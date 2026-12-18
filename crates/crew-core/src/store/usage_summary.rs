use std::collections::{BTreeMap, BTreeSet, HashSet};

use rusqlite::params;

use super::usage::SLOT_MS;
use super::{Result, Store, StoreError};
use crate::usage::{
    CostByType, DayUsage, ModelUsage, Part, PriceTable, TokenCounts, Tool, ToolUsage, UsageQuery,
    UsageSummary,
};

pub(crate) struct BucketRow {
    pub tool: Tool,
    pub session: String,
    pub model: String,
    pub slot: i64,
    pub tokens: TokenCounts,
}

/// The day an instant falls in, if any.
pub(crate) fn day_of(q: &UsageQuery, at_ms: i64) -> Option<usize> {
    if at_ms >= q.until_ms {
        return None;
    }
    q.day_starts_ms
        .partition_point(|start| *start <= at_ms)
        .checked_sub(1)
}

pub(crate) fn tool_index(tool: Tool) -> usize {
    Tool::ALL.iter().position(|t| *t == tool).unwrap_or(0)
}

pub(crate) fn day_part(day: &mut DayUsage, tool: Tool) -> &mut Part {
    day.part_mut(tool)
}

impl Store {
    pub(super) fn usage_rows(&self, q: &UsageQuery) -> Result<Vec<BucketRow>> {
        let first = q.day_starts_ms[0];
        let mut stmt = self.conn.prepare_cached(
            "SELECT f.tool, b.session, b.model, b.slot, SUM(b.input), SUM(b.cache_read), \
             SUM(b.cache_write_5m), SUM(b.cache_write_1h), SUM(b.output), SUM(b.reasoning) \
             FROM usage_buckets b JOIN usage_files f ON f.id = b.file_id \
             WHERE b.slot >= ?1 AND b.slot < ?2 \
             GROUP BY f.tool, b.session, b.model, b.slot",
        )?;
        let lo = first.div_euclid(SLOT_MS) + i64::from(first.rem_euclid(SLOT_MS) != 0);
        let hi = q.until_ms.div_euclid(SLOT_MS) + i64::from(q.until_ms.rem_euclid(SLOT_MS) != 0);
        let rows = stmt.query_map(params![lo, hi], |r| {
            let n = |i: usize| r.get::<_, i64>(i).map(|v| v.max(0) as u64);
            Ok((
                r.get::<_, String>(0)?,
                BucketRow {
                    tool: Tool::Claude,
                    session: r.get(1)?,
                    model: r.get(2)?,
                    slot: r.get(3)?,
                    tokens: TokenCounts {
                        input: n(4)?,
                        cache_read: n(5)?,
                        cache_write_5m: n(6)?,
                        cache_write_1h: n(7)?,
                        output: n(8)?,
                        reasoning: n(9)?,
                    },
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (tool, row) = row?;
            let Some(tool) = Tool::parse(&tool) else {
                continue;
            };
            out.push(BucketRow { tool, ..row });
        }
        Ok(out)
    }

    pub fn usage_summary(&self, q: &UsageQuery, prices: &PriceTable) -> Result<UsageSummary> {
        if q.day_starts_ms.is_empty() || q.day_starts_ms.windows(2).any(|w| w[0] >= w[1]) {
            return Err(StoreError::Invalid(
                "usage days must be given oldest first".into(),
            ));
        }
        let rows = self.usage_rows(q)?;

        let mut s = UsageSummary {
            days: q
                .day_starts_ms
                .iter()
                .map(|start| DayUsage {
                    start_ms: *start,
                    ..DayUsage::default()
                })
                .collect(),
            tools: Tool::ALL
                .iter()
                .map(|tool| ToolUsage {
                    tool: *tool,
                    ..ToolUsage::default()
                })
                .collect(),
            ..UsageSummary::default()
        };
        let mut sessions: HashSet<(Tool, &str)> = HashSet::new();
        let mut tool_sessions: [HashSet<&str>; 4] = Default::default();
        let mut day_sessions: Vec<HashSet<(Tool, &str)>> = vec![HashSet::new(); s.days.len()];
        let mut models: BTreeMap<(Tool, &str), (ModelUsage, HashSet<&str>)> = BTreeMap::new();
        let mut unpriced = BTreeSet::new();
        let mut by_type = CostByType::default();

        for row in &rows {
            let Some(day) = day_of(q, row.slot * SLOT_MS) else {
                continue;
            };
            let priced = prices.cost(&row.model, &row.tokens);
            let cost = priced.map_or(0, |p| p.total_micros());
            if let Some(p) = priced {
                by_type.input_micros += p.input_micros;
                by_type.cache_read_micros += p.cache_read_micros;
                by_type.cache_write_micros += p.cache_write_micros;
                by_type.output_micros += p.output_micros;
                s.totals.savings_micros += p.savings_micros;
                s.days[day].savings.cost_micros += p.savings_micros;
            } else {
                unpriced.insert(row.model.as_str());
            }
            let processed = row.tokens.processed();
            s.totals.cost_micros += cost;
            s.totals.tokens.add(&row.tokens);
            sessions.insert((row.tool, &row.session));
            tool_sessions[tool_index(row.tool)].insert(&row.session);
            day_sessions[day].insert((row.tool, &row.session));

            let t = &mut s.tools[tool_index(row.tool)];
            t.cost_micros += cost;
            t.tokens += processed;
            let part = day_part(&mut s.days[day], row.tool);
            part.cost_micros += cost;
            part.tokens += processed;
            s.days[day].savings.tokens += row.tokens.cache_read;

            let (m, m_sessions) = models.entry((row.tool, &row.model)).or_insert_with(|| {
                (
                    ModelUsage {
                        tool: row.tool,
                        model: row.model.clone(),
                        ..ModelUsage::default()
                    },
                    HashSet::new(),
                )
            });
            m.tokens.add(&row.tokens);
            if priced.is_some() {
                *m.cost_micros.get_or_insert(0) += cost;
            }
            m_sessions.insert(&row.session);
        }

        s.totals.sessions = sessions.len() as u32;
        for (t, set) in s.tools.iter_mut().zip(&tool_sessions) {
            t.sessions = set.len() as u32;
        }
        for (d, set) in s.days.iter_mut().zip(&day_sessions) {
            d.sessions = set.len() as u32;
        }
        s.models = models
            .into_values()
            .map(|(mut m, set)| {
                m.sessions = set.len() as u32;
                m
            })
            .collect();
        s.models.sort_by(|a, b| {
            b.cost_micros
                .unwrap_or(0)
                .cmp(&a.cost_micros.unwrap_or(0))
                .then(b.tokens.processed().cmp(&a.tokens.processed()))
        });
        s.unpriced = unpriced.into_iter().map(str::to_string).collect();
        s.cost_by_type = by_type;
        self.usage_crew(q, prices, &rows, &mut s)?;
        // Grok and Gemini show only once Crew has run them.
        s.tools.retain(|t| {
            matches!(t.tool, Tool::Claude | Tool::Codex) || t.tokens > 0 || t.cost_micros > 0
        });
        Ok(s)
    }
}
