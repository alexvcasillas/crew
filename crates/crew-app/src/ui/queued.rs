use crew_core::event::RunStatus;
use crew_core::ids::{MessageId, RunId, ThreadId};
use crew_core::store::Author;
use crew_proto::Request;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{MoveToEnd, Textarea, TextareaState};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, ui_px};

pub(super) struct QueuedEdit {
    run: RunId,
    pub(super) thread: ThreadId,
    pub(super) message: MessageId,
    input: Entity<TextareaState>,
    /// Sent, and crewd hasn't answered yet.
    saving: bool,
}

/// What a queued line offers on hover.
pub(super) enum QueuedActions {
    /// Not your message: it can only be stopped.
    Stop,
    /// `steer` names the agent when its live run may make way for this one.
    Yours { steer: Option<String> },
}

/// Lucide's zap (ISC).
const BOLT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/></svg>"#;
const STOP_QUEUED: &str = "Stop this before it starts";

impl Workspace {
    pub(super) fn queued_actions(&self, run: RunId) -> QueuedActions {
        let state = self.state();
        let Some(run) = state.run(run) else {
            return QueuedActions::Stop;
        };
        let yours = run
            .message
            .and_then(|m| state.messages(run.thread).iter().find(|x| x.id == m))
            .is_some_and(|m| m.author == Author::You);
        if !yours {
            return QueuedActions::Stop;
        }
        let working = state
            .live_runs(run.thread)
            .iter()
            .any(|r| r.status == RunStatus::Working && r.agent == run.agent);
        let steer = (working && state.queue_place(run) == 0)
            .then(|| state.agent(run.agent).map(|a| a.spec.name.clone()))
            .flatten();
        QueuedActions::Yours { steer }
    }

    pub(super) fn render_queued_actions(
        &self,
        id: RunId,
        actions: QueuedActions,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let action =
            |element: String, label: &'static str, tint: &'static str, hover: &'static str| {
                div()
                    .id(element)
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(ui_px(4.))
                    .px(ui_px(4.))
                    .cursor_pointer()
                    .text_color(color(tint))
                    .hover(move |s| s.text_color(color(hover)))
                    .aria_label(label)
                    .child(label)
            };
        let row = div().flex().flex_none().items_center().gap(ui_px(4.));
        match actions {
            _ if self.hovered_queued != Some(id) => None,
            QueuedActions::Stop => Some(
                row.child(
                    action(format!("run-stop-{id}"), "Stop", "text-secondary", "danger")
                        .aria_description(STOP_QUEUED)
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(STOP_QUEUED)
                                .build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.stop_run(id, window, cx);
                        }))
                        .test_support(),
                )
                .into_any_element(),
            ),
            QueuedActions::Yours { steer } => Some(
                row.when_some(steer, |row, name| {
                    let tip = format!("Stop {name}'s current run and start this now");
                    row.child(
                        action(
                            format!("queued-steer-{id}"),
                            "Steer now",
                            "accent-blue",
                            "accent-blue",
                        )
                        .aria_description(tip.clone())
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                .build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.request(Request::SteerNow { run: id }, window, cx);
                        }))
                        .child(
                            Icon::default()
                                .data(BOLT_SVG)
                                .size(ui_px(12.))
                                .text_color(color("accent-blue")),
                        )
                        .test_support(),
                    )
                })
                .child(
                    action(
                        format!("queued-edit-{id}"),
                        "Edit",
                        "text-secondary",
                        "text-primary",
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_queued(id, window, cx);
                    }))
                    .test_support(),
                )
                .child(
                    action(
                        format!("queued-take-back-{id}"),
                        "Take back",
                        "text-secondary",
                        "text-primary",
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.take_back(id, window, cx);
                    }))
                    .test_support(),
                )
                .into_any_element(),
            ),
        }
    }

    pub(super) fn hover_queued(&mut self, run: RunId, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.hovered_queued = Some(run);
        } else if self.hovered_queued == Some(run) {
            self.hovered_queued = None;
        }
        cx.notify();
    }

    pub(super) fn edit_queued(&mut self, run: RunId, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state();
        let Some(message) = state.run(run).and_then(|r| {
            let m = r.message?;
            state.messages(r.thread).iter().find(|x| x.id == m)
        }) else {
            return;
        };
        let (thread, message, body) = (message.thread, message.id, message.body.clone());
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .default_value(body)
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        window.dispatch_action(Box::new(MoveToEnd), cx);
        self.queued_edit = Some(QueuedEdit {
            run,
            thread,
            message,
            input,
            saving: false,
        });
        cx.notify();
    }

    /// The latest queued run of yours in the open thread.
    pub(super) fn edit_last_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.nav.thread else {
            return;
        };
        let latest = self
            .state()
            .thread_runs(thread)
            .iter()
            .rev()
            .filter(|r| r.status == RunStatus::Queued)
            .map(|r| r.id)
            .find(|run| matches!(self.queued_actions(*run), QueuedActions::Yours { .. }));
        if let Some(run) = latest {
            self.edit_queued(run, window, cx);
        }
    }

    /// The editor stays until crewd answers. Refused, the text stays in it, or goes to the
    /// message box once the run has started.
    pub(super) fn save_queued_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.queued_edit.as_mut().filter(|e| !e.saving) else {
            return;
        };
        let body = edit.input.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        edit.saving = true;
        let (run, thread, input) = (edit.run, edit.thread, edit.input.clone());
        let answer = self.client.request(Request::EditQueued {
            run,
            body: body.clone(),
        });
        let (windows, kind) = (self.windows.clone(), self.kind);
        self.spawn_request(window, cx, async move |_, cx| {
            let answer = answer.await;
            let result = answer.clone().map(drop).map_err(|e| (e, None));
            windows.answer(kind, cx, move |this, window, cx| {
                let ours = this.queued_edit.as_ref().is_some_and(|e| e.input == input);
                let started = |this: &Self| {
                    this.state()
                        .run(run)
                        .is_none_or(|r| r.status != RunStatus::Queued)
                };
                match &answer {
                    Ok(_) => {
                        if ours {
                            this.close_queued_edit(window, cx);
                        }
                    }
                    Err(e) if e.ends_with("already started on this.") || started(this) => {
                        if ours {
                            this.close_queued_edit(window, cx);
                        }
                        this.put_back(thread, body, vec![], window, cx);
                    }
                    Err(_) => match this.queued_edit.as_mut().filter(|_| ours) {
                        Some(edit) => edit.saving = false,
                        None => this.put_back(thread, body, vec![], window, cx),
                    },
                }
                cx.notify();
            });
            result
        });
        cx.notify();
    }

    /// `None` while it is being saved: then the answer decides where the text goes.
    pub(super) fn unsaved_queued_edit(
        &self,
        thread: ThreadId,
        cx: &App,
    ) -> Option<(RunId, String)> {
        let edit = self.queued_edit.as_ref()?;
        (edit.thread == thread && !edit.saving)
            .then(|| (edit.run, edit.input.read(cx).value().to_string()))
    }

    pub(super) fn set_queued_edit(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(edit) = &self.queued_edit {
            edit.input
                .update(cx, |input, cx| input.set_value(text, window, cx));
            super::half_written::cursor_to_end(&edit.input, cx);
        }
    }

    fn close_queued_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queued_edit = None;
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        cx.notify();
    }

    fn cancel_queued_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_queued_edit(window, cx);
    }

    pub(super) fn take_back(&mut self, run: RunId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.state().run(run).map(|r| r.thread) else {
            return;
        };
        // Looked up now: the message is gone once crewd answers.
        let files = self
            .state()
            .run(run)
            .and_then(|r| r.message)
            .and_then(|id| self.state().messages(thread).iter().find(|m| m.id == id))
            .map(|m| m.attachments.iter().map(Into::into).collect())
            .unwrap_or_default();
        let answer = self.client.request(Request::TakeBack { run });
        let (windows, kind) = (self.windows.clone(), self.kind);
        self.spawn_request(window, cx, async move |_, cx| {
            let body = answer
                .await
                .and_then(|v| serde_json::from_value::<String>(v).map_err(|e| e.to_string()))
                .map_err(|e| (e, None))?;
            windows.answer(kind, cx, move |this, window, cx| {
                this.put_back(thread, body, files, window, cx);
            });
            Ok(())
        });
    }

    #[cfg(test)]
    pub(super) fn queued_edit_text(&self, cx: &App) -> Option<String> {
        self.queued_edit
            .as_ref()
            .map(|e| e.input.read(cx).value().to_string())
    }

    pub(super) fn render_queued_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.queued_edit.as_ref()?;
        Some(
            div()
                .pl(scale::chrome(24.) + ui_px(32. + 12.))
                .pr(scale::chrome(24.))
                .child(
                    div()
                        .id("queued-editor")
                        .flex()
                        .flex_col()
                        .gap(ui_px(6.))
                        .p(ui_px(8.))
                        .bg(color("surface-raised"))
                        .border_1()
                        .border_color(color("accent-blue"))
                        .rounded(ui_px(8.))
                        .aria_label("Edit your message")
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            let key = &event.keystroke;
                            if key.key == "enter" && key.modifiers.platform {
                                cx.stop_propagation();
                                this.save_queued_edit(window, cx);
                            } else if key.key == "escape" {
                                cx.stop_propagation();
                                this.cancel_queued_edit(window, cx);
                            }
                        }))
                        .child(Textarea::new(&edit.input).aria_label("Message"))
                        .child(
                            div()
                                .flex()
                                .gap(ui_px(6.))
                                .child(
                                    Button::new("queued-editor-save")
                                        .primary()
                                        .xsmall()
                                        .label("Save · ⌘↵")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_queued_edit(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("queued-editor-cancel")
                                        .ghost()
                                        .xsmall()
                                        .label("Cancel · esc")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.cancel_queued_edit(window, cx);
                                        })),
                                ),
                        )
                        .test_support(),
                )
                .into_any_element(),
        )
    }
}
