use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::model::Theme;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::theme::{color, with_theme};
use crate::ui::common::{dot, monogram};

const DIFF: [&str; 4] = [
    "  fn sidebar(cx: &App) -> Div {",
    "-     div().bg(BLACK)",
    "+     div().bg(color(\"bg-100\"))",
    "  }",
];

/// A small picture of a theme: its background, a line of text and its accent.
pub fn swatch(theme: &Theme) -> Div {
    with_theme(theme, || {
        div()
            .flex()
            .flex_none()
            .flex_col()
            .justify_center()
            .gap(ui_px(3.))
            .w(ui_px(28.))
            .h(ui_px(20.))
            .px(ui_px(4.))
            .rounded(ui_px(4.))
            .border_1()
            .border_color(color("border-200"))
            .bg(color("bg-100"))
            .child(
                div()
                    .w(ui_px(14.))
                    .h(ui_px(2.))
                    .rounded_full()
                    .bg(color("text-primary")),
            )
            .child(
                div()
                    .flex()
                    .gap(ui_px(2.))
                    .child(
                        div()
                            .w(ui_px(8.))
                            .h(ui_px(3.))
                            .rounded_full()
                            .bg(color("accent-blue")),
                    )
                    .child(dot("success").size(ui_px(3.)))
                    .child(dot("danger").size(ui_px(3.))),
            )
    })
}

/// A Crew window drawn in `theme`, whatever the app is showing.
pub fn preview(theme: &Theme) -> AnyElement {
    let label = format!("Preview of {}", theme.name);
    with_theme(theme, || {
        div()
            .id("themes-preview")
            .flex()
            .flex_col()
            .w_full()
            .min_h(ui_px(460.))
            .rounded(ui_px(10.))
            .border_1()
            .border_color(color("border-200"))
            .bg(color("bg-100"))
            .text_color(color("text-primary"))
            .text_size(scale::text(13.))
            .overflow_hidden()
            .aria_label(label)
            .child(title_bar())
            .child(div().flex().flex_1().child(sidebar()).child(conversation()))
            .test_support()
            .into_any_element()
    })
}

fn title_bar() -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(ui_px(8.))
        .h(ui_px(36.))
        .px(ui_px(12.))
        .border_b_1()
        .border_color(color("border-100"))
        .child(
            div()
                .flex()
                .gap(ui_px(6.))
                .children((0..3).map(|_| dot("surface-300").size(ui_px(10.)))),
        )
        .child(
            div()
                .flex()
                .gap(ui_px(6.))
                .ml(ui_px(8.))
                .text_color(color("text-secondary"))
                .child("demo-app")
                .child(div().text_color(color("slash")).child("/"))
                .child(div().text_color(color("text-primary")).child("general")),
        )
}

fn channel(name: &str, selected: bool, status: &str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .h(ui_px(26.))
        .px(ui_px(8.))
        .rounded(ui_px(6.))
        .when(selected, |row| row.bg(color("surface-200")))
        .text_color(color(if selected {
            "text-primary"
        } else {
            "text-secondary"
        }))
        .child(div().flex_1().child(format!("# {name}")))
        .child(dot(status))
}

fn sidebar() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(ui_px(170.))
        .p(ui_px(8.))
        .gap(ui_px(2.))
        .border_r_1()
        .border_color(color("border-100"))
        .child(
            div()
                .px(ui_px(8.))
                .py(ui_px(4.))
                .text_size(scale::text(11.))
                .text_color(color("text-tertiary"))
                .child("DEMO-APP"),
        )
        .child(channel("general", true, "warning"))
        .child(channel("bugs", false, "accent-blue"))
        .child(channel("release", false, "success"))
        .child(channel("infra", false, "danger"))
}

fn message(name: &str, chip: Option<&str>, text: &str) -> Div {
    div()
        .flex()
        .gap(ui_px(10.))
        .child(monogram(name, 28.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(ui_px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(6.))
                        .child(
                            div()
                                .font_weight(weight(FontWeight::SEMIBOLD))
                                .child(name.to_string()),
                        )
                        .when_some(chip, |row, chip| {
                            row.child(
                                div()
                                    .px(ui_px(6.))
                                    .rounded(ui_px(4.))
                                    .bg(color("surface-300"))
                                    .text_size(scale::text(11.))
                                    .text_color(color("text-secondary"))
                                    .child(chip.to_string()),
                            )
                        })
                        .child(
                            div()
                                .text_size(scale::text(11.))
                                .text_color(color("text-tertiary"))
                                .child("10:11"),
                        ),
                )
                .child(div().child(text.to_string())),
        )
}

fn working_card() -> Div {
    div()
        .flex()
        .items_center()
        .gap(ui_px(10.))
        .p(ui_px(10.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color("border-200"))
        .bg(color("surface-100"))
        .child(dot("accent-blue").size(ui_px(8.)))
        .child(
            div()
                .font_weight(weight(FontWeight::MEDIUM))
                .child("Forge is working"),
        )
        .child(
            div()
                .text_color(color("text-tertiary"))
                .child("Editing sidebar.rs"),
        )
}

fn diff() -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(ui_px(6.))
        .border_1()
        .border_color(color("border-100"))
        .overflow_hidden()
        .font_family(code_family())
        .text_size(scale::mono(12.))
        .child(
            div()
                .px(ui_px(10.))
                .py(ui_px(4.))
                .bg(color("surface-100"))
                .text_color(color("text-secondary"))
                .child("src/sidebar.rs"),
        )
        .children(DIFF.iter().map(|line| {
            let tint = match line.chars().next() {
                Some('-') => Some(("danger-subtle", "danger")),
                Some('+') => Some(("success-subtle", "success")),
                _ => None,
            };
            div()
                .px(ui_px(10.))
                .text_color(color("text-secondary"))
                .when_some(tint, |l, (bg, fg)| l.bg(color(bg)).text_color(color(fg)))
                .child(line.to_string())
        }))
}

fn conversation() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .p(ui_px(16.))
        .gap(ui_px(14.))
        .child(message(
            "You",
            None,
            "Can the sidebar follow the theme too?",
        ))
        .child(message(
            "Forge",
            Some("claude · opus"),
            "On it. The sidebar reads its colours from the palette now.",
        ))
        .child(working_card())
        .child(diff())
}
