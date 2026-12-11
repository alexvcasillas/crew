//! A review's drafts: line comments and replies waiting in Crew to go to
//! GitHub as one review, and the review's verdict and summary.

use rusqlite::{OptionalExtension as _, Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, enum_text, parse_enum, uuid_col};
use crate::ids::{DraftId, ThreadId};

/// Which side of a diff a line is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// The new code.
    #[default]
    Right,
    /// The old code: a removed line.
    Left,
}

/// What a review says of a pull request as a whole.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    #[default]
    Comment,
}

/// A comment on a line of a reviewed pull request, or a reply to one of
/// its threads on GitHub, not sent yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDraft {
    pub id: DraftId,
    pub thread: ThreadId,
    /// Relative to the project folder; empty when the project is the repo.
    #[serde(default)]
    pub repo: String,
    /// Path in the repo.
    pub path: String,
    pub line: u32,
    pub side: Side,
    /// GitHub's id of the thread this replies to; None for a new comment.
    #[serde(default)]
    pub reply_to: Option<String>,
    pub body: String,
    /// The agent that wrote it; None when you did.
    #[serde(default)]
    pub agent: Option<String>,
    pub approved: bool,
    /// An agent changed it after it was approved.
    #[serde(default)]
    pub changed_by_agent: bool,
    /// The pull request's head it was written against.
    pub head_sha: String,
    /// Its line is no longer in the pull request's diff.
    #[serde(default)]
    pub outdated: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A review's verdict and summary, and whether it goes by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewVerdictDraft {
    pub thread: ThreadId,
    pub verdict: ReviewVerdict,
    #[serde(default)]
    pub summary: String,
    pub approved: bool,
    /// Sent as soon as everything is approved.
    #[serde(default)]
    pub auto_send: bool,
    pub updated_at: i64,
}

const DRAFT_COLUMNS: &str = "id, thread_id, repo, path, line, side, reply_to, body, agent, approved, changed_by_agent, head_sha, outdated, created_at, updated_at";

fn read_draft(row: &Row) -> rusqlite::Result<(ReviewDraft, String)> {
    let draft = ReviewDraft {
        id: DraftId(uuid_col(row, 0)?),
        thread: ThreadId(uuid_col(row, 1)?),
        repo: row.get(2)?,
        path: row.get(3)?,
        line: row.get(4)?,
        side: Side::Right,
        reply_to: row.get(6)?,
        body: row.get(7)?,
        agent: row.get(8)?,
        approved: row.get(9)?,
        changed_by_agent: row.get(10)?,
        head_sha: row.get(11)?,
        outdated: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    };
    Ok((draft, row.get(5)?))
}

fn finish((mut draft, side): (ReviewDraft, String)) -> Result<ReviewDraft> {
    draft.side = parse_enum(&side)?;
    Ok(draft)
}

impl Store {
    /// Saves a draft, replacing one with its id.
    pub fn upsert_draft(&self, d: &ReviewDraft) -> Result<()> {
        self.conn.execute(
            &format!(
                "INSERT OR REPLACE INTO review_drafts ({DRAFT_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"
            ),
            params![
                d.id.0.to_string(),
                d.thread.0.to_string(),
                d.repo,
                d.path,
                d.line,
                enum_text(&d.side)?,
                d.reply_to,
                d.body,
                d.agent,
                d.approved,
                d.changed_by_agent,
                d.head_sha,
                d.outdated,
                d.created_at,
                d.updated_at,
            ],
        )?;
        Ok(())
    }

    /// A thread's drafts, oldest first.
    pub fn drafts(&self, thread: ThreadId) -> Result<Vec<ReviewDraft>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DRAFT_COLUMNS} FROM review_drafts WHERE thread_id = ?1
             ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([thread.0.to_string()], read_draft)?;
        rows.map(|r| finish(r?)).collect()
    }

    /// One draft, by its id.
    pub fn draft(&self, id: DraftId) -> Result<Option<ReviewDraft>> {
        self.conn
            .query_row(
                &format!("SELECT {DRAFT_COLUMNS} FROM review_drafts WHERE id = ?1"),
                [id.0.to_string()],
                read_draft,
            )
            .optional()?
            .map(finish)
            .transpose()
    }

    pub fn delete_draft(&self, id: DraftId) -> Result<()> {
        self.conn.execute(
            "DELETE FROM review_drafts WHERE id = ?1",
            [id.0.to_string()],
        )?;
        Ok(())
    }

    /// Saves a thread's verdict and summary.
    pub fn set_verdict_draft(&self, v: &ReviewVerdictDraft) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO review_verdicts
             (thread_id, verdict, summary, approved, auto_send, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                v.thread.0.to_string(),
                enum_text(&v.verdict)?,
                v.summary,
                v.approved,
                v.auto_send,
                v.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn verdict_draft(&self, thread: ThreadId) -> Result<Option<ReviewVerdictDraft>> {
        let row = self
            .conn
            .query_row(
                "SELECT verdict, summary, approved, auto_send, updated_at
                 FROM review_verdicts WHERE thread_id = ?1",
                [thread.0.to_string()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, bool>(2)?,
                        r.get::<_, bool>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(verdict, summary, approved, auto_send, updated_at)| {
            Ok(ReviewVerdictDraft {
                thread,
                verdict: parse_enum(&verdict)?,
                summary,
                approved,
                auto_send,
                updated_at,
            })
        })
        .transpose()
    }

    /// Every thread's drafts, oldest first.
    pub fn all_drafts(&self) -> Result<Vec<ReviewDraft>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DRAFT_COLUMNS} FROM review_drafts ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([], read_draft)?;
        rows.map(|r| finish(r?)).collect()
    }

    /// Every thread's verdict and summary.
    pub fn all_verdict_drafts(&self) -> Result<Vec<ReviewVerdictDraft>> {
        let mut stmt = self.conn.prepare("SELECT thread_id FROM review_verdicts")?;
        let threads: Vec<ThreadId> = stmt
            .query_map([], |r| Ok(ThreadId(uuid_col(r, 0)?)))?
            .collect::<rusqlite::Result<_>>()?;
        threads
            .into_iter()
            .filter_map(|t| self.verdict_draft(t).transpose())
            .collect()
    }

    /// Whether AI may approve review drafts. Off unless turned on.
    pub fn ai_approval(&self) -> Result<bool> {
        Ok(self.setting("ai_approval")?.as_deref() == Some("on"))
    }

    pub fn set_ai_approval(&self, on: bool) -> Result<()> {
        self.set_setting("ai_approval", if on { "on" } else { "off" })
    }

    /// Drops a thread's drafts and its verdict: after they were sent.
    pub fn clear_review_drafts(&self, thread: ThreadId) -> Result<()> {
        let id = thread.0.to_string();
        self.conn
            .execute("DELETE FROM review_drafts WHERE thread_id = ?1", [&id])?;
        self.conn
            .execute("DELETE FROM review_verdicts WHERE thread_id = ?1", [&id])?;
        Ok(())
    }
}
