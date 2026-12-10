//! Clean up: remove a thread's worktree and branch once its pull request
//! is merged. crewd does it by itself unless work would be lost or the
//! setting is off; then the thread offers it, and asks before losing
//! anything.

use crew_core::ids::ThreadId;
use crew_proto::{CleanUpAnswer, Request};
use gpui_kit::component::button::Button;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::*;

use super::super::workspace::Workspace;
use super::{DialogKind, heading};

/// What the dialog asks, for work crewd says would be lost.
pub(super) fn body(blocked: &str) -> AnyElement {
    let text = format!("This removes {blocked}. It can't be recovered.");
    heading(
        "clean-up-dialog",
        "Clean up anyway?".into(),
        Some(text.clone().into_any_element()),
        format!("Clean up anyway? {text}"),
    )
}

impl Workspace {
    /// The Clean up button of `thread`, as `id`.
    pub(crate) fn render_clean_up(
        &self,
        id: SharedString,
        thread: ThreadId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Button::new(id)
            .outline()
            .xsmall()
            .label("Clean up")
            .disabled(self.cleaning.contains(&thread))
            .loading(self.cleaning.contains(&thread))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.clean_up(thread, window, cx);
            }))
            .into_any_element()
    }

    /// Removes the worktree and branch of `thread`'s merged pull request.
    /// crewd refuses when work would be lost: then a dialog says what and
    /// asks.
    pub(crate) fn clean_up(
        &mut self,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.cleaning.insert(thread) {
            return;
        }
        let answer = self.client.request(Request::CleanUp {
            thread,
            force: false,
        });
        self.spawn_request(window, cx, async move |this, cx| {
            let answer = answer.await.and_then(|v| {
                serde_json::from_value::<CleanUpAnswer>(v).map_err(|e| e.to_string())
            });
            this.update_in(cx, |this, window, cx| {
                this.cleaning.remove(&thread);
                if let Ok(CleanUpAnswer {
                    blocked: Some(blocked),
                }) = &answer
                {
                    let blocked = blocked.clone();
                    this.show_dialog(DialogKind::CleanUp { thread, blocked }, window, cx);
                }
                cx.notify();
            })
            .ok();
            answer.map(drop).map_err(|e| (e, None))
        });
        cx.notify();
    }
}
