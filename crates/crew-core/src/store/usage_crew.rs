use std::collections::{HashMap, HashSet};

use rusqlite::params;

use super::usage::SLOT_MS;
use super::usage_summary::{BucketRow, day_of, day_part, tool_index};
use super::{RUN_COLUMNS, Result, Store, StoredRun, read_run};
use crate::agent::Runtime;
use crate::ids::{AgentId, ChannelId, JobId, ProjectId, ThreadId};
use crate::usage::{
    AgentUsage, ChannelUsage, JobUsage, PriceTable, ProjectUsage, ThreadUsage, TokenCounts, Tool,
    UsageQuery, UsageSummary,
};

const TOP_THREADS: usize = 10;

/// `None` for runtimes whose usage Crew doesn't count yet.
fn run_tool(r: &StoredRun) -> Option<Tool> {
    match r.runtime {
        Runtime::ClaudeCode => Some(Tool::Claude),
        Runtime::Codex => Some(Tool::Codex),
        Runtime::Grok | Runtime::Gemini => None,
    }
}

/// Part of a bucket row that belongs to one run.
pub(crate) struct Piece {
    pub run: usize,
    pub row: usize,
    pub tokens: TokenCounts,
    /// The run's share of the row; the row's cost is split by it.
    pub weight: u64,
}

/// Gives each bucket row of a Crew session to its runs. Several runs on one
/// session (resumed runs) split a slot by how long each was active in it,
/// field by field with the largest-remainder method so sums stay exact.
pub(crate) fn attribute(rows: &[BucketRow], runs: &[StoredRun], until_ms: i64) -> Vec<Piece> {
    let mut by_session: HashMap<(Tool, &str), Vec<usize>> = HashMap::new();
    for (i, r) in runs.iter().enumerate() {
        if let (false, Some(tool)) = (r.session_id.is_empty(), run_tool(r)) {
            by_session
                .entry((tool, r.session_id.as_str()))
                .or_default()
                .push(i);
        }
    }
    for group in by_session.values_mut() {
        group.sort_by_key(|i| (runs[*i].started_at, runs[*i].ord));
    }

    let mut pieces = Vec::new();
    for (row_i, row) in rows.iter().enumerate() {
        let Some(group) = by_session.get(&(row.tool, row.session.as_str())) else {
            continue;
        };
        if let [only] = group.as_slice() {
            pieces.push(Piece {
                run: *only,
                row: row_i,
                tokens: row.tokens,
                weight: 1,
            });
            continue;
        }
        let (h0, h1) = (row.slot * SLOT_MS, (row.slot + 1) * SLOT_MS);
        let span = |i: usize| {
            let r = &runs[i];
            (
                r.started_at,
                r.ended_at.unwrap_or(until_ms).max(r.started_at),
            )
        };
        let weights: Vec<u64> = group
            .iter()
            .map(|i| {
                let (a, b) = span(*i);
                (b.min(h1) - a.max(h0)).max(0) as u64
            })
            .collect();
        if weights.iter().all(|w| *w == 0) {
            let distance = |i: &usize| {
                let (a, b) = span(*i);
                if b < h0 {
                    h0 - b
                } else if a >= h1 {
                    a - h1
                } else {
                    0
                }
            };
            let nearest = *group
                .iter()
                .min_by_key(|i| distance(i))
                .unwrap_or(&group[0]);
            pieces.push(Piece {
                run: nearest,
                row: row_i,
                tokens: row.tokens,
                weight: 1,
            });
            continue;
        }
        let t = &row.tokens;
        let fields = [
            split(t.input, &weights),
            split(t.cache_read, &weights),
            split(t.cache_write_5m, &weights),
            split(t.cache_write_1h, &weights),
            split(t.output, &weights),
            split(t.reasoning, &weights),
        ];
        for (k, run) in group.iter().enumerate() {
            let tokens = TokenCounts {
                input: fields[0][k],
                cache_read: fields[1][k],
                cache_write_5m: fields[2][k],
                cache_write_1h: fields[3][k],
                output: fields[4][k],
                reasoning: fields[5][k],
            };
            pieces.push(Piece {
                run: *run,
                row: row_i,
                tokens,
                weight: weights[k],
            });
        }
    }
    pieces
}

fn split(total: u64, weights: &[u64]) -> Vec<u64> {
    let sum: u128 = weights.iter().map(|w| u128::from(*w)).sum();
    let mut out = Vec::with_capacity(weights.len());
    let mut remainders = Vec::with_capacity(weights.len());
    for (i, w) in weights.iter().enumerate() {
        let q = u128::from(total) * u128::from(*w);
        out.push((q / sum) as u64);
        remainders.push((q % sum, i));
    }
    let left = total - out.iter().sum::<u64>();
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, i) in remainders.into_iter().take(left as usize) {
        out[i] += 1;
    }
    out
}

#[derive(Default)]
struct Bucket {
    cost: u64,
    tokens: u64,
}

impl Bucket {
    fn add(&mut self, cost: u64, tokens: u64) {
        self.cost += cost;
        self.tokens += tokens;
    }
}

#[derive(Default)]
struct ThreadAcc {
    total: Bucket,
    by_agent: HashMap<AgentId, u64>,
    by_model: HashMap<String, u64>,
    from_record: bool,
}

#[derive(Default)]
struct Acc {
    runs: HashSet<usize>,
    sessions: HashSet<(Tool, String)>,
    agents: HashMap<AgentId, (Bucket, HashSet<usize>, bool)>,
    projects: HashMap<ProjectId, (Bucket, HashMap<ChannelId, Bucket>)>,
    threads: HashMap<ThreadId, ThreadAcc>,
    jobs: HashMap<JobId, (u64, HashSet<usize>, Vec<u64>)>,
    day_runs: HashSet<(usize, usize)>,
}

struct Share<'a> {
    run: usize,
    day: usize,
    model: Option<&'a str>,
    cost: u64,
    tokens: u64,
    from_record: bool,
}

impl Acc {
    fn add(
        &mut self,
        s: &mut UsageSummary,
        run: &StoredRun,
        place: Option<&(ChannelId, ProjectId)>,
        x: Share,
    ) {
        self.runs.insert(x.run);
        if self.day_runs.insert((x.day, x.run)) {
            s.days[x.day].crew_runs += 1;
        }
        let a = self.agents.entry(run.agent).or_default();
        a.0.add(x.cost, x.tokens);
        a.1.insert(x.run);
        a.2 |= x.from_record;
        let t = self.threads.entry(run.thread).or_default();
        t.total.add(x.cost, x.tokens);
        *t.by_agent.entry(run.agent).or_default() += x.cost;
        if let Some(m) = x.model {
            *t.by_model.entry(m.to_string()).or_default() += x.cost;
        }
        t.from_record |= x.from_record;
        if let Some((channel, project)) = place {
            let p = self.projects.entry(*project).or_default();
            p.0.add(x.cost, x.tokens);
            p.1.entry(*channel).or_default().add(x.cost, x.tokens);
        }
        if let Some(job) = run.job {
            let days = s.days.len();
            let j = self
                .jobs
                .entry(job)
                .or_insert_with(|| (0, HashSet::new(), vec![0; days]));
            j.0 += x.cost;
            j.1.insert(x.run);
            j.2[x.day] += x.cost;
        }
        s.crew.cost_micros += x.cost;
        s.crew.tokens += x.tokens;
        s.days[x.day].crew.cost_micros += x.cost;
        s.days[x.day].crew.tokens += x.tokens;
    }
}

impl Store {
    pub(super) fn usage_crew(
        &self,
        q: &UsageQuery,
        prices: &PriceTable,
        rows: &[BucketRow],
        s: &mut UsageSummary,
    ) -> Result<()> {
        let first = q.day_starts_ms[0];
        let runs: Vec<StoredRun> = {
            let mut stmt = self.conn.prepare_cached(&format!(
                "{RUN_COLUMNS} WHERE session_id <> '' OR ended_at >= ?1 ORDER BY ord"
            ))?;
            let rows = stmt.query_map(params![first], read_run)?;
            rows.map(|r| r?).collect::<Result<_>>()?
        };
        if runs.is_empty() {
            return Ok(());
        }
        let places: HashMap<ThreadId, (ChannelId, ProjectId)> = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT t.id, t.channel_id, c.project_id FROM threads t \
                 JOIN channels c ON c.id = t.channel_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    ThreadId(super::uuid_col(r, 0)?),
                    (
                        ChannelId(super::uuid_col(r, 1)?),
                        ProjectId(super::uuid_col(r, 2)?),
                    ),
                ))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        let mut acc = Acc::default();

        let pieces = attribute(rows, &runs, q.until_ms);
        for group in pieces.chunk_by(|a, b| a.row == b.row) {
            let row = &rows[group[0].row];
            let Some(day) = day_of(q, row.slot * SLOT_MS) else {
                continue;
            };
            // Priced once per row, like the global totals, so Crew never
            // rounds past them.
            let row_cost = prices
                .cost(&row.model, &row.tokens)
                .map_or(0, |p| p.total_micros());
            let weights: Vec<u64> = group.iter().map(|p| p.weight).collect();
            let costs = split(row_cost, &weights);
            for (piece, cost) in group.iter().zip(costs) {
                if piece.tokens.is_empty() && cost == 0 {
                    continue;
                }
                acc.sessions.insert((row.tool, row.session.clone()));
                acc.add(
                    s,
                    &runs[piece.run],
                    places.get(&runs[piece.run].thread),
                    Share {
                        run: piece.run,
                        day,
                        model: Some(&row.model),
                        cost,
                        tokens: piece.tokens.processed(),
                        from_record: false,
                    },
                );
            }
        }

        let logged = self.logged_sessions(&runs)?;
        let mut record_sessions: HashSet<(Tool, &str)> = HashSet::new();
        for (i, run) in runs.iter().enumerate() {
            let Some(tool) = run_tool(run) else { continue };
            let Some(ended) = run.ended_at else { continue };
            let Some(day) = day_of(q, ended) else {
                continue;
            };
            if run.spend.is_empty()
                || acc.runs.contains(&i)
                || logged.contains(&(tool, run.session_id.clone()))
            {
                continue;
            }
            let tokens = TokenCounts {
                input: run.spend.input_tokens,
                cache_read: run.spend.cache_read_tokens,
                cache_write_5m: run.spend.cache_write_tokens,
                output: run.spend.output_tokens,
                ..TokenCounts::default()
            };
            let cost = run.spend.cost_micros.unwrap_or(0);
            let processed = tokens.processed();
            acc.add(
                s,
                run,
                places.get(&run.thread),
                Share {
                    run: i,
                    day,
                    model: None,
                    cost,
                    tokens: processed,
                    from_record: true,
                },
            );
            s.crew.from_record_micros += cost;
            s.crew.from_record_runs += 1;
            s.totals.cost_micros += cost;
            s.totals.tokens.add(&tokens);
            let t = &mut s.tools[tool_index(tool)];
            t.cost_micros += cost;
            t.tokens += processed;
            let part = day_part(&mut s.days[day], tool);
            part.cost_micros += cost;
            part.tokens += processed;
            if run.session_id.is_empty() || record_sessions.insert((tool, &run.session_id)) {
                s.totals.sessions += 1;
                s.tools[tool_index(tool)].sessions += 1;
                s.days[day].sessions += 1;
            }
        }

        s.crew.runs = acc.runs.len() as u32;
        s.crew.sessions = acc.sessions.len() as u32;
        s.agents = acc
            .agents
            .into_iter()
            .map(|(agent, (b, runs, from_record))| AgentUsage {
                agent,
                runs: runs.len() as u32,
                cost_micros: b.cost,
                tokens: b.tokens,
                from_record,
            })
            .collect();
        s.agents.sort_by(|a, b| {
            b.cost_micros
                .cmp(&a.cost_micros)
                .then(b.tokens.cmp(&a.tokens))
        });
        s.projects = acc
            .projects
            .into_iter()
            .map(|(project, (b, channels))| {
                let mut channels: Vec<ChannelUsage> = channels
                    .into_iter()
                    .map(|(channel, c)| ChannelUsage {
                        channel,
                        cost_micros: c.cost,
                        tokens: c.tokens,
                    })
                    .collect();
                channels.sort_by(|a, b| {
                    b.cost_micros
                        .cmp(&a.cost_micros)
                        .then(b.tokens.cmp(&a.tokens))
                });
                ProjectUsage {
                    project,
                    cost_micros: b.cost,
                    tokens: b.tokens,
                    channels,
                }
            })
            .collect();
        s.projects.sort_by(|a, b| {
            b.cost_micros
                .cmp(&a.cost_micros)
                .then(b.tokens.cmp(&a.tokens))
        });
        s.threads = acc
            .threads
            .into_iter()
            .map(|(thread, t)| {
                let agent = t
                    .by_agent
                    .iter()
                    .max_by_key(|(id, cost)| (**cost, std::cmp::Reverse(id.0)))
                    .map(|(id, _)| *id)
                    .unwrap_or_default();
                let mut models: Vec<(String, u64)> = t.by_model.into_iter().collect();
                models.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                ThreadUsage {
                    thread,
                    agent,
                    cost_micros: t.total.cost,
                    tokens: t.total.tokens,
                    models: models.into_iter().map(|(m, _)| m).collect(),
                    from_record: t.from_record,
                }
            })
            .collect();
        s.threads.sort_by(|a, b| {
            b.cost_micros
                .cmp(&a.cost_micros)
                .then(b.tokens.cmp(&a.tokens))
        });
        s.threads.truncate(TOP_THREADS);
        s.jobs = acc
            .jobs
            .into_iter()
            .map(|(job, (cost, runs, per_day))| JobUsage {
                job,
                runs: runs.len() as u32,
                cost_micros: cost,
                per_day,
            })
            .collect();
        s.jobs.sort_by_key(|j| std::cmp::Reverse(j.cost_micros));
        Ok(())
    }

    /// The run sessions that have any indexed log, in or out of the range.
    fn logged_sessions(&self, runs: &[StoredRun]) -> Result<HashSet<(Tool, String)>> {
        let sessions: Vec<&str> = runs
            .iter()
            .filter(|r| r.ended_at.is_some() && !r.session_id.is_empty() && !r.spend.is_empty())
            .map(|r| r.session_id.as_str())
            .collect();
        if sessions.is_empty() {
            return Ok(HashSet::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT f.tool, b.session FROM usage_buckets b \
             JOIN usage_files f ON f.id = b.file_id \
             WHERE b.session IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = stmt.query_map([serde_json::to_string(&sessions)?], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = HashSet::new();
        for row in rows {
            let (tool, session) = row?;
            if let Some(tool) = Tool::parse(&tool) {
                out.insert((tool, session));
            }
        }
        Ok(out)
    }
}
