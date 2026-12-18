//! The agent editor's Checks and Screenshots sections.

use crew_core::agent::Runtime;
use crew_core::checks::{AgentChecks, CODEX_CANT_BLOCK, ShellChecks, image_tokens};
use crew_proto::Request;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agents::AgentForm;
use super::{help, segment, segmented};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::common::switch;
use crate::ui::workspace::Workspace;

pub const SHELL_HELP: &str = "A reminder costs nothing if the agent listens. Block refuses each check's command and its short form, like";
pub const SHELL_HELP_END: &str = "Other commands still run.";
pub const UPLOADS_KEPT: &str =
    "Your own uploads aren't changed. The full-size picture stays in Crew, so you see it sharp.";
pub const SIZES: [(u32, &str); 4] = [
    (1024, "1024 px"),
    (1280, "1280 px"),
    (1600, "1600 px"),
    (0, "Full size"),
];
/// The example screenshot the Before and After lines describe.
const SHOT: (u32, u32) = (2880, 1800);

/// `~2,050`: rounded to tens.
fn tokens_text(n: u64) -> String {
    format!("~{}", super::super::dialogs::thousands((n + 5) / 10 * 10))
}

/// "1280×800 JPEG · 180 KB" and its token line, for the example screenshot.
pub fn after_lines(s: &AgentChecks) -> (String, String) {
    let (w, h) = match s.screenshot_px {
        0 => SHOT,
        px if px >= SHOT.0 => SHOT,
        px => (px, SHOT.1 * px / SHOT.0),
    };
    let (kind, bytes_per_px) = if s.jpeg {
        ("JPEG", 0.176)
    } else {
        ("PNG", 0.405)
    };
    let kb = (w as f64 * h as f64 * bytes_per_px / 1000.0).round() as u64;
    let size = if kb >= 1000 {
        format!("{:.1} MB", kb as f64 / 1000.0)
    } else {
        format!("{} KB", (kb + 5) / 10 * 10)
    };
    let mut tokens = format!("{} tokens", tokens_text(image_tokens(w, h)));
    if s.crop {
        tokens.push_str(" · cropped: often under 500");
    }
    (format!("{w}×{h} {kind} · {size}"), tokens)
}

fn toggle_row(id: &'static str, label: &str, detail: Option<&str>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .cursor_pointer()
        .text_size(scale::text(13.))
        .role(Role::Switch)
        .aria_label(label.to_string())
        .aria_description(if on { "on" } else { "off" })
        .child(switch(on))
        .child(label.to_string())
        .when_some(detail, |row, d| {
            row.child(
                div()
                    .font_family(code_family())
                    .text_size(scale::mono(11.5))
                    .text_color(color("text-tertiary"))
                    .child(d.to_string()),
            )
        })
}

fn compare(id: &'static str, head: &str, line: String, sub: String) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .flex()
        .flex_col()
        .gap(ui_px(2.))
        .p(ui_px(10.))
        .rounded(ui_px(6.))
        .border_1()
        .border_color(color("border-100"))
        .bg(color("surface-100"))
        .text_size(scale::text(12.))
        .aria_label(format!("{head} {line} {sub}"))
        .child(
            div()
                .text_color(color("text-tertiary"))
                .font_weight(weight(FontWeight::MEDIUM))
                .child(head.to_string()),
        )
        .child(div().text_color(color("text-primary")).child(line))
        .child(div().text_color(color("text-secondary")).child(sub))
        .test_support()
}

impl Workspace {
    fn change_agent_checks(
        &mut self,
        change: impl FnOnce(&mut AgentChecks),
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.agent_form_mut() else {
            return;
        };
        let (Some(agent), Some(checks)) = (form.editing, form.checks.as_mut()) else {
            return;
        };
        change(checks);
        let checks = *checks;
        let answer = self
            .client
            .request(Request::SetAgentChecks { agent, checks });
        cx.spawn(async move |this, cx| {
            if let Err(e) = answer.await {
                this.update(cx, |this, cx| {
                    if let Some(form) = this.agent_form_mut() {
                        form.error = Some(e);
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_agent_checks(
        &self,
        form: &AgentForm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(s) = form.checks else {
            return help("Loading…").into_any_element();
        };
        let picked = s.shell.on(&form.runtime);
        let choices = [
            (ShellChecks::Let, "agent-shell-let", "Let it"),
            (
                ShellChecks::Remind,
                "agent-shell-remind",
                "Remind it to use the check",
            ),
            (ShellChecks::Block, "agent-shell-block", "Block it"),
        ];
        let segments = choices
            .into_iter()
            .map(|(choice, id, label)| {
                segment(id, label, picked == choice)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change_agent_checks(|c| c.shell = choice, cx)
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(ui_px(10.))
            .child(
                toggle_row(
                    "agent-checks-on",
                    "Let this agent use the project's checks",
                    Some("run_tests · run_build · run_check"),
                    s.on,
                )
                .on_click(
                    cx.listener(|this, _, _, cx| this.change_agent_checks(|c| c.on = !c.on, cx)),
                )
                .test_support(),
            )
            .child(
                div()
                    .text_size(scale::text(13.))
                    .child("When it runs a test or build command in its shell"),
            )
            .child(segmented(segments).w_full())
            .child(
                div()
                    .id("agent-shell-help")
                    .flex()
                    .flex_wrap()
                    .gap(ui_px(4.))
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(format!(
                        "{SHELL_HELP} pnpm run test and pnpm test. {SHELL_HELP_END}"
                    ))
                    .child(SHELL_HELP)
                    .child(
                        div()
                            .font_family(code_family())
                            .text_size(scale::mono(11.5))
                            .child("pnpm run test"),
                    )
                    .child("and")
                    .child(
                        div()
                            .flex()
                            .child(
                                div()
                                    .font_family(code_family())
                                    .text_size(scale::mono(11.5))
                                    .child("pnpm test"),
                            )
                            .child("."),
                    )
                    .child(SHELL_HELP_END)
                    .test_support(),
            )
            .when(form.runtime == Runtime::Codex, |col| {
                col.child(
                    div()
                        .id("agent-shell-codex")
                        .text_size(scale::text(12.))
                        .text_color(color("warning"))
                        .aria_label(format!("{CODEX_CANT_BLOCK}."))
                        .child(format!("{CODEX_CANT_BLOCK}."))
                        .test_support(),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_agent_screenshots(
        &self,
        form: &AgentForm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(s) = form.checks else {
            return help("Loading…").into_any_element();
        };
        let sizes = SIZES
            .into_iter()
            .map(|(px, label)| {
                segment(format!("agent-shot-{px}"), label, s.screenshot_px == px)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change_agent_checks(|c| c.screenshot_px = px, cx)
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let (line, tokens) = after_lines(&s);
        div()
            .flex()
            .flex_col()
            .gap(ui_px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(10.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(scale::text(13.))
                            .child("Longest side"),
                    )
                    .child(segmented(sizes).flex_1()),
            )
            .child(
                toggle_row(
                    "agent-shot-crop",
                    "Let the agent crop to an area or a window",
                    None,
                    s.crop,
                )
                .on_click(
                    cx.listener(|this, _, _, cx| {
                        this.change_agent_checks(|c| c.crop = !c.crop, cx)
                    }),
                )
                .test_support(),
            )
            .child(
                toggle_row("agent-shot-jpeg", "Save as JPEG", None, s.jpeg)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.change_agent_checks(|c| c.jpeg = !c.jpeg, cx)
                    }))
                    .test_support(),
            )
            .child(
                div()
                    .flex()
                    .gap(ui_px(8.))
                    .child(compare(
                        "agent-shot-before",
                        "Before",
                        "2880×1800 PNG · 2.1 MB".into(),
                        "~2,050 tokens each, the model shrinks it anyway".into(),
                    ))
                    .child(compare("agent-shot-after", "After", line, tokens)),
            )
            .child(
                div()
                    .id("agent-shot-kept")
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(UPLOADS_KEPT)
                    .child(UPLOADS_KEPT)
                    .test_support(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::after_lines;
    use crew_core::checks::AgentChecks;

    #[test]
    fn after_follows_the_board_at_1280() {
        let (line, tokens) = after_lines(&AgentChecks::default());
        assert_eq!(line, "1280×800 JPEG · 180 KB");
        assert_eq!(tokens, "~1,370 tokens · cropped: often under 500");
        let full = AgentChecks {
            screenshot_px: 0,
            crop: false,
            ..AgentChecks::default()
        };
        assert_eq!(after_lines(&full).1, "~2,050 tokens");
    }
}
