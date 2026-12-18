//! Checks Crew ran for agents, for Activity and Usage › Savings.

use rusqlite::{Row, params};

use super::{Result, Store, uuid_col};
use crate::checks::{CheckRun, CheckRunKind, CheckState, Reading};
use crate::ids::{ProjectId, RunId, ThreadId};

const COLUMNS: &str = "SELECT id, run, thread, project, check_id, name, kind, started_at, secs, passed, \
     cached, timed_out, reading, tokens_full, tokens_summary, log, failures, total, cant_start FROM check_runs";

/// Totals over a time range, for Usage › Savings.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckSavings {
    pub checks: u64,
    pub cached: u64,
    pub tokens_full: u64,
    pub tokens_summary: u64,
    /// Agents' own shell test runs, and the tokens their output cost.
    pub shell_runs: u64,
    pub shell_tokens: u64,
    /// Pictures view_image made smaller, and the tokens that saved.
    pub images: u64,
    pub image_tokens_saved: u64,
    /// Tokens kept out of context by checks and smaller pictures.
    pub kept: u64,
}

/// Tokens a project's checks kept out of context.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProjectSaved {
    pub project: ProjectId,
    pub saved: u64,
}

/// A check's runs and the tokens they kept out, by check name.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckSaved {
    pub name: String,
    pub runs: u64,
    pub saved: u64,
}

fn reading_str(r: Reading) -> &'static str {
    match r {
        Reading::Structured => "structured",
        Reading::Text => "text",
        Reading::Basic => "basic",
    }
}

fn reading_of(s: &str) -> Reading {
    match s {
        "structured" => Reading::Structured,
        "text" => Reading::Text,
        _ => Reading::Basic,
    }
}

fn row_to_run(row: &Row) -> rusqlite::Result<(i64, CheckRun)> {
    let passed: bool = row.get(9)?;
    let timed_out: bool = row.get(11)?;
    let kind: String = row.get(6)?;
    Ok((
        row.get(0)?,
        CheckRun {
            key: String::new(),
            run: RunId(uuid_col(row, 1)?),
            thread: ThreadId(uuid_col(row, 2)?),
            project: ProjectId(uuid_col(row, 3)?),
            check_id: row.get(4)?,
            name: row.get(5)?,
            tool: String::new(),
            kind: match kind.as_str() {
                "shell" => CheckRunKind::Shell,
                "image" => CheckRunKind::Image,
                _ => CheckRunKind::Check,
            },
            started_at_ms: row.get(7)?,
            secs: row.get::<_, i64>(8)? as u64,
            state: match (passed, timed_out) {
                (_, true) => CheckState::Stopped,
                (true, _) => CheckState::Passed,
                _ => CheckState::Failed,
            },
            cached: row.get(10)?,
            timed_out,
            reading: reading_of(&row.get::<_, String>(12)?),
            tokens_full: row.get::<_, i64>(13)? as u64,
            tokens_summary: row.get::<_, i64>(14)? as u64,
            log: row.get(15)?,
            summary: String::new(),
            failures: row.get::<_, i64>(16)? as usize,
            total: row.get::<_, i64>(17)? as u64,
            cant_start: row.get(18)?,
            reminded: false,
            command: String::new(),
            filter: None,
            log_lines: 0,
            warnings: 0,
        },
    ))
}

impl Store {
    pub fn add_check_run(&self, c: &CheckRun) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO check_runs (run, thread, project, check_id, name, kind, started_at, secs, \
             passed, cached, timed_out, reading, tokens_full, tokens_summary, log, failures, total, cant_start) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                c.run.to_string(),
                c.thread.to_string(),
                c.project.to_string(),
                c.check_id,
                c.name,
                c.kind.as_str(),
                c.started_at_ms,
                c.secs as i64,
                c.state == CheckState::Passed,
                c.cached,
                c.timed_out || c.state == CheckState::Stopped,
                reading_str(c.reading),
                c.tokens_full as i64,
                c.tokens_summary as i64,
                c.log,
                c.failures as i64,
                c.total as i64,
                c.cant_start,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn check_runs_of_thread(&self, thread: ThreadId) -> Result<Vec<(i64, CheckRun)>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{COLUMNS} WHERE thread = ?1 ORDER BY id"))?;
        let rows = stmt.query_map([thread.to_string()], row_to_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest run of each check of the project, not counting shell runs
    /// or cache hits.
    pub fn last_check_runs(&self, project: ProjectId) -> Result<Vec<CheckRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "{COLUMNS} WHERE id IN (SELECT MAX(id) FROM check_runs \
             WHERE project = ?1 AND kind = 'check' AND NOT cached GROUP BY check_id)"
        ))?;
        let rows = stmt.query_map([project.to_string()], row_to_run)?;
        Ok(rows
            .map(|r| r.map(|(_, run)| run))
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn check_runs_of_project(
        &self,
        project: ProjectId,
        since_ms: i64,
    ) -> Result<Vec<(i64, CheckRun)>> {
        let mut stmt = self.conn.prepare(&format!(
            "{COLUMNS} WHERE project = ?1 AND started_at >= ?2 ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![project.to_string(), since_ms], row_to_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One query over `check_runs`: never a scan of logs.
    pub fn check_savings(
        &self,
        project: Option<ProjectId>,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<CheckSavings> {
        let project = project.map(|p| p.to_string());
        Ok(self.conn.query_row(
            "SELECT \
               COALESCE(SUM(kind = 'check'), 0), \
               COALESCE(SUM(kind = 'check' AND cached), 0), \
               COALESCE(SUM(CASE WHEN kind = 'check' THEN tokens_full END), 0), \
               COALESCE(SUM(CASE WHEN kind = 'check' THEN tokens_summary END), 0), \
               COALESCE(SUM(kind = 'shell'), 0), \
               COALESCE(SUM(CASE WHEN kind = 'shell' THEN tokens_full END), 0), \
               COALESCE(SUM(kind = 'image'), 0), \
               COALESCE(SUM(CASE WHEN kind = 'image' THEN MAX(tokens_full - tokens_summary, 0) END), 0), \
               COALESCE(SUM(CASE WHEN kind != 'shell' THEN MAX(tokens_full - tokens_summary, 0) END), 0) \
             FROM check_runs WHERE started_at >= ?1 AND started_at < ?2 \
               AND (?3 IS NULL OR project = ?3)",
            params![from_ms, to_ms, project],
            |row| {
                Ok(CheckSavings {
                    checks: row.get::<_, i64>(0)? as u64,
                    cached: row.get::<_, i64>(1)? as u64,
                    tokens_full: row.get::<_, i64>(2)? as u64,
                    tokens_summary: row.get::<_, i64>(3)? as u64,
                    shell_runs: row.get::<_, i64>(4)? as u64,
                    shell_tokens: row.get::<_, i64>(5)? as u64,
                    images: row.get::<_, i64>(6)? as u64,
                    image_tokens_saved: row.get::<_, i64>(7)? as u64,
                    kept: row.get::<_, i64>(8)? as u64,
                })
            },
        )?)
    }

    /// Tokens kept out by each project's checks in the range, most first.
    pub fn savings_by_project(&self, from_ms: i64, to_ms: i64) -> Result<Vec<ProjectSaved>> {
        let mut stmt = self.conn.prepare(
            "SELECT project, SUM(MAX(tokens_full - tokens_summary, 0)) AS saved FROM check_runs \
             WHERE kind != 'shell' AND started_at >= ?1 AND started_at < ?2 \
             GROUP BY project ORDER BY saved DESC",
        )?;
        let rows = stmt.query_map(params![from_ms, to_ms], |row| {
            Ok(ProjectSaved {
                project: ProjectId(uuid_col(row, 0)?),
                saved: row.get::<_, i64>(1)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Runs and tokens kept out per check name in the range, most saved first.
    pub fn savings_by_check(&self, from_ms: i64, to_ms: i64) -> Result<Vec<CheckSaved>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, COUNT(*), SUM(MAX(tokens_full - tokens_summary, 0)) AS saved \
             FROM check_runs WHERE kind = 'check' AND started_at >= ?1 AND started_at < ?2 \
             GROUP BY name ORDER BY saved DESC",
        )?;
        let rows = stmt.query_map(params![from_ms, to_ms], |row| {
            Ok(CheckSaved {
                name: row.get(0)?,
                runs: row.get::<_, i64>(1)? as u64,
                saved: row.get::<_, i64>(2)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
