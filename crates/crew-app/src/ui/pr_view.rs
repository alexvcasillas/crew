use std::collections::HashMap;

use crew_core::ids::ThreadId;
use crew_core::store::{Cleanup, PrState, ThreadPr};
use crew_proto::{
    CheckState, Mergeable, PrAction, PrCheck, PrDetails, Request, ReviewDecision, ReviewState,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::{ago, elapsed, now_ms, skeleton, spinner};
use super::inspector::InspectorTab;
use super::markdown_view::render_doc;
use super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

const STALE_MS: i64 = 60_000;
const COMMENTS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Wait,
    Bad,
    Quiet,
}

impl Tone {
    fn token(self) -> &'static str {
        match self {
            Tone::Good => "success",
            Tone::Wait => "warning",
            Tone::Bad => "danger",
            Tone::Quiet => "text-secondary",
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn count(checks: &[PrCheck], state: CheckState) -> usize {
    checks.iter().filter(|c| c.state == state).count()
}

pub fn verdict(d: &PrDetails) -> (Tone, String) {
    match d.state.as_str() {
        "merged" => return (Tone::Quiet, format!("Merged into {}", d.base)),
        "closed" => return (Tone::Quiet, "Closed without merging".into()),
        _ => {}
    }
    let mut why: Vec<String> = Vec::new();
    if d.draft {
        why.push("still a draft".into());
    }
    if d.mergeable == Mergeable::Conflicts {
        why.push(format!("conflicts with {}", d.base));
    }
    let failing = count(&d.checks, CheckState::Failed);
    if failing > 0 {
        why.push(format!("{} failing", plural(failing, "check", "checks")));
    }
    let asked = d.review_decision == Some(ReviewDecision::ChangesRequested)
        || d.reviews
            .iter()
            .any(|r| r.state == ReviewState::ChangesRequested);
    if asked {
        why.push("changes requested".into());
    } else if d.review_decision == Some(ReviewDecision::ReviewRequired) {
        why.push("review required".into());
    }
    if !why.is_empty() {
        return (Tone::Bad, format!("Can't merge yet · {}", why.join(", ")));
    }
    let going = count(&d.checks, CheckState::Running) + count(&d.checks, CheckState::Queued);
    if going > 0 {
        let checks = plural(going, "check", "checks");
        return (Tone::Wait, format!("Waiting for {checks}"));
    }
    if d.mergeable == Mergeable::Unknown {
        return (
            Tone::Wait,
            "GitHub is still working out if it can merge".into(),
        );
    }
    if d.merge_state == "BEHIND" {
        return (
            Tone::Wait,
            format!("Behind {}: update the branch first", d.base),
        );
    }
    if d.merge_state == "BLOCKED" {
        return (
            Tone::Bad,
            "Can't merge yet · blocked by the branch's rules".into(),
        );
    }
    (Tone::Good, "Ready to merge".into())
}

pub fn checks_summary(checks: &[PrCheck]) -> String {
    [
        (CheckState::Passed, "passed"),
        (CheckState::Failed, "failed"),
        (CheckState::Running, "running"),
        (CheckState::Queued, "queued"),
        (CheckState::Skipped, "skipped"),
        (CheckState::Cancelled, "cancelled"),
        (CheckState::Neutral, "neutral"),
    ]
    .into_iter()
    .filter_map(|(state, word)| {
        let n = count(checks, state);
        (n > 0).then(|| format!("{n} {word}"))
    })
    .collect::<Vec<_>>()
    .join(" · ")
}

fn check_word(state: CheckState) -> (&'static str, Tone) {
    match state {
        CheckState::Passed => ("passed", Tone::Good),
        CheckState::Failed => ("failed", Tone::Bad),
        CheckState::Running => ("running", Tone::Wait),
        CheckState::Queued => ("queued", Tone::Quiet),
        CheckState::Cancelled => ("cancelled", Tone::Quiet),
        CheckState::Skipped => ("skipped", Tone::Quiet),
        CheckState::Neutral => ("neutral", Tone::Quiet),
    }
}

pub fn check_time(check: &PrCheck, now: i64) -> Option<String> {
    let started = check.started_at?;
    match (check.state, check.completed_at) {
        (CheckState::Running, _) => Some(elapsed(now - started)),
        (_, Some(done)) => Some(elapsed(done - started)),
        _ => None,
    }
}

fn review_word(state: ReviewState) -> (&'static str, Tone) {
    match state {
        ReviewState::Approved => ("approved", Tone::Good),
        ReviewState::ChangesRequested => ("requested changes", Tone::Bad),
        ReviewState::Commented => ("commented", Tone::Quiet),
        ReviewState::Dismissed => ("dismissed", Tone::Quiet),
        ReviewState::Pending => ("reviewing", Tone::Quiet),
    }
}

pub fn changes_line(d: &PrDetails) -> String {
    format!(
        "{} · {} · +{} −{}",
        plural(d.commits.len(), "commit", "commits"),
        plural(d.changed_files as usize, "file", "files"),
        d.additions,
        d.deletions
    )
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

#[derive(Default)]
pub(super) struct Loaded {
    pub(super) details: Option<PrDetails>,
    pub(super) error: Option<String>,
    pub(super) reading: bool,
    /// Unix ms.
    asked_at: i64,
    task: Option<Task<()>>,
}

pub(super) type PrDetailsCache = HashMap<(ThreadId, String), Loaded>;

fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .mt(scale::row(14.))
        .mb(scale::row(4.))
        .text_size(scale::text(12.))
        .font_weight(weight(FontWeight::MEDIUM))
        .text_color(color("text-secondary"))
        .child(text.into())
}

fn tone_dot(tone: Tone) -> Div {
    div()
        .flex_none()
        .size(ui_px(7.))
        .rounded_full()
        .bg(color(tone.token()))
}

fn line(id: impl Into<ElementId>, label: String) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .min_h(scale::row(24.))
        .text_size(scale::text(12.))
        .aria_label(label)
}

fn state_of(d: &PrDetails) -> PrState {
    match d.state.as_str() {
        "merged" => PrState::Merged,
        "closed" => PrState::Closed,
        _ => PrState::Open,
    }
}

pub(super) fn state_token(state: PrState) -> &'static str {
    match state {
        PrState::Open => "success",
        PrState::Merged => "accent-purple",
        PrState::Closed => "text-tertiary",
    }
}

impl Workspace {
    pub(super) fn load_pr_details(
        &mut self,
        thread: ThreadId,
        repo: String,
        cx: &mut Context<Self>,
    ) {
        let answer = self.client.request(Request::PrDetails {
            thread,
            repo: repo.clone(),
        });
        let key = (thread, repo);
        let entry = self.inspector.pr_details.entry(key.clone()).or_default();
        entry.reading = true;
        entry.asked_at = now_ms();
        entry.task = Some(cx.spawn(async move |this, cx| {
            let read = answer
                .await
                .and_then(|v| serde_json::from_value::<PrDetails>(v).map_err(|e| e.to_string()));
            this.update(cx, |this, cx| {
                let Some(entry) = this.inspector.pr_details.get_mut(&key) else {
                    return;
                };
                entry.reading = false;
                match read {
                    Ok(details) => {
                        entry.details = Some(details);
                        entry.error = None;
                    }
                    // What was known stays on screen.
                    Err(e) => entry.error = Some(e),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn pr_act(
        &mut self,
        thread: ThreadId,
        repo: String,
        what: &'static str,
        action: PrAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = (thread, repo.clone(), what);
        if !self.pr_acting.insert(key.clone()) {
            return;
        }
        let answer = self.client.request(Request::PrAct {
            thread,
            repo: repo.clone(),
            action,
        });
        self.windows.redraw(thread, cx);
        let (windows, acting) = (self.windows.clone(), self.pr_acting.clone());
        self.spawn_request(window, cx, async move |this, cx| {
            let result = answer.await;
            acting.remove(&key);
            AsyncApp::update(cx, |cx| windows.redraw(thread, cx));
            this.update(cx, |this, cx| {
                this.load_pr_details(thread, repo, cx);
            })
            .ok();
            result.map(drop).map_err(|e| (e, None))
        });
        cx.notify();
    }

    pub(super) fn sync_pr_tab(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        if self.inspector.tab != InspectorTab::Pr {
            return;
        }
        let now = now_ms();
        let due: Vec<String> = self
            .state()
            .tab_prs(thread)
            .iter()
            .filter(|pr| {
                let Some(known) = self.inspector.pr_details.get(&(thread, pr.repo.clone())) else {
                    return true;
                };
                if known.reading {
                    return false;
                }
                let differs = known
                    .details
                    .as_ref()
                    .is_some_and(|d| d.number != pr.number || state_of(d) != pr.state);
                // A failed read isn't asked again before it is old too.
                let old = now - known.asked_at >= STALE_MS;
                old || (differs && known.error.is_none())
            })
            .map(|pr| pr.repo.clone())
            .collect();
        for repo in due {
            self.load_pr_details(thread, repo, cx);
        }
    }

    pub(super) fn sync_pr_threads(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        let Some(repo) = self.state().thread_review(thread).map(|r| r.repo.clone()) else {
            return;
        };
        let now = now_ms();
        if self
            .inspector
            .pr_threads
            .get(&thread)
            .is_some_and(|(asked, _)| now - asked < STALE_MS)
        {
            return;
        }
        // Asked now: a failed read waits as long as a good one.
        let known = self
            .inspector
            .pr_threads
            .get(&thread)
            .map(|(_, t)| t.clone())
            .unwrap_or_default();
        self.inspector.pr_threads.insert(thread, (now, known));
        let answer = self.client.request(Request::PrThreads { thread, repo });
        self.inspector.pr_threads_task = Some(cx.spawn(async move |this, cx| {
            let read = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<crew_proto::PrThread>>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                if let Ok(threads) = read {
                    this.inspector.pr_threads.insert(thread, (now, threads));
                    this.review_threads_read(thread, cx);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    pub(super) fn pr_tab_dot(&self, thread: ThreadId) -> Option<&'static str> {
        self.state()
            .tab_prs(thread)
            .first()
            .map(|pr| state_token(pr.state))
    }

    pub(super) fn render_pr_tab(&self, thread: ThreadId, cx: &mut Context<Self>) -> AnyElement {
        let prs = self.state().tab_prs(thread);
        let reviewing = self.render_review_lines(thread, cx);
        let several = prs.len() > 1;
        let body: Vec<AnyElement> = if prs.is_empty() {
            vec![self.render_no_pr(thread, cx)]
        } else {
            prs.iter()
                .map(|pr| self.render_pr(thread, pr, several, cx))
                .collect()
        };
        div()
            .id("pr-tab")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .px(ui_px(16.))
            .pb(scale::row(16.))
            .children(reviewing)
            .children(body)
            .test_support()
            .into_any_element()
    }

    fn render_review_lines(&self, thread: ThreadId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let review = self.state().thread_review(thread)?;
        let short = review
            .head_sha
            .get(..7)
            .unwrap_or(&review.head_sha)
            .to_string();
        let where_ = if review.checked_out {
            format!("Reviewing · read-only checkout at {short}")
        } else {
            "Reviewing · the checkout was removed".to_string()
        };
        let newer = review
            .latest_sha
            .is_some()
            .then(|| match review.new_commits {
                1 => "1 new commit".to_string(),
                0 => "New commits".to_string(),
                n => format!("{n} new commits"),
            });
        let updating = self
            .pr_acting
            .contains(&(thread, review.repo.clone(), "update-review"));
        Some(
            div()
                .flex()
                .flex_col()
                .gap(scale::row(6.))
                .pt(scale::row(14.))
                .child(
                    line("pr-review-checkout", where_.clone())
                        .text_color(color("text-secondary"))
                        .child(tone_dot(Tone::Quiet).bg(color("accent-purple")))
                        .child(where_)
                        .test_support(),
                )
                .children(newer.map(|newer| {
                    let repo = review.repo.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(8.))
                        .child(
                            Button::new("pr-review-update")
                                .outline()
                                .small()
                                .label("Update to latest")
                                .loading(updating)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.update_review(thread, repo.clone(), window, cx);
                                })),
                        )
                        .child(
                            div()
                                .id("pr-review-new")
                                .text_size(scale::text(12.))
                                .text_color(color("warning"))
                                .aria_label(newer.clone())
                                .child(newer)
                                .test_support(),
                        )
                }))
                .child(self.render_pr_files(thread, cx))
                .children(self.render_review_conversation(thread))
                .into_any_element(),
        )
    }

    fn render_pr_files(&self, thread: ThreadId, cx: &mut Context<Self>) -> AnyElement {
        let files = self.thread_changed(thread).files;
        let mut col = div().flex().flex_col().child(heading(match files.len() {
            1 => "Files · 1".to_string(),
            n => format!("Files · {n}"),
        }));
        for (ix, f) in files.into_iter().enumerate() {
            let path = f.path.clone();
            col = col.child(
                div()
                    .id(("pr-file", ix))
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .h(scale::row(24.))
                    .rounded(ui_px(4.))
                    .cursor_pointer()
                    .hover(|row| row.bg(color("surface-100")))
                    .font_family(code_family())
                    .text_size(scale::mono(12.))
                    .aria_label(f.path.clone())
                    .child(div().flex_1().min_w_0().truncate().child(f.path.clone()))
                    .child(
                        div()
                            .text_color(color("success"))
                            .child(format!("+{}", f.added)),
                    )
                    .child(
                        div()
                            .text_color(color("danger"))
                            .child(format!("−{}", f.removed)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_review_at(thread, path.clone(), window, cx);
                    }))
                    .test_support(),
            );
        }
        col.into_any_element()
    }

    fn render_review_conversation(&self, thread: ThreadId) -> Option<AnyElement> {
        let threads = &self.inspector.pr_threads.get(&thread)?.1;
        if threads.is_empty() {
            return None;
        }
        let mut col = div()
            .flex()
            .flex_col()
            .child(heading(format!("Conversation · {}", threads.len())));
        for (ix, t) in threads.iter().enumerate() {
            let Some(first) = t.comments.first() else {
                continue;
            };
            let at = match t.line {
                Some(line) => format!("{}:{line}", t.path),
                None => t.path.clone(),
            };
            let said = first_line(&first.body).to_string();
            let label = format!("{} · {at} · {said}", first.author);
            let mut marks = Vec::new();
            if t.comments.len() > 1 {
                marks.push(match t.comments.len() - 1 {
                    1 => "1 reply".to_string(),
                    n => format!("{n} replies"),
                });
            }
            if t.outdated {
                marks.push("outdated".to_string());
            }
            if t.resolved {
                marks.push("resolved".to_string());
            }
            col = col.child(
                div()
                    .id(("pr-conversation", ix))
                    .flex()
                    .flex_col()
                    .py(scale::row(3.))
                    .text_size(scale::text(12.))
                    .when(t.resolved || t.outdated, |row| row.opacity(0.7))
                    .aria_label(label)
                    .child(
                        div()
                            .flex()
                            .gap(ui_px(6.))
                            .child(
                                div()
                                    .font_weight(weight(FontWeight::MEDIUM))
                                    .child(first.author.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(code_family())
                                    .text_color(color("text-tertiary"))
                                    .child(at),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_color(color("text-tertiary"))
                                    .child(marks.join(" · ")),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(color("text-secondary"))
                            .child(said),
                    )
                    .test_support(),
            );
        }
        Some(col.into_any_element())
    }

    fn update_review(
        &mut self,
        thread: ThreadId,
        repo: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = (thread, repo, "update-review");
        if !self.pr_acting.insert(key.clone()) {
            return;
        }
        let answer = self.client.request(Request::UpdateReview { thread });
        self.windows.redraw(thread, cx);
        let (windows, acting) = (self.windows.clone(), self.pr_acting.clone());
        self.spawn_request(window, cx, async move |this, cx| {
            let result = answer.await;
            acting.remove(&key);
            AsyncApp::update(cx, |cx| windows.redraw(thread, cx));
            this.update(cx, |this, cx| {
                cx.notify();
            })
            .ok();
            result.map(drop).map_err(|e| (e, None))
        });
        cx.notify();
    }

    fn render_no_pr(&self, thread: ThreadId, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(scale::row(8.))
            .pt(scale::row(16.))
            .child(
                div()
                    .id("pr-none")
                    .font_weight(weight(FontWeight::MEDIUM))
                    .aria_label("No pull request yet")
                    .child("No pull request yet")
                    .test_support(),
            )
            .child(
                div()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .child("Once this thread's branch has one, what GitHub says about it shows here: checks, reviews and whether it can merge."),
            )
            .children(self.render_open_pr(thread, cx))
            .into_any_element()
    }

    fn render_pr(
        &self,
        thread: ThreadId,
        pr: &ThreadPr,
        several: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (thread, pr.repo.clone());
        let loaded = self.inspector.pr_details.get(&key);
        let details = loaded.and_then(|l| l.details.as_ref());
        let reading = loaded.is_none_or(|l| l.reading);
        let error = loaded.and_then(|l| l.error.clone());
        let now = now_ms();
        // One pull request has plain ids; a folder's are told apart.
        let id = |name: &str| -> SharedString {
            if several {
                format!("{name}-{}", pr.repo).into()
            } else {
                name.to_string().into()
            }
        };
        let title = details.map_or(pr.title.clone(), |d| d.title.clone());
        let state_word = super::common::pr_state_word(pr.state);
        let meta = match details {
            Some(d) if d.draft => format!(
                "#{} · draft · {} opened {}",
                d.number,
                d.author,
                ago(d.created_at, now)
            ),
            Some(d) => format!(
                "#{} · {state_word} · {} opened {}",
                d.number,
                d.author,
                ago(d.created_at, now)
            ),
            None => format!("#{} · {state_word}", pr.number),
        };
        let branches = format!("{} → {}", pr.branch, pr.base);
        let url = pr.url.clone();
        let repo = pr.repo.clone();
        let checked = loaded
            .and_then(|l| l.details.as_ref())
            .map(|d| format!("checked {}", ago(d.fetched_at, now)));

        let mut col = div()
            .flex()
            .flex_col()
            .pt(scale::row(14.))
            .when(several, |c| {
                c.child(
                    div()
                        .font_family(code_family())
                        .text_size(scale::mono(11.))
                        .text_color(color("text-tertiary"))
                        .child(pr.repo.clone()),
                )
            })
            .child(
                div()
                    .id(id("pr-title"))
                    .font_weight(weight(FontWeight::SEMIBOLD))
                    .text_size(scale::text(14.))
                    .line_height(scale::line(20.))
                    .aria_label(title.clone())
                    .child(title)
                    .test_support(),
            )
            .child(
                line(id("pr-meta"), meta.clone())
                    .text_color(color("text-secondary"))
                    .child(tone_dot(Tone::Quiet).bg(color(state_token(pr.state))))
                    .child(meta)
                    .test_support(),
            )
            .child(
                line(id("pr-branches"), branches.clone())
                    .font_family(code_family())
                    .text_size(scale::mono(11.))
                    .text_color(color("text-tertiary"))
                    .child(div().min_w_0().truncate().child(branches))
                    .test_support(),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .mt(scale::row(8.))
                    .child(
                        Button::new(id("pr-open-github"))
                            .outline()
                            .xsmall()
                            .label("Open on GitHub")
                            .on_click(move |_, _, cx| {
                                if url.starts_with("https://") {
                                    cx.open_url(&url);
                                }
                            }),
                    )
                    .child(
                        Button::new(id("pr-refresh"))
                            .ghost()
                            .xsmall()
                            .icon(IconName::RefreshCw)
                            .accessibility_label("Check GitHub again")
                            .loading(reading)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.load_pr_details(thread, repo.clone(), cx);
                            })),
                    )
                    .children(checked.map(|text| {
                        div()
                            .text_size(scale::text(11.))
                            .text_color(color("text-tertiary"))
                            .child(text)
                    })),
            );
        let own = self
            .state()
            .thread_prs(thread)
            .iter()
            .any(|p| p.repo == pr.repo);
        if own && pr.state == PrState::Open {
            let on = pr.watch.auto_fix;
            let agent_repo = pr.repo.clone();
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(4.))
                    .mt(scale::row(12.))
                    .child(
                        div().flex().child(
                            div()
                                .id(id("pr-auto-fix"))
                                .flex()
                                .items_center()
                                .gap(ui_px(8.))
                                .cursor_pointer()
                                .text_size(scale::text(12.))
                                .role(Role::Switch)
                                .aria_label("Auto-fix")
                                .aria_description(if on { "on" } else { "off" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let answer = this.client.request(Request::SetAutoFix {
                                        thread,
                                        repo: agent_repo.clone(),
                                        on: !on,
                                    });
                                    cx.spawn(async move |_, _| {
                                        answer.await.ok();
                                    })
                                    .detach();
                                    cx.notify();
                                }))
                                .child(super::common::switch(on))
                                .child("Auto-fix")
                                .test_support(),
                        ),
                    )
                    .child(
                        div()
                            .text_size(scale::text(11.))
                            .text_color(color("text-tertiary"))
                            .child(
                                "When checks fail, a comment comes in or it conflicts, wake the \
                                 thread's agent to fix it. Stops after 3 tries.",
                            ),
                    ),
            );
        }
        if let Some(error) = error {
            let text = match details {
                Some(d) => format!(
                    "Couldn't reach GitHub. Showing what was known {}. ({error})",
                    ago(d.fetched_at, now)
                ),
                None => format!("Couldn't read this from GitHub: {error}"),
            };
            col = col.child(
                div()
                    .id(id("pr-error"))
                    .mt(scale::row(8.))
                    .text_size(scale::text(12.))
                    .text_color(color("warning"))
                    .aria_label(text.clone())
                    .child(text)
                    .test_support(),
            );
        }
        let Some(d) = details else {
            if reading {
                col = col.children((0..6).map(|ix| {
                    div().mt(scale::row(12.)).child(skeleton(
                        format!("pr-skeleton-{}-{ix}", pr.repo),
                        relative([0.6, 0.4, 0.75, 0.5, 0.66, 0.3][ix]),
                        scale::line(10.),
                    ))
                }));
            }
            return col.into_any_element();
        };

        if d.state == "open" {
            let (tone, _) = verdict(d);
            let ready = tone == Tone::Good;
            let own = !d.viewer.is_empty() && d.viewer == d.author;
            let (number, head) = (d.number, d.head_sha.clone());
            let acting =
                |what: &'static str| self.pr_acting.contains(&(thread, pr.repo.clone(), what));
            let (merge_repo, review_repo) = (pr.repo.clone(), pr.repo.clone());
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(ui_px(6.))
                .mt(scale::row(10.))
                .child(
                    Button::new(id("pr-merge"))
                        .map(|b| if ready { b.primary() } else { b.outline() })
                        .small()
                        .label("Merge…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.merge_pr_dialog(
                                thread,
                                merge_repo.clone(),
                                (number, head.clone()),
                                ready,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new(id("pr-review"))
                        .outline()
                        .small()
                        .label(if own { "Comment…" } else { "Review…" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.review_pr_dialog(
                                thread,
                                review_repo.clone(),
                                number,
                                own,
                                window,
                                cx,
                            );
                        })),
                );
            // A pull request under review is its author's to update.
            let reviewing = self.state().thread_review(thread).is_some();
            if d.merge_state == "BEHIND" && !reviewing {
                let repo = pr.repo.clone();
                row = row.child(
                    Button::new(id("pr-update-branch"))
                        .outline()
                        .small()
                        .label("Update branch")
                        .loading(acting("update"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let action = PrAction::UpdateBranch { rebase: false };
                            this.pr_act(thread, repo.clone(), "update", action, window, cx);
                        })),
                );
            }
            if d.draft && !reviewing {
                let repo = pr.repo.clone();
                row = row.child(
                    Button::new(id("pr-ready"))
                        .outline()
                        .small()
                        .label("Ready for review")
                        .loading(acting("ready"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pr_act(thread, repo.clone(), "ready", PrAction::Ready, window, cx);
                        })),
                );
            }
            col = col.child(row);
        }

        let (tone, says) = verdict(d);
        col = col.child(heading("Merge")).child(
            line(id("pr-verdict"), says.clone())
                .child(tone_dot(tone))
                .child(div().min_w_0().text_color(color(tone.token())).child(says))
                .test_support(),
        );
        if d.state == "open" {
            let conflicts = match d.mergeable {
                Mergeable::Yes => Some("No conflicts"),
                Mergeable::Conflicts => Some("Has conflicts"),
                Mergeable::Unknown => None,
            };
            col = col.children(conflicts.map(|text| {
                div()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .child(text)
            }));
        }
        if let Some(at) = d.merged_at {
            let by = d.merged_by.clone().unwrap_or_default();
            let cleaned = match &pr.cleanup {
                Some(Cleanup::Done { .. }) => " · worktree and branch removed",
                _ => "",
            };
            let text = format!("{} by {by}{cleaned}", ago(at, now));
            col = col.child(
                line(id("pr-merged"), text.clone())
                    .text_color(color("text-tertiary"))
                    .child(text)
                    .test_support(),
            );
        }

        if !d.reviews.is_empty() || !d.review_requests.is_empty() {
            col = col.child(heading("Reviews"));
            for (ix, review) in d.reviews.iter().enumerate() {
                let (word, tone) = review_word(review.state);
                let said = first_line(&review.body).to_string();
                let label = if said.is_empty() {
                    format!("{} {word}", review.author)
                } else {
                    format!("{} {word}: {said}", review.author)
                };
                col = col.child(
                    div()
                        .id((id("pr-review"), ix))
                        .flex()
                        .flex_col()
                        .py(scale::row(3.))
                        .text_size(scale::text(12.))
                        .aria_label(label)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_px(6.))
                                .child(
                                    div()
                                        .font_weight(weight(FontWeight::MEDIUM))
                                        .child(review.author.clone()),
                                )
                                .child(div().text_color(color(tone.token())).child(word))
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .text_color(color("text-tertiary"))
                                        .child(ago(review.at, now)),
                                ),
                        )
                        .when(!said.is_empty(), |r| {
                            r.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(color("text-secondary"))
                                    .child(said),
                            )
                        })
                        .test_support(),
                );
            }
            for (ix, who) in d.review_requests.iter().enumerate() {
                let label = format!("{who} review requested");
                col = col.child(
                    line((id("pr-review-request"), ix), label)
                        .child(
                            div()
                                .font_weight(weight(FontWeight::MEDIUM))
                                .child(who.clone()),
                        )
                        .child(
                            div()
                                .text_color(color("text-tertiary"))
                                .child("review requested"),
                        )
                        .test_support(),
                );
            }
        }

        if !d.checks.is_empty() {
            let summary = checks_summary(&d.checks);
            let can_rerun = d.state == "open"
                && d.checks
                    .iter()
                    .any(|c| c.state == CheckState::Failed && c.url.contains("/actions/runs/"));
            let rerun_repo = pr.repo.clone();
            let rerunning = self.pr_acting.contains(&(thread, pr.repo.clone(), "rerun"));
            col = col.child(heading("Checks")).child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .child(
                        line(id("pr-checks-summary"), summary.clone())
                            .flex_1()
                            .text_color(color("text-secondary"))
                            .child(summary)
                            .test_support(),
                    )
                    .when(can_rerun, |row| {
                        row.child(
                            Button::new(id("pr-rerun"))
                                .ghost()
                                .xsmall()
                                .label("Re-run failed")
                                .loading(rerunning)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.pr_act(
                                        thread,
                                        rerun_repo.clone(),
                                        "rerun",
                                        PrAction::RerunFailed,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    }),
            );
            for (ix, check) in d.checks.iter().enumerate() {
                let (word, tone) = check_word(check.state);
                let time = check_time(check, now);
                let label = match &time {
                    Some(time) => format!("{} {word} {time}", check.name),
                    None => format!("{} {word}", check.name),
                };
                let url = check.url.clone();
                let mark = match check.state {
                    CheckState::Running => {
                        spinner(format!("pr-check-spin-{}-{ix}", pr.repo), 11., "warning")
                            .into_any_element()
                    }
                    CheckState::Passed => Icon::new(IconName::Check)
                        .size(ui_px(12.))
                        .text_color(color("success"))
                        .into_any_element(),
                    CheckState::Failed => Icon::new(IconName::Close)
                        .size(ui_px(12.))
                        .text_color(color("danger"))
                        .into_any_element(),
                    _ => tone_dot(Tone::Quiet).into_any_element(),
                };
                col = col.child(
                    line((id("pr-check"), ix), label)
                        .cursor_pointer()
                        .hover(|l| l.bg(color("surface-100")))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .justify_center()
                                .w(ui_px(14.))
                                .child(mark),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(color(if tone == Tone::Bad {
                                    "danger"
                                } else {
                                    "text-primary"
                                }))
                                .child(check.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_family(code_family())
                                .text_size(scale::mono(11.))
                                .text_color(color("text-tertiary"))
                                .child(time.unwrap_or_else(|| word.to_string())),
                        )
                        .on_click(move |_, _, cx| {
                            if url.starts_with("https://") {
                                cx.open_url(&url);
                            }
                        })
                        .test_support(),
                );
            }
        }

        let changes = changes_line(d);
        col = col.child(heading("Changes")).child(
            line(id("pr-changes"), changes.clone())
                .text_color(color("text-secondary"))
                .child(changes)
                .test_support(),
        );

        if !d.labels.is_empty() {
            col = col.child(heading("Labels")).child(
                div()
                    .id(id("pr-labels"))
                    .flex()
                    .flex_wrap()
                    .gap(ui_px(4.))
                    .aria_label(d.labels.join(", "))
                    .children(d.labels.iter().map(|label| {
                        div()
                            .px(ui_px(6.))
                            .rounded_full()
                            .border_1()
                            .border_color(color("border-200"))
                            .text_size(scale::text(11.))
                            .text_color(color("text-secondary"))
                            .child(label.clone())
                    }))
                    .test_support(),
            );
        }
        if !d.assignees.is_empty() || d.milestone.is_some() {
            let mut facts = Vec::new();
            if !d.assignees.is_empty() {
                facts.push(format!("Assigned to {}", d.assignees.join(", ")));
            }
            if let Some(milestone) = &d.milestone {
                facts.push(format!("Milestone {milestone}"));
            }
            let text = facts.join(" · ");
            col = col.child(
                line(id("pr-assigned"), text.clone())
                    .mt(scale::row(6.))
                    .text_color(color("text-tertiary"))
                    .child(text)
                    .test_support(),
            );
        }

        if !d.body.trim().is_empty() {
            let names: Vec<String> = Vec::new();
            let doc = crate::markdown::parse(&d.body);
            col = col.child(heading("Description")).child(
                div()
                    .id(id("pr-description"))
                    .text_size(scale::text(12.))
                    .aria_label("Description")
                    .child(render_doc(&doc, &names, &format!("pr-doc-{}", pr.repo)))
                    .test_support(),
            );
        }

        if !d.comments.is_empty() {
            let n = d.comments.len();
            col = col.child(heading(format!("Comments · {n}")));
            let from = n.saturating_sub(COMMENTS);
            for (ix, comment) in d.comments[from..].iter().enumerate() {
                let said = first_line(&comment.body).to_string();
                col = col.child(
                    div()
                        .id((id("pr-comment"), ix))
                        .flex()
                        .flex_col()
                        .py(scale::row(3.))
                        .text_size(scale::text(12.))
                        .aria_label(format!("{}: {said}", comment.author))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_px(6.))
                                .child(
                                    div()
                                        .font_weight(weight(FontWeight::MEDIUM))
                                        .child(comment.author.clone()),
                                )
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .text_color(color("text-tertiary"))
                                        .child(ago(comment.at, now)),
                                ),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(color("text-secondary"))
                                .child(said),
                        )
                        .test_support(),
                );
            }
        }
        col.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crew_proto::{
        CheckState, Mergeable, PrCheck, PrDetails, PrReview, ReviewDecision, ReviewState,
    };

    use super::{Tone, changes_line, check_time, checks_summary, first_line, verdict};

    fn check(name: &str, state: CheckState) -> PrCheck {
        PrCheck {
            name: name.into(),
            state,
            ..PrCheck::default()
        }
    }

    fn open() -> PrDetails {
        PrDetails {
            number: 31,
            state: "open".into(),
            base: "main".into(),
            mergeable: Mergeable::Yes,
            merge_state: "CLEAN".into(),
            ..PrDetails::default()
        }
    }

    #[test]
    fn the_verdict_says_whether_it_can_merge() {
        assert_eq!(verdict(&open()), (Tone::Good, "Ready to merge".into()));

        let mut d = open();
        d.checks = vec![
            check("a", CheckState::Passed),
            check("b", CheckState::Failed),
            check("c", CheckState::Running),
        ];
        d.reviews = vec![PrReview {
            author: "mara".into(),
            state: ReviewState::ChangesRequested,
            ..PrReview::default()
        }];
        assert_eq!(
            verdict(&d),
            (
                Tone::Bad,
                "Can't merge yet · 1 check failing, changes requested".into()
            )
        );

        let mut d = open();
        d.draft = true;
        d.mergeable = Mergeable::Conflicts;
        d.review_decision = Some(ReviewDecision::ReviewRequired);
        assert_eq!(
            verdict(&d).1,
            "Can't merge yet · still a draft, conflicts with main, review required"
        );
    }

    #[test]
    fn nothing_blocking_it_may_still_have_to_wait() {
        let mut d = open();
        d.checks = vec![
            check("a", CheckState::Running),
            check("b", CheckState::Queued),
        ];
        assert_eq!(verdict(&d), (Tone::Wait, "Waiting for 2 checks".into()));

        let mut d = open();
        d.mergeable = Mergeable::Unknown;
        assert_eq!(verdict(&d).0, Tone::Wait);

        let mut d = open();
        d.merge_state = "BEHIND".into();
        assert_eq!(
            verdict(&d),
            (Tone::Wait, "Behind main: update the branch first".into())
        );
        d.merge_state = "BLOCKED".into();
        assert_eq!(verdict(&d).0, Tone::Bad);
        // Checks that were skipped or cancelled hold nothing up.
        let mut d = open();
        d.checks = vec![
            check("a", CheckState::Skipped),
            check("b", CheckState::Cancelled),
        ];
        assert_eq!(verdict(&d).1, "Ready to merge");
    }

    #[test]
    fn a_merged_or_closed_one_says_so() {
        let mut d = open();
        d.state = "merged".into();
        d.checks = vec![check("b", CheckState::Failed)];
        assert_eq!(verdict(&d), (Tone::Quiet, "Merged into main".into()));
        d.state = "closed".into();
        assert_eq!(verdict(&d).1, "Closed without merging");
    }

    #[test]
    fn checks_are_summed_up_and_timed() {
        let checks = [
            check("a", CheckState::Passed),
            check("b", CheckState::Passed),
            check("c", CheckState::Failed),
            check("d", CheckState::Running),
        ];
        assert_eq!(checks_summary(&checks), "2 passed · 1 failed · 1 running");
        assert_eq!(checks_summary(&[]), "");

        let done = PrCheck {
            started_at: Some(1_000),
            completed_at: Some(253_000),
            ..check("a", CheckState::Passed)
        };
        assert_eq!(check_time(&done, 900_000).as_deref(), Some("4m 12s"));
        let going = PrCheck {
            started_at: Some(1_000),
            ..check("a", CheckState::Running)
        };
        assert_eq!(check_time(&going, 13_000).as_deref(), Some("12s"));
        assert_eq!(check_time(&check("a", CheckState::Queued), 5), None);
    }

    #[test]
    fn the_changes_line_counts_commits_files_and_lines() {
        let mut d = open();
        d.commits = vec![Default::default()];
        d.changed_files = 187;
        d.additions = 770;
        d.deletions = 5537;
        assert_eq!(changes_line(&d), "1 commit · 187 files · +770 −5537");
        assert_eq!(first_line("\n  \n Why \nmore"), "Why");
    }
}
