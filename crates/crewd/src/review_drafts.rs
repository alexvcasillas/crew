//! A review's drafts: comments and replies on a reviewed pull request,
//! its verdict and summary, approved one by one before they go to GitHub
//! as one review.

use std::collections::HashSet;

use crew_core::ids::{DraftId, ThreadId};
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
            Request::ApproveDraft { draft, approved } => {
                let mut d = self.draft_of(draft)?;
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
            Request::SendReview { .. } => Err("Not yet.".into()),
            _ => unreachable!("not a draft request"),
        }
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
        if body == d.body {
            return Ok(serde_json::Value::Null);
        }
        // An agent changing what you approved says so.
        d.changed_by_agent = agent.is_some() && (d.approved || d.changed_by_agent);
        d.approved = false;
        d.body = body.to_string();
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
        self.publish_global(
            &mut db,
            ServerMsg::DraftsChanged {
                thread,
                drafts,
                verdict,
            },
        );
        Ok(serde_json::Value::Null)
    }
}

/// The lines of `path` a comment may be put on in `patch`: what was added
/// on the new side, what was removed on the old side, and the unchanged
/// lines shown around them on both.
pub(crate) fn lines_in_patch(patch: &str, path: &str) -> HashSet<(Side, u32)> {
    let mut lines = HashSet::new();
    let header = format!("diff --git a/{path} b/{path}");
    let mut inside = false;
    let (mut old, mut new) = (0u32, 0u32);
    for l in patch.lines() {
        if l.starts_with("diff --git ") {
            inside = l == header;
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
            continue;
        }
        if l.starts_with("+++") || l.starts_with("---") || l.starts_with('\\') {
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
}
