use crew_core::usage::{LimitWindow, Tool};
use crew_proto::{UsageLimitsView, UsageSummary};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::counting::changes_roughly_at;
use super::chart::short_tokens;
use super::motion::Motion;
use super::{CLOSE_TO_LIMIT, money, share, value_of};
use crate::prefs::UsageUnit;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

pub(super) const COST_NOTE: &str =
    "Cost is tokens times API prices, not a bill. Plan limits stay with each provider.";
const TREND_HEIGHT: f32 = 28.;
/// Below this, at the default text size, five cards go 3 + 2.
const CARD_WIDTH: f32 = 170.;
const GAP: f32 = 12.;

pub(super) enum Trend {
    Columns(Vec<u64>, &'static str),
    Bar(f32, bool),
}

pub(super) struct Card {
    pub key: &'static str,
    pub title: &'static str,
    pub value: String,
    pub line: String,
    /// A quieter second line, dropped from view first when space is short.
    pub sub: Option<&'static str>,
    pub info: bool,
    pub warn: bool,
    pub trend: Trend,
}

impl Card {
    /// What the card says, as one line.
    pub fn description(&self) -> String {
        match self.sub {
            Some(sub) => format!("{} · {} · {sub}", self.value, self.line),
            None => format!("{} · {}", self.value, self.line),
        }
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
        if let Some(at) = w.resets_at_ms {
            changes_roughly_at(at);
        }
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
            short_tokens(tokens_n)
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
        sub: None,
        info: !tokens,
        warn: false,
        trend: Trend::Columns(
            day_values(&|d| (d.all().cost_micros, d.all().tokens)),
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
        line: format!("{crew_share} of total"),
        sub: Some("Crew vs your terminal"),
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
        sub: None,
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
            sub: None,
            info: false,
            warn: used >= f32::from(CLOSE_TO_LIMIT),
            trend: Trend::Bar(used / 100., used >= f32::from(CLOSE_TO_LIMIT)),
        },
        None => Card {
            key: "limit",
            title: "Closest to the limit",
            value: "—".into(),
            line: "No limits yet".into(),
            sub: None,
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
        value: if runs == 0 {
            "—".into()
        } else {
            show(per(s.crew.cost_micros, runs), per(s.crew.tokens, runs))
        },
        line: if runs == 0 {
            "No runs yet".into()
        } else {
            plural(runs, "run", "runs")
        },
        sub: None,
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

fn trend(card: &Card, m: &mut Motion) -> AnyElement {
    let id = format!("usage-trend-{}", card.key);
    match &card.trend {
        Trend::Columns(values, token) => {
            super::chart::columns(id, values, token, TREND_HEIGHT).into_any_element()
        }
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
                    .child(m.grow(
                        "usage-trend-limit-fill",
                        div().h_full().rounded(ui_px(3.)).bg(color(if *warn {
                            "warning"
                        } else {
                            "accent-blue"
                        })),
                        *fill,
                    )),
            )
            .test_support()
            .into_any_element(),
    }
}

fn card(c: Card, m: &mut Motion) -> AnyElement {
    let description = c.description();
    let mut info = c.info.then(|| {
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
    // Split at the separators, each kept at the end of the piece before it,
    // so a wrapped line never starts with one.
    let parts: Vec<&str> = c.line.split(" · ").collect();
    let last = parts.len().saturating_sub(1);
    let pieces: Vec<AnyElement> = parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let sep = if i < last { " ·" } else { "" };
            let (text, icon) = match part.split_once("ⓘ") {
                Some((a, _)) => (a.trim_end().to_string(), info.take()),
                None => (part.to_string(), None),
            };
            let label = format!("{text}{sep}");
            let has_icon = icon.is_some();
            div()
                .id(SharedString::from(format!("usage-card-{}-line-{i}", c.key)))
                .flex()
                .items_center()
                .gap(ui_px(3.))
                .min_w_0()
                .aria_label(label.clone())
                .child(div().min_w_0().child(if has_icon { text } else { label }))
                .children(icon)
                .when(has_icon && !sep.is_empty(), |d| d.child(sep.trim_start()))
                .test_support()
                .into_any_element()
        })
        .collect();
    div()
        .id(SharedString::from(format!("usage-card-{}", c.key)))
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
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
                .id(SharedString::from(format!("usage-card-{}-title", c.key)))
                .text_size(scale::text(11.))
                .font_weight(weight(FontWeight::MEDIUM))
                .text_color(color(if c.warn { "warning" } else { "text-tertiary" }))
                .child(c.title.to_uppercase())
                .test_support(),
        )
        .child(
            div()
                .id(SharedString::from(format!("usage-card-{}-number", c.key)))
                .flex()
                .text_size(scale::text(22.))
                .line_height(scale::line(28.))
                .font_weight(weight(FontWeight::SEMIBOLD))
                .when(c.warn, |v| v.text_color(color("warning")))
                .child(m.roll(&format!("usage-card-{}-value", c.key), c.value.clone()))
                .test_support(),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(ui_px(4.))
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .children(pieces),
        )
        .when_some(c.sub, |card, sub| {
            card.child(
                div()
                    .id(SharedString::from(format!("usage-card-{}-sub", c.key)))
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .child(sub)
                    .test_support(),
            )
        })
        .child(div().flex_1())
        .child(div().mt(ui_px(6.)).child(trend(&c, m)))
        .test_support()
        .into_any_element()
}

pub(super) fn render(
    s: &UsageSummary,
    unit: UsageUnit,
    limits: Option<&UsageLimitsView>,
    now: i64,
    m: &mut Motion,
) -> Div {
    let [a, b, c, d, e] = cards(s, unit, limits, now).map(|c| card(c, m));
    // Each group's basis is its cards' widths plus its inner gaps, and it
    // grows by its card count, so cards side by side end up the same width.
    let group = |n: f32, cards: Vec<AnyElement>| {
        div()
            .flex()
            .gap(ui_px(GAP))
            .flex_grow(n)
            .flex_basis(scale::text(CARD_WIDTH) * n + ui_px(GAP) * (n - 1.))
            .min_w_0()
            .children(cards)
    };
    div()
        .flex()
        .flex_wrap()
        .gap(ui_px(GAP))
        .mb(scale::row(16.))
        .child(group(3., vec![a, b, c]))
        .child(group(2., vec![d, e]))
}

#[cfg(test)]
mod tests {
    use crew_proto::UsageSummary;

    use super::cards;
    use crate::prefs::UsageUnit;

    #[test]
    fn cards_use_the_short_token_form_with_billions() {
        let mut s = UsageSummary::default();
        s.totals.tokens.cache_read = 2_810_000_000;
        s.totals.tokens.input = 592_000;
        let [total, ..] = cards(&s, UsageUnit::Tokens, None, 0);
        assert_eq!(total.value, "2.8B");
        s.totals.tokens.cache_read = 0;
        let [total, ..] = cards(&s, UsageUnit::Tokens, None, 0);
        assert_eq!(total.value, "592k");
    }

    #[test]
    fn nothing_yet_shows_a_dash_not_a_zero() {
        let s = UsageSummary::default();
        let [.., limit, per_run] = cards(&s, UsageUnit::Cost, None, 0);
        assert_eq!(
            (limit.value.as_str(), limit.line.as_str()),
            ("—", "No limits yet")
        );
        assert_eq!(
            (per_run.value.as_str(), per_run.line.as_str()),
            ("—", "No runs yet")
        );
    }
}
