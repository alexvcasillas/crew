//! The Running page's Usage tab: every Claude Code and Codex session on
//! this Mac, with Crew's own runs tagged, and the plan limits.

mod breakdown;
mod cards;
mod chart;
mod controls;
mod limits;
mod motion;
mod savings;
mod scan;
mod split;

pub(super) use chart::short_tokens;
#[cfg(test)]
pub(super) use chart::{day_label, day_line, hours_today};
pub(crate) use limits::used_up_line;
#[cfg(test)]
pub(super) use motion::{progress, slide_offset};

use crew_core::agent::Runtime;
use crew_core::event::{PlanWindow, Spend};
use crew_proto::{Request, RuntimeLimits, UsageSummary};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::now_ms;
use super::counting::changes_roughly_at;
use super::running_view::{RunningView, Section, local_midnight, token_count};
use super::workspace::Workspace;
use crate::prefs::{UsagePrefs, UsageRange, UsageUnit};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

/// A window this full is close to its limit.
const CLOSE_TO_LIMIT: u8 = 80;
pub(super) const USAGE_NOTE: &str = "Cost is at API prices. Plan limits stay with each provider. Global numbers are read from logs on this Mac.";

/// The cost or the processed tokens, as the unit says.
pub(super) fn value_of(cost_micros: u64, tokens: u64, unit: UsageUnit) -> u64 {
    match unit {
        UsageUnit::Cost => cost_micros,
        UsageUnit::Tokens => tokens,
    }
}

/// "86%", "<1%" for a sliver, "0%" of nothing.
pub(in crate::ui) fn share(part: u64, whole: u64) -> String {
    if whole == 0 || part == 0 {
        return "0%".into();
    }
    let pct = part as f64 * 100. / whole as f64;
    if pct < 0.5 {
        "<1%".into()
    } else {
        format!("{}%", pct.round() as u64)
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

/// "$2.84", "$1,284.37", "<$0.01".
pub(super) fn money(micros: u64) -> String {
    if micros > 0 && micros < 10_000 {
        return "<$0.01".to_string();
    }
    let cents = (micros + 5_000) / 10_000;
    let dollars = (cents / 100).to_string();
    let mut grouped = String::new();
    for (i, c) in dollars.chars().enumerate() {
        if i > 0 && (dollars.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("${grouped}.{:02}", cents % 100)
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
        Runtime::Grok => "grok",
        Runtime::Gemini => "gemini",
    }
}

pub(super) fn runtime_of(tool: crew_core::usage::Tool) -> Runtime {
    use crew_core::usage::Tool;
    match tool {
        Tool::Claude => Runtime::ClaudeCode,
        Tool::Codex => Runtime::Codex,
        Tool::Grok => Runtime::Grok,
        Tool::Gemini => Runtime::Gemini,
    }
}

/// Each CLI's series takes its mark's color.
pub(super) fn tool_color(tool: crew_core::usage::Tool) -> &'static str {
    use crew_core::usage::Tool;
    match tool {
        Tool::Claude => chart::CLAUDE,
        Tool::Codex => chart::CODEX,
        Tool::Grok => "text-primary",
        Tool::Gemini => "brand-gemini",
    }
}

fn runtime_name(runtime: &Runtime) -> &'static str {
    runtime.label()
}

fn window_name(runtime: &Runtime, minutes: u32) -> String {
    match (minutes, runtime) {
        (300, _) => "5-hour".into(),
        (10080, Runtime::ClaudeCode) => "7-day".into(),
        (10080, _) => "weekly".into(),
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
    let resets = limits.iter().flat_map(|l| &l.windows);
    if let Some(at) = resets
        .filter_map(|w| w.resets_at_ms)
        .filter(|at| *at > now)
        .min()
    {
        changes_roughly_at(at);
    }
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
        _ => rt.label(),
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

/// The Usage tab's state while Running now is open.
#[derive(Default)]
pub(super) struct UsageTab {
    pub(super) prefs: UsagePrefs,
    pub(super) summary: Option<UsageSummary>,
    pub(super) first_ms: Option<i64>,
    pub(super) error: Option<String>,
    pub(super) task: Option<Task<()>>,
    /// The range `summary` is for.
    pub(super) shown: UsageRange,
    pub(super) models_by_day: bool,
    /// The local day `summary` was asked on, so a new day asks again.
    pub(super) day: Option<i64>,
    pub(super) motion: std::cell::RefCell<motion::Motion>,
    /// Asked again while a request was in flight.
    again: bool,
    pub(super) savings_open: bool,
    pub(super) savings: Option<crew_proto::Savings>,
    pub(super) savings_task: Option<Task<()>>,
}

impl UsageTab {
    pub(super) fn new(prefs: UsagePrefs) -> Self {
        Self {
            prefs,
            ..Self::default()
        }
    }
}

pub(super) fn range_days(range: UsageRange) -> usize {
    match range {
        UsageRange::Today => 1,
        UsageRange::Week => 7,
        UsageRange::Month => 30,
        UsageRange::All => 1,
    }
}

/// Local midnights from the day of `first_ms` to today, oldest first.
pub(super) fn day_starts_between(first_ms: i64, now_ms: i64) -> Vec<i64> {
    day_starts_between_in(&chrono::Local, first_ms, now_ms)
}

pub(super) fn day_starts_between_in<Tz: chrono::TimeZone>(
    tz: &Tz,
    first_ms: i64,
    now_ms: i64,
) -> Vec<i64> {
    let day = |ms: i64| tz.timestamp_millis_opt(ms).single().map(|t| t.date_naive());
    let midnight = |d: chrono::NaiveDate| {
        (0..3)
            .find_map(|h| tz.from_local_datetime(&d.and_hms_opt(h, 0, 0)?).earliest())
            .map(|t| t.timestamp_millis())
    };
    let (Some(first), Some(today)) = (day(first_ms), day(now_ms)) else {
        return vec![local_midnight(now_ms)];
    };
    first
        .min(today)
        .iter_days()
        .take_while(|d| *d <= today)
        .filter_map(midnight)
        .collect()
}

impl Workspace {
    /// Asks crewd for the range's summary; for All it first asks where the
    /// data starts. One ask at a time, and a failed one keeps what was shown.
    pub(super) fn load_usage(&mut self, cx: &mut Context<Self>) {
        let connected = self.connected();
        let Some(view) = self.running.as_mut() else {
            return;
        };
        if view.section != Section::Usage || !connected {
            return;
        }
        let tab = &mut view.usage_tab;
        if tab.task.is_some() {
            tab.again = true;
            return;
        }
        let range = tab.prefs.range;
        let client = self.client.clone();
        let task = cx.spawn(async move |this, cx| {
            let now = now_ms();
            let first: Result<Option<i64>, String> = if range == UsageRange::All {
                client.request(Request::UsageFirst).await.and_then(|v| {
                    serde_json::from_value::<Option<i64>>(v).map_err(|e| e.to_string())
                })
            } else {
                Ok(None)
            };
            let summary = match &first {
                Ok(first) => {
                    let day_starts_ms = match (range, first) {
                        (UsageRange::All, Some(first)) => day_starts_between(*first, now),
                        (UsageRange::Today, _) => chart::hour_starts(now),
                        _ => day_starts(now, range_days(range)),
                    };
                    client
                        .request(Request::UsageSummary {
                            day_starts_ms,
                            until_ms: now,
                        })
                        .await
                        .and_then(|v| {
                            serde_json::from_value::<UsageSummary>(v).map_err(|e| e.to_string())
                        })
                }
                Err(e) => Err(e.clone()),
            };
            let _ = this.update(cx, |this, cx| {
                let mut scan = None;
                let again = this.running.as_mut().is_some_and(|view| {
                    let tab = &mut view.usage_tab;
                    tab.task = None;
                    match summary {
                        Ok(summary) => {
                            scan = Some(summary.scan.clone());
                            tab.summary = Some(summary);
                            tab.day = Some(local_midnight(now));
                            tab.shown = range;
                            tab.first_ms = first.ok().flatten();
                            tab.error = None;
                        }
                        Err(e) => tab.error = Some(e),
                    }
                    std::mem::take(&mut tab.again)
                });
                if let Some(scan) = scan {
                    this.change_state(cx, |s| s.set_usage_scan(scan));
                }
                if again {
                    this.load_usage(cx);
                }
                cx.notify();
            });
        });
        if let Some(view) = self.running.as_mut() {
            view.usage_tab.task = Some(task);
        }
    }

    /// Each minute: a tab left open over midnight moves on to the new day.
    pub(super) fn usage_day_check(&mut self, cx: &mut Context<Self>) {
        let stale = self.running.as_ref().is_some_and(|v| {
            v.section == Section::Usage
                && v.usage_tab
                    .day
                    .is_some_and(|day| day != local_midnight(now_ms()))
        });
        if stale {
            self.load_usage(cx);
        }
    }

    pub(super) fn save_usage_prefs(&mut self, cx: &mut Context<Self>) {
        let Some(prefs) = self.running.as_ref().map(|v| v.usage_tab.prefs) else {
            return;
        };
        if let Err(e) = prefs.save(&self.conn.crew_home) {
            eprintln!("crew: couldn't save the Usage tab's choices: {e}");
        }
        cx.notify();
    }

    pub(super) fn set_usage_range(&mut self, range: UsageRange, cx: &mut Context<Self>) {
        if let Some(view) = self.running.as_mut() {
            view.usage_tab.prefs.range = range;
        }
        self.save_usage_prefs(cx);
        self.load_usage(cx);
    }

    pub(super) fn set_usage_unit(&mut self, unit: UsageUnit, cx: &mut Context<Self>) {
        if let Some(view) = self.running.as_mut() {
            view.usage_tab.prefs.unit = unit;
        }
        self.save_usage_prefs(cx);
    }

    pub(super) fn render_usage_tab(
        &self,
        view: &RunningView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &view.usage_tab;
        let mut motion = tab.motion.borrow_mut();
        let m = &mut *motion;
        m.begin(cx.reduce_motion());
        let state = self.state();
        let now = now_ms();
        let empty_summary = UsageSummary::default();
        let summary = tab.summary.as_ref().unwrap_or(&empty_summary);
        let limits = state.usage_limits();
        let empty = tab.summary.as_ref().is_some_and(|s| {
            s.totals.tokens.processed() == 0 && s.crew.cost_micros == 0 && s.scan.is_empty()
        });
        let main = div()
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
            .child(self.render_usage_switch(tab.savings_open, cx));
        if tab.savings_open {
            return main
                .child(self.render_savings(tab.savings.as_ref(), cx))
                .test_support()
                .into_any_element();
        }
        main.child(controls::render(tab, now, cx))
            .when_some(tab.error.clone(), |main, e| {
                let line = format!("Couldn't load usage. {e}");
                main.child(
                    div()
                        .id("usage-error")
                        .mb(ui_px(12.))
                        .text_size(scale::text(12.))
                        .text_color(color("danger"))
                        .aria_label(line.clone())
                        .child(line)
                        .test_support(),
                )
            })
            .when(empty, |main| {
                main.child(
                    div()
                        .id("usage-empty")
                        .mb(ui_px(12.))
                        .p(ui_px(12.))
                        .rounded(ui_px(8.))
                        .border_1()
                        .border_color(color("border-100"))
                        .bg(color("surface-100"))
                        .text_size(scale::text(13.))
                        .text_color(color("text-secondary"))
                        .aria_label("No usage yet")
                        .child("No usage yet")
                        .child(
                            div()
                                .mt(ui_px(2.))
                                .text_size(scale::text(12.))
                                .text_color(color("text-tertiary"))
                                .child(
                                    "Usage shows here once Claude Code or Codex runs on this Mac.",
                                ),
                        )
                        .test_support(),
                )
            })
            .children(scan::render_scan(state.usage_scan(), m))
            .child(cards::render(summary, tab.prefs.unit, limits, now, m))
            .child(limits::render_limits(limits, now, m))
            .child({
                let hourly = tab.shown == UsageRange::Today;
                let slots = if hourly {
                    chart::hours_today(now)
                } else {
                    summary.days.len()
                };
                chart::render_chart(
                    &summary.days,
                    tab.prefs.unit,
                    slots,
                    hourly,
                    tab.shown as u8,
                    m,
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap(ui_px(16.))
                    .mb(scale::row(16.))
                    .child(split::render_tools(
                        &summary.tools,
                        &summary.totals,
                        &summary.crew,
                        tab.prefs.unit,
                        m,
                    ))
                    .child(split::render_cost_by_type(summary, tab.prefs.unit, m)),
            )
            .child(split::render_totals(
                &summary.totals,
                controls::range_label(tab.shown),
                m,
            ))
            .children(split::render_notes(summary))
            .child(self.render_breakdown(view, summary, m, cx))
            .child(
                div()
                    .mt(scale::row(24.))
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .child(USAGE_NOTE),
            )
            .test_support()
            .into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use crew_core::agent::Runtime;
    use crew_core::event::PlanWindow;
    use crew_proto::RuntimeLimits;

    use super::{day_starts_between_in, live_limits, money, plan_chip};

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
    fn money_groups_thousands() {
        assert_eq!(money(0), "$0.00");
        assert_eq!(money(5_000), "<$0.01");
        assert_eq!(money(28_750_000), "$28.75");
        assert_eq!(money(1_284_370_000), "$1,284.37");
        assert_eq!(money(12_345_678_900_000), "$12,345,678.90");
    }

    #[test]
    fn day_starts_between_covers_dst() {
        use chrono::TimeZone as _;
        let madrid = chrono_tz::Europe::Madrid;
        let at = |d: u32, h: u32| {
            madrid
                .with_ymd_and_hms(2026, 3, d, h, 0, 0)
                .unwrap()
                .timestamp_millis()
        };
        let starts = day_starts_between_in(&madrid, at(27, 15), at(30, 9));
        assert_eq!(starts, [at(27, 0), at(28, 0), at(29, 0), at(30, 0)]);
        assert_eq!(starts[2] - starts[1], 24 * 3_600_000);
        assert_eq!(starts[3] - starts[2], 23 * 3_600_000);
        assert_eq!(
            day_starts_between_in(&madrid, at(30, 9), at(30, 9)),
            [at(30, 0)]
        );
        assert_eq!(
            day_starts_between_in(&madrid, at(30, 9), at(28, 9)),
            [at(28, 0)],
            "a first day after today is today"
        );
    }

    #[test]
    fn prefs_fall_back_on_unknown_values() {
        use crate::prefs::{Breakdown, UsagePrefs, UsageRange, UsageUnit};
        let got = UsagePrefs::from_value(
            &serde_json::json!({"range": "month", "unit": "furlongs", "breakdown": 3}),
        );
        assert_eq!(
            got,
            UsagePrefs {
                range: UsageRange::Month,
                unit: UsageUnit::Cost,
                breakdown: Breakdown::Models,
            }
        );
        assert_eq!(
            UsagePrefs::from_value(&serde_json::json!("nonsense")),
            UsagePrefs::default()
        );
    }
}
