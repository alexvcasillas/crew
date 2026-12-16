use crew_core::usage::DayUsage;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{money, value_of};
use crate::prefs::UsageUnit;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::running_view::local_midnight;

pub(super) const CHART_HEIGHT: f32 = 180.;
const AXIS_WIDTH: f32 = 52.;
pub(super) const CLAUDE: &str = "brand-claude";
pub(super) const CODEX: &str = "brand-cyan";
const HOUR: i64 = 3_600_000;

/// "600k", "1.2M", "3.4B": short, for axes.
pub(in crate::ui) fn short_tokens(n: u64) -> String {
    // A unit starts where the one below would round up to 1000.
    let (v, suffix) = match n {
        0..1_000 => return n.to_string(),
        1_000..999_950 => (n as f64 / 1e3, "k"),
        999_950..999_950_000 => (n as f64 / 1e6, "M"),
        _ => (n as f64 / 1e9, "B"),
    };
    let text = format!("{v:.1}");
    format!("{}{suffix}", text.trim_end_matches(".0"))
}

/// The y axis: nothing, half the most, the most.
pub(super) fn axis_ticks(max: u64, unit: UsageUnit) -> [String; 3] {
    let show = |n: u64| match unit {
        UsageUnit::Cost => money(n),
        UsageUnit::Tokens => short_tokens(n),
    };
    if max == 0 {
        return [show(0), String::new(), String::new()];
    }
    [show(0), show(max / 2), show(max)]
}

fn local(ms: i64) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::{Local, TimeZone as _};
    Local.timestamp_millis_opt(ms).single()
}

/// "Dec 16".
pub(in crate::ui) fn day_label(start_ms: i64) -> String {
    local(start_ms).map_or_else(String::new, |t| t.format("%b %-d").to_string())
}

/// "14:00".
pub(super) fn hour_label(start_ms: i64) -> String {
    local(start_ms).map_or_else(String::new, |t| t.format("%H:00").to_string())
}

/// Today's local hour starts up to `now`, oldest first.
pub(super) fn hour_starts(now: i64) -> Vec<i64> {
    let midnight = local_midnight(now);
    (0..)
        .map(|i| midnight + i * HOUR)
        .take_while(|s| *s <= now)
        .collect()
}

/// The hours in today, 23 to 25.
pub(in crate::ui) fn hours_today(now: i64) -> usize {
    let midnight = local_midnight(now);
    let next = local_midnight(midnight + 25 * HOUR);
    let next = if next <= midnight {
        midnight + 24 * HOUR
    } else {
        next
    };
    ((next - midnight) / HOUR) as usize
}

/// What hovering a column says: "Dec 16 · $4.20 · Claude Code $3.10 · Codex $1.10 · Crew $2.40".
pub(in crate::ui) fn day_line(day: &DayUsage, unit: UsageUnit, hourly: bool) -> String {
    let show = |p: &crew_core::usage::Part| match unit {
        UsageUnit::Cost => money(p.cost_micros),
        UsageUnit::Tokens => short_tokens(p.tokens),
    };
    let total = crew_core::usage::Part {
        cost_micros: day.claude.cost_micros + day.codex.cost_micros,
        tokens: day.claude.tokens + day.codex.tokens,
    };
    let when = if hourly {
        hour_label(day.start_ms)
    } else {
        day_label(day.start_ms)
    };
    format!(
        "{when} · {} · Claude Code {} · Codex {} · Crew {}",
        show(&total),
        show(&day.claude),
        show(&day.codex),
        show(&day.crew)
    )
}

fn day_total(day: &DayUsage, unit: UsageUnit) -> u64 {
    value_of(day.claude.cost_micros, day.claude.tokens, unit)
        + value_of(day.codex.cost_micros, day.codex.tokens, unit)
}

/// Thin columns, one per value, scaled to the largest.
pub(super) fn columns(
    id: String,
    values: &[u64],
    token: &'static str,
    height: f32,
) -> impl IntoElement {
    let most = values.iter().copied().max().unwrap_or(0).max(1);
    div()
        .id(SharedString::from(id))
        .flex()
        .items_end()
        .gap(ui_px(2.))
        .h(ui_px(height))
        .children(values.iter().map(|v| {
            div()
                .flex_1()
                .min_h(ui_px(1.))
                .h(ui_px(height * *v as f32 / most as f32))
                .rounded_t(ui_px(1.5))
                .bg(color(token).opacity(0.7))
        }))
        .test_support()
}

fn hover_card(day: &DayUsage, unit: UsageUnit, hourly: bool) -> impl IntoElement + use<> {
    let show = |c: u64, t: u64| match unit {
        UsageUnit::Cost => money(c),
        UsageUnit::Tokens => short_tokens(t),
    };
    let row = |swatch: Option<&'static str>, name: &'static str, value: String| {
        div()
            .flex()
            .items_center()
            .gap(ui_px(6.))
            .min_w(ui_px(150.))
            .children(swatch.map(|s| div().size(ui_px(7.)).rounded(ui_px(2.)).bg(color(s))))
            .child(name)
            .child(div().flex_1())
            .child(div().font_weight(weight(FontWeight::MEDIUM)).child(value))
    };
    let when = if hourly {
        hour_label(day.start_ms)
    } else {
        local(day.start_ms).map_or_else(String::new, |t| t.format("%a, %b %-d").to_string())
    };
    div()
        .flex()
        .flex_col()
        .gap(ui_px(3.))
        .text_size(scale::text(12.))
        .child(div().font_weight(weight(FontWeight::SEMIBOLD)).child(when))
        .child(row(
            Some(CLAUDE),
            "Claude Code",
            show(day.claude.cost_micros, day.claude.tokens),
        ))
        .child(row(
            Some(CODEX),
            "Codex",
            show(day.codex.cost_micros, day.codex.tokens),
        ))
        .child(row(
            Some("accent-purple"),
            "Crew",
            show(day.crew.cost_micros, day.crew.tokens),
        ))
        .child(
            div()
                .mt(ui_px(2.))
                .pt(ui_px(3.))
                .border_t_1()
                .border_color(color("border-100"))
                .child(row(
                    None,
                    "Total",
                    show(
                        day.claude.cost_micros + day.codex.cost_micros,
                        day.claude.tokens + day.codex.tokens,
                    ),
                )),
        )
}

/// Which columns get an x label.
fn labelled(count: usize, hourly: bool) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    if hourly {
        return vec![0, 12.min(count - 1), count - 1];
    }
    if count <= 7 {
        return (0..count).collect();
    }
    vec![0, (count - 1) / 2, count - 1]
}

/// One column per day, Claude Code under Codex, with a hover card each.
/// `slots` pads with empty columns, as for the hours left today.
pub(super) fn render_chart(
    days: &[DayUsage],
    unit: UsageUnit,
    slots: usize,
    hourly: bool,
    key: u8,
    m: &mut super::motion::Motion,
) -> AnyElement {
    let count = slots.max(days.len());
    let empty = DayUsage::default();
    let most = days.iter().map(|d| day_total(d, unit)).max().unwrap_or(0);
    let scale_to = most.max(1) as f32;
    let ticks = axis_ticks(most, unit);
    let labels = labelled(count, hourly);
    let title = match (unit, hourly) {
        (UsageUnit::Cost, false) => "Cost per day",
        (UsageUnit::Tokens, false) => "Tokens per day",
        (UsageUnit::Cost, true) => "Cost per hour",
        (UsageUnit::Tokens, true) => "Tokens per hour",
    };
    let legend = |token: &'static str, name: &'static str| {
        div()
            .id(SharedString::from(format!("usage-legend-{name}")))
            .flex()
            .items_center()
            .gap(ui_px(6.))
            .child(div().size(ui_px(8.)).rounded(ui_px(2.)).bg(color(token)))
            .child(name)
            .test_support()
    };
    let bars = (0..count).map(|i| {
        let day = days.get(i).unwrap_or(&empty);
        let (claude, codex) = (
            value_of(day.claude.cost_micros, day.claude.tokens, unit),
            value_of(day.codex.cost_micros, day.codex.tokens, unit),
        );
        let height = CHART_HEIGHT * (claude + codex) as f32 / scale_to;
        let line = day_line(day, unit, hourly);
        let card_day = day.clone();
        div()
            .id(SharedString::from(format!("usage-day-{i}")))
            .flex()
            .flex_col()
            .justify_end()
            .items_center()
            .flex_1()
            .h_full()
            .aria_label(if hourly {
                hour_label(day.start_ms)
            } else {
                day_label(day.start_ms)
            })
            .aria_description(line)
            .when(i < days.len(), |c| {
                c.tooltip(move |window, cx| {
                    let d = card_day.clone();
                    gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                        hover_card(&d, unit, hourly)
                    })
                    .build(window, cx)
                })
            })
            .child(
                m.rise(
                    i,
                    count,
                    key,
                    div()
                        .id(SharedString::from(format!("usage-day-{i}-bar")))
                        .flex()
                        .flex_col()
                        .w_full()
                        .max_w(ui_px(28.))
                        .rounded_t(ui_px(3.))
                        .overflow_hidden()
                        .opacity(0.88)
                        .hover(|b| b.opacity(1.))
                        .child(
                            div()
                                .w_full()
                                .h(relative(codex as f32 / (claude + codex).max(1) as f32))
                                .bg(color(CODEX)),
                        )
                        .child(div().w_full().flex_1().bg(color(CLAUDE)))
                        .test_support(),
                    ui_px(height).as_f32(),
                ),
            )
            .test_support()
    });
    let x_labels = (0..count).map(|i| {
        let start = days.get(i).map(|d| d.start_ms);
        let text = labels
            .contains(&i)
            .then(|| {
                start.map(|s| {
                    if hourly {
                        hour_label(s)
                    } else {
                        day_label(s).to_uppercase()
                    }
                })
            })
            .flatten()
            .or_else(|| (hourly && labels.contains(&i)).then(|| format!("{:02}:00", i.min(23))));
        div()
            .id(SharedString::from(format!("usage-x-{i}")))
            .flex()
            .justify_center()
            .flex_1()
            .whitespace_nowrap()
            .when_some(text, |d, t| d.aria_label(t.clone()).child(t))
            .test_support()
    });
    let y = |text: String, at: f32| {
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(ui_px(at - 7.))
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .child(
                div()
                    .w(ui_px(AXIS_WIDTH - 8.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(text),
            )
            .child(div().flex_1().h(px(1.)).bg(color("border-100")))
    };
    let [zero, half, max] = ticks.clone();
    div()
        .id("usage-chart")
        .flex()
        .flex_col()
        .gap(ui_px(12.))
        .mb(scale::row(16.))
        .p(ui_px(16.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color("border-100"))
        .bg(color("surface-100"))
        .aria_label(title)
        .aria_description(
            ticks
                .iter()
                .filter(|t| !t.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" · "),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(ui_px(16.))
                .text_size(scale::text(12.))
                .child(
                    div()
                        .id("usage-chart-title")
                        .text_size(scale::text(13.))
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .child(title)
                        .test_support(),
                )
                .child(div().flex_1())
                .child(legend(CLAUDE, "Claude Code"))
                .child(legend(CODEX, "Codex")),
        )
        .child(
            div()
                .relative()
                .h(ui_px(CHART_HEIGHT))
                .text_size(scale::text(10.))
                .text_color(color("text-tertiary"))
                .child(y(max, 0.))
                .child(y(half, CHART_HEIGHT / 2.))
                .child(y(zero, CHART_HEIGHT))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(ui_px(AXIS_WIDTH))
                        .right_0()
                        .flex()
                        .items_end()
                        .gap(ui_px(if count > 40 { 2. } else { 5. }))
                        .children(bars),
                ),
        )
        .child(
            div()
                .flex()
                .pl(ui_px(AXIS_WIDTH))
                .gap(ui_px(if count > 40 { 2. } else { 5. }))
                .text_size(scale::text(10.))
                .text_color(color("text-tertiary"))
                .children(x_labels),
        )
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{axis_ticks, day_label, short_tokens};
    use crate::prefs::UsageUnit;

    #[test]
    fn axis_ticks_for_cost_and_tokens() {
        assert_eq!(
            axis_ticks(12_500_000, UsageUnit::Cost),
            ["$0.00", "$6.25", "$12.50"]
        );
        assert_eq!(
            axis_ticks(1_200_000, UsageUnit::Tokens),
            ["0", "600k", "1.2M"]
        );
        assert_eq!(axis_ticks(0, UsageUnit::Cost), ["$0.00", "", ""]);
        assert_eq!(axis_ticks(0, UsageUnit::Tokens), ["0", "", ""]);
        assert_eq!(short_tokens(2_810_000_000), "2.8B");
        assert_eq!(short_tokens(999), "999");
        assert_eq!(short_tokens(999_949), "999.9k");
        assert_eq!(short_tokens(999_950), "1M");
        assert_eq!(short_tokens(999_960_000), "1B");
        assert_eq!(short_tokens(592_000), "592k");
    }

    #[test]
    fn day_labels() {
        use chrono::{Local, TimeZone as _};
        let ms = Local
            .with_ymd_and_hms(2026, 12, 16, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(day_label(ms), "Dec 16");
        let ms = Local
            .with_ymd_and_hms(2026, 3, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(day_label(ms), "Mar 1");
    }
}
