use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{UsageTab, day_starts, range_days};
use crate::prefs::{UsageRange, UsageUnit};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::workspace::Workspace;

pub(super) const RANGES: [UsageRange; 4] = [
    UsageRange::Today,
    UsageRange::Week,
    UsageRange::Month,
    UsageRange::All,
];

pub(super) fn range_label(range: UsageRange) -> &'static str {
    match range {
        UsageRange::Today => "Today",
        UsageRange::Week => "7 days",
        UsageRange::Month => "30 days",
        UsageRange::All => "All",
    }
}

pub(super) fn range_key(range: UsageRange) -> &'static str {
    match range {
        UsageRange::Today => "today",
        UsageRange::Week => "week",
        UsageRange::Month => "month",
        UsageRange::All => "all",
    }
}

/// "7 days (selected)" for the one that's on.
pub(super) fn selected_label(label: &str, on: bool) -> String {
    if on {
        format!("{label} (selected)")
    } else {
        label.to_string()
    }
}

fn short_day(ms: i64) -> String {
    use chrono::{Local, TimeZone as _};
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(String::new, |t| t.format("%b %-d").to_string())
}

/// "Nov 17 to Dec 16", or just "Dec 16" for one day.
pub(super) fn span_line(tab: &UsageTab, now: i64) -> String {
    let first = match tab.prefs.range {
        UsageRange::All => tab
            .summary
            .as_ref()
            .and_then(|s| s.days.first())
            .map_or(now, |d| d.start_ms),
        range => day_starts(now, range_days(range))[0],
    };
    let (from, to) = (short_day(first), short_day(now));
    if from == to {
        to
    } else {
        format!("{from} to {to}")
    }
}

fn pill(id: String, label: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .h(scale::row(24.))
        .px(ui_px(10.))
        .rounded(ui_px(12.))
        .border_1()
        .border_color(color(if on { "border-200" } else { "border-100" }))
        .when(on, |c| {
            c.bg(color("surface-300"))
                .font_weight(weight(FontWeight::MEDIUM))
        })
        .when(!on, |c| {
            c.text_color(color("text-secondary"))
                .hover(|c| c.bg(color("surface-200")))
        })
        .cursor_pointer()
        .text_size(scale::text(12.))
        .aria_label(selected_label(label, on))
        .child(label)
}

pub(super) fn render(tab: &UsageTab, now: i64, cx: &mut Context<Workspace>) -> impl IntoElement {
    let ranges = RANGES.map(|range| {
        pill(
            format!("usage-range-{}", range_key(range)),
            range_label(range),
            tab.prefs.range == range,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.set_usage_range(range, cx)))
        .test_support()
    });
    let units = [
        (UsageUnit::Cost, "cost", "$"),
        (UsageUnit::Tokens, "tokens", "Tokens"),
    ]
    .map(|(unit, key, label)| {
        let on = tab.prefs.unit == unit;
        div()
            .id(SharedString::from(format!("usage-unit-{key}")))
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
            .when(!on, |c| c.text_color(color("text-secondary")))
            .aria_label(selected_label(label, on))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.set_usage_unit(unit, cx)))
            .test_support()
    });
    let span = span_line(tab, now);
    div()
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .mb(scale::row(16.))
        .children(ranges)
        .child(
            div()
                .id("usage-span")
                .ml(ui_px(6.))
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .aria_label(span.clone())
                .child(span)
                .test_support(),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .items_center()
                .h(scale::row(26.))
                .p(ui_px(2.))
                .gap(ui_px(2.))
                .rounded(ui_px(7.))
                .border_1()
                .border_color(color("border-100"))
                .children(units),
        )
}
