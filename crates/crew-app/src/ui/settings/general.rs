//! Settings › General: how new threads get their titles and commits and PRs their messages, where crewd
//! keeps its data and the editor Open in editor uses.

use crew_proto::{AgentPriority, PrSettings, Request, TitleMode, TitleModel, TitleSettings};
use gpui_kit::component::IndexPath;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{control, field, segment, segmented};
use crate::prefs::NotifyPrefs;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::common::switch;
use crate::ui::workspace::Workspace;

pub const PAGE_WIDTH: f32 = 720.;
const MODEL_WIDTH: f32 = 220.;

pub const MODELS: [(TitleModel, &str); 3] = [
    (TitleModel::Haiku, "Haiku"),
    (TitleModel::Sonnet, "Sonnet"),
    (TitleModel::CodexCheapest, "Codex, cheapest model"),
];

pub const TITLES_NOTE: &str = "Generated also suggests commit messages, and PR titles and descriptions. \
     With First line of the message, you write those.";

const PRIORITIES: [(AgentPriority, &str, &str); 3] = [
    (AgentPriority::Lower, "lower", "Lower"),
    (AgentPriority::Normal, "normal", "Normal"),
    (AgentPriority::Background, "background", "Background"),
];

/// What each of [`PRIORITIES`] does, in the same order.
pub const PRIORITY_HINTS: [&str; 3] = [
    "Yields to your apps, and Cargo builds leave some cores free for them.",
    "The same priority as your apps, and builds use every core.",
    "Efficiency cores only: quiet fans, but builds take far longer.",
];

pub const CODEX_FALLBACK: &str = "When Claude isn't signed in, Crew uses Codex's cheapest model.";

pub fn cost_hint(model: TitleModel) -> String {
    let on = match model {
        TitleModel::Haiku => "Haiku",
        TitleModel::Sonnet => "Sonnet",
        TitleModel::CodexCheapest => "Codex's cheapest model",
    };
    format!(
        "Generated titles, commit messages and PRs use a short run on {on}. It counts toward your plan."
    )
}

pub type ModelSelect = SelectState<Vec<SharedString>>;

pub struct GeneralPage {
    pub model: Entity<ModelSelect>,
    _events: Subscription,
}

fn model_index(model: TitleModel) -> Option<IndexPath> {
    MODELS
        .iter()
        .position(|(m, _)| *m == model)
        .map(IndexPath::new)
}

/// What the AI control switch says.
const CONTROL: &str = "Let AI tools control Crew through MCP";

/// The command that adds Crew's control server to Claude Code: the
/// `crew-mcp` beside this app's own executable.
fn control_command() -> String {
    let bin = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("crew-mcp")))
        .map_or_else(|| "crew-mcp".to_string(), |p| p.display().to_string());
    format!("claude mcp add crew -- \"{bin}\" --control")
}

/// What the Pull requests switch says.
const PR_CLEANUP: &str = "Clean up a thread when its PR is merged";
const LIVE_LIMITS: &str = "Live plan limits";

/// A form row as the boards draw them: 16 above and below, a rule on top.
pub(crate) fn board_row(row: impl Styled + IntoElement) -> impl IntoElement {
    row.py(scale::row(16.)).border_b_0().border_t_1()
}

impl Workspace {
    pub(super) fn general_page_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.state().titles().model;
        let shown = self
            .settings
            .as_ref()
            .and_then(|s| s.general.as_ref())
            .map(|g| g.model.clone());
        if let Some(select) = shown {
            select.update(cx, |select, cx| {
                select.set_selected_index(model_index(model), window, cx);
            });
            return;
        }
        let labels: Vec<SharedString> = MODELS.iter().map(|(_, l)| (*l).into()).collect();
        let select = cx.new(|cx| SelectState::new(labels, model_index(model), window, cx));
        let events = cx.subscribe_in(
            &select,
            window,
            |this, _, event: &SelectEvent<Vec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    let picked = MODELS.iter().find(|(_, l)| *l == label.as_ref());
                    if let Some((model, _)) = picked {
                        let titles = this.state().titles();
                        this.set_titles(
                            TitleSettings {
                                model: *model,
                                ..titles
                            },
                            window,
                            cx,
                        );
                    }
                }
            },
        );
        if let Some(settings) = self.settings.as_mut() {
            settings.general = Some(GeneralPage {
                model: select,
                _events: events,
            });
        }
    }

    /// It shows at once; crewd's refusal puts it back.
    pub(crate) fn set_titles(
        &mut self,
        titles: TitleSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state().titles() == titles {
            return;
        }
        self.change_state(cx, |s| s.expect_titles(titles));
        let answer = self.client.request(Request::SetTitleSettings { titles });
        self.spawn_request(window, cx, async move |this, cx| {
            let Err(error) = answer.await else {
                return Ok(());
            };
            this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.drop_titles());
                cx.notify();
            })
            .ok();
            Err((error, None))
        });
        cx.notify();
    }

    /// For new runs. It shows at once; crewd's refusal puts it back.
    pub(crate) fn set_agent_priority(
        &mut self,
        priority: AgentPriority,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state().agent_priority() == priority {
            return;
        }
        self.change_state(cx, |s| s.expect_agent_priority(priority));
        let answer = self.client.request(Request::SetAgentPriority { priority });
        self.spawn_request(window, cx, async move |this, cx| {
            let Err(error) = answer.await else {
                return Ok(());
            };
            this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.drop_agent_priority());
                cx.notify();
            })
            .ok();
            Err((error, None))
        });
        cx.notify();
    }

    pub(super) fn render_agent_priority_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let now = self.state().agent_priority();
        let choices: Vec<AnyElement> = PRIORITIES
            .into_iter()
            .map(|(priority, key, label)| {
                segment(format!("general-priority-{key}"), label, now == priority)
                    .flex_none()
                    .min_w(ui_px(36.))
                    .text_size(scale::text(12.))
                    .font_weight(weight(FontWeight::MEDIUM))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_agent_priority(priority, window, cx);
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let at = PRIORITIES.iter().position(|(p, ..)| *p == now).unwrap_or(0);
        let hint = PRIORITY_HINTS[at];
        board_row(field(
            &jump,
            "field-general-agent-priority",
            "Agent priority",
            Some("For agent runs and all they start: builds, tests and servers. Applies to new runs."),
            div()
                .flex()
                .flex_col()
                .gap(ui_px(10.))
                .child(div().flex().child(segmented(choices)))
                .child(
                    div()
                        .id("general-priority-hint")
                        .text_size(scale::text(12.))
                        .line_height(scale::line(18.))
                        .text_color(color("text-tertiary"))
                        .aria_label(hint)
                        .child(hint)
                        .test_support(),
                ),
        ))
        .into_any_element()
    }

    /// Saves what happens once a pull request merges. It shows at once;
    /// crewd's refusal puts it back.
    pub(crate) fn set_pr_settings(
        &mut self,
        settings: PrSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state().pr_settings() == settings {
            return;
        }
        self.change_state(cx, |s| s.expect_pr_settings(settings));
        let answer = self.client.request(Request::SetPrSettings { settings });
        self.spawn_request(window, cx, async move |this, cx| {
            let Err(error) = answer.await else {
                return Ok(());
            };
            this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.drop_pr_settings());
                cx.notify();
            })
            .ok();
            Err((error, None))
        });
        cx.notify();
    }

    /// The Pull requests row: whether a merge cleans its thread up.
    pub(super) fn render_pr_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let on = self.state().pr_settings().auto_cleanup;
        board_row(field(
            &jump,
            "field-general-pull-requests",
            "Pull requests",
            Some(
                "Removes the worktree and the branch. Work the PR doesn't have stays until you say so.",
            ),
            div().flex().child(
                div()
                    .id("settings-pr-auto-cleanup")
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .cursor_pointer()
                    .text_size(scale::text(13.))
                    .role(Role::Switch)
                    .aria_label(PR_CLEANUP)
                    .aria_description(if on { "on" } else { "off" })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let settings = PrSettings { auto_cleanup: !on };
                        this.set_pr_settings(settings, window, cx);
                    }))
                    .child(switch(on))
                    .child(PR_CLEANUP)
                    .test_support(),
            ),
        ))
        .into_any_element()
    }

    /// Asks Claude Code and Codex for live limits, or not. It shows at
    /// once; crewd's refusal puts it back.
    pub(crate) fn set_live_limits(
        &mut self,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state().live_limits() == on {
            return;
        }
        self.change_state(cx, |s| s.expect_live_limits(on));
        let answer = self.client.request(Request::SetLiveLimits { on });
        self.spawn_request(window, cx, async move |this, cx| {
            let Err(error) = answer.await else {
                return Ok(());
            };
            this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.drop_live_limits());
                cx.notify();
            })
            .ok();
            Err((error, None))
        });
        cx.notify();
    }

    pub(super) fn render_live_limits_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let on = self.state().live_limits();
        board_row(field(
            &jump,
            "field-general-live-limits",
            LIVE_LIMITS,
            Some(
                "Asks Claude Code and Codex for your limits with the sign-in they already saved. Off shows what your runs report.",
            ),
            div().flex().child(
                div()
                    .id("settings-live-limits")
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .cursor_pointer()
                    .text_size(scale::text(13.))
                    .role(Role::Switch)
                    .aria_label(LIVE_LIMITS)
                    .aria_description(if on { "on" } else { "off" })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_live_limits(!on, window, cx);
                    }))
                    .child(switch(on))
                    .child(LIVE_LIMITS)
                    .test_support(),
            ),
        ))
        .into_any_element()
    }

    /// The Notifications row: which macOS notifications Crew sends while it isn't in front.
    pub(super) fn render_notify_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let prefs = self.notify_prefs;
        let toggle =
            |id: &'static str, label: &'static str, on: bool, flip: fn(&mut NotifyPrefs)| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .cursor_pointer()
                    .text_size(scale::text(13.))
                    .role(Role::Switch)
                    .aria_label(label)
                    .aria_description(if on { "on" } else { "off" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut next = this.notify_prefs;
                        flip(&mut next);
                        this.set_notify(next, cx);
                    }))
                    .child(switch(on))
                    .child(label)
                    .test_support()
            };
        board_row(field(
            &jump,
            "field-general-notifications",
            "Notifications",
            Some("Sent while Crew isn't in front. Clicking one opens its thread."),
            div()
                .flex()
                .flex_col()
                .gap(ui_px(10.))
                .child(div().flex().child(toggle(
                    "settings-notify-asks",
                    "When an agent needs me",
                    prefs.asks,
                    |p| p.asks = !p.asks,
                )))
                .child(div().flex().child(toggle(
                    "settings-notify-runs",
                    "When a run finishes or fails",
                    prefs.runs,
                    |p| p.runs = !p.runs,
                ))),
        ))
        .into_any_element()
    }

    /// The AI control row: whether AI tools may control Crew through
    /// its MCP server and, while they may, the command that adds it.
    pub(super) fn render_control_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let on = self.state().control();
        let command = control_command();
        let copied = command.clone();
        board_row(field(
            &jump,
            "field-general-ai-control",
            "AI control",
            Some(
                "Whatever connects can do what you can: post as you, commit, merge and discard. Merging and what loses work still ask first.",
            ),
            div()
                .flex()
                .flex_col()
                .gap(ui_px(10.))
                .child(
                    div().flex().child(
                        div()
                            .id("settings-control")
                            .flex()
                            .items_center()
                            .gap(ui_px(8.))
                            .cursor_pointer()
                            .text_size(scale::text(13.))
                            .role(Role::Switch)
                            .aria_label(CONTROL)
                            .aria_description(if on { "on" } else { "off" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.request(Request::SetControl { on: !on }, window, cx);
                            }))
                            .child(switch(on))
                            .child(CONTROL)
                            .test_support(),
                    ),
                )
                .when(on, |col| {
                    col.child(
                        div()
                            .text_size(scale::text(12.))
                            .text_color(color("text-tertiary"))
                            .child("Add it to Claude Code with:"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(8.))
                            .child(
                                div()
                                    .id("settings-control-command")
                                    .flex_1()
                                    .min_w_0()
                                    .px(ui_px(8.))
                                    .py(scale::row(6.))
                                    .rounded(ui_px(6.))
                                    .bg(color("surface-200"))
                                    .font_family(crate::theme::scale::code_family())
                                    .text_size(scale::mono(11.))
                                    .aria_label(command.clone())
                                    .child(command)
                                    .test_support(),
                            )
                            .child(
                                gpui_kit::component::button::Button::new("settings-control-copy")
                                    .label("Copy")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copied.clone(),
                                        ));
                                    }),
                            ),
                    )
                }),
        ))
        .into_any_element()
    }

    /// The board's Thread titles row and the comparison under it.
    pub(super) fn render_title_fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let jump = self.jump(cx);
        let titles = self.state().titles();
        let modes: Vec<AnyElement> = [
            (TitleMode::Generated, "generated", "Generated"),
            (
                TitleMode::FirstLine,
                "first-line",
                "First line of the message",
            ),
        ]
        .into_iter()
        .map(|(mode, key, label)| {
            segment(format!("general-titles-{key}"), label, titles.mode == mode)
                .flex_none()
                .min_w(ui_px(36.))
                .text_size(scale::text(12.))
                .font_weight(weight(FontWeight::MEDIUM))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let titles = this.state().titles();
                    this.set_titles(TitleSettings { mode, ..titles }, window, cx);
                }))
                .test_support()
                .into_any_element()
        })
        .collect();
        let hint = |id: &'static str, text: String| {
            div()
                .id(id)
                .text_size(scale::text(12.))
                .line_height(scale::line(18.))
                .text_color(color("text-tertiary"))
                .aria_label(text.clone())
                .child(text)
                .test_support()
        };
        let model = self
            .settings
            .as_ref()
            .and_then(|s| s.general.as_ref())
            .map(|g| g.model.clone());
        let titles_row = div()
            .id("general-row-titles")
            .aria_label("Thread titles")
            .child(board_row(field(
                &jump,
                "field-general-thread-titles",
                "Thread titles",
                Some("Set after the first message in a thread."),
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(10.))
                    .child(div().flex().child(segmented(modes)))
                    .child(hint("general-titles-note", TITLES_NOTE.into()))
                    .child(hint("general-titles-cost", cost_hint(titles.model)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(8.))
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child("Model")
                            .children(model.map(|model| {
                                div().w(ui_px(MODEL_WIDTH)).child(control(
                                    "general-titles-model",
                                    Select::new(&model).accessibility_label("Model"),
                                ))
                            })),
                    )
                    .child(hint("general-titles-fallback", CODEX_FALLBACK.into())),
            )))
            .test_support();

        let example = |label: &'static str, text: &'static str| {
            div()
                .flex()
                .gap(ui_px(4.))
                .min_w_0()
                .child(format!("{label}:"))
                .child(
                    div()
                        .min_w_0()
                        .text_color(color("text-primary"))
                        .child(text),
                )
        };
        let comparison = board_row(field(
            &jump,
            "general-titles-comparison",
            "First line, for comparison",
            Some("What the other option gives you."),
            div()
                .flex()
                .flex_col()
                .gap(ui_px(6.))
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .child(example("Generated", "Flaky parallel runner on Linux"))
                .child(example(
                    "First line",
                    "can you look at why the parallel runner flakes on linux sometimes, saw it twi…",
                )),
        ));
        div().flex().flex_col().child(titles_row).child(comparison)
    }
}

#[cfg(test)]
mod tests {
    use crew_proto::TitleModel;

    use super::cost_hint;

    #[test]
    fn the_cost_hint_names_the_model_picked() {
        assert_eq!(
            cost_hint(TitleModel::Haiku),
            "Generated titles, commit messages and PRs use a short run on Haiku. It counts toward your plan."
        );
        assert!(cost_hint(TitleModel::Sonnet).contains("on Sonnet."));
        assert!(cost_hint(TitleModel::CodexCheapest).contains("on Codex's cheapest model."));
    }
}
