use crew_core::usage::{LimitWindow, Tool};
use crew_proto::{UsageLimitsView, UsageSummary};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{CLOSE_TO_LIMIT, money, share, value_of};
use crate::prefs::UsageUnit;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::running_view::token_count;

pub(super) const COST_NOTE: &str =
    "Cost is tokens times API prices, not a bill. Plan limits stay with each provider.";
const TREND_HEIGHT: f32 = 28.;

pub(super) enum Trend {
    Columns(Vec<u64>, &'static str),
    Bar(f32, bool),
}

pub(super) struct Card {
    pub key: &'static str,
    pub title: &'static str,
    pub value: String,
    pub line: String,
    pub info: bool,
    pub warn: bool,
    pub trend: Trend,
}

impl Card {
    /// What the card says, as one line.
    pub fn description(&self) -> String {
        format!("{} · {}", self.value, self.line)
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A window whose reset has passed counts as unused.
pub(super) fn used_now(w: &LimitWindow, now: i64) -> f32 {
    if w.resets_at_ms.is_some_and(|at| at <= now) {
        0.
    } else {
        w.used_percent.clamp(0., 100.)
    }
}

/// The window closest to running out, across both providers.
pub(super) fn closest(
    limits: Option<&UsageLimitsView>,
    now: i64,
) -> Option<(Tool, &LimitWindow, f32)> {
    limits?
        .providers
        .iter()
        .flat_map(|p| p.windows.iter().map(move |w| (p.tool, w, used_now(w, now))))
        .max_by(|a, b| a.2.total_cmp(&b.2))
}

pub(super) fn cards(
    s: &UsageSummary,
    unit: UsageUnit,
    limits: Option<&UsageLimitsView>,
    now: i64,
) -> [Card; 5] {
    let tokens = unit == UsageUnit::Tokens;
    let show = |cost: u64, tokens_n: u64| {
        if tokens {
            token_count(tokens_n)
        } else {
            money(cost)
        }
    };
    let day_values = |f: &dyn Fn(&crew_core::usage::DayUsage) -> (u64, u64)| {
        s.days
            .iter()
            .map(|d| {
                let (c, t) = f(d);
                if tokens { t } else { c }
            })
            .collect::<Vec<u64>>()
    };
    let sessions = plural(s.totals.sessions, "session", "sessions");
    let total = Card {
        key: "total",
        title: "Total",
        value: show(s.totals.cost_micros, s.totals.tokens.processed()),
        line: if tokens {
            format!("tokens processed · {sessions}")
        } else {
            format!("API estimate ⓘ · {sessions}")
        },
        info: !tokens,
        warn: false,
        trend: Trend::Columns(
            day_values(&|d| {
                (
                    d.claude.cost_micros + d.codex.cost_micros,
                    d.claude.tokens + d.codex.tokens,
                )
            }),
            "accent-blue",
        ),
    };
    let crew_share = share(
        value_of(s.crew.cost_micros, s.crew.tokens, unit),
        value_of(s.totals.cost_micros, s.totals.tokens.processed(), unit),
    );
    let crew = Card {
        key: "crew",
        title: "Crew's share",
        value: show(s.crew.cost_micros, s.crew.tokens),
        line: format!("{crew_share} of total · Crew vs your terminal"),
        info: false,
        warn: false,
        trend: Trend::Columns(
            day_values(&|d| (d.crew.cost_micros, d.crew.tokens)),
            "accent-purple",
        ),
    };
    let savings = Card {
        key: "savings",
        title: "Cache savings",
        value: show(s.totals.savings_micros, s.totals.tokens.cache_read),
        line: "saved by cached input".into(),
        info: false,
        warn: false,
        trend: Trend::Columns(
            day_values(&|d| (d.savings.cost_micros, d.savings.tokens)),
            "success",
        ),
    };
    let limit = match closest(limits, now) {
        Some((tool, w, used)) => Card {
            key: "limit",
            title: "Closest to the limit",
            value: format!("{}%", used.round() as u32),
            line: format!("{} · {}", tool.name(), super::limits::window_label(tool, w)),
            info: false,
            warn: used >= f32::from(CLOSE_TO_LIMIT),
            trend: Trend::Bar(used / 100., used >= f32::from(CLOSE_TO_LIMIT)),
        },
        None => Card {
            key: "limit",
            title: "Closest to the limit",
            value: "0%".into(),
            line: "No limits yet".into(),
            info: false,
            warn: false,
            trend: Trend::Bar(0., false),
        },
    };
    let runs = s.crew.runs;
    let per = |n: u64, d: u32| n.checked_div(u64::from(d)).unwrap_or(0);
    let per_run = Card {
        key: "per-run",
        title: "Cost per Crew run",
        value: show(per(s.crew.cost_micros, runs), per(s.crew.tokens, runs)),
        line: if runs == 0 {
            "No runs yet".into()
        } else {
            plural(runs, "run", "runs")
        },
        info: false,
        warn: false,
        trend: Trend::Columns(
            day_values(&|d| {
                (
                    per(d.crew.cost_micros, d.crew_runs),
                    per(d.crew.tokens, d.crew_runs),
                )
            }),
            "warning",
        ),
    };
    [total, crew, savings, limit, per_run]
}

/// Thin columns, one per value, scaled to the largest.
pub(super) fn columns(id: String, values: &[u64], token: &'static str) -> impl IntoElement {
    let most = values.iter().copied().max().unwrap_or(0).max(1);
    div()
        .id(SharedString::from(id))
        .flex()
        .items_end()
        .gap(ui_px(2.))
        .h(ui_px(TREND_HEIGHT))
        .children(values.iter().map(|v| {
            div()
                .flex_1()
                .max_w(ui_px(10.))
                .min_h(ui_px(1.))
                .h(ui_px(TREND_HEIGHT * *v as f32 / most as f32))
                .rounded_t(ui_px(1.5))
                .bg(color(token).opacity(0.7))
        }))
        .test_support()
}

fn trend(card: &Card) -> AnyElement {
    let id = format!("usage-trend-{}", card.key);
    match &card.trend {
        Trend::Columns(values, token) => columns(id, values, token).into_any_element(),
        Trend::Bar(fill, warn) => div()
            .id(SharedString::from(id))
            .flex()
            .items_end()
            .h(ui_px(TREND_HEIGHT))
            .child(
                div()
                    .w_full()
                    .h(ui_px(5.))
                    .rounded(ui_px(3.))
                    .bg(color("surface-300"))
                    .child(
                        div()
                            .h_full()
                            .rounded(ui_px(3.))
                            .w(relative(fill.clamp(0., 1.)))
                            .bg(color(if *warn { "warning" } else { "accent-blue" })),
                    ),
            )
            .test_support()
            .into_any_element(),
    }
}

fn card(c: Card) -> impl IntoElement {
    let description = c.description();
    let info = c.info.then(|| {
        div()
            .id("usage-card-total-info")
            .cursor_default()
            .aria_label(COST_NOTE)
            .child("ⓘ")
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(COST_NOTE).build(window, cx)
            })
            .test_support()
    });
    let (before, after) = match c.line.split_once("ⓘ") {
        Some((a, b)) => (a.trim_end().to_string(), b.trim_start().to_string()),
        None => (c.line.clone(), String::new()),
    };
    div()
        .id(SharedString::from(format!("usage-card-{}", c.key)))
        .flex()
        .flex_col()
        .flex_1()
        .min_w(ui_px(170.))
        .gap(ui_px(4.))
        .p(ui_px(14.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color(if c.warn { "warning" } else { "border-100" }))
        .bg(color("surface-100"))
        .aria_label(c.title)
        .aria_description(description)
        .child(
            div()
                .text_size(scale::text(11.))
                .font_weight(weight(FontWeight::MEDIUM))
                .text_color(color(if c.warn { "warning" } else { "text-tertiary" }))
                .child(c.title.to_uppercase()),
        )
        .child(
            div()
                .id(SharedString::from(format!("usage-card-{}-value", c.key)))
                .text_size(scale::text(22.))
                .line_height(scale::line(28.))
                .font_weight(weight(FontWeight::SEMIBOLD))
                .when(c.warn, |v| v.text_color(color("warning")))
                .child(c.value.clone()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(ui_px(3.))
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .whitespace_nowrap()
                .overflow_hidden()
                .child(before)
                .children(info)
                .when(!after.is_empty(), |l| l.child(after)),
        )
        .child(div().mt(ui_px(6.)).child(trend(&c)))
        .test_support()
}

pub(super) fn render(
    s: &UsageSummary,
    unit: UsageUnit,
    limits: Option<&UsageLimitsView>,
    now: i64,
) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .gap(ui_px(12.))
        .mb(scale::row(16.))
        .children(cards(s, unit, limits, now).into_iter().map(card))
}
