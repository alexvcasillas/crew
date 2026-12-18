use crew_core::usage::{CostByType, CrewUsage, Tool, ToolUsage, Totals};
use crew_proto::UsageSummary;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::chart::short_tokens;
use super::motion::Motion;
use super::{money, share, value_of};
use crate::prefs::UsageUnit;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

const CREW: &str = "accent-blue";
const TERMINAL: &str = "surface-300";

fn show(cost: u64, tokens: u64, unit: UsageUnit) -> String {
    match unit {
        UsageUnit::Cost => money(cost),
        UsageUnit::Tokens => short_tokens(tokens),
    }
}

fn other(cost: u64, tokens: u64, unit: UsageUnit) -> String {
    match unit {
        UsageUnit::Cost => format!("{} tokens", short_tokens(tokens)),
        UsageUnit::Tokens => money(cost),
    }
}

fn sessions(n: u32) -> String {
    format!("{n} {}", if n == 1 { "session" } else { "sessions" })
}

/// "12 sessions · $24.75 · 86% · 31.2M tokens".
pub(super) fn tool_line(t: &ToolUsage, totals: &Totals, unit: UsageUnit) -> String {
    let whole = value_of(totals.cost_micros, totals.tokens.processed(), unit);
    format!(
        "{} · {} · {} · {}",
        sessions(t.sessions),
        show(t.cost_micros, t.tokens, unit),
        share(value_of(t.cost_micros, t.tokens, unit), whole),
        other(t.cost_micros, t.tokens, unit),
    )
}

/// "Crew $24.75 · Your terminal $4.00".
pub(super) fn split_line(crew: &CrewUsage, totals: &Totals, unit: UsageUnit) -> String {
    let (crew_v, total_v) = (
        value_of(crew.cost_micros, crew.tokens, unit),
        value_of(totals.cost_micros, totals.tokens.processed(), unit),
    );
    let terminal = total_v.saturating_sub(crew_v);
    let show = |v: u64| match unit {
        UsageUnit::Cost => money(v),
        UsageUnit::Tokens => short_tokens(v),
    };
    format!("Crew {} · Your terminal {}", show(crew_v), show(terminal))
}

/// "Left out of cost: a, b have no published price."
pub(super) fn unpriced_line(models: &[String]) -> Option<String> {
    match models {
        [] => None,
        [one] => Some(format!("Left out of cost: {one} has no published price.")),
        many => Some(format!(
            "Left out of cost: {} have no published price.",
            many.join(", ")
        )),
    }
}

pub(super) fn from_record_line(runs: u32) -> Option<String> {
    match runs {
        0 => None,
        1 => Some("1 older Crew run is counted from Crew's record.".into()),
        n => Some(format!(
            "{n} older Crew runs are counted from Crew's record."
        )),
    }
}

fn card(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(ui_px(12.))
        .p(ui_px(16.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color("border-100"))
        .bg(color("surface-100"))
}

fn title(text: impl Into<SharedString>, note: Option<String>) -> impl IntoElement {
    div()
        .flex()
        .items_baseline()
        .gap(ui_px(8.))
        .child(
            div()
                .text_size(scale::text(13.))
                .font_weight(weight(FontWeight::SEMIBOLD))
                .child(text.into()),
        )
        .children(note.map(|n| {
            div()
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .child(n)
        }))
}

fn bar(id: &str, fill: f32, token: &'static str, m: &mut Motion) -> impl IntoElement + use<> {
    div()
        .id(SharedString::from(id.replace("-fill", "-track")))
        .w_full()
        .h(ui_px(5.))
        .rounded(ui_px(3.))
        .bg(color("surface-300"))
        .child(m.grow(id, div().h_full().rounded(ui_px(3.)).bg(color(token)), fill))
        .test_support()
}

fn fraction(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.
    } else {
        part as f32 / whole as f32
    }
}

pub(super) fn render_tools(
    tools: &[ToolUsage],
    totals: &Totals,
    crew: &CrewUsage,
    unit: UsageUnit,
    m: &mut Motion,
) -> AnyElement {
    let whole = value_of(totals.cost_micros, totals.tokens.processed(), unit);
    let shown = Tool::ALL.into_iter().filter(|tool| {
        matches!(tool, Tool::Claude | Tool::Codex) || tools.iter().any(|t| t.tool == *tool)
    });
    let rows = shown
        .map(|tool| {
            let t = tools
                .iter()
                .find(|t| t.tool == tool)
                .cloned()
                .unwrap_or(ToolUsage {
                    tool,
                    ..ToolUsage::default()
                });
            let token = super::tool_color(tool);
            let value = value_of(t.cost_micros, t.tokens, unit);
            let what = match unit {
                UsageUnit::Cost => "of cost",
                UsageUnit::Tokens => "of tokens",
            };
            div()
                .id(SharedString::from(format!("usage-tool-{}", tool.as_str())))
                .flex()
                .flex_col()
                .gap(ui_px(6.))
                .aria_label(tool.name())
                .aria_description(tool_line(&t, totals, unit))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(8.))
                        .text_size(scale::text(13.))
                        .child(div().size(ui_px(7.)).rounded_full().bg(color(token)))
                        .child(
                            div()
                                .font_weight(weight(FontWeight::MEDIUM))
                                .child(tool.name()),
                        )
                        .child(
                            div()
                                .text_size(scale::text(12.))
                                .text_color(color("text-tertiary"))
                                .child(sessions(t.sessions)),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex()
                                .font_weight(weight(FontWeight::SEMIBOLD))
                                .child(m.roll(
                                    &format!("usage-tool-{}-value", tool.as_str()),
                                    show(t.cost_micros, t.tokens, unit),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(12.))
                        .child(div().flex_1().child(bar(
                            &format!("usage-tool-{}-fill", tool.as_str()),
                            fraction(value, whole),
                            token,
                            m,
                        )))
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "usage-tool-{}-share",
                                    tool.as_str()
                                )))
                                .flex_none()
                                .min_w(ui_px(230.))
                                .flex()
                                .justify_end()
                                .text_size(scale::text(12.))
                                .text_color(color("text-tertiary"))
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "usage-tool-{}-share-text",
                                            tool.as_str()
                                        )))
                                        .flex_none()
                                        .child(format!(
                                            "{} {what} · {}",
                                            share(value, whole),
                                            other(t.cost_micros, t.tokens, unit)
                                        ))
                                        .test_support(),
                                )
                                .test_support(),
                        ),
                )
                .test_support()
        })
        .collect::<Vec<_>>();
    let crew_v = value_of(crew.cost_micros, crew.tokens, unit);
    let terminal = whole.saturating_sub(crew_v);
    let split = div()
        .id("usage-split")
        .flex()
        .flex_col()
        .gap(ui_px(6.))
        .pt(ui_px(12.))
        .border_t_1()
        .border_color(color("border-100"))
        .aria_label("Crew vs your terminal")
        .aria_description(split_line(crew, totals, unit))
        .child(
            div()
                .flex()
                .items_center()
                .gap(ui_px(6.))
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .child(div().size(ui_px(7.)).rounded(ui_px(2.)).bg(color(CREW)))
                .child("Crew's agents")
                .child(
                    div()
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .text_color(color("text-primary"))
                        .child(share(crew_v, whole)),
                )
                .child(show(crew.cost_micros, crew.tokens, unit))
                .child(div().flex_1())
                .child("Your terminal")
                .child(
                    div()
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .text_color(color("text-primary"))
                        .child(share(terminal, whole)),
                )
                .child(match unit {
                    UsageUnit::Cost => money(terminal),
                    UsageUnit::Tokens => short_tokens(terminal),
                })
                .child(div().size(ui_px(7.)).rounded(ui_px(2.)).bg(color(TERMINAL))),
        )
        .child(
            div()
                .flex()
                .w_full()
                .h(ui_px(6.))
                .rounded(ui_px(3.))
                .overflow_hidden()
                .bg(color(TERMINAL))
                .child(m.grow(
                    "usage-split-fill",
                    div().h_full().bg(color(CREW)),
                    fraction(crew_v, whole),
                )),
        )
        .test_support();
    card("usage-tools")
        .flex_1()
        .min_w(ui_px(320.))
        .child(title("By tool", None))
        .children(rows)
        .child(split)
        .test_support()
        .into_any_element()
}

pub(super) struct TypePart {
    pub key: &'static str,
    pub name: &'static str,
    pub token: &'static str,
    pub cost: u64,
    pub tokens: u64,
    pub value: u64,
}

/// Each kind of token, and what only Crew's record knows (runs whose logs
/// are gone), so the parts add up to the total.
pub(super) fn type_parts(s: &UsageSummary, unit: UsageUnit) -> Vec<TypePart> {
    let c: &CostByType = &s.cost_by_type;
    let t = &s.totals.tokens;
    let part = |key, name, token, cost, tokens| TypePart {
        key,
        name,
        token,
        cost,
        tokens,
        value: value_of(cost, tokens, unit),
    };
    let mut parts = vec![
        part("input", "Input", "accent-blue", c.input_micros, t.input),
        part(
            "cache-read",
            "Cache read",
            "success",
            c.cache_read_micros,
            t.cache_read,
        ),
        part(
            "cache-write",
            "Cache write",
            "accent-purple",
            c.cache_write_micros,
            t.cache_write(),
        ),
        part("output", "Output", "warning", c.output_micros, t.output),
    ];
    let whole = value_of(s.totals.cost_micros, t.processed(), unit);
    let known: u64 = parts.iter().map(|p| p.value).sum();
    if whole > known {
        let rest = whole - known;
        parts.push(TypePart {
            key: "record",
            name: "From Crew's record",
            token: "text-tertiary",
            cost: rest,
            tokens: 0,
            value: rest,
        });
    }
    parts
}

pub(super) fn render_cost_by_type(s: &UsageSummary, unit: UsageUnit, m: &mut Motion) -> AnyElement {
    let parts = type_parts(s, unit);
    let whole: u64 = parts.iter().map(|p| p.value).sum();
    let title_text = match unit {
        UsageUnit::Cost => "Cost by type",
        UsageUnit::Tokens => "Tokens by type",
    };
    card("usage-by-type")
        .flex_1()
        .min_w(ui_px(320.))
        .aria_label(title_text)
        .child(title(title_text, None))
        .child(
            div()
                .flex()
                .w_full()
                .h(ui_px(8.))
                .gap(ui_px(2.))
                .rounded(ui_px(4.))
                .overflow_hidden()
                .bg(color("surface-300"))
                .children(parts.iter().filter(|p| p.value > 0).map(|p| {
                    m.grow(
                        &format!("usage-by-type-{}-fill", p.key),
                        div().h_full().bg(color(p.token)),
                        fraction(p.value, whole),
                    )
                })),
        )
        .children(parts.iter().map(|p| {
            let v = if p.key == "record" {
                money(p.cost)
            } else {
                show(p.cost, p.tokens, unit)
            };
            div()
                .id(SharedString::from(format!("usage-by-type-{}", p.key)))
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .text_size(scale::text(12.))
                .aria_label(format!("{} {v}", p.name))
                .aria_description(share(p.value, whole))
                .child(div().size(ui_px(7.)).rounded(ui_px(2.)).bg(color(p.token)))
                .child(
                    div()
                        .id(SharedString::from(format!("usage-by-type-{}-name", p.key)))
                        .min_w_0()
                        .truncate()
                        .text_color(color("text-secondary"))
                        .child(p.name)
                        .test_support(),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id(SharedString::from(format!("usage-by-type-{}-value", p.key)))
                        .flex_none()
                        .font_weight(weight(FontWeight::MEDIUM))
                        .child(v)
                        .test_support(),
                )
                .child(
                    div()
                        .flex_none()
                        .min_w(scale::text(40.))
                        .flex()
                        .justify_end()
                        .text_color(color("text-tertiary"))
                        .child(share(p.value, whole)),
                )
                .test_support()
        }))
        .test_support()
        .into_any_element()
}

pub(super) fn render_totals(t: &Totals, range: &str, m: &mut Motion) -> AnyElement {
    let k = &t.tokens;
    let processed = k.processed();
    let tiles: [(&str, &str, String, Option<String>); 5] = [
        ("processed", "Processed", short_tokens(processed), None),
        (
            "cached-input",
            "Cached input",
            short_tokens(k.cache_read),
            Some(format!("{} of processed", share(k.cache_read, processed))),
        ),
        (
            "uncached-input",
            "Uncached input",
            short_tokens(k.input),
            None,
        ),
        ("output", "Output", short_tokens(k.output), None),
        (
            "savings",
            "Cache savings",
            money(t.savings_micros),
            Some("vs. no caching".into()),
        ),
    ];
    card("usage-totals")
        .mb(scale::row(16.))
        .child(title("Tokens", Some(range.to_string())))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(ui_px(10.))
                .children(tiles.into_iter().map(|(key, name, value, note)| {
                    let description = match &note {
                        Some(n) => format!("{value} · {n}"),
                        None => value.clone(),
                    };
                    div()
                        .id(SharedString::from(format!("usage-total-{key}")))
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(ui_px(130.))
                        .gap(ui_px(3.))
                        .p(ui_px(12.))
                        .rounded(ui_px(6.))
                        .border_1()
                        .border_color(color("border-100"))
                        .aria_label(name)
                        .aria_description(description)
                        .child(
                            div()
                                .text_size(scale::text(11.))
                                .font_weight(weight(FontWeight::MEDIUM))
                                .text_color(color("text-tertiary"))
                                .child(name.to_uppercase()),
                        )
                        .child(
                            div()
                                .flex()
                                .text_size(scale::text(17.))
                                .font_weight(weight(FontWeight::SEMIBOLD))
                                .child(m.roll(&format!("usage-total-{key}-value"), value)),
                        )
                        .when_some(note, |d, n| {
                            d.child(
                                div()
                                    .text_size(scale::text(12.))
                                    .text_color(color("text-tertiary"))
                                    .child(n),
                            )
                        })
                        .test_support()
                })),
        )
        .test_support()
        .into_any_element()
}

/// What is left out of cost or counted another way, when anything is.
pub(super) fn render_notes(s: &UsageSummary) -> Option<AnyElement> {
    let notes: Vec<(&str, String)> = [
        ("usage-unpriced", unpriced_line(&s.unpriced)),
        (
            "usage-from-record",
            from_record_line(s.crew.from_record_runs),
        ),
    ]
    .into_iter()
    .filter_map(|(id, line)| Some((id, line?)))
    .collect();
    (!notes.is_empty()).then(|| {
        div()
            .flex()
            .flex_col()
            .gap(ui_px(2.))
            .mb(scale::row(16.))
            .text_size(scale::text(12.))
            .text_color(color("text-tertiary"))
            .children(notes.into_iter().map(|(id, line)| {
                div()
                    .id(id)
                    .aria_label(line.clone())
                    .child(line)
                    .test_support()
            }))
            .into_any_element()
    })
}

#[cfg(test)]
pub(super) fn with_a_record_run() -> UsageSummary {
    use crew_core::usage::{CrewUsage, TokenCounts};
    UsageSummary {
        cost_by_type: CostByType {
            input_micros: 400_000,
            cache_read_micros: 100_000,
            cache_write_micros: 200_000,
            output_micros: 300_000,
        },
        totals: Totals {
            cost_micros: 1_250_000,
            tokens: TokenCounts {
                input: 3_000,
                cache_read: 1_000,
                cache_write_5m: 500,
                output: 500,
                ..TokenCounts::default()
            },
            ..Totals::default()
        },
        crew: CrewUsage {
            from_record_micros: 250_000,
            from_record_runs: 1,
            ..CrewUsage::default()
        },
        ..UsageSummary::default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::share;
    use super::{from_record_line, type_parts, unpriced_line, with_a_record_run};
    use crate::prefs::UsageUnit;

    #[test]
    fn cost_by_type_adds_up_to_the_total_with_crew_only_runs() {
        let s = with_a_record_run();
        let parts = type_parts(&s, UsageUnit::Cost);
        let sum: u64 = parts.iter().map(|p| p.value).sum();
        assert_eq!(sum, 1_250_000);
        let record = parts.iter().find(|p| p.key == "record").unwrap();
        assert_eq!(record.value, 250_000);
        assert_eq!(share(record.value, sum), "20%");
        let tokens = type_parts(&s, UsageUnit::Tokens);
        assert_eq!(tokens.iter().map(|p| p.value).sum::<u64>(), 5_000);
        assert!(tokens.iter().all(|p| p.key != "record"));
    }

    #[test]
    fn shares_add_to_whole_numbers_or_say_less_than_one() {
        assert_eq!(share(2_475, 2_875), "86%");
        assert_eq!(share(400, 2_875), "14%");
        assert_eq!(share(4, 1_000), "<1%");
        assert_eq!(share(5, 1_000), "1%");
        assert_eq!(share(1_000, 1_000), "100%");
    }

    #[test]
    fn a_zero_total_has_no_nan_share() {
        assert_eq!(share(0, 0), "0%");
        assert_eq!(share(5, 0), "0%");
        assert_eq!(share(0, 10), "0%");
    }

    #[test]
    fn notes_name_what_they_leave_out() {
        assert_eq!(unpriced_line(&[]), None);
        assert_eq!(
            unpriced_line(&["mystery-model".into()]).as_deref(),
            Some("Left out of cost: mystery-model has no published price.")
        );
        assert_eq!(
            unpriced_line(&["a".into(), "b".into()]).as_deref(),
            Some("Left out of cost: a, b have no published price.")
        );
        assert_eq!(from_record_line(0), None);
        assert_eq!(
            from_record_line(3).as_deref(),
            Some("3 older Crew runs are counted from Crew's record.")
        );
    }
}
