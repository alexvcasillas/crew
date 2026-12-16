//! Restoring a thread's files to before a run, from the run's reply.

use crew_core::agent::PermissionMode;
use crew_core::event::RunStatus;
use crew_core::ids::MessageId;
use crew_core::store::{Author, StoredMessage};
use crew_proto::Request;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, ui_px};

const HISTORY_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/></svg>"#;
pub const RESTORE: &str = "Restore files to before this run";
pub const STOP_FIRST: &str = "Stop the run first";
const RESTORED: &str = "You restored the files to before ";
const UNDONE: &str = "You undid the restore.";

/// The restore note whose Undo still works: the latest not yet undone,
/// with no message since that would have started a run.
pub(super) fn undoable_restore(messages: &[StoredMessage]) -> Option<MessageId> {
    let mut open = Vec::new();
    for m in messages {
        match m.author {
            Author::System if m.body.starts_with(RESTORED) => open.push(m.id),
            Author::System if m.body.starts_with(UNDONE) => {
                open.pop();
            }
            Author::System => {}
            _ => open.clear(),
        }
    }
    open.last().copied()
}

impl Workspace {
    /// The action a message carries at the end of its row: restoring
    /// before an agent's run, or undoing the restore its note tells of.
    pub(super) fn message_action(
        &self,
        message: &StoredMessage,
        undoable: Option<MessageId>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match message.author {
            Author::Agent(_) => self.restore_action(message, cx),
            Author::System if undoable == Some(message.id) => Some(self.undo_action(message, cx)),
            _ => None,
        }
    }

    fn restore_action(
        &self,
        message: &StoredMessage,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.state();
        let run = state.run(message.run?)?;
        let thread = state.thread(message.thread)?;
        let writes = state
            .agent(run.agent)
            .is_some_and(|a| a.spec.permission_mode != PermissionMode::ReadOnly);
        if thread.worktree.is_none() || state.thread_review(thread.id).is_some() || !writes {
            return None;
        }
        let busy = state
            .thread_runs(thread.id)
            .iter()
            .any(|r| matches!(r.status, RunStatus::Working | RunStatus::Queued));
        let (id, group) = (run.id, format!("message-{}", message.id));
        let tip = if busy { STOP_FIRST } else { RESTORE };
        Some(
            div()
                .id(format!("message-restore-{}", message.id))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(ui_px(24.))
                .rounded(ui_px(4.))
                .opacity(0.)
                .group_hover(group, |s| s.opacity(1.))
                .role(Role::Button)
                .aria_label(RESTORE)
                .aria_description(tip)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                })
                .when(!busy, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(color("surface-300")))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_restore_dialog(id, window, cx);
                        }))
                })
                .child(
                    Icon::default()
                        .data(HISTORY_SVG)
                        .size(ui_px(14.))
                        .text_color(color(if busy {
                            "text-tertiary"
                        } else {
                            "text-secondary"
                        })),
                )
                .test_support()
                .into_any_element(),
        )
    }

    fn undo_action(&self, message: &StoredMessage, cx: &mut Context<Self>) -> AnyElement {
        let thread = message.thread;
        div()
            .id(format!("message-undo-{}", message.id))
            .text_size(scale::text(12.))
            .text_color(color("accent-blue"))
            .cursor_pointer()
            .hover(|s| s.underline())
            .role(Role::Button)
            .aria_label("Undo")
            .on_click(cx.listener(move |this, _, window, cx| {
                this.request(Request::UndoRestore { thread }, window, cx);
            }))
            .child("Undo")
            .test_support()
            .into_any_element()
    }
}
