use chrono::{Datelike as _, NaiveDate, TimeZone};
use crew_core::usage::Tool;
use crew_proto::UsageSummary;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::chart::{CLAUDE, CODEX, day_label, hour_label, short_tokens};
use super::controls::selected_label;
use super::{money, share, value_of};
use crate::prefs::{Breakdown, UsageRange, UsageUnit};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::running_view::RunningView;
use crate::ui::workspace::Workspace;

const TABS: [(Breakdown, &str, &str); 5] = [
    (Breakdown::Models, "models", "Models"),
    (Breakdown::Agents, "agents", "Agents"),
    (Breakdown::Projects, "projects", "Projects"),
    (Breakdown::Threads, "threads", "Threads"),
    (Breakdown::Jobs, "jobs", "Jobs"),
];

fn model_value(m: &crew_core::usage::ModelUsage, unit: UsageUnit) -> u64 {
    value_of(m.cost_micros.unwrap_or(0), m.tokens.processed(), unit)
}

/// Each model's value, and what only Crew's record holds, which together
/// make the total.
pub(super) fn model_values(s: &UsageSummary, unit: UsageUnit) -> (Vec<u64>, u64) {
    let values: Vec<u64> = s.models.iter().map(|m| model_value(m, unit)).collect();
    let whole = value_of(s.totals.cost_micros, s.totals.tokens.processed(), unit);
    let known: u64 = values.iter().sum();
    (values, whole.saturating_sub(known))
}

const FROM_RECORD: &str = " · from Crew's record";

/// Each Monday from the days' starts, with the cost of its days in range.
pub(super) fn job_weeks_in<Tz: TimeZone>(
    tz: &Tz,
    day_starts: &[i64],
    per_day: &[u64],
) -> Vec<(NaiveDate, u64)> {
    let mut weeks: Vec<(NaiveDate, u64)> = Vec::new();
    for (start, cost) in day_starts.iter().zip(per_day) {
        let Some(day) = tz.timestamp_millis_opt(*start).single() else {
            continue;
        };
        let day = day.date_naive();
        let monday = day - chrono::Days::new(day.weekday().num_days_from_monday().into());
        match weeks.last_mut() {
            Some((m, c)) if *m == monday => *c += cost,
            _ => weeks.push((monday, *cost)),
        }
    }
    weeks
}

/// "Week of Dec 14 · $1.20".
pub(super) fn week_line(monday: NaiveDate, micros: u64) -> String {
    format!("Week of {} · {}", monday.format("%b %-d"), money(micros))
}

fn runs(n: u32) -> String {
    format!("{n} {}", if n == 1 { "run" } else { "runs" })
}

fn show(v: u64, unit: UsageUnit) -> String {
    match unit {
        UsageUnit::Cost => money(v),
        UsageUnit::Tokens => short_tokens(v),
    }
}

fn fraction(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.
    } else {
        (part as f32 / whole as f32).clamp(0., 1.)
    }
}

struct Row {
    id: String,
    name: String,
    description: String,
    rank: Option<usize>,
    swatch: Option<&'static str>,
    meta: String,
    value: String,
    part: u64,
    whole: u64,
    indent: bool,
}

fn row(r: Row) -> Stateful<Div> {
    let pct = share(r.part, r.whole);
    let part = |name: &str| SharedString::from(format!("{}-{name}", r.id));
    let (name_id, meta_id, value_id, pct_id, bar_id) = (
        part("name"),
        part("meta"),
        part("value"),
        part("pct"),
        part("bar"),
    );
    div()
        .id(SharedString::from(r.id))
        .flex()
        .items_center()
        .gap(ui_px(12.))
        .h(scale::row(32.))
        .px(ui_px(8.))
        .rounded(ui_px(5.))
        .text_size(scale::text(13.))
        .aria_label(r.name.clone())
        .aria_description(r.description)
        .when(r.indent, |d| d.pl(ui_px(28.)))
        .children(r.rank.map(|n| {
            div()
                .w(ui_px(16.))
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .child(n.to_string())
        }))
        .children(r.swatch.map(|t| {
            div()
                .flex_none()
                .size(ui_px(8.))
                .rounded(ui_px(2.))
                .bg(color(t))
        }))
        .child(
            div()
                .id(name_id)
                .flex_1()
                .min_w(scale::text(90.))
                .truncate()
                .when(r.indent, |d| d.text_color(color("text-secondary")))
                .child(r.name)
                .test_support(),
        )
        .child(
            div()
                .id(meta_id)
                .min_w_0()
                .truncate()
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .aria_label(r.meta.clone())
                .child(r.meta)
                .test_support(),
        )
        .child(
            div()
                .id(value_id)
                .flex_none()
                .min_w(scale::text(84.))
                .flex()
                .justify_end()
                .font_weight(weight(FontWeight::MEDIUM))
                .child(r.value)
                .test_support(),
        )
        .child(
            div()
                .id(bar_id)
                .w(ui_px(160.))
                .min_w_0()
                // Gives up width well before the numbers beside it do.
                .flex_shrink(1000.)
                .h(ui_px(5.))
                .rounded(ui_px(3.))
                .bg(color("surface-300"))
                .child(
                    div()
                        .h_full()
                        .rounded(ui_px(3.))
                        .w(relative(fraction(r.part, r.whole)))
                        .bg(color(r.swatch.unwrap_or("accent-blue"))),
                )
                .test_support(),
        )
        .child(
            div()
                .id(pct_id)
                .flex_none()
                .min_w(scale::text(40.))
                .flex()
                .justify_end()
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .child(pct)
                .test_support(),
        )
}

/// "Forge", "Forge (deleted)", or "Deleted agent" once nothing is left of it.
fn agent_name(state: &crate::model::State, agent: crew_core::ids::AgentId) -> String {
    match state.agent(agent) {
        Some(a) if a.deleted_at.is_some() => format!("{} (deleted)", a.spec.name),
        Some(a) => a.spec.name.clone(),
        None => "Deleted agent".into(),
    }
}

fn tool_token(tool: Tool) -> &'static str {
    if tool == Tool::Claude { CLAUDE } else { CODEX }
}

fn note(id: &'static str, text: &'static str) -> impl IntoElement {
    div()
        .id(id)
        .text_size(scale::text(12.))
        .text_color(color("text-tertiary"))
        .aria_label(text)
        .child(text)
        .test_support()
}

fn seg_button(id: String, label: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .h_full()
        .px(ui_px(10.))
        .rounded(ui_px(5.))
        .cursor_pointer()
        .text_size(scale::text(12.))
        .when(on, |c| {
            c.bg(color("surface-300"))
                .font_weight(weight(FontWeight::MEDIUM))
        })
        .when(!on, |c| {
            c.text_color(color("text-secondary"))
                .hover(|c| c.bg(color("surface-200")))
        })
        .aria_label(selected_label(label, on))
        .child(label)
}

fn seg(children: impl IntoIterator<Item = impl IntoElement>) -> Div {
    div()
        .flex()
        .items_center()
        .h(scale::row(26.))
        .p(ui_px(2.))
        .gap(ui_px(2.))
        .rounded(ui_px(7.))
        .border_1()
        .border_color(color("border-100"))
        .children(children)
}

impl Workspace {
    pub(in crate::ui) fn set_usage_breakdown(
        &mut self,
        breakdown: Breakdown,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.running.as_mut() {
            view.usage_tab.prefs.breakdown = breakdown;
        }
        self.save_usage_prefs(cx);
    }

    fn set_models_by_day(&mut self, by_day: bool, cx: &mut Context<Self>) {
        if let Some(view) = self.running.as_mut() {
            view.usage_tab.models_by_day = by_day;
        }
        cx.notify();
    }

    pub(super) fn render_breakdown(
        &self,
        view: &RunningView,
        s: &UsageSummary,
        m: &mut super::motion::Motion,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &view.usage_tab;
        let open = tab.prefs.breakdown;
        let tabs = TABS.map(|(b, key, label)| {
            seg_button(format!("usage-breakdown-{key}"), label, b == open)
                .on_click(cx.listener(move |this, _, _, cx| this.set_usage_breakdown(b, cx)))
                .test_support()
        });
        let (title, header): (&str, AnyElement) =
            match open {
                Breakdown::Models => (
                    if tab.models_by_day {
                        "By day"
                    } else {
                        "By model"
                    },
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(12.))
                        .child(note("usage-everything", "Everything on this Mac."))
                        .child(seg([(false, "model", "By model"), (true, "day", "By day")]
                            .map(|(by_day, key, label)| {
                                seg_button(
                                    format!("usage-models-by-{key}"),
                                    label,
                                    tab.models_by_day == by_day,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_models_by_day(by_day, cx)
                                }))
                                .test_support()
                            })))
                        .into_any_element(),
                ),
                other => (
                    match other {
                        Breakdown::Agents => "By agent",
                        Breakdown::Projects => "Projects and channels",
                        Breakdown::Threads => "Threads that cost the most",
                        _ => "Cost per week",
                    },
                    note("usage-crew-only", "Crew's own runs only.").into_any_element(),
                ),
            };
        let rows: Vec<AnyElement> = match open {
            Breakdown::Models if tab.models_by_day => self.day_rows(tab.shown, s, tab.prefs.unit),
            Breakdown::Models => self.model_rows(s, tab.prefs.unit),
            Breakdown::Agents => self.agent_rows(s, tab.prefs.unit),
            Breakdown::Projects => self.project_rows(view, s, tab.prefs.unit),
            Breakdown::Threads => self.thread_rows(s, tab.prefs.unit, cx),
            Breakdown::Jobs => self.job_rows(s),
        };
        div()
            .id("usage-breakdown")
            .flex()
            .flex_col()
            .gap(ui_px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(12.))
                    .child(
                        div()
                            .text_size(scale::text(15.))
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .child("Breakdown"),
                    )
                    .child(div().flex_1())
                    .child(seg(tabs)),
            )
            .child(
                div()
                    .id("usage-breakdown-box")
                    .p(ui_px(16.))
                    .rounded(ui_px(8.))
                    .border_1()
                    .border_color(color("border-100"))
                    .bg(color("surface-100"))
                    .overflow_hidden()
                    .child(
                        m.slide_in(
                            TABS.iter().position(|t| t.0 == open).unwrap_or(0),
                            div()
                                .id("usage-breakdown-content")
                                .flex()
                                .flex_col()
                                .gap(ui_px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .mb(ui_px(8.))
                                        .child(
                                            div()
                                                .text_size(scale::text(13.))
                                                .font_weight(weight(FontWeight::SEMIBOLD))
                                                .child(title),
                                        )
                                        .child(div().flex_1())
                                        .child(header),
                                )
                                .when(rows.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .id("usage-breakdown-empty")
                                            .py(ui_px(8.))
                                            .text_size(scale::text(12.))
                                            .text_color(color("text-tertiary"))
                                            .aria_label("Nothing in this range.")
                                            .child("Nothing in this range.")
                                            .test_support(),
                                    )
                                })
                                .children(rows)
                                .test_support(),
                        ),
                    )
                    .test_support(),
            )
            .test_support()
            .into_any_element()
    }

    fn model_rows(&self, s: &UsageSummary, unit: UsageUnit) -> Vec<AnyElement> {
        let whole = value_of(s.totals.cost_micros, s.totals.tokens.processed(), unit);
        let (_, record) = model_values(s, unit);
        let mut models: Vec<_> = s.models.iter().collect();
        let value = |m: &crew_core::usage::ModelUsage| model_value(m, unit);
        models.sort_by_key(|m| std::cmp::Reverse(value(m)));
        let record_row = (record > 0).then(|| {
            let v = show(record, unit);
            row(Row {
                id: "usage-model-record".into(),
                name: "From Crew's record".into(),
                description: format!("{v} · {}", share(record, whole)),
                rank: None,
                swatch: Some("text-tertiary"),
                meta: "older Crew runs, model not logged".into(),
                value: v,
                part: record,
                whole,
                indent: false,
            })
            .test_support()
            .into_any_element()
        });
        models
            .into_iter()
            .enumerate()
            .map(|(i, m)| {
                let tokens = short_tokens(m.tokens.processed());
                let cost = m
                    .cost_micros
                    .map_or_else(|| "no published price".to_string(), money);
                let part = value(m);
                row(Row {
                    id: format!("usage-model-{}-{}", m.tool.as_str(), m.model),
                    name: m.model.clone(),
                    description: format!("{tokens} · {cost} · {}", share(part, whole)),
                    rank: Some(i + 1),
                    swatch: Some(tool_token(m.tool)),
                    meta: match unit {
                        UsageUnit::Cost => format!("{tokens} tokens"),
                        UsageUnit::Tokens => cost.clone(),
                    },
                    value: match (unit, m.cost_micros) {
                        (UsageUnit::Cost, None) => "—".into(),
                        _ => show(part, unit),
                    },
                    part,
                    whole,
                    indent: false,
                })
                .test_support()
                .into_any_element()
            })
            .chain(record_row)
            .collect()
    }

    fn day_rows(&self, shown: UsageRange, s: &UsageSummary, unit: UsageUnit) -> Vec<AnyElement> {
        let value = |d: &crew_core::usage::DayUsage| {
            value_of(
                d.claude.cost_micros + d.codex.cost_micros,
                d.claude.tokens + d.codex.tokens,
                unit,
            )
        };
        let whole: u64 = s.days.iter().map(value).sum();
        s.days
            .iter()
            .rev()
            .filter(|d| d.sessions > 0)
            .enumerate()
            .map(|(i, d)| {
                let v = show(value(d), unit);
                let sessions = if d.sessions == 1 {
                    "1 session".to_string()
                } else {
                    format!("{} sessions", d.sessions)
                };
                row(Row {
                    id: format!("usage-day-row-{i}"),
                    name: if shown == UsageRange::Today {
                        hour_label(d.start_ms)
                    } else {
                        day_label(d.start_ms)
                    },
                    description: format!("{sessions} · {v}"),
                    rank: None,
                    swatch: None,
                    meta: sessions,
                    value: v,
                    part: value(d),
                    whole,
                    indent: false,
                })
                .test_support()
                .into_any_element()
            })
            .collect()
    }

    fn agent_rows(&self, s: &UsageSummary, unit: UsageUnit) -> Vec<AnyElement> {
        let state = self.state();
        let whole = value_of(s.crew.cost_micros, s.crew.tokens, unit);
        s.agents
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let part = value_of(a.cost_micros, a.tokens, unit);
                let v = show(part, unit);
                let mark = if a.from_record { FROM_RECORD } else { "" };
                row(Row {
                    id: format!("usage-agent-{}", a.agent),
                    name: agent_name(state, a.agent),
                    description: format!("{} · {v}{mark}", runs(a.runs)),
                    rank: Some(i + 1),
                    swatch: None,
                    meta: runs(a.runs),
                    value: v,
                    part,
                    whole,
                    indent: false,
                })
                .test_support()
                .into_any_element()
            })
            .collect()
    }

    fn project_rows(
        &self,
        view: &RunningView,
        s: &UsageSummary,
        unit: UsageUnit,
    ) -> Vec<AnyElement> {
        let state = self.state();
        let only = self.running_project(view);
        let whole = value_of(s.crew.cost_micros, s.crew.tokens, unit);
        let mut rows = Vec::new();
        for p in s
            .projects
            .iter()
            .filter(|p| only.is_none_or(|o| o == p.project))
        {
            let part = value_of(p.cost_micros, p.tokens, unit);
            let v = show(part, unit);
            rows.push(
                row(Row {
                    id: format!("usage-project-{}", p.project),
                    name: state
                        .project(p.project)
                        .map_or_else(|| "Deleted project".into(), |x| x.name.clone()),
                    description: v.clone(),
                    rank: None,
                    swatch: None,
                    meta: String::new(),
                    value: v,
                    part,
                    whole,
                    indent: false,
                })
                .test_support()
                .into_any_element(),
            );
            for c in &p.channels {
                let part = value_of(c.cost_micros, c.tokens, unit);
                let v = show(part, unit);
                rows.push(
                    row(Row {
                        id: format!("usage-channel-{}", c.channel),
                        name: state
                            .channel(c.channel)
                            .map_or_else(|| "Deleted channel".into(), |x| format!("#{}", x.name)),
                        description: v.clone(),
                        rank: None,
                        swatch: None,
                        meta: String::new(),
                        value: v,
                        part,
                        whole,
                        indent: true,
                    })
                    .test_support()
                    .into_any_element(),
                );
            }
        }
        rows
    }

    fn thread_rows(
        &self,
        s: &UsageSummary,
        unit: UsageUnit,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let state = self.state();
        let whole = value_of(s.crew.cost_micros, s.crew.tokens, unit);
        s.threads
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let part = value_of(t.cost_micros, t.tokens, unit);
                let v = show(part, unit);
                let agent = agent_name(state, t.agent);
                let mark = if t.from_record { FROM_RECORD } else { "" };
                let thread = t.thread;
                let exists = state.thread(thread).is_some();
                let models = if t.models.is_empty() {
                    "No model recorded".to_string()
                } else {
                    format!("Models: {}", t.models.join(", "))
                };
                row(Row {
                    id: format!("usage-thread-{thread}"),
                    name: state
                        .thread(thread)
                        .map_or_else(|| "Deleted thread".into(), |x| x.title.clone()),
                    description: format!("{agent} · {v}{mark}"),
                    rank: Some(i + 1),
                    swatch: None,
                    meta: agent,
                    value: v,
                    part,
                    whole,
                    indent: false,
                })
                .tooltip(move |window, cx| Tooltip::new(models.clone()).build(window, cx))
                .when(exists, |r| {
                    r.cursor_pointer()
                        .hover(|r| r.bg(color("surface-200")))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_thread(thread, window, cx)
                        }))
                })
                .test_support()
                .into_any_element()
            })
            .collect()
    }

    fn job_rows(&self, s: &UsageSummary) -> Vec<AnyElement> {
        let state = self.state();
        let starts: Vec<i64> = s.days.iter().map(|d| d.start_ms).collect();
        let whole: u64 = s.jobs.iter().map(|j| j.cost_micros).sum();
        let mut rows = Vec::new();
        for j in &s.jobs {
            let id = format!("usage-job-{}", j.job);
            let name = state
                .job(j.job)
                .map_or_else(|| "Deleted job".into(), |x| x.name.clone());
            rows.push(
                row(Row {
                    id: id.clone(),
                    name,
                    description: format!("{} · {} this range", runs(j.runs), money(j.cost_micros)),
                    rank: None,
                    swatch: None,
                    meta: runs(j.runs),
                    value: money(j.cost_micros),
                    part: j.cost_micros,
                    whole,
                    indent: false,
                })
                .test_support()
                .into_any_element(),
            );
            let weeks = job_weeks_in(&chrono::Local, &starts, &j.per_day);
            for (n, (monday, micros)) in weeks.into_iter().filter(|w| w.1 > 0).enumerate() {
                let line = week_line(monday, micros);
                rows.push(
                    div()
                        .id(SharedString::from(format!("{id}-week-{n}")))
                        .pl(ui_px(36.))
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .aria_label(line.clone())
                        .child(line)
                        .test_support()
                        .into_any_element(),
                );
            }
        }
        rows
    }
}

#[cfg(test)]
mod model_tests {
    use crew_core::usage::{ModelUsage, TokenCounts, Tool};

    use super::model_values;
    use crate::prefs::UsageUnit;

    #[test]
    fn model_shares_add_up_to_the_total_with_crew_only_runs() {
        let mut s = super::super::split::with_a_record_run();
        s.models = vec![ModelUsage {
            tool: Tool::Claude,
            model: "claude-opus-5".into(),
            sessions: 1,
            tokens: TokenCounts {
                input: 2_000,
                ..TokenCounts::default()
            },
            cost_micros: Some(1_000_000),
        }];
        let (values, record) = model_values(&s, UsageUnit::Cost);
        assert_eq!(values, [1_000_000]);
        assert_eq!(record, 250_000);
        let (values, record) = model_values(&s, UsageUnit::Tokens);
        assert_eq!(
            values.iter().sum::<u64>() + record,
            s.totals.tokens.processed()
        );
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Datelike as _, NaiveDate, TimeZone as _};
    use chrono_tz::Europe::Madrid;

    use super::{job_weeks_in, week_line};

    fn days(from: NaiveDate, n: u64) -> Vec<i64> {
        (0..n)
            .map(|i| {
                let d = from + chrono::Days::new(i);
                Madrid
                    .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
                    .unwrap()
                    .timestamp_millis()
            })
            .collect()
    }

    #[test]
    fn weeks_start_on_monday() {
        let sunday = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let per_day = [100, 200, 300, 0, 400, 0, 500];
        let weeks = job_weeks_in(&Madrid, &days(sunday, 7), &per_day);
        assert_eq!(
            weeks,
            [
                (NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(), 100),
                (NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(), 1_400),
            ]
        );
        assert_eq!(week_line(weeks[1].0, 1_200_000), "Week of Dec 14 · $1.20");
    }

    #[test]
    fn job_weeks_sum_to_the_job_total() {
        let from = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
        let per_day: Vec<u64> = (0..30).map(|i| i * 37 % 11 * 1_000).collect();
        let weeks = job_weeks_in(&Madrid, &days(from, 30), &per_day);
        assert_eq!(weeks.len(), 5);
        assert_eq!(
            weeks.iter().map(|w| w.1).sum::<u64>(),
            per_day.iter().sum::<u64>()
        );
        assert!(weeks.iter().all(|w| w.0.weekday() == chrono::Weekday::Mon));
    }
}
