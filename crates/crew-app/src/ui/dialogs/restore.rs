use crew_core::ids::RunId;
use crew_core::worktree::SinceCheckpoint;
use crew_proto::Request;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::workspace::Workspace;
use super::discard::more_files;
use super::{DialogKind, heading};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_family, ui_px};

const ROWS: usize = 6;

pub fn restore_label(files: Option<usize>) -> String {
    match files {
        None | Some(0) => "Restore".into(),
        Some(1) => "Restore 1 file".into(),
        Some(n) => format!("Restore {n} files"),
    }
}

/// What restoring takes away besides the files, if anything.
/// Ignored files the restore leaves alone, which a reader might expect back.
pub fn kept_note(kept: &[String]) -> Option<String> {
    match kept {
        [] => None,
        [one] => Some(format!("{one} stays as it is now: Git ignores it.")),
        many => Some(format!(
            "{} stay as they are now: Git ignores them.",
            many.join(", ")
        )),
    }
}

pub fn commits_note(commits: usize) -> Option<String> {
    match commits {
        0 => None,
        1 => Some("The commit made since goes too.".into()),
        n => Some(format!("The {n} commits made since go too.")),
    }
}

impl Workspace {
    pub(crate) fn open_restore_dialog(
        &mut self,
        run: RunId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self
            .state()
            .run(run)
            .and_then(|r| self.state().agent(r.agent))
            .map(|a| a.spec.name.clone())
        else {
            return;
        };
        self.show_dialog(
            DialogKind::Restore {
                run,
                agent,
                since: None,
            },
            window,
            cx,
        );
        let answer = self.client.request(Request::RestorePreview { run });
        let task = cx.spawn(async move |this, cx| {
            let since = answer.await.and_then(|v| {
                serde_json::from_value::<SinceCheckpoint>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                if let Some(open) = &mut this.dialog
                    && let DialogKind::Restore {
                        run: shown,
                        since: slot,
                        ..
                    } = &mut open.kind
                    && *shown == run
                {
                    match since {
                        Ok(since) => *slot = Some(since),
                        Err(e) => open.error = Some(e),
                    }
                    cx.notify();
                }
            })
            .ok();
        });
        if let Some(open) = &mut self.dialog {
            open.task = Some(task);
        }
    }

    pub(super) fn restore_body(&self, agent: &str, since: Option<&SinceCheckpoint>) -> AnyElement {
        let title = format!("Restore the files to before {agent}'s run?");
        let lead = "These files go back to how they were before it started:";
        let files: Vec<String> = since
            .map(|s| s.files.iter().map(|f| f.path.clone()).collect())
            .unwrap_or_default();
        let note = since.and_then(|s| commits_note(s.commits));
        let kept = since.and_then(|s| kept_note(&s.kept));
        let label = title.clone();
        let shown = files.len().min(ROWS);
        let body = div()
            .flex()
            .flex_col()
            .gap(ui_px(6.))
            .child(if since.is_some() {
                lead
            } else {
                "Reading what changed…"
            })
            .child(
                div()
                    .id("restore-files")
                    .aria_label(files.join(", "))
                    .flex()
                    .flex_col()
                    .font_family(code_family())
                    .text_size(scale::mono(12.))
                    .text_color(color("text-primary"))
                    .children(files.iter().take(ROWS).cloned())
                    .when(files.len() > shown, |list| {
                        list.child(
                            div()
                                .font_family(ui_family())
                                .text_color(color("text-tertiary"))
                                .child(more_files(files.len() - shown)),
                        )
                    }),
            )
            .children(note)
            .children(kept.map(|k| div().id("restore-kept").aria_label(k.clone()).child(k)));
        heading(
            "restore-heading",
            title,
            Some(body.into_any_element()),
            label,
        )
    }
}
