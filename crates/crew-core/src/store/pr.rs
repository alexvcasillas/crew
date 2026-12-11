use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, enum_text, parse_enum, uuid_col};
use crate::ids::ThreadId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Cleanup {
    /// Unix ms.
    Done {
        at: i64,
    },
    Skipped {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadPr {
    pub thread: ThreadId,
    /// Empty when the worktree is the repo.
    #[serde(default)]
    pub repo: String,
    pub branch: String,
    pub number: u64,
    pub url: String,
    pub state: PrState,
    pub base: String,
    pub title: String,
    pub head_sha: String,
    /// crewd saw it open before it saw it merged.
    #[serde(default)]
    pub seen_open: bool,
    #[serde(default)]
    pub cleanup: Option<Cleanup>,
    /// Unix ms.
    pub checked_at: i64,
}

const COLUMNS: &str = "thread_id, repo, number, url, state, base, title, head_sha, seen_open, cleanup, checked_at, branch";

fn read(row: &Row) -> rusqlite::Result<(ThreadPr, String, Option<String>)> {
    let pr = ThreadPr {
        thread: ThreadId(uuid_col(row, 0)?),
        repo: row.get(1)?,
        number: row.get::<_, i64>(2)? as u64,
        url: row.get(3)?,
        state: PrState::Open,
        base: row.get(5)?,
        title: row.get(6)?,
        head_sha: row.get(7)?,
        seen_open: row.get(8)?,
        cleanup: None,
        checked_at: row.get(10)?,
        branch: row.get(11)?,
    };
    Ok((pr, row.get(4)?, row.get(9)?))
}

fn finish((mut pr, state, cleanup): (ThreadPr, String, Option<String>)) -> Result<ThreadPr> {
    pr.state = parse_enum(&state)?;
    pr.cleanup = cleanup.map(|c| serde_json::from_str(&c)).transpose()?;
    Ok(pr)
}

impl Store {
    pub fn upsert_thread_pr(&self, pr: &ThreadPr) -> Result<()> {
        let cleanup = pr.cleanup.as_ref().map(serde_json::to_string).transpose()?;
        self.conn.execute(
            &format!(
                "INSERT INTO thread_prs ({COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(thread_id, repo) DO UPDATE SET
                     number = excluded.number, url = excluded.url, state = excluded.state,
                     base = excluded.base, title = excluded.title, head_sha = excluded.head_sha,
                     seen_open = excluded.seen_open, cleanup = excluded.cleanup,
                     checked_at = excluded.checked_at, branch = excluded.branch"
            ),
            params![
                pr.thread.0.to_string(),
                pr.repo,
                pr.number as i64,
                pr.url,
                enum_text(&pr.state)?,
                pr.base,
                pr.title,
                pr.head_sha,
                pr.seen_open,
                cleanup,
                pr.checked_at,
                pr.branch,
            ],
        )?;
        Ok(())
    }

    pub fn thread_prs(&self) -> Result<Vec<ThreadPr>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM thread_prs ORDER BY thread_id, repo"
        ))?;
        let rows = stmt.query_map([], read)?;
        rows.map(|r| finish(r?)).collect()
    }

    pub fn thread_prs_of(&self, thread: ThreadId) -> Result<Vec<ThreadPr>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM thread_prs WHERE thread_id = ?1 ORDER BY repo"
        ))?;
        let rows = stmt.query_map([thread.0.to_string()], read)?;
        rows.map(|r| finish(r?)).collect()
    }

    pub fn auto_cleanup(&self) -> Result<bool> {
        Ok(self.setting("pr_auto_cleanup")?.as_deref() != Some("off"))
    }

    pub fn set_auto_cleanup(&self, on: bool) -> Result<()> {
        self.set_setting("pr_auto_cleanup", if on { "on" } else { "off" })
    }

    pub fn control(&self) -> Result<bool> {
        Ok(self.setting("mcp_control")?.as_deref() == Some("on"))
    }

    pub fn set_control(&self, on: bool) -> Result<()> {
        self.set_setting("mcp_control", if on { "on" } else { "off" })
    }
}
