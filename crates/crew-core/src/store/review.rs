//! The pull request a review thread reviews, and the read-only checkout
//! of its code the thread's runs work in. Apart from a thread's own pull
//! request (`thread_prs`): nothing here is ever cleaned up as a thread's
//! own work.

use std::path::PathBuf;

use rusqlite::{OptionalExtension as _, Row, params};
use serde::{Deserialize, Serialize};

use super::{PrState, Result, Store, enum_text, parse_enum, uuid_col};
use crate::ids::ThreadId;

/// The pull request a thread reviews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadReview {
    pub thread: ThreadId,
    /// Relative to the project folder; empty when the project is the repo.
    #[serde(default)]
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub author: String,
    /// The branch it merges into.
    pub base: String,
    /// The branch it comes from, as GitHub names it.
    pub head_ref: String,
    /// The commit checked out.
    pub head_sha: String,
    /// The newest head GitHub knows, when it differs from `head_sha`.
    #[serde(default)]
    pub latest_sha: Option<String>,
    /// How many commits `latest_sha` has that `head_sha` doesn't.
    #[serde(default)]
    pub new_commits: u32,
    pub state: PrState,
    /// The checkout's folder.
    pub path: PathBuf,
    /// Whether `path` holds the checkout now.
    pub checked_out: bool,
    /// When GitHub was last asked about it, in Unix milliseconds.
    pub checked_at: i64,
}

const COLUMNS: &str = "thread_id, repo, number, url, title, author, base, head_ref, head_sha, latest_sha, state, path, checked_out, checked_at, new_commits";

fn read(row: &Row) -> rusqlite::Result<(ThreadReview, String)> {
    let review = ThreadReview {
        thread: ThreadId(uuid_col(row, 0)?),
        repo: row.get(1)?,
        number: row.get::<_, i64>(2)? as u64,
        url: row.get(3)?,
        title: row.get(4)?,
        author: row.get(5)?,
        base: row.get(6)?,
        head_ref: row.get(7)?,
        head_sha: row.get(8)?,
        latest_sha: row.get(9)?,
        state: PrState::Open,
        path: PathBuf::from(row.get::<_, String>(11)?),
        checked_out: row.get(12)?,
        checked_at: row.get(13)?,
        new_commits: row.get(14)?,
    };
    Ok((review, row.get(10)?))
}

fn finish((mut review, state): (ThreadReview, String)) -> Result<ThreadReview> {
    review.state = parse_enum(&state)?;
    Ok(review)
}

impl Store {
    /// Saves what a thread reviews, replacing what was saved.
    pub fn upsert_thread_review(&self, r: &ThreadReview) -> Result<()> {
        self.conn.execute(
            &format!(
                "INSERT INTO thread_reviews ({COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(thread_id) DO UPDATE SET
                     repo = excluded.repo, number = excluded.number, url = excluded.url,
                     title = excluded.title, author = excluded.author, base = excluded.base,
                     head_ref = excluded.head_ref, head_sha = excluded.head_sha,
                     latest_sha = excluded.latest_sha, state = excluded.state,
                     path = excluded.path, checked_out = excluded.checked_out,
                     checked_at = excluded.checked_at, new_commits = excluded.new_commits"
            ),
            params![
                r.thread.0.to_string(),
                r.repo,
                r.number as i64,
                r.url,
                r.title,
                r.author,
                r.base,
                r.head_ref,
                r.head_sha,
                r.latest_sha,
                enum_text(&r.state)?,
                r.path.to_string_lossy(),
                r.checked_out,
                r.checked_at,
                r.new_commits,
            ],
        )?;
        Ok(())
    }

    /// What `thread` reviews, if it is a review thread.
    pub fn thread_review(&self, thread: ThreadId) -> Result<Option<ThreadReview>> {
        let found = self
            .conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM thread_reviews WHERE thread_id = ?1"),
                [thread.0.to_string()],
                read,
            )
            .optional()?;
        found.map(finish).transpose()
    }

    /// What every review thread reviews.
    pub fn thread_reviews(&self) -> Result<Vec<ThreadReview>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM thread_reviews ORDER BY thread_id"
        ))?;
        let rows = stmt.query_map([], read)?;
        rows.map(|r| finish(r?)).collect()
    }
}
