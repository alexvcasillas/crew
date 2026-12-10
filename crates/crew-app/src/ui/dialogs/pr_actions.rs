//! Merge and Review: the two things done to a pull request that ask
//! first. crewd runs `gh` for them, as whoever is signed in to it.

use crew_core::ids::ThreadId;
use crew_proto::{MergeMethod, PrAction, Request, ReviewVerdict};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::settings::{segment, segmented};
use super::super::workspace::Workspace;
use super::{DialogKind, field_label, heading, hint};
use crate::theme::scale::ui_px;

/// Under the merge methods.
const AUTO_NOTE: &str = "GitHub merges it by itself once its checks pass and its reviews are in.";
/// Why a pull request of your own offers a comment only.
const OWN_NOTE: &str =
    "You opened this pull request, so GitHub won't let you approve it or request changes.";

/// What the Merge dialog's button says.
pub(super) fn merge_label(method: MergeMethod, auto: bool) -> &'static str {
    match (auto, method) {
        (true, _) => "Merge when ready",
        (false, MergeMethod::Squash) => "Squash and merge",
        (false, MergeMethod::Merge) => "Merge",
        (false, MergeMethod::Rebase) => "Rebase and merge",
    }
}

/// What the Review dialog's button says.
pub(super) fn review_label(verdict: ReviewVerdict) -> &'static str {
    match verdict {
        ReviewVerdict::Approve => "Approve",
        ReviewVerdict::RequestChanges => "Request changes",
        ReviewVerdict::Comment => "Comment",
    }
}

/// The review the dialog sends, or what is missing.
pub(super) fn checked_review(
    thread: ThreadId,
    repo: &str,
    verdict: ReviewVerdict,
    body: &str,
) -> Result<Request, String> {
    let body = body.trim();
    if body.is_empty() && verdict != ReviewVerdict::Approve {
        return Err(match verdict {
            ReviewVerdict::RequestChanges => "Say what should change.".into(),
            _ => "Write a comment first.".into(),
        });
    }
    Ok(Request::PrAct {
        thread,
        repo: repo.to_string(),
        action: PrAction::Review {
            verdict,
            body: body.to_string(),
        },
    })
}

impl Workspace {
    /// Asks how to merge pull request `number` of `thread` in `repo`,
    /// as it stands at the commit `head`. `ready` says it can merge now;
    /// else merging once it can is offered.
    pub(crate) fn merge_pr_dialog(
        &mut self,
        thread: ThreadId,
        repo: String,
        (number, head): (u64, String),
        ready: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = DialogKind::MergePr {
            thread,
            repo,
            number,
            head,
            method: MergeMethod::Squash,
            auto: !ready,
            ready,
        };
        self.show_dialog(kind, window, cx);
    }

    /// Asks what to say about the pull request of `thread` in `repo`.
    /// `own` is whether you opened it.
    pub(crate) fn review_pr_dialog(
        &mut self,
        thread: ThreadId,
        repo: String,
        number: u64,
        own: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
                .placeholder("What do you think?")
        });
        let field = body.clone();
        let kind = DialogKind::ReviewPr {
            thread,
            repo,
            number,
            verdict: ReviewVerdict::Comment,
            body,
            own,
        };
        self.show_dialog(kind, window, cx);
        field.update(cx, |input, cx| input.focus(window, cx));
    }

    fn set_merge(
        &mut self,
        change: impl FnOnce(&mut MergeMethod, &mut bool),
        cx: &mut Context<Self>,
    ) {
        if let Some(DialogKind::MergePr { method, auto, .. }) =
            self.dialog.as_mut().map(|d| &mut d.kind)
        {
            change(method, auto);
            cx.notify();
        }
    }

    fn set_review_verdict(&mut self, to: ReviewVerdict, cx: &mut Context<Self>) {
        if let Some(open) = self.dialog.as_mut()
            && let DialogKind::ReviewPr { verdict, .. } = &mut open.kind
        {
            *verdict = to;
            open.error = None;
            cx.notify();
        }
    }

    pub(super) fn merge_pr_body(
        &self,
        number: u64,
        method: MergeMethod,
        auto: bool,
        ready: bool,
        this: WeakEntity<Self>,
    ) -> AnyElement {
        let cleans = self.state().pr_settings().auto_cleanup;
        let methods: Vec<AnyElement> = [
            (MergeMethod::Squash, "squash", "Squash"),
            (MergeMethod::Merge, "merge", "Merge commit"),
            (MergeMethod::Rebase, "rebase", "Rebase"),
        ]
        .into_iter()
        .map(|(which, key, label)| {
            let this = this.clone();
            segment(format!("merge-method-{key}"), label, method == which)
                .on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| this.set_merge(|m, _| *m = which, cx))
                        .ok();
                })
                .test_support()
                .into_any_element()
        })
        .collect();
        let title = format!("Merge #{number}?");
        let toggle = this.clone();
        div()
            .id("merge-pr-dialog")
            .flex()
            .flex_col()
            .gap(ui_px(14.))
            .child(heading("merge-pr-heading", title.clone(), None, title))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .child(field_label("How"))
                    .child(segmented(methods)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .child(
                        Checkbox::new("merge-auto")
                            .label("Merge when it's ready")
                            .checked(auto)
                            .on_click(move |_, _, cx| {
                                toggle
                                    .update(cx, |this, cx| {
                                        this.set_merge(|_, auto| *auto = !*auto, cx)
                                    })
                                    .ok();
                            }),
                    )
                    .child(hint().child(AUTO_NOTE)),
            )
            .when(!ready && !auto, |body| {
                body.child(hint().child("GitHub may refuse: it isn't ready to merge yet."))
            })
            .when(cleans, |body| {
                body.child(
                    hint()
                        .child("Once it's merged, Crew removes this thread's worktree and branch."),
                )
            })
            .test_support()
            .into_any_element()
    }

    pub(super) fn review_pr_body(
        &self,
        number: u64,
        verdict: ReviewVerdict,
        body: &Entity<TextareaState>,
        own: bool,
        this: WeakEntity<Self>,
    ) -> AnyElement {
        let mut kinds = vec![(ReviewVerdict::Comment, "comment", "Comment")];
        if !own {
            kinds.push((ReviewVerdict::Approve, "approve", "Approve"));
            kinds.push((
                ReviewVerdict::RequestChanges,
                "request-changes",
                "Request changes",
            ));
        }
        let verdicts: Vec<AnyElement> = kinds
            .into_iter()
            .map(|(which, key, label)| {
                let this = this.clone();
                segment(format!("review-verdict-{key}"), label, verdict == which)
                    .on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| this.set_review_verdict(which, cx))
                            .ok();
                    })
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let title = format!("Review #{number}");
        let field = body.clone();
        div()
            .id("review-pr-dialog")
            .flex()
            .flex_col()
            .gap(ui_px(14.))
            .child(heading("review-pr-heading", title.clone(), None, title))
            .when(!own, |col| col.child(segmented(verdicts)))
            .child(
                div()
                    .id("review-pr-body")
                    .child(Textarea::new(body).aria_label("Your review"))
                    .on_click(move |_, window, cx| {
                        field.update(cx, |input, cx| input.focus(window, cx));
                    })
                    .test_support(),
            )
            .when(own, |col| col.child(hint().child(OWN_NOTE)))
            .child(hint().child("Posted on GitHub under your name."))
            .test_support()
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crew_core::ids::ThreadId;
    use crew_proto::{MergeMethod, PrAction, Request, ReviewVerdict};

    use super::{checked_review, merge_label};

    #[test]
    fn a_review_needs_words_unless_it_approves() {
        let t = ThreadId::new();
        assert_eq!(
            checked_review(t, "", ReviewVerdict::RequestChanges, "  "),
            Err("Say what should change.".to_string())
        );
        assert_eq!(
            checked_review(t, "", ReviewVerdict::Comment, ""),
            Err("Write a comment first.".to_string())
        );
        assert_eq!(
            checked_review(t, "api", ReviewVerdict::Approve, " "),
            Ok(Request::PrAct {
                thread: t,
                repo: "api".into(),
                action: PrAction::Review {
                    verdict: ReviewVerdict::Approve,
                    body: String::new(),
                },
            })
        );
    }

    #[test]
    fn the_merge_button_says_how() {
        assert_eq!(merge_label(MergeMethod::Squash, false), "Squash and merge");
        assert_eq!(merge_label(MergeMethod::Rebase, false), "Rebase and merge");
        assert_eq!(merge_label(MergeMethod::Merge, false), "Merge");
        assert_eq!(merge_label(MergeMethod::Squash, true), "Merge when ready");
    }
}
