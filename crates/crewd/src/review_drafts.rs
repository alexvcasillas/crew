//! A review's drafts: comments and replies on a reviewed pull request,
//! its verdict and summary, approved one by one before they go to GitHub
//! as one review.

use std::collections::HashSet;

use crew_core::ids::{DraftId, RunId, ThreadId};
use crew_core::store::{ReviewDraft, ReviewVerdict, ReviewVerdictDraft, Side, ThreadReview};
use crew_proto::{Request, ServerMsg};

use crate::service::{Reply, Service, json, now_ms};

/// What an AI tool or an agent is told when it tries to approve.
pub(crate) const ONLY_YOU_APPROVE: &str = "Only you can approve, in Crew.";
/// What an AI tool or an agent is told when it tries to let AI approve.
pub(crate) const ONLY_YOU_LET_AI: &str = "Only you can let AI approve, in Crew.";

/// Whether `req`, from an AI tool or an agent, is refused because it
/// approves and AI may not; with the reason.
pub(crate) fn ai_refusal(req: &Request, ai_may_approve: bool) -> Option<&'static str> {
    match req {
        Request::SetAiApproval { .. } => Some(ONLY_YOU_LET_AI),
        Request::ApproveDraft { .. } | Request::ApproveReview { .. } if !ai_may_approve => {
            Some(ONLY_YOU_APPROVE)
        }
        _ => None,
    }
}

impl Service {
    /// Whether AI may approve review drafts. Not knowing is a no.
    pub(crate) fn ai_approval(&self) -> bool {
        self.db().store.ai_approval().unwrap_or(false)
    }

    /// A draft request, by you (`agent` None) or by the named agent.
    pub(crate) async fn draft_request(&self, req: Request, agent: Option<String>) -> Reply {
        match req {
            Request::AddDraft {
                thread,
                repo,
                path,
                line,
                side,
                reply_to,
                body,
            } => {
                let id = self
                    .add_draft(thread, repo, path, line, side, reply_to, body, agent)
                    .await?;
                json(id)
            }
            Request::EditDraft { draft, body } => self.edit_draft(draft, &body, agent),
            Request::DropDraft { draft } => {
                let d = self.draft_of(draft)?;
                self.db()
                    .store
                    .delete_draft(draft)
                    .map_err(|e| e.to_string())?;
                self.drafts_changed(d.thread)
            }
            Request::ApproveDraft {
                draft,
                approved,
                seen,
            } => {
                let mut d = self.draft_of(draft)?;
                // What you approve is what you read.
                if approved && seen.is_some_and(|seen| seen != d.updated_at) {
                    return Err("That draft changed since you read it. Read it again.".into());
                }
                d.approved = approved;
                d.changed_by_agent = false;
                d.updated_at = now_ms();
                self.save_draft(&d)
            }
            Request::SetReviewVerdict {
                thread,
                verdict,
                summary,
            } => {
                self.review_of(thread)?;
                let mut v = self.verdict_of(thread);
                let summary = summary.trim().to_string();
                if v.verdict != verdict || v.summary != summary {
                    v.approved = false;
                }
                v.verdict = verdict;
                v.summary = summary;
                v.updated_at = now_ms();
                self.save_verdict(&v)
            }
            Request::ApproveReview { thread, approved } => {
                self.review_of(thread)?;
                let mut v = self.verdict_of(thread);
                v.approved = approved;
                v.updated_at = now_ms();
                self.save_verdict(&v)
            }
            Request::SetAutoSend { thread, on } => {
                self.review_of(thread)?;
                let mut v = self.verdict_of(thread);
                v.auto_send = on;
                v.updated_at = now_ms();
                self.save_verdict(&v)
            }
            Request::SetAiApproval { on } => {
                let mut db = self.db();
                db.store.set_ai_approval(on).map_err(|e| e.to_string())?;
                self.publish_global(&mut db, ServerMsg::AiApprovalChanged { on });
                Ok(serde_json::Value::Null)
            }
            Request::SendReview { thread } => {
                self.send_review(thread).await?;
                Ok(serde_json::Value::Null)
            }
            _ => unreachable!("not a draft request"),
        }
    }

    /// A review tool `run` called through crew-mcp, done for its thread
    /// as its agent. Answers with text for the agent.
    pub(crate) async fn review_tool(
        &self,
        run: RunId,
        tool: &str,
        args: serde_json::Value,
    ) -> Reply {
        let (thread, agent) = {
            let db = self.db();
            let r = db.store.run(run).map_err(|e| e.to_string())?;
            let agent = db.store.agent(r.agent).map_err(|e| e.to_string())?;
            (r.thread, agent.spec.name)
        };
        let review = self.review_of(thread)?;
        let text = |k: &str| {
            args.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let id = || -> Result<DraftId, String> {
            let id: DraftId = serde_json::from_value(args["id"].clone())
                .map_err(|_| "Name the draft by its id, as drafts lists it.".to_string())?;
            // Only this thread's drafts.
            match self.db().store.draft(id).map_err(|e| e.to_string())? {
                Some(d) if d.thread == thread => Ok(id),
                _ => Err("No such draft in this review.".into()),
            }
        };
        let said = match tool {
            "pr_files" => {
                let changes = self.review_diff(thread, &review).await?;
                changes
                    .files
                    .iter()
                    .map(|f| format!("{} {} +{} -{}", f.status, f.path, f.added, f.removed))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            "pr_threads" => {
                let threads: Vec<crew_proto::PrThread> =
                    serde_json::from_value(self.pr_threads(thread, review.repo.clone()).await?)
                        .map_err(|e| e.to_string())?;
                if threads.is_empty() {
                    "No comment threads on its lines yet.".into()
                } else {
                    threads
                        .iter()
                        .map(|t| {
                            let mut s = format!(
                                "{} · {}:{}{}{}",
                                t.id,
                                t.path,
                                t.line.map(|l| l.to_string()).unwrap_or_default(),
                                if t.outdated { " · outdated" } else { "" },
                                if t.resolved { " · resolved" } else { "" },
                            );
                            for c in &t.comments {
                                s.push_str(&format!("\n  {}: {}", c.author, c.body));
                            }
                            s
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "draft_comment" => {
                let line = args["line"].as_u64().ok_or("draft_comment needs a line.")? as u32;
                let side = match text("side").to_uppercase().as_str() {
                    "LEFT" => Side::Left,
                    _ => Side::Right,
                };
                let path = text("path");
                let id = self
                    .add_draft(
                        thread,
                        review.repo.clone(),
                        path.clone(),
                        line,
                        side,
                        None,
                        text("body"),
                        Some(agent),
                    )
                    .await?;
                format!("Drafted {id} on {path}:{line}. It goes to GitHub once approved.")
            }
            "draft_reply" => {
                let on = text("thread_id");
                let threads: Vec<crew_proto::PrThread> =
                    serde_json::from_value(self.pr_threads(thread, review.repo.clone()).await?)
                        .map_err(|e| e.to_string())?;
                let t = threads
                    .iter()
                    .find(|t| t.id == on)
                    .ok_or_else(|| format!("No thread {on} on #{}.", review.number))?;
                let id = self
                    .add_draft(
                        thread,
                        review.repo.clone(),
                        t.path.clone(),
                        t.line.unwrap_or(0),
                        t.side,
                        Some(on.clone()),
                        text("body"),
                        Some(agent),
                    )
                    .await?;
                format!("Drafted reply {id} to {on}. It goes to GitHub once approved.")
            }
            "drafts" => {
                let drafts = self.db().store.drafts(thread).map_err(|e| e.to_string())?;
                if drafts.is_empty() {
                    "No drafts yet.".into()
                } else {
                    drafts
                        .iter()
                        .map(|d| {
                            format!(
                                "{} · {}:{} · {} · {}: {}",
                                d.id,
                                d.path,
                                d.line,
                                if d.approved { "approved" } else { "draft" },
                                d.agent.as_deref().unwrap_or("you"),
                                d.body
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "edit_draft" => {
                self.edit_draft(id()?, &text("body"), Some(agent))?;
                "Changed. It waits for approval again.".into()
            }
            "drop_draft" => {
                let id = id()?;
                self.draft_request(Request::DropDraft { draft: id }, Some(agent))
                    .await?;
                "Dropped.".into()
            }
            "set_review" => {
                let verdict = match text("verdict").as_str() {
                    "approve" => ReviewVerdict::Approve,
                    "request_changes" => ReviewVerdict::RequestChanges,
                    _ => ReviewVerdict::Comment,
                };
                self.draft_request(
                    Request::SetReviewVerdict {
                        thread,
                        verdict,
                        summary: text("summary"),
                    },
                    Some(agent),
                )
                .await?;
                "Set. It goes once approved.".into()
            }
            "send_review" => {
                self.send_review(thread).await?;
                "Sent.".into()
            }
            "approve_draft" => {
                if !self.ai_approval() {
                    return Err(ONLY_YOU_APPROVE.into());
                }
                let id = id()?;
                self.draft_request(
                    Request::ApproveDraft {
                        draft: id,
                        approved: true,
                        seen: None,
                    },
                    Some(agent),
                )
                .await?;
                "Approved.".into()
            }
            other => return Err(format!("No review tool {other}.")),
        };
        json(said)
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_draft(
        &self,
        thread: ThreadId,
        repo: String,
        path: String,
        line: u32,
        side: Side,
        reply_to: Option<String>,
        body: String,
        agent: Option<String>,
    ) -> Result<DraftId, String> {
        let review = self.review_of(thread)?;
        let body = body.trim().to_string();
        if body.is_empty() {
            return Err("Write the comment first.".into());
        }
        let path = in_repo(&repo, &path).to_string();
        // A reply goes to its thread on GitHub, wherever that is now.
        if reply_to.is_none() {
            let changes = self.review_diff(thread, &review).await?;
            let shown = if repo.is_empty() {
                path.clone()
            } else {
                format!("{repo}/{path}")
            };
            if !lines_in_patch(&changes.patch, &shown).contains(&(side, line)) {
                return Err(format!(
                    "That line isn't part of #{}'s changes.",
                    review.number
                ));
            }
        }
        let now = now_ms();
        let draft = ReviewDraft {
            id: DraftId::new(),
            thread,
            repo,
            path,
            line,
            side,
            reply_to,
            body,
            agent,
            approved: false,
            changed_by_agent: false,
            head_sha: review.head_sha.clone(),
            outdated: false,
            created_at: now,
            updated_at: now,
        };
        self.save_draft(&draft)?;
        Ok(draft.id)
    }

    fn edit_draft(&self, id: DraftId, body: &str, agent: Option<String>) -> Reply {
        let mut d = self.draft_of(id)?;
        let body = body.trim();
        if body.is_empty() {
            return Err("Write the comment first.".into());
        }
        // Saving a draft from an older commit again, even unchanged, puts
        // it on the commit the review is at now.
        let head = self.review_of(d.thread)?.head_sha;
        let moved = d.head_sha != head;
        if body == d.body && !moved {
            return Ok(serde_json::Value::Null);
        }
        // An agent changing what you approved says so.
        d.changed_by_agent = agent.is_some() && (d.approved || d.changed_by_agent);
        d.approved = false;
        d.body = body.to_string();
        d.head_sha = head;
        d.outdated = false;
        d.updated_at = now_ms();
        self.save_draft(&d)
    }

    fn review_of(&self, thread: ThreadId) -> Result<ThreadReview, String> {
        self.db()
            .store
            .thread_review(thread)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "This thread reviews no pull request.".into())
    }

    fn draft_of(&self, id: DraftId) -> Result<ReviewDraft, String> {
        self.db()
            .store
            .draft(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "That draft is gone.".into())
    }

    fn verdict_of(&self, thread: ThreadId) -> ReviewVerdictDraft {
        self.db()
            .store
            .verdict_draft(thread)
            .ok()
            .flatten()
            .unwrap_or(ReviewVerdictDraft {
                thread,
                verdict: ReviewVerdict::Comment,
                summary: String::new(),
                approved: false,
                auto_send: false,
                updated_at: 0,
            })
    }

    fn save_draft(&self, d: &ReviewDraft) -> Reply {
        self.db().store.upsert_draft(d).map_err(|e| e.to_string())?;
        self.drafts_changed(d.thread)
    }

    fn save_verdict(&self, v: &ReviewVerdictDraft) -> Reply {
        self.db()
            .store
            .set_verdict_draft(v)
            .map_err(|e| e.to_string())?;
        self.drafts_changed(v.thread)
    }

    /// Tells every client the thread's drafts and verdict as they are.
    pub(crate) fn drafts_changed(&self, thread: ThreadId) -> Reply {
        let mut db = self.db();
        let drafts = db.store.drafts(thread).map_err(|e| e.to_string())?;
        let verdict = db.store.verdict_draft(thread).map_err(|e| e.to_string())?;
        let auto = verdict.as_ref().is_some_and(|v| v.auto_send) && ready(&drafts, &verdict);
        self.publish_global(
            &mut db,
            ServerMsg::DraftsChanged {
                thread,
                drafts,
                verdict,
            },
        );
        drop(db);
        // Everything approved, and it may go by itself: it goes.
        if auto {
            let svc = self.clone();
            tokio::spawn(async move {
                if let Err(why) = svc.send_review(thread).await {
                    svc.note(thread, &format!("Couldn't send the review: {why}"));
                }
            });
        }
        Ok(serde_json::Value::Null)
    }

    /// Sends the approved drafts, verdict and summary of `thread` as one
    /// review on GitHub: all of it, or nothing.
    pub(crate) async fn send_review(&self, thread: ThreadId) -> Result<(), String> {
        {
            let mut sending = self.pr_state().sending.lock().unwrap();
            if !sending.insert(thread) {
                return Err("The review is being sent.".into());
            }
        }
        let result = self.send_review_now(thread).await;
        self.pr_state().sending.lock().unwrap().remove(&thread);
        result
    }

    async fn send_review_now(&self, thread: ThreadId) -> Result<(), String> {
        let review = self.review_of(thread)?;
        let drafts = self.db().store.drafts(thread).map_err(|e| e.to_string())?;
        let v = self.verdict_of(thread);
        let go: Vec<ReviewDraft> = drafts.into_iter().filter(|d| d.approved).collect();
        let says = v.verdict != ReviewVerdict::Comment || !v.summary.is_empty();
        if says && !v.approved {
            return Err("Approve the verdict and summary first.".into());
        }
        if go.is_empty() && !says {
            return Err("Nothing approved to send.".into());
        }
        let n = review.number;
        // A line number means something only on the commit it was read on.
        let old = go
            .iter()
            .filter(|d| d.reply_to.is_none() && d.head_sha != review.head_sha)
            .count();
        if old > 0 {
            let drafts = if old == 1 {
                "1 draft was".to_string()
            } else {
                format!("{old} drafts were")
            };
            return Err(format!(
                "{drafts} written on an older commit of #{n}. Read it again and save it, or drop it."
            ));
        }
        let (pr, src) = self.pr_for_gh(thread, &review.repo).await?;
        let (owner, name) = crate::pr_threads::owner_name(&pr.url)
            .ok_or_else(|| format!("Can't tell which repo #{n} is in."))?;
        let gh = self.gh();
        // What GitHub has now: its head, and who opened it.
        let details = gh.view(&src, n).await.map_err(|e| e.to_string())?;
        if !details.head_sha.is_empty() && details.head_sha != review.head_sha {
            return Err(format!(
                "#{n} has new commits. Update to latest, then send."
            ));
        }
        let viewer = self.gh_viewer().await;
        if v.verdict != ReviewVerdict::Comment && !viewer.is_empty() && viewer == details.author {
            return Err("You can't approve or request changes on your own pull request. Send it as a comment.".into());
        }
        let pending = gh
            .graphql(
                &src,
                PENDING,
                &[("owner", owner), ("name", name), ("number", n.to_string())],
            )
            .await
            .map_err(|e| e.to_string())?;
        let pr_node = &pending["data"]["repository"]["pullRequest"];
        if pr_node["reviews"]["nodes"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
        {
            return Err(format!(
                "You have a review in progress on #{n} on GitHub. Submit or discard it there first."
            ));
        }
        let pr_id = pr_node["id"].as_str().unwrap_or_default().to_string();
        // One pending review with the new comments, the replies, then the
        // verdict. Any step failing takes it all back.
        let threads: Vec<serde_json::Value> = go
            .iter()
            .filter(|d| d.reply_to.is_none())
            .map(|d| {
                serde_json::json!({
                    "path": d.path,
                    "line": d.line,
                    "side": match d.side { Side::Right => "RIGHT", Side::Left => "LEFT" },
                    "body": d.body,
                })
            })
            .collect();
        let made = gh
            .graphql_body(
                &src,
                &serde_json::json!({
                    "query": ADD_REVIEW,
                    "variables": { "input": {
                        "pullRequestId": pr_id,
                        "commitOID": review.head_sha,
                        "threads": threads,
                    }},
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let review_id = made["data"]["addPullRequestReview"]["pullRequestReview"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if review_id.is_empty() {
            return Err("GitHub didn't make the review.".into());
        }
        let rest = async {
            for d in go.iter().filter(|d| d.reply_to.is_some()) {
                gh.graphql_body(
                    &src,
                    &serde_json::json!({
                        "query": REPLY,
                        "variables": { "input": {
                            "pullRequestReviewId": review_id,
                            "pullRequestReviewThreadId": d.reply_to,
                            "body": d.body,
                        }},
                    }),
                )
                .await?;
            }
            gh.graphql_body(
                &src,
                &serde_json::json!({
                    "query": SUBMIT,
                    "variables": { "input": {
                        "pullRequestReviewId": review_id,
                        "event": match v.verdict {
                            ReviewVerdict::Approve => "APPROVE",
                            ReviewVerdict::RequestChanges => "REQUEST_CHANGES",
                            ReviewVerdict::Comment => "COMMENT",
                        },
                        "body": v.summary,
                    }},
                }),
            )
            .await
        }
        .await;
        if let Err(e) = rest {
            let _ = gh
                .graphql_body(
                    &src,
                    &serde_json::json!({
                        "query": DELETE,
                        "variables": { "input": { "pullRequestReviewId": review_id }},
                    }),
                )
                .await;
            return Err(e.to_string());
        }
        // What went is done with in Crew.
        {
            let db = self.db();
            for d in &go {
                // A draft changed while it was sent stays, as its new text.
                let now_saved = db.store.draft(d.id).map_err(|e| e.to_string())?;
                if now_saved.is_some_and(|n| n.updated_at == d.updated_at) {
                    db.store.delete_draft(d.id).map_err(|e| e.to_string())?;
                }
            }
            let verdict_now = db.store.verdict_draft(thread).map_err(|e| e.to_string())?;
            let unchanged = verdict_now.is_none_or(|now| now.updated_at == v.updated_at);
            if (v.approved || says) && unchanged {
                let left = ReviewVerdictDraft {
                    verdict: ReviewVerdict::Comment,
                    summary: String::new(),
                    approved: false,
                    updated_at: now_ms(),
                    ..v.clone()
                };
                db.store
                    .set_verdict_draft(&left)
                    .map_err(|e| e.to_string())?;
            }
        }
        self.drafts_changed(thread)?;
        let word = match v.verdict {
            ReviewVerdict::Approve => "approved",
            ReviewVerdict::RequestChanges => "changes requested",
            ReviewVerdict::Comment => "comment",
        };
        let k = go.len();
        let comments = if k == 1 {
            "1 comment".to_string()
        } else {
            format!("{k} comments")
        };
        self.note(
            thread,
            &format!("You sent a review of #{n} on GitHub: {word}, {comments}."),
        );
        Ok(())
    }
}

/// Whether everything there is to approve is approved, and there is
/// something to send.
fn ready(drafts: &[ReviewDraft], verdict: &Option<ReviewVerdictDraft>) -> bool {
    let says = verdict
        .as_ref()
        .is_some_and(|v| v.verdict != ReviewVerdict::Comment || !v.summary.is_empty());
    let verdict_ok = !says || verdict.as_ref().is_some_and(|v| v.approved);
    (says || !drafts.is_empty()) && verdict_ok && drafts.iter().all(|d| d.approved)
}

/// Whether you have a review in progress on the pull request: GitHub
/// shows a pending review only to who wrote it.
const PENDING: &str = "query pendingReviews($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { id reviews(first: 1, states: [PENDING]) { nodes { id } } } } }";
const ADD_REVIEW: &str = "mutation addPullRequestReview($input: AddPullRequestReviewInput!) { addPullRequestReview(input: $input) { pullRequestReview { id } } }";
const REPLY: &str = "mutation addPullRequestReviewThreadReply($input: AddPullRequestReviewThreadReplyInput!) { addPullRequestReviewThreadReply(input: $input) { comment { id } } }";
const SUBMIT: &str = "mutation submitPullRequestReview($input: SubmitPullRequestReviewInput!) { submitPullRequestReview(input: $input) { pullRequestReview { id } } }";
const DELETE: &str = "mutation deletePullRequestReview($input: DeletePullRequestReviewInput!) { deletePullRequestReview(input: $input) { pullRequestReview { id } } }";

/// The lines of `path` a comment may be put on in `patch`: what was added
/// on the new side, what was removed on the old side, and the unchanged
/// lines shown around them on both.
/// `path` inside the repo `repo` of a folder review: the app names files
/// as the folder shows them, `<repo>/<path>`, GitHub and agents as the
/// repo does.
fn in_repo<'a>(repo: &str, path: &'a str) -> &'a str {
    if repo.is_empty() {
        return path;
    }
    path.strip_prefix(repo)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

pub(crate) fn lines_in_patch(patch: &str, path: &str) -> HashSet<(Side, u32)> {
    let mut lines = HashSet::new();
    let header = format!("diff --git a/{path} b/{path}");
    let mut inside = false;
    // `---` and `+++` are the file's names only before its first hunk.
    let mut in_hunk = false;
    let (mut old, mut new) = (0u32, 0u32);
    for l in patch.lines() {
        if l.starts_with("diff --git ") {
            inside = l == header;
            in_hunk = false;
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(rest) = l.strip_prefix("@@ ") {
            // "@@ -12,3 +14,5 @@"
            let mut parts = rest.split_whitespace();
            let start = |p: Option<&str>| {
                p.and_then(|p| p[1..].split(',').next()?.parse::<u32>().ok())
                    .unwrap_or(0)
            };
            old = start(parts.next());
            new = start(parts.next());
            in_hunk = true;
            continue;
        }
        if !in_hunk || l.starts_with('\\') {
            continue;
        }
        match l.chars().next() {
            Some('+') => {
                lines.insert((Side::Right, new));
                new += 1;
            }
            Some('-') => {
                lines.insert((Side::Left, old));
                old += 1;
            }
            Some(' ') => {
                lines.insert((Side::Right, new));
                lines.insert((Side::Left, old));
                old += 1;
                new += 1;
            }
            _ => {}
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_a_comment_may_be_put_on() {
        let patch = "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -10,3 +10,3 @@ fn x\n a\n-b\n+c\n d\ndiff --git a/y.rs b/y.rs\n@@ -0,0 +1 @@\n+y\n";
        let x = lines_in_patch(patch, "x.rs");
        assert!(x.contains(&(Side::Right, 10)) && x.contains(&(Side::Left, 10)));
        assert!(x.contains(&(Side::Left, 11)), "the removed line");
        assert!(x.contains(&(Side::Right, 11)), "the added line");
        assert!(x.contains(&(Side::Right, 12)) && x.contains(&(Side::Left, 12)));
        assert!(!x.contains(&(Side::Right, 13)));
        assert_eq!(
            lines_in_patch(patch, "y.rs"),
            HashSet::from([(Side::Right, 1)])
        );
    }

    #[test]
    fn a_folders_path_is_read_inside_its_repo() {
        assert_eq!(in_repo("api", "api/src/x.rs"), "src/x.rs");
        assert_eq!(in_repo("api", "src/x.rs"), "src/x.rs");
        assert_eq!(in_repo("", "src/x.rs"), "src/x.rs");
        assert_eq!(in_repo("api", "apis/x.rs"), "apis/x.rs");
    }

    #[test]
    fn a_line_that_looks_like_a_header_is_still_a_line() {
        // A removed SQL comment and an added `++i` inside a hunk.
        let patch = "diff --git a/q.sql b/q.sql\n--- a/q.sql\n+++ b/q.sql\n@@ -1,3 +1,3 @@\n--- old note\n+++i;\n a\n b\n";
        let q = lines_in_patch(patch, "q.sql");
        assert!(q.contains(&(Side::Left, 1)), "the removed `-- old note`");
        assert!(q.contains(&(Side::Right, 1)), "the added `++i;`");
        assert!(
            q.contains(&(Side::Right, 2)) && q.contains(&(Side::Left, 2)),
            "{q:?}"
        );
        assert!(
            q.contains(&(Side::Right, 3)) && q.contains(&(Side::Left, 3)),
            "{q:?}"
        );
        assert!(!q.contains(&(Side::Right, 4)), "{q:?}");
    }
}
