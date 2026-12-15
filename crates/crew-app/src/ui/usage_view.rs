//! The Running page's Usage tab and the plan limits: what runs cost, by agent, thread and day.

use crew_core::agent::Runtime;
use crew_core::event::{PlanWindow, Spend};
use crew_core::ids::{AgentId, ThreadId};
use crew_proto::{Request, RunUsage, RuntimeLimits};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::now_ms;
use super::running_view::{RunningView, Section, local_midnight, token_count};
use super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

/// A window this full is close to its limit.
const CLOSE_TO_LIMIT: u8 = 80;
const TOP_THREADS: usize = 5;
pub(super) const USAGE_NOTE: &str = "Cost is at API prices. Plan limits stay with each provider.";
/// Bar colours, by each agent's rank in what it spent.
const AGENT_COLORS: [&str; 6] = [
    "accent-blue",
    "warning",
    "success",
    "accent-purple",
    "brand-cyan",
    "brand-claude",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum UsageRange {
    Today,
    #[default]
    Week,
    Month,
}

impl UsageRange {
    fn days(self) -> usize {
        match self {
            UsageRange::Today => 1,
            UsageRange::Week => 7,
            UsageRange::Month => 30,
        }
    }

    fn label(self) -> &'static str {
        match self {
            UsageRange::Today => "Today",
            UsageRange::Week => "7 days",
            UsageRange::Month => "30 days",
        }
    }

    fn key(self) -> &'static str {
        match self {
            UsageRange::Today => "today",
            UsageRange::Week => "week",
            UsageRange::Month => "month",
        }
    }
}

/// The last `days` local midnights, oldest first.
pub(super) fn day_starts(now: i64, days: usize) -> Vec<i64> {
    let mut starts = vec![local_midnight(now)];
    while starts.len() < days {
        let earlier = local_midnight(starts[0] - 1);
        starts.insert(0, earlier);
    }
    starts
}

/// "$2.84", "<$0.01".
pub(super) fn money(micros: u64) -> String {
    if micros > 0 && micros < 10_000 {
        "<$0.01".to_string()
    } else {
        format!("${:.2}", micros as f64 / 1e6)
    }
}

pub(super) fn tokens_of(spend: &Spend) -> u64 {
    spend.input_total() + spend.output_tokens
}

/// "1.5k tokens · $0.25", or `None` when nothing was spent.
pub(super) fn spend_short(spend: &Spend) -> Option<String> {
    if spend.is_empty() {
        return None;
    }
    let tokens = format!("{} tokens", token_count(tokens_of(spend)));
    Some(match spend.cost_micros {
        Some(cost) => format!("{tokens} · {}", money(cost)),
        None => tokens,
    })
}

fn runtime_key(runtime: &Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCode => "claude",
        Runtime::Codex => "codex",
    }
}

fn runtime_name(runtime: &Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCode => "Claude Code",
        Runtime::Codex => "Codex",
    }
}

fn window_name(runtime: &Runtime, minutes: u32) -> String {
    match (minutes, runtime) {
        (300, _) => "5-hour".into(),
        (10080, Runtime::ClaudeCode) => "7-day".into(),
        (10080, Runtime::Codex) => "weekly".into(),
        (m, _) if m % 60 == 0 => format!("{}-hour", m / 60),
        (m, _) => format!("{m}-minute"),
    }
}

/// "resets 23:00" today, else "resets Fri 09:00".
fn resets(at: Option<i64>, now: i64) -> String {
    use chrono::{Local, TimeZone as _};
    let Some(at) = at.and_then(|ms| Local.timestamp_millis_opt(ms).single()) else {
        return String::new();
    };
    let today = Local
        .timestamp_millis_opt(now)
        .single()
        .map(|t| t.date_naive());
    if Some(at.date_naive()) == today {
        format!(" · resets {}", at.format("%H:%M"))
    } else {
        format!(" · resets {}", at.format("%a %H:%M"))
    }
}

/// Windows whose reset has passed say nothing about now: the runtime
/// doesn't age them, so they go until it reports again.
pub(super) fn live_limits(limits: &[RuntimeLimits], now: i64) -> Vec<RuntimeLimits> {
    limits
        .iter()
        .filter_map(|l| {
            let windows: Vec<PlanWindow> = l
                .windows
                .iter()
                .filter(|w| w.resets_at_ms.is_none_or(|at| at > now))
                .copied()
                .collect();
            (!windows.is_empty()).then(|| RuntimeLimits {
                windows,
                ..l.clone()
            })
        })
        .collect()
}

pub(super) fn in_range(runs: &[RunUsage], start: i64) -> Vec<RunUsage> {
    runs.iter()
        .filter(|r| r.ended_at >= start)
        .cloned()
        .collect()
}

/// The status bar's word: Claude's fullest window, else Codex's.
pub(super) fn plan_chip(limits: &[RuntimeLimits]) -> Option<(String, bool)> {
    let pick = |rt: Runtime| {
        limits
            .iter()
            .filter(|l| l.runtime == rt)
            .flat_map(|l| l.windows.iter().map(|w| (l.runtime.clone(), *w)))
            .max_by_key(|(_, w)| (w.used_percent, std::cmp::Reverse(w.minutes)))
    };
    let (rt, w) = pick(Runtime::ClaudeCode).or_else(|| pick(Runtime::Codex))?;
    let who = match rt {
        Runtime::ClaudeCode => "Claude",
        Runtime::Codex => "Codex",
    };
    let hours = if w.minutes % 60 == 0 && w.minutes < 1440 {
        format!("{}h", w.minutes / 60)
    } else if w.minutes % 1440 == 0 {
        format!("{}d", w.minutes / 1440)
    } else {
        window_name(&rt, w.minutes)
    };
    Some((
        format!("{who} {}% · {hours}", w.used_percent),
        w.used_percent >= CLOSE_TO_LIMIT,
    ))
}

fn bar(used: u8, warn: bool) -> Div {
    div()
        .h(ui_px(4.))
        .w(ui_px(120.))
        .flex_none()
        .rounded(ui_px(2.))
        .bg(color("surface-300"))
        .child(
            div()
                .h_full()
                .rounded(ui_px(2.))
                .w(ui_px(120. * f32::from(used.min(100)) / 100.))
                .bg(color(if warn { "warning" } else { "accent-blue" })),
        )
}

fn window_row(runtime: &Runtime, w: &PlanWindow, now: i64) -> impl IntoElement {
    let warn = w.used_percent >= CLOSE_TO_LIMIT;
    let name = format!(
        "{} {}",
        runtime_name(runtime),
        window_name(runtime, w.minutes)
    );
    let detail = format!("{}%{}", w.used_percent, resets(w.resets_at_ms, now));
    div()
        .id(SharedString::from(format!(
            "plan-limits-{}-{}",
            runtime_key(runtime),
            w.minutes
        )))
        .flex()
        .items_center()
        .gap(ui_px(10.))
        .h(scale::row(22.))
        .text_size(scale::text(12.))
        .aria_label(name)
        .aria_description(detail.clone())
        .child(
            div()
                .w(ui_px(70.))
                .flex_none()
                .text_color(color("text-secondary"))
                .child(window_name(runtime, w.minutes)),
        )
        .child(bar(w.used_percent, warn))
        .child(
            div()
                .text_color(color(if warn { "warning" } else { "text-tertiary" }))
                .child(detail),
        )
        .test_support()
}

/// What each runtime last said about its plan, or nothing before any run reported.
pub(super) fn render_plan_limits(limits: &[RuntimeLimits]) -> Option<AnyElement> {
    let now = now_ms();
    let limits = live_limits(limits, now);
    if limits.is_empty() {
        return None;
    }
    let mut sorted: Vec<&RuntimeLimits> = limits.iter().collect();
    sorted.sort_by_key(|l| runtime_key(&l.runtime));
    Some(
        div()
            .id("plan-limits")
            .flex()
            .flex_wrap()
            .gap(ui_px(32.))
            .p(ui_px(12.))
            .mb(scale::row(16.))
            .rounded(ui_px(8.))
            .border_1()
            .border_color(color("border-100"))
            .bg(color("surface-100"))
            .children(sorted.into_iter().map(|l| {
                let mut windows = l.windows.clone();
                windows.sort_by_key(|w| w.minutes);
                let close = windows.iter().any(|w| w.used_percent >= CLOSE_TO_LIMIT);
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(2.))
                    .child(
                        div()
                            .text_size(scale::text(12.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .child(runtime_name(&l.runtime)),
                    )
                    .children(windows.iter().map(|w| window_row(&l.runtime, w, now)))
                    .when(close, |col| {
                        let text = "Close to the limit: new runs may wait";
                        col.child(
                            div()
                                .id(SharedString::from(format!(
                                    "plan-limits-{}-warning",
                                    runtime_key(&l.runtime)
                                )))
                                .text_size(scale::text(12.))
                                .text_color(color("warning"))
                                .aria_label(text)
                                .child(text)
                                .test_support(),
                        )
                    })
            }))
            .into_any_element(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct AgentTotal {
    pub agent: AgentId,
    pub runs: u32,
    pub spend: Spend,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ThreadTotal {
    pub thread: ThreadId,
    /// The agent that spent most in it.
    pub agent: AgentId,
    pub cost_micros: u64,
}

/// Agents by what they cost, then by tokens.
pub(super) fn by_agent(runs: &[RunUsage]) -> Vec<AgentTotal> {
    let mut totals: Vec<AgentTotal> = Vec::new();
    for r in runs {
        match totals.iter_mut().find(|t| t.agent == r.agent) {
            Some(t) => {
                t.runs += 1;
                t.spend.add(&r.spend);
            }
            None => totals.push(AgentTotal {
                agent: r.agent,
                runs: 1,
                spend: r.spend,
            }),
        }
    }
    let tokens = |s: &Spend| s.input_total() + s.output_tokens;
    totals.sort_by(|a, b| {
        b.spend
            .cost_micros
            .cmp(&a.spend.cost_micros)
            .then(tokens(&b.spend).cmp(&tokens(&a.spend)))
    });
    totals
}

/// The `n` threads that cost the most. Threads with no cost are left out.
pub(super) fn top_threads(runs: &[RunUsage], n: usize) -> Vec<ThreadTotal> {
    let mut threads: Vec<(ThreadId, Vec<(AgentId, u64)>)> = Vec::new();
    for r in runs {
        let Some(cost) = r.spend.cost_micros.filter(|c| *c > 0) else {
            continue;
        };
        let at = match threads.iter().position(|(t, _)| *t == r.thread) {
            Some(i) => i,
            None => {
                threads.push((r.thread, Vec::new()));
                threads.len() - 1
            }
        };
        add_to(&mut threads[at].1, r.agent, cost);
    }
    let mut top: Vec<ThreadTotal> = threads
        .into_iter()
        .map(|(thread, agents)| {
            let agent = agents.iter().max_by_key(|(_, c)| *c).map(|(a, _)| *a);
            ThreadTotal {
                thread,
                agent: agent.unwrap_or_default(),
                cost_micros: agents.iter().map(|(_, c)| c).sum(),
            }
        })
        .collect();
    top.sort_by_key(|t| std::cmp::Reverse(t.cost_micros));
    top.truncate(n);
    top
}

fn add_to(costs: &mut Vec<(AgentId, u64)>, agent: AgentId, cost: u64) {
    match costs.iter_mut().find(|(a, _)| *a == agent) {
        Some((_, c)) => *c += cost,
        None => costs.push((agent, cost)),
    }
}

/// Each day's cost per agent, for days starting at `starts` (oldest first, local midnights).
pub(super) fn by_day(runs: &[RunUsage], starts: &[i64]) -> Vec<Vec<(AgentId, u64)>> {
    let mut days = vec![Vec::new(); starts.len()];
    for r in runs {
        let Some(cost) = r.spend.cost_micros else {
            continue;
        };
        if let Some(day) = starts.iter().rposition(|s| *s <= r.ended_at) {
            add_to(&mut days[day], r.agent, cost);
        }
    }
    days
}

impl Workspace {
    /// Asks for the range's runs. A failed ask keeps what was shown.
    pub(super) fn load_usage_runs(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.running.as_ref() else {
            return;
        };
        if view.section != Section::Usage || !self.connected() {
            return;
        }
        let since_ms = day_starts(now_ms(), view.usage_range.days())[0];
        let answer = self.client.request(Request::UsageRuns { since_ms });
        let task = cx.spawn(async move |this, cx| {
            let runs = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<RunUsage>>(v).map_err(|e| e.to_string())
            });
            let _ = this.update(cx, |this, cx| {
                if let Some(view) = this.running.as_mut() {
                    match runs {
                        Ok(runs) => {
                            view.usage_runs = Some(runs);
                            view.usage_error = None;
                        }
                        Err(e) => view.usage_error = Some(e),
                    }
                }
                cx.notify();
            });
        });
        if let Some(view) = self.running.as_mut() {
            view.usage_runs_task = Some(task);
        }
    }

    fn set_usage_range(&mut self, range: UsageRange, cx: &mut Context<Self>) {
        if let Some(view) = self.running.as_mut() {
            view.usage_range = range;
        }
        self.load_usage_runs(cx);
        cx.notify();
    }

    pub(super) fn render_usage_tab(
        &self,
        view: &RunningView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state();
        let shown_project = self.running_project(view);
        let starts = day_starts(now_ms(), view.usage_range.days());
        let runs: Vec<RunUsage> =
            in_range(view.usage_runs.as_deref().unwrap_or_default(), starts[0])
                .into_iter()
                .filter(|r| shown_project.is_none_or(|p| state.thread_project(r.thread) == Some(p)))
                .collect();
        let agents = by_agent(&runs);
        let name = |agent: AgentId| {
            state
                .agent(agent)
                .map_or_else(|| "Deleted agent".to_string(), |a| a.spec.name.clone())
        };
        let colour = |agent: AgentId| {
            let rank = agents.iter().position(|a| a.agent == agent).unwrap_or(0);
            AGENT_COLORS[rank % AGENT_COLORS.len()]
        };
        let cost: u64 = runs.iter().filter_map(|r| r.spend.cost_micros).sum();
        let plural = |n: usize| if n == 1 { "run" } else { "runs" };
        let total = format!("{} · {} {}", money(cost), runs.len(), plural(runs.len()));
        let ranges = [UsageRange::Today, UsageRange::Week, UsageRange::Month].map(|range| {
            let on = view.usage_range == range;
            let label = if on {
                format!("{} (selected)", range.label())
            } else {
                range.label().to_string()
            };
            div()
                .id(SharedString::from(format!("usage-range-{}", range.key())))
                .flex()
                .items_center()
                .h(scale::row(24.))
                .px(ui_px(10.))
                .rounded(ui_px(12.))
                .border_1()
                .border_color(color(if on { "primary" } else { "border-200" }))
                .when(on, |c| c.bg(color("surface-300")))
                .cursor_pointer()
                .text_size(scale::text(12.))
                .aria_label(label)
                .child(range.label())
                .on_click(cx.listener(move |this, _, _, cx| this.set_usage_range(range, cx)))
                .test_support()
        });
        let days = by_day(&runs, &starts);
        let most = days
            .iter()
            .map(|d| d.iter().map(|(_, c)| c).sum::<u64>())
            .max()
            .unwrap_or(0)
            .max(1);
        let chart = (view.usage_range != UsageRange::Today && cost > 0).then(|| {
            use chrono::{Local, TimeZone as _};
            let day_name = |ms: i64| {
                Local
                    .timestamp_millis_opt(ms)
                    .single()
                    .map_or_else(String::new, |t| t.format("%b %-d").to_string())
            };
            let bars = days
                .iter()
                .zip(&starts)
                .enumerate()
                .map(|(i, (day, start))| {
                    let sum: u64 = day.iter().map(|(_, c)| c).sum();
                    let label = format!("{} · {}", day_name(*start), money(sum));
                    div()
                        .id(SharedString::from(format!("usage-day-{i}")))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_end()
                        .flex_1()
                        .h_full()
                        .gap(ui_px(4.))
                        .aria_label(label.clone())
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(label.clone())
                                .build(window, cx)
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col_reverse()
                                .w(ui_px(18.))
                                .h(ui_px(140. * sum as f32 / most as f32))
                                .rounded_t(ui_px(3.))
                                .overflow_hidden()
                                .children(day.iter().map(|(agent, c)| {
                                    div()
                                        .w_full()
                                        .h(relative(*c as f32 / sum.max(1) as f32))
                                        .bg(color(colour(*agent)))
                                })),
                        )
                        .test_support()
                });
            div()
                .id("usage-chart")
                .flex()
                .items_end()
                .gap(ui_px(4.))
                .h(ui_px(150.))
                .mb(scale::row(8.))
                .children(bars)
        });
        let legend = div()
            .flex()
            .flex_wrap()
            .gap(ui_px(12.))
            .mb(scale::row(16.))
            .children(
                agents
                    .iter()
                    .filter(|a| a.spend.cost_micros.is_some())
                    .map(|a| {
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(6.))
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child(
                                div()
                                    .size(ui_px(8.))
                                    .rounded(ui_px(2.))
                                    .bg(color(colour(a.agent))),
                            )
                            .child(name(a.agent))
                    }),
            );
        let heading = |text: &'static str| {
            div()
                .text_size(scale::text(12.))
                .font_weight(weight(FontWeight::MEDIUM))
                .text_color(color("text-secondary"))
                .mb(scale::row(6.))
                .child(text)
        };
        let row = |id: String, left: String, right: String| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .justify_between()
                .gap(ui_px(12.))
                .h(scale::row(28.))
                .px(ui_px(8.))
                .rounded(ui_px(4.))
                .text_size(scale::text(13.))
                .aria_label(left.clone())
                .aria_description(right.clone())
                .child(div().truncate().child(left))
                .child(
                    div()
                        .flex_none()
                        .text_color(color("text-tertiary"))
                        .child(right),
                )
        };
        let agent_rows = agents
            .iter()
            .map(|a| {
                let n = a.runs as usize;
                let mut right = format!(
                    "{n} {} · {} tokens",
                    plural(n),
                    token_count(tokens_of(&a.spend))
                );
                if let Some(cost) = a.spend.cost_micros {
                    right.push_str(&format!(" · {}", money(cost)));
                }
                row(format!("usage-agent-{}", a.agent), name(a.agent), right)
                    .test_support()
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let thread_rows = top_threads(&runs, TOP_THREADS)
            .into_iter()
            .map(|t| {
                let title = state
                    .thread(t.thread)
                    .map_or_else(|| "Removed thread".to_string(), |th| th.title.clone());
                let thread = t.thread;
                row(
                    format!("usage-thread-{}", t.thread),
                    title,
                    format!("{} · {}", name(t.agent), money(t.cost_micros)),
                )
                .cursor_pointer()
                .hover(|r| r.bg(color("surface-200")))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.open_thread(thread, window, cx)),
                )
                .test_support()
                .into_any_element()
            })
            .collect::<Vec<_>>();
        let empty = view.usage_runs.is_some() && runs.is_empty();
        div()
            .id("running-main")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px(ui_px(32.))
            .py(ui_px(24.))
            .child(
                div()
                    .text_size(scale::text(20.))
                    .line_height(scale::line(28.))
                    .font_weight(weight(FontWeight::SEMIBOLD))
                    .child("Usage"),
            )
            .child(
                div()
                    .mb(ui_px(16.))
                    .child(self.render_running_bar(view, cx)),
            )
            .children(render_plan_limits(state.plan_limits()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .mb(scale::row(16.))
                    .children(ranges)
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("usage-total")
                            .text_size(scale::text(13.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .aria_label(total.clone())
                            .child(total)
                            .test_support(),
                    ),
            )
            .when_some(view.usage_error.clone(), |main, e| {
                main.child(
                    div()
                        .mb(ui_px(12.))
                        .text_color(color("danger"))
                        .child(format!("Couldn't load usage. {e}")),
                )
            })
            .when(empty, |main| {
                main.child(
                    div()
                        .id("usage-empty")
                        .text_color(color("text-tertiary"))
                        .aria_label("No runs in this range.")
                        .child("No runs in this range.")
                        .test_support(),
                )
            })
            .children(chart)
            .child(legend)
            .when(!runs.is_empty(), |main| {
                main.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(ui_px(32.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(ui_px(280.))
                                .child(heading("By agent"))
                                .children(agent_rows),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(ui_px(280.))
                                .child(heading("Threads that cost the most"))
                                .children(thread_rows),
                        ),
                )
            })
            .child(
                div()
                    .mt(scale::row(24.))
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .child(USAGE_NOTE),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crew_core::agent::Runtime;
    use crew_core::event::Spend;
    use crew_core::ids::{AgentId, RunId, ThreadId};
    use crew_proto::RunUsage;

    use crew_core::event::PlanWindow;
    use crew_proto::RuntimeLimits;

    use super::{ThreadTotal, by_agent, by_day, in_range, live_limits, plan_chip, top_threads};

    fn limits(runtime: Runtime, windows: &[(u32, u8, Option<i64>)]) -> RuntimeLimits {
        RuntimeLimits {
            runtime,
            windows: windows
                .iter()
                .map(|&(minutes, used_percent, resets_at_ms)| PlanWindow {
                    minutes,
                    used_percent,
                    resets_at_ms,
                })
                .collect(),
            at_ms: 1,
        }
    }

    #[test]
    fn a_window_past_its_reset_is_not_shown() {
        let now = 1_000;
        let shown = live_limits(
            &[limits(
                Runtime::ClaudeCode,
                &[
                    (300, 86, Some(900)),
                    (10080, 40, Some(5_000)),
                    (60, 5, None),
                ],
            )],
            now,
        );
        let minutes: Vec<u32> = shown[0].windows.iter().map(|w| w.minutes).collect();
        assert_eq!(minutes, [10080, 60]);
        let gone = live_limits(&[limits(Runtime::ClaudeCode, &[(300, 86, Some(900))])], now);
        assert!(gone.is_empty());
    }

    #[test]
    fn the_chip_shows_the_fullest_window() {
        let all = [
            limits(Runtime::ClaudeCode, &[(300, 12, None), (10080, 95, None)]),
            limits(Runtime::Codex, &[(300, 99, None)]),
        ];
        let (text, warn) = plan_chip(&all).unwrap();
        assert!(text.starts_with("Claude 95% · "), "{text}");
        assert!(warn);
        let calm = [limits(
            Runtime::ClaudeCode,
            &[(300, 12, None), (10080, 30, None)],
        )];
        assert_eq!(
            plan_chip(&calm),
            Some(("Claude 30% · 7d".to_string(), false))
        );
    }

    #[test]
    fn runs_outside_the_range_are_left_out() {
        let (a, t) = (AgentId::new(), ThreadId::new());
        let runs = vec![
            run(a, t, 9 * DAY, Some(1), 1),
            run(a, t, 10 * DAY, Some(2), 1),
            run(a, t, 11 * DAY, Some(3), 1),
        ];
        let kept: Vec<i64> = in_range(&runs, 10 * DAY)
            .iter()
            .map(|r| r.ended_at)
            .collect();
        assert_eq!(kept, [10 * DAY, 11 * DAY]);
    }

    const DAY: i64 = 24 * 60 * 60 * 1000;

    fn run(
        agent: AgentId,
        thread: ThreadId,
        ended_at: i64,
        cost: Option<u64>,
        tokens: u64,
    ) -> RunUsage {
        RunUsage {
            run: RunId::new(),
            thread,
            agent,
            runtime: Runtime::ClaudeCode,
            ended_at,
            took_ms: 1000,
            spend: Spend {
                input_tokens: tokens,
                cost_micros: cost,
                ..Spend::default()
            },
        }
    }

    #[test]
    fn agents_are_ranked_by_cost() {
        let (forge, scout) = (AgentId::new(), AgentId::new());
        let t = ThreadId::new();
        let runs = [
            run(scout, t, 1, None, 900),
            run(forge, t, 2, Some(2_000_000), 10),
            run(forge, t, 3, Some(500_000), 20),
        ];
        let totals = by_agent(&runs);
        assert_eq!(totals.len(), 2);
        assert_eq!((totals[0].agent, totals[0].runs), (forge, 2));
        assert_eq!(totals[0].spend.cost_micros, Some(2_500_000));
        assert_eq!(totals[0].spend.input_tokens, 30);
        assert_eq!(
            (totals[1].agent, totals[1].spend.cost_micros),
            (scout, None)
        );
    }

    #[test]
    fn the_costliest_threads_name_who_spent_most() {
        let (forge, sentinel) = (AgentId::new(), AgentId::new());
        let (a, b, free) = (ThreadId::new(), ThreadId::new(), ThreadId::new());
        let runs = [
            run(forge, a, 1, Some(1_000_000), 0),
            run(sentinel, a, 2, Some(3_000_000), 0),
            run(forge, b, 3, Some(5_000_000), 0),
            run(forge, free, 4, None, 50),
        ];
        let top = top_threads(&runs, 5);
        assert_eq!(
            top,
            [
                ThreadTotal {
                    thread: b,
                    agent: forge,
                    cost_micros: 5_000_000
                },
                ThreadTotal {
                    thread: a,
                    agent: sentinel,
                    cost_micros: 4_000_000
                },
            ]
        );
        assert_eq!(top_threads(&runs, 1).len(), 1);
    }

    #[test]
    fn each_day_sums_its_runs_per_agent() {
        let (forge, sentinel) = (AgentId::new(), AgentId::new());
        let t = ThreadId::new();
        let starts = [10 * DAY, 11 * DAY, 12 * DAY];
        let runs = [
            run(forge, t, 9 * DAY, Some(9), 0),
            run(forge, t, 10 * DAY + 5, Some(1), 0),
            run(forge, t, 10 * DAY + 6, Some(2), 0),
            run(sentinel, t, 12 * DAY + 1, Some(4), 0),
            run(sentinel, t, 12 * DAY + 2, None, 7),
        ];
        assert_eq!(
            by_day(&runs, &starts),
            vec![vec![(forge, 3)], vec![], vec![(sentinel, 4)]]
        );
    }
}
