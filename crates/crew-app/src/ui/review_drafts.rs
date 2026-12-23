use std::cell::Cell;

use crew_core::ids::{DraftId, ThreadId};
use crew_core::store::ReviewDraft;
use crew_proto::{Request, ReviewVerdict, Side};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::switch;
use super::diff_view::DraftSpot;
use super::markdown_view::render_doc;
use super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

thread_local! {
    /// Set while AI control's window tools click or type.
    pub(crate) static DRIVEN: Cell<bool> = const { Cell::new(false) };
}

const ONLY_YOU_APPROVE: &str = "Only you can approve, in Crew.";

const ONLY_YOU_LET_AI: &str = "Only you can let AI approve, in Crew.";

pub(super) const AI_APPROVAL: &str = "Let AI approve review drafts";

const VERDICTS: [(ReviewVerdict, &str); 3] = [
    (ReviewVerdict::Comment, "Comment"),
    (ReviewVerdict::Approve, "Approve"),
    (ReviewVerdict::RequestChanges, "Request changes"),
];

pub(super) fn draft_header(draft: &ReviewDraft, threads: &[crew_proto::PrThread]) -> String {
    let who = draft.agent.clone().unwrap_or_else(|| "You".to_string());
    let at = match &draft.reply_to {
        Some(id) => {
            let author = threads
                .iter()
                .find(|t| &t.id == id)
                .and_then(|t| t.comments.first())
                .map_or("a thread", |c| c.author.as_str());
            format!("reply to {author}")
        }
        None => format!("{}:{}", draft.path, draft.line),
    };
    let state = if draft.changed_by_agent {
        let by = draft.agent.as_deref().unwrap_or("an agent");
        format!("changed by {by} after you approved")
    } else if draft.approved {
        "approved".to_string()
    } else {
        "draft".to_string()
    };
    format!("{who} · {at} · {state}")
}

impl Workspace {
    #[cfg(test)]
    pub(super) fn review_summary_text(&self, cx: &App) -> String {
        self.review
            .as_ref()
            .map(|r| r.summary.read(cx).value().to_string())
            .unwrap_or_default()
    }

    /// Shows the summary when it changed in crewd; what you typed and haven't saved stays.
    pub(super) fn sync_review_summary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.review.as_ref().map(|r| r.thread) else {
            return;
        };
        let saved = self
            .state()
            .verdict_draft(thread)
            .map(|v| v.summary.clone())
            .unwrap_or_default();
        let Some(review) = self.review.as_mut() else {
            return;
        };
        if review.summary_synced == saved {
            return;
        }
        let typed = review.summary.read(cx).value().trim().to_string();
        let untouched = typed == review.summary_synced.trim() || typed == saved.trim();
        review.summary_synced = saved.clone();
        if untouched {
            review
                .summary
                .update(cx, |input, cx| input.set_value(saved, window, cx));
        }
    }

    pub(super) fn start_draft(
        &mut self,
        path: String,
        line: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_draft_editor(
            DraftSpot {
                path,
                line,
                reply_to: None,
                editing: None,
            },
            String::new(),
            window,
            cx,
        );
    }

    pub(super) fn start_reply(&mut self, t: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.review.as_ref().and_then(|r| r.threads.get(t)).cloned() else {
            return;
        };
        self.open_draft_editor(
            DraftSpot {
                path: thread.path.clone(),
                line: thread.line.unwrap_or(0),
                reply_to: Some(thread.id.clone()),
                editing: None,
            },
            String::new(),
            window,
            cx,
        );
    }

    fn edit_draft(&mut self, d: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review.as_ref() else {
            return;
        };
        let Some(draft) = review.drafts.get(d).cloned() else {
            return;
        };
        let path = format!("{}{}", review.prefix, draft.path);
        self.open_draft_editor(
            DraftSpot {
                path,
                line: draft.line,
                reply_to: draft.reply_to.clone(),
                editing: Some(draft.id),
            },
            draft.body,
            window,
            cx,
        );
    }

    pub(super) fn open_draft_editor(
        &mut self,
        spot: DraftSpot,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.review.as_mut() else {
            return;
        };
        review.spot = Some(spot);
        review.draft_error = None;
        // A fresh field, so the cursor starts after the text.
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("Leave a comment")
                .default_value(text)
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        super::half_written::cursor_to_end(&input, cx);
        review.draft_input = input;
        self.rebuild_review_rows(cx);
    }

    fn cancel_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(review) = self.review.as_mut() {
            review.spot = None;
        }
        self.rebuild_review_rows(cx);
    }

    pub(super) fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review.as_ref() else {
            return;
        };
        let Some(spot) = review.spot.clone() else {
            return;
        };
        let body = review.draft_input.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        let thread = review.thread;
        let repo = self
            .state()
            .thread_review(thread)
            .map(|r| r.repo.clone())
            .unwrap_or_default();
        let req = match spot.editing {
            Some(draft) => Request::EditDraft {
                draft,
                body: body.clone(),
            },
            None => Request::AddDraft {
                thread,
                repo,
                path: spot.path.clone(),
                line: spot.line,
                side: Side::Right,
                reply_to: spot.reply_to.clone(),
                body: body.clone(),
            },
        };
        if let Some(review) = self.review.as_mut() {
            review.spot = None;
        }
        let input = self.review.as_ref().map(|r| r.draft_input.clone());
        if let Some(input) = input {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.rebuild_review_rows(cx);
        self.send_draft(req, Some((spot, body)), cx);
    }

    /// AI control's clicks may not approve unless you let AI approve.
    fn approve_draft(&mut self, id: DraftId, approve: bool, seen: i64, cx: &mut Context<Self>) {
        let req = Request::ApproveDraft {
            draft: id,
            approved: approve,
            seen: Some(seen),
        };
        if self.refuse_ai_approval(cx) {
            return;
        }
        self.send_draft_request(req, cx);
    }

    fn drop_draft(&mut self, id: DraftId, cx: &mut Context<Self>) {
        self.send_draft_request(Request::DropDraft { draft: id }, cx);
    }

    fn refuse_ai_approval(&mut self, cx: &mut Context<Self>) -> bool {
        if !DRIVEN.with(Cell::get) || self.state().ai_approval {
            return false;
        }
        if let Some(review) = self.review.as_mut() {
            review.draft_error = Some(ONLY_YOU_APPROVE.to_string());
        }
        cx.notify();
        true
    }

    pub(super) fn load_findings_target(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::FindingsTarget { thread });
        cx.spawn(async move |this, cx| {
            let Ok(found) = answer.await else {
                return;
            };
            let found: Option<crew_proto::FindingsTarget> =
                serde_json::from_value(found).ok().flatten();
            this.update(cx, |this, cx| {
                if let Some(review) = this.review.as_mut().filter(|r| r.thread == thread) {
                    review.findings_to = found;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn send_draft_request(&mut self, req: Request, cx: &mut Context<Self>) {
        self.send_draft(req, None, cx);
    }

    /// Refused, what was `written` goes back to its editor, or else to the message box.
    fn send_draft(
        &mut self,
        req: Request,
        written: Option<(DraftSpot, String)>,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.review.as_ref().map(|r| r.thread) else {
            return;
        };
        let answer = self.client.request(req);
        let (windows, kind) = (self.windows.clone(), self.kind);
        cx.spawn(async move |_, cx| {
            let error = answer.await.err();
            windows.answer(kind, cx, move |this, window, cx| {
                if error.is_some()
                    && let Some((spot, text)) = written
                {
                    this.restore_comment(thread, spot, text, window, cx);
                }
                match (this.review.as_mut().filter(|r| r.thread == thread), error) {
                    (Some(review), error) => review.draft_error = error,
                    (None, Some(error)) => this.show_error(error, window, cx),
                    (None, None) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn summary_text(&self, cx: &App) -> String {
        self.review
            .as_ref()
            .map(|r| r.summary.read(cx).value().trim().to_string())
            .unwrap_or_default()
    }

    fn set_verdict(&mut self, thread: ThreadId, verdict: ReviewVerdict, cx: &mut Context<Self>) {
        let summary = self.summary_text(cx);
        self.send_draft_request(
            Request::SetReviewVerdict {
                thread,
                verdict,
                summary,
            },
            cx,
        );
    }

    fn approve_summary(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        let state = self.state();
        let verdict = state.verdict_draft(thread).cloned().unwrap_or_default();
        if verdict.approved {
            self.send_draft_request(
                Request::ApproveReview {
                    thread,
                    approved: false,
                },
                cx,
            );
            return;
        }
        if self.refuse_ai_approval(cx) {
            return;
        }
        let summary = self.summary_text(cx);
        if summary != verdict.summary {
            self.send_draft_request(
                Request::SetReviewVerdict {
                    thread,
                    verdict: verdict.verdict,
                    summary,
                },
                cx,
            );
        }
        self.send_draft_request(
            Request::ApproveReview {
                thread,
                approved: true,
            },
            cx,
        );
    }

    /// What is approved to go, and how many drafts stay.
    fn review_counts(&self, thread: ThreadId) -> (usize, usize) {
        let state = self.state();
        let drafts = state.drafts(thread);
        let approved = drafts
            .iter()
            .filter(|d| d.approved && !d.changed_by_agent)
            .count();
        (approved, drafts.len() - approved)
    }

    fn own_pr(&self, thread: ThreadId) -> bool {
        let Some(review) = self.state().thread_review(thread) else {
            return false;
        };
        self.inspector
            .pr_details
            .get(&(thread, review.repo.clone()))
            .and_then(|d| d.details.as_ref())
            .is_some_and(|d| !d.viewer.is_empty() && d.viewer == review.author)
    }

    pub(super) fn render_draft_row(
        &self,
        ix: usize,
        d: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(review) = &self.review else {
            return div().into_any_element();
        };
        let Some(draft) = review.drafts.get(d) else {
            return div().into_any_element();
        };
        let header = draft_header(draft, &review.threads);
        let doc = crate::markdown::parse(&draft.body);
        let gutters = if review.split { 1. } else { 2. };
        let id = draft.id;
        let seen = draft.updated_at;
        let approved = draft.approved && !draft.changed_by_agent;
        let border = if draft.changed_by_agent {
            "warning"
        } else if approved {
            "success"
        } else {
            "accent-blue"
        };
        div()
            .id(("diff-row", ix))
            .w_full()
            .py(scale::row(6.))
            .pl(scale::mono(super::diff_view::GUTTER * gutters + 16.))
            .pr(ui_px(16.))
            .child(
                div()
                    .id(("draft", d))
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .max_w(ui_px(720.))
                    .px(ui_px(12.))
                    .py(scale::row(10.))
                    .bg(color("surface-raised"))
                    .border_1()
                    .border_dashed()
                    .border_color(color(border))
                    .rounded(ui_px(8.))
                    .aria_label(header.clone())
                    .child(
                        div()
                            .text_size(scale::text(12.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .text_color(color("text-secondary"))
                            .child(header),
                    )
                    .child(
                        div()
                            .id(("draft-body", d))
                            .aria_label(draft.body.clone())
                            .child(render_doc(&doc, &[], &format!("draft-{d}")))
                            .test_support(),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(ui_px(6.))
                            .child(
                                Button::new(("draft-approve", d))
                                    .outline()
                                    .xsmall()
                                    .label(if approved { "Approved" } else { "Approve" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.approve_draft(id, !approved, seen, cx);
                                    })),
                            )
                            .child(
                                Button::new(("draft-edit", d))
                                    .ghost()
                                    .xsmall()
                                    .label("Edit")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_draft(d, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("draft-drop", d))
                                    .ghost()
                                    .xsmall()
                                    .label("Drop")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.drop_draft(id, cx);
                                    })),
                            ),
                    )
                    .test_support(),
            )
            .test_support()
            .into_any_element()
    }

    pub(super) fn render_draft_editor(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(review) = &self.review else {
            return div().into_any_element();
        };
        let gutters = if review.split { 1. } else { 2. };
        let editing = review.spot.as_ref().is_some_and(|s| s.editing.is_some());
        div()
            .id(("diff-row", ix))
            .w_full()
            .py(scale::row(6.))
            .pl(scale::mono(super::diff_view::GUTTER * gutters + 16.))
            .pr(ui_px(16.))
            .child(
                div()
                    .id("draft-editor")
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .max_w(ui_px(720.))
                    .p(ui_px(8.))
                    .bg(color("surface-raised"))
                    .border_1()
                    .border_color(color("accent-blue"))
                    .rounded(ui_px(8.))
                    .aria_label("Draft a comment")
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        if key.key == "enter" && key.modifiers.platform {
                            cx.stop_propagation();
                            this.save_draft(window, cx);
                        } else if key.key == "escape" {
                            cx.stop_propagation();
                            this.cancel_draft(cx);
                        }
                    }))
                    .child(Textarea::new(&review.draft_input).aria_label("Comment"))
                    .child(
                        div()
                            .flex()
                            .gap(ui_px(6.))
                            .child(
                                Button::new("draft-editor-save")
                                    .primary()
                                    .xsmall()
                                    .label(if editing {
                                        "Save · ⌘↵"
                                    } else {
                                        "Save draft · ⌘↵"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_draft(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("draft-editor-cancel")
                                    .ghost()
                                    .xsmall()
                                    .label("Cancel · esc")
                                    .on_click(cx.listener(|this, _, _, cx| this.cancel_draft(cx))),
                            ),
                    )
                    .test_support(),
            )
            .test_support()
            .into_any_element()
    }

    pub(super) fn render_your_review(
        &self,
        thread: ThreadId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(review) = &self.review else {
            return div().into_any_element();
        };
        let state = self.state();
        let verdict = state.verdict_draft(thread).cloned().unwrap_or_default();
        let own = self.own_pr(thread);
        let (approved, left) = self.review_counts(thread);
        // The verdict and summary go too, once approved.
        let says_something =
            verdict.verdict != ReviewVerdict::Comment || !verdict.summary.trim().is_empty();
        let sendable = approved + usize::from(verdict.approved && says_something);
        let heading = |text: &'static str| {
            div()
                .text_size(scale::text(11.))
                .font_weight(weight(FontWeight::MEDIUM))
                .text_color(color("text-tertiary"))
                .child(text)
        };
        let verdicts = VERDICTS
            .iter()
            .enumerate()
            .filter(|(_, (v, _))| !own || *v == ReviewVerdict::Comment)
            .map(|(ix, &(v, label))| {
                let picked = verdict.verdict == v;
                Button::new(("review-verdict", ix))
                    .xsmall()
                    .when(picked, |b| b.primary())
                    .when(!picked, |b| b.outline())
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_verdict(thread, v, cx)))
            });
        let drafts: Vec<(usize, String)> = review
            .drafts
            .iter()
            .enumerate()
            .map(|(d, draft)| (d, draft_header(draft, &review.threads)))
            .collect();
        let auto = verdict.auto_send;
        div()
            .id("your-review")
            .flex()
            .flex_col()
            .gap(scale::row(10.))
            .p(ui_px(16.))
            .text_size(scale::text(12.))
            .child(heading("Your review"))
            .child(div().flex().flex_wrap().gap(ui_px(4.)).children(verdicts))
            .when(own, |col| {
                col.child(
                    div()
                        .id("review-own-pr")
                        .text_color(color("text-tertiary"))
                        .aria_label("Your own pull request takes a comment only.")
                        .child("Your own pull request takes a comment only.")
                        .test_support(),
                )
            })
            .child(Textarea::new(&review.summary).aria_label("Summary"))
            .child(
                div().flex().child(
                    Button::new("review-summary-approve")
                        .outline()
                        .xsmall()
                        .label(if verdict.approved {
                            "Verdict and summary approved"
                        } else {
                            "Approve verdict and summary"
                        })
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.approve_summary(thread, cx)),
                        ),
                ),
            )
            .child(heading("Drafts"))
            .when(drafts.is_empty(), |col| {
                col.child(
                    div()
                        .text_color(color("text-tertiary"))
                        .child("Hover a line and click + to comment."),
                )
            })
            .children(drafts.into_iter().map(|(d, label)| {
                div()
                    .id(("review-draft-item", d))
                    .truncate()
                    .cursor_pointer()
                    .text_color(color("text-secondary"))
                    .aria_label(label.clone())
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.reveal_draft(d, cx)))
                    .test_support()
            }))
            .child(
                div()
                    .id("review-auto-send")
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .cursor_pointer()
                    .role(Role::Switch)
                    .aria_label("Send once everything is approved")
                    .aria_description(if auto { "on" } else { "off" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_draft_request(Request::SetAutoSend { thread, on: !auto }, cx);
                    }))
                    .child(switch(auto))
                    .child("Send once everything is approved")
                    .test_support(),
            )
            .child(
                Button::new("review-send")
                    .primary()
                    .w_full()
                    .label(format!("Send review · {sendable} approved"))
                    .disabled(sendable == 0)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_send_review(thread, window, cx);
                    })),
            )
            .when(!review.drafts.is_empty(), |col| {
                let n = review.drafts.len();
                match review.findings_to.clone() {
                    Some(to) => {
                        let what = if n == 1 {
                            "this finding".to_string()
                        } else {
                            format!("these {n} findings")
                        };
                        let hint =
                            format!("Posts {what} in “{}” and wakes {}.", to.title, to.agent);
                        col.child(
                            Button::new("review-send-findings")
                                .outline()
                                .w_full()
                                .label(format!("Send to {}", to.agent))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.send_draft_request(Request::SendFindings { thread }, cx);
                                })),
                        )
                        .child(findings_hint(hint))
                    }
                    None => col.child(findings_hint(
                        "Only for PRs Crew opened from a thread.".to_string(),
                    )),
                }
            })
            .when(left > 0, |col| {
                let text = match left {
                    1 => "1 draft not approved stays in Crew.".to_string(),
                    n => format!("{n} drafts not approved stay in Crew."),
                };
                col.child(div().text_color(color("text-tertiary")).child(text))
            })
            .when_some(review.draft_error.clone(), |col, error| {
                col.child(
                    div()
                        .id("review-draft-error")
                        .text_color(color("danger"))
                        .aria_label(error.clone())
                        .child(error)
                        .test_support(),
                )
            })
            .test_support()
            .into_any_element()
    }

    pub(super) fn render_review_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let on = self.state().ai_approval;
        super::settings::general::board_row(super::settings::field(
            &jump,
            "field-general-reviews",
            "Reviews",
            Some("How reviews of other people's pull requests are approved."),
            div()
                .flex()
                .flex_col()
                .gap(ui_px(10.))
                .child(
                    div().flex().child(
                        div()
                            .id("settings-ai-approval")
                            .flex()
                            .items_center()
                            .gap(ui_px(8.))
                            .cursor_pointer()
                            .text_size(scale::text(13.))
                            .role(Role::Switch)
                            .aria_label(AI_APPROVAL)
                            .aria_description(if on { "on" } else { "off" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                // Letting AI approve is never AI control's call.
                                if !on && DRIVEN.with(Cell::get) {
                                    this.ai_approval_refused = true;
                                    cx.notify();
                                    return;
                                }
                                this.ai_approval_refused = false;
                                let answer =
                                    this.client.request(Request::SetAiApproval { on: !on });
                                cx.spawn(async move |_, _| {
                                    answer.await.ok();
                                })
                                .detach();
                            }))
                            .child(switch(on))
                            .child(AI_APPROVAL)
                            .test_support(),
                    ),
                )
                .when(self.ai_approval_refused, |col| {
                    col.child(
                        div()
                            .id("settings-ai-approval-refused")
                            .text_size(scale::text(12.))
                            .text_color(color("danger"))
                            .aria_label(ONLY_YOU_LET_AI)
                            .child(ONLY_YOU_LET_AI)
                            .test_support(),
                    )
                })
                .when(on, |col| {
                    let text =
                        "Reviews can now reach GitHub in your name without you seeing them first.";
                    col.child(
                        div()
                            .id("settings-ai-approval-warning")
                            .px(ui_px(10.))
                            .py(scale::row(8.))
                            .rounded(ui_px(6.))
                            .bg(color("warning-subtle"))
                            .border_1()
                            .border_color(color("warning-border"))
                            .text_size(scale::text(12.))
                            .text_color(color("warning"))
                            .aria_label(text)
                            .child(text)
                            .test_support(),
                    )
                }),
        ))
        .into_any_element()
    }
}

fn findings_hint(text: String) -> impl IntoElement {
    div()
        .id("review-send-findings-hint")
        .text_color(color("text-tertiary"))
        .aria_label(text.clone())
        .child(text)
        .test_support()
}
