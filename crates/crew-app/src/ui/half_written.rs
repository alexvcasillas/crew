//! What is in a thread's open editors, as plain text: a field belongs to one window.

use crew_core::event::RunStatus;
use crew_core::ids::{ApprovalId, RunId, ThreadId};
use crew_core::store::ApprovalStatus;
use gpui_kit::component::input::TextareaState;
use gpui_kit::*;

use super::diff_view::DraftSpot;
use super::workspace::Workspace;

/// At once, unlike the action, which needs the field drawn.
pub(super) fn cursor_to_end(input: &Entity<TextareaState>, cx: &mut App) {
    input.update(cx, |input, cx| {
        let end = input.value().len();
        input.set_selected_range(end..end, cx);
    });
}

#[derive(Default)]
pub(super) struct HalfWritten {
    queued: Option<(RunId, String)>,
    brief: Option<(ApprovalId, String)>,
    comment: Option<(DraftSpot, String)>,
    summary: Option<String>,
}

impl Workspace {
    /// Call while the thread still shows, before it leaves this window.
    pub(super) fn half_written(&self, thread: ThreadId, cx: &App) -> HalfWritten {
        if self.nav.thread != Some(thread) {
            return HalfWritten::default();
        }
        let review = self.review.as_ref().filter(|r| r.thread == thread);
        HalfWritten {
            queued: self.unsaved_queued_edit(thread, cx),
            brief: self
                .editing
                .as_ref()
                .map(|e| (e.approval, e.input.read(cx).value().to_string())),
            comment: review.and_then(|r| {
                let text = r.draft_input.read(cx).value().to_string();
                Some((r.spot.clone()?, text)).filter(|(_, text)| !text.trim().is_empty())
            }),
            summary: review
                .map(|r| (r.summary.read(cx).value().to_string(), &r.summary_synced))
                .filter(|(text, saved)| text.trim() != saved.trim())
                .map(|(text, _)| text),
        }
    }

    /// Opens the editors again. What can't be edited any more goes to the message box.
    pub(super) fn go_on_writing(
        &mut self,
        thread: ThreadId,
        half: HalfWritten,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if half.comment.is_some() || half.summary.is_some() {
            self.open_review(thread, window, cx);
        }
        if let Some(text) = half.summary
            && let Some(review) = &self.review
        {
            let summary = review.summary.clone();
            summary.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        if let Some((run, text)) = half.queued {
            let queued = self
                .state()
                .run(run)
                .is_some_and(|r| r.status == RunStatus::Queued);
            if queued {
                self.edit_queued(run, window, cx);
                self.set_queued_edit(text, window, cx);
            } else {
                self.put_back(thread, text, vec![], window, cx);
            }
        }
        if let Some((approval, text)) = half.brief {
            self.restore_brief(thread, approval, text, window, cx);
        }
        if let Some((spot, text)) = half.comment {
            self.restore_comment(thread, spot, text, window, cx);
        }
    }

    /// A draft that was dropped meanwhile becomes a new comment.
    pub(super) fn restore_comment(
        &mut self,
        thread: ThreadId,
        mut spot: DraftSpot,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let free = self
            .review
            .as_ref()
            .is_some_and(|r| r.thread == thread && r.spot.is_none());
        if !free {
            self.put_back(thread, text, vec![], window, cx);
            return;
        }
        let there = |id| self.state().drafts(thread).iter().any(|d| d.id == id);
        spot.editing = spot.editing.filter(|id| there(*id));
        self.open_draft_editor(spot, text, window, cx);
    }

    /// Into its editor if it still waits for an answer here, else into the message box.
    pub(super) fn restore_brief(
        &mut self,
        thread: ThreadId,
        approval: ApprovalId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let waits = self
            .state()
            .approval(approval)
            .is_some_and(|a| a.status == ApprovalStatus::Pending);
        if waits && self.nav.thread == Some(thread) && self.editing.is_none() {
            self.edit_brief(approval, text, window, cx);
            if let Some(editor) = &self.editing {
                cursor_to_end(&editor.input, cx);
            }
        } else {
            self.put_back(thread, text, vec![], window, cx);
        }
    }
}
