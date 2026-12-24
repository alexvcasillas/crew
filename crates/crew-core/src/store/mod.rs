mod approval;
mod ask;
mod check_run;
mod draft;
mod job;
mod library;
mod packed;
#[cfg(test)]
mod packed_tests;
mod pr;
mod review;
mod usage;
mod usage_crew;
mod usage_summary;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agent::{AgentSpec, AgentTools, Runtime};
use crate::attachment::{Attachment, AttachmentKind};
use crate::event::{Event, RunStatus, Spend};
use crate::ids::{
    AgentId, ApprovalId, AskId, AttachmentId, ChannelId, JobId, MessageId, ProjectId, RunId,
    ThreadId,
};
use crate::policy::HandoffPolicy;
use crate::project_kind::{ProjectKind, WorkMode};

pub use approval::{
    ApprovalKind, ApprovalStatus, OUTSIDE_SANDBOX, StoredApproval, another_way_text, blocked_text,
    blocked_text_for, handoff_ask_text, paused_text, permission_text, short_ask, short_input,
    stopped_text, stopper, stopper_name,
};
pub use check_run::{CheckSaved, CheckSavings, ProjectSaved};
pub use draft::{ReviewDraft, ReviewVerdict, ReviewVerdictDraft, Side};
pub use job::{JobPatch, Missed, NewJob, OnAsk, StoredJob, Tell};
pub use library::{LibraryItem, StoredTeam};
pub use packed::{EventRows, PackedRun, Space};
pub use pr::{Cleanup, PrState, PrWatch, ThreadPr};
pub use review::ThreadReview;
pub use usage::{FileStat, ScanProgress, UsageChunk, UsageFile};

const SCHEMA: &str = include_str!("schema.sql");
pub const REMOVED: &str = "That project was removed.";
pub const ARCHIVED: &str = "That channel is archived.";
const SCHEMA_VERSION: i64 = 34;
/// `MIGRATIONS[n]` moves a database from version `n + 1` to `n + 2`.
const MIGRATIONS: &[&str] = &[
    include_str!("migrate_v2.sql"),
    include_str!("migrate_v3.sql"),
    include_str!("migrate_v4.sql"),
    include_str!("migrate_v5.sql"),
    include_str!("migrate_v6.sql"),
    include_str!("migrate_v7.sql"),
    include_str!("migrate_v8.sql"),
    include_str!("migrate_v9.sql"),
    include_str!("migrate_v10.sql"),
    include_str!("migrate_v11.sql"),
    include_str!("migrate_v12.sql"),
    include_str!("migrate_v13.sql"),
    include_str!("migrate_v14.sql"),
    include_str!("migrate_v15.sql"),
    include_str!("migrate_v16.sql"),
    include_str!("migrate_v17.sql"),
    include_str!("migrate_v18.sql"),
    include_str!("migrate_v19.sql"),
    include_str!("migrate_v20.sql"),
    include_str!("migrate_v21.sql"),
    include_str!("migrate_v22.sql"),
    include_str!("migrate_v23.sql"),
    include_str!("migrate_v24.sql"),
    include_str!("migrate_v25.sql"),
    include_str!("migrate_v26.sql"),
    include_str!("migrate_v27.sql"),
    include_str!("migrate_v28.sql"),
    include_str!("migrate_v29.sql"),
    include_str!("migrate_v30.sql"),
    include_str!("migrate_v31.sql"),
    include_str!("migrate_v32.sql"),
    include_str!("migrate_v33.sql"),
    include_str!("migrate_v34.sql"),
];

/// How agent runs and everything they start are scheduled next to the user's own apps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPriority {
    /// 10 more than crewd's own nice value, and Cargo builds capped at half the cores.
    #[default]
    Lower,
    Normal,
    /// The macOS background tier: throttled CPU and disk.
    Background,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleMode {
    #[default]
    Generated,
    FirstLine,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleModel {
    #[default]
    Haiku,
    Sonnet,
    CodexCheapest,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TitleSettings {
    pub mode: TitleMode,
    pub model: TitleModel,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    #[default]
    FirstLine,
    Generating,
    Generated,
    User,
}

impl TitleSource {
    fn parse(raw: &str) -> TitleSource {
        match raw {
            "generating" => TitleSource::Generating,
            "generated" => TitleSource::Generated,
            "user" => TitleSource::User,
            _ => TitleSource::FirstLine,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Agents that may run at once, 1 to 8.
    pub max_runs: u32,
    pub paused: bool,
    /// The handoff policy when nothing narrower sets one. Only `AskFirst`
    /// and `Budget` are valid here.
    pub handoff_policy: HandoffPolicy,
    /// Handoffs per thread when nothing narrower sets a budget, 1 to 10.
    pub handoff_budget: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_runs: 2,
            paused: false,
            handoff_policy: HandoffPolicy::AskFirst,
            handoff_budget: 3,
        }
    }
}

impl Limits {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if !(1..=8).contains(&self.max_runs) {
            return Err("Choose between 1 and 8 agents at once.".into());
        }
        if !(1..=10).contains(&self.handoff_budget) {
            return Err("Choose between 1 and 10 handoffs.".into());
        }
        if self.handoff_policy == HandoffPolicy::PerAgent {
            return Err("Choose Ask first or Run with budget.".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeUsage {
    pub runtime: Runtime,
    pub runs: u32,
    pub total_ms: i64,
    /// The tokens those runs spent. A live run counts once it reports.
    #[serde(default)]
    pub spend: Spend,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("an agent named {0:?} already exists")]
    DuplicateAgentName(String),
    #[error("{0}")]
    Invalid(String),
    #[error("This database was written by a newer Crew.")]
    NewerSchema,
    #[error("Upgrading the database left broken references. It was left as it was.")]
    BrokenMigration,
    #[error("The saved events of run {run} can't be read: {reason}")]
    PackedEvents { run: RunId, reason: String },
    #[error("The packed events of run {0} differ from its rows. They were left as they were.")]
    PackMismatch(RunId),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Who wrote a message. On the wire: `{"kind":"you"}`,
/// `{"kind":"agent","id":"<uuid>"}` or `{"kind":"system"}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Author {
    You,
    Agent(AgentId),
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredMessage {
    pub id: MessageId,
    pub thread: ThreadId,
    pub author: Author,
    pub body: String,
    /// Unix milliseconds.
    pub created_at: i64,
    #[serde(default)]
    pub run: Option<RunId>,
    #[serde(default)]
    pub approval: Option<ApprovalId>,
    /// An agent reply a job's run marked as nothing to report. Pruned
    /// after a while; the run stays.
    #[serde(default)]
    pub quiet: bool,
    #[serde(default)]
    pub job_message: bool,
    /// Changed while its run was queued.
    #[serde(default)]
    pub edited: bool,
    /// The ask of another project this line shows.
    #[serde(default)]
    pub ask: Option<AskId>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

/// Deleted agents stay, so their past messages and runs can still name them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredAgent {
    pub id: AgentId,
    pub spec: AgentSpec,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Unix milliseconds, set once the agent was deleted.
    pub deleted_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredProject {
    pub id: ProjectId,
    pub name: String,
    pub root: PathBuf,
    pub main_branch: String,
    /// Unix milliseconds.
    pub created_at: i64,
    pub setup_command: Option<String>,
    pub copy_files: Vec<String>,
    #[serde(default)]
    pub kind: ProjectKind,
    #[serde(default)]
    pub work_mode: WorkMode,
    /// Unix ms; `None` when it isn't pinned.
    #[serde(default)]
    pub pinned_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredChannel {
    pub id: ChannelId,
    pub project: ProjectId,
    pub name: String,
    /// Unix milliseconds.
    pub created_at: i64,
    pub handoff_policy: Option<HandoffPolicy>,
    pub handoff_budget: Option<u32>,
    #[serde(default)]
    pub description: String,
    /// Unix milliseconds.
    #[serde(default)]
    pub archived_at: Option<i64>,
    /// The channel's agent list is its own, even when empty. Otherwise an empty list means everyone.
    #[serde(default)]
    pub own_agents: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub base: String,
    #[serde(default)]
    pub ready: bool,
    /// For a folder of repos: one worktree per repo at the same path
    /// inside `path`, each on `branch`. Empty when `path` is the worktree.
    #[serde(default)]
    pub repos: Vec<RepoWorktree>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoWorktree {
    pub repo: String,
    pub base: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredThread {
    pub id: ThreadId,
    pub channel: ChannelId,
    pub title: String,
    /// Unix milliseconds.
    pub created_at: i64,
    pub worktree: Option<ThreadWorktree>,
    pub handoff_policy: Option<HandoffPolicy>,
    pub handoff_budget: Option<u32>,
    pub handoffs_used: u32,
    /// Unix milliseconds, set while the thread is archived.
    #[serde(default)]
    pub archived_at: Option<i64>,
    #[serde(default)]
    pub title_source: TitleSource,
    #[serde(default)]
    pub fresh_starts: Vec<FreshStart>,
    #[serde(default)]
    pub origin: Option<Box<ThreadOrigin>>,
    /// The other project's ask that opened it.
    #[serde(default)]
    pub ask: Option<AskId>,
}

/// The agent's reply a thread was started from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadOrigin {
    pub message: MessageId,
    pub thread: ThreadId,
    pub agent: AgentId,
    /// When the reply came, in Unix milliseconds. Outlives a pruned reply.
    pub at: i64,
    pub files: OriginFiles,
    /// The repos whose files are pinned until the worktree is made, with the original's base.
    #[serde(default)]
    pub pins: Vec<RepoWorktree>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginFiles {
    /// As they were at the reply. The repos in `gone` start from the main branch.
    Then { changed: u32, gone: Vec<String> },
    /// `lost` when there were files then and they are gone.
    Main { lost: bool },
    /// The project folder, where both threads work.
    Shared,
}

impl StoredThread {
    /// The `ord` of the agent's last run before it was told to start fresh here.
    pub fn fresh_after(&self, agent: AgentId) -> Option<i64> {
        self.fresh_starts
            .iter()
            .find(|f| f.agent == agent)
            .map(|f| f.after)
    }
}

/// The agent's runs up to `after` are never resumed in the thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshStart {
    pub agent: AgentId,
    pub after: i64,
}

/// What the first call of a new session read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartingContext {
    /// Unix milliseconds.
    pub started_at: i64,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThreadActivity {
    pub thread: ThreadId,
    /// Messages from you and from agents. System notes don't count.
    pub messages: u32,
    /// Unix milliseconds of the newest message of any kind.
    pub last_message_at: Option<i64>,
    pub latest_agent: Option<String>,
    pub first_you: Option<String>,
    pub needs_you: bool,
    pub pending_ask: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredRun {
    pub id: RunId,
    pub thread: ThreadId,
    pub agent: AgentId,
    pub session_id: String,
    pub status: RunStatus,
    /// Unix milliseconds.
    pub started_at: i64,
    /// Unix milliseconds, set once the run reaches a terminal status.
    pub ended_at: Option<i64>,
    /// The CLI that ran it. Set when it starts; Claude Code until then.
    #[serde(default = "claude_code")]
    pub runtime: Runtime,
    /// While queued: the run writing in the same folder it waits for.
    #[serde(default)]
    pub waiting_for: Option<RunId>,
    #[serde(default)]
    pub skill: Option<String>,
    /// The model the run was asked to use instead of its agent's, for
    /// this one message. Boxed to keep runs small in messages.
    #[serde(default)]
    pub model_override: Option<Box<str>>,
    #[serde(default)]
    pub message: Option<MessageId>,
    #[serde(default)]
    pub job: Option<JobId>,
    #[serde(default)]
    pub found: Option<bool>,
    #[serde(default)]
    pub summary: Option<Box<str>>,
    /// For a job's run: how many due slots it stands for after a wake.
    #[serde(default)]
    pub missed: u32,
    /// How long the Mac was awake while it ran, in ms. Unknown for runs
    /// crewd didn't see both start and end.
    #[serde(default)]
    pub awake_ms: Option<i64>,
    /// Where crewd made it among all runs: runs asked for at once start in
    /// this order.
    #[serde(default)]
    pub ord: i64,
    /// The run this one follows on from: the one that handed off to it,
    /// or the one it retries.
    #[serde(default)]
    pub after: Option<RunId>,
    /// What it spent so far, as the runtime last reported.
    #[serde(default)]
    pub spend: Spend,
    /// It only compacts the agent's session, for no message.
    #[serde(default)]
    pub compact: bool,
    /// The other project's ask it answers or works on, or follows from.
    #[serde(default)]
    pub ask: Option<AskId>,
}

impl StoredRun {
    /// How long an ended run took: the time the Mac was awake for it when
    /// known, else from start to end. `None` while it goes on.
    pub fn took_ms(&self) -> Option<i64> {
        let ended = self.ended_at?;
        Some(self.awake_ms.unwrap_or(ended - self.started_at).max(0))
    }
}

fn claude_code() -> Runtime {
    Runtime::ClaudeCode
}

/// Unset fields match everything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunFilter {
    pub status: Option<RunStatus>,
    pub thread: Option<ThreadId>,
}

pub struct Store {
    conn: Connection,
    /// When each run crewd is running started, on a clock that stops
    /// while the Mac sleeps (`Instant` on macOS), so a run that slept
    /// counts only its awake time.
    starts: Mutex<HashMap<RunId, Instant>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn enum_text<T: Serialize>(v: &T) -> Result<String> {
    match serde_json::to_value(v)? {
        serde_json::Value::String(s) => Ok(s),
        _ => unreachable!("unit enums serialize to a string"),
    }
}

fn parse_enum<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(
        s.to_string(),
    ))?)
}

fn status_text(s: &RunStatus) -> Result<String> {
    enum_text(s)
}

fn parse_status(s: &str) -> Result<RunStatus> {
    parse_enum(s)
}

pub(crate) fn runtime_text(r: &Runtime) -> Result<String> {
    enum_text(r)
}

fn parse_runtime(s: &str) -> Result<Runtime> {
    parse_enum(s)
}

fn policy_text(p: Option<HandoffPolicy>) -> Result<Option<String>> {
    p.as_ref().map(enum_text).transpose()
}

fn parse_policy(s: Option<String>) -> Result<Option<HandoffPolicy>> {
    s.as_deref().map(parse_enum).transpose()
}

fn is_terminal(s: &RunStatus) -> bool {
    matches!(
        s,
        RunStatus::Done | RunStatus::Failed | RunStatus::Stopped | RunStatus::Interrupted
    )
}

fn uuid_col(row: &Row, idx: usize) -> rusqlite::Result<Uuid> {
    let text: String = row.get(idx)?;
    Uuid::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

impl Store {
    fn with(conn: Connection) -> Store {
        Store {
            conn,
            starts: Mutex::default(),
        }
    }

    fn started(&self, r: RunId) {
        self.starts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(r, Instant::now());
    }

    pub fn open(path: &Path) -> Result<Store> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            // Has to come before anything is written; `rebuild` does it for older databases.
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // Off while migrating: a migration may rebuild a table others point to.
        conn.pragma_update(None, "foreign_keys", false)?;
        if version > SCHEMA_VERSION {
            return Err(StoreError::NewerSchema);
        }
        if version == 0 {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        } else if version < SCHEMA_VERSION {
            let tx = conn.unchecked_transaction()?;
            for migration in &MIGRATIONS[version as usize - 1..] {
                tx.execute_batch(migration)?;
            }
            if tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
                return Err(StoreError::BrokenMigration);
            }
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        conn.pragma_update(None, "foreign_keys", true)?;
        Ok(Store::with(conn))
    }

    /// For reads that may take a while without holding up writers: WAL lets readers and a writer go side
    /// by side. `None` for an in-memory database.
    pub fn open_reader(&self) -> Result<Option<Store>> {
        let Some(path) = self.conn.path().filter(|p| !p.is_empty()) else {
            return Ok(None);
        };
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.pragma_update(None, "query_only", true)?;
        // A checkpoint can hold the file for a moment.
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        Ok(Some(Store::with(conn)))
    }

    fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// The events of the agent's runs that may be MCP or Skill calls, as stored.
    pub fn lean_call_bodies(&self, a: AgentId) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            r#"SELECT e.body FROM events e JOIN runs r ON r.id = e.run_id
               WHERE r.agent_id = ?1
                 AND (e.body LIKE '%"name":"mcp\_\_%' ESCAPE '\' OR e.body LIKE '%"name":"Skill"%')"#,
        )?;
        let rows = stmt.query_map([a.to_string()], |r| r.get(0))?;
        let mut bodies: Vec<String> = rows.collect::<rusqlite::Result<_>>()?;
        bodies.extend(self.packed_bodies(a, |body| {
            let body = body.to_ascii_lowercase();
            body.contains(r#""name":"mcp__"#) || body.contains(r#""name":"skill""#)
        })?);
        Ok(bodies)
    }

    /// Kept in settings, so the agent's spec stays as it was.
    pub fn agent_tools(&self, a: AgentId) -> Result<AgentTools> {
        Ok(self
            .setting(&format!("agent_tools:{a}"))?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default())
    }

    pub fn set_agent_tools(&self, a: AgentId, tools: &AgentTools) -> Result<()> {
        let value = serde_json::to_string(tools).expect("agent tools serialize");
        self.set_setting(&format!("agent_tools:{a}"), &value)
    }

    /// When crewd last checked the agent CLIs for updates, in Unix ms.
    pub fn cli_updates_checked_at(&self) -> Result<Option<i64>> {
        Ok(self
            .setting("cli_updates_checked_at")?
            .and_then(|v| v.parse().ok()))
    }

    pub fn set_cli_updates_checked_at(&self, at: i64) -> Result<()> {
        self.set_setting("cli_updates_checked_at", &at.to_string())
    }

    pub fn cli_updates_found(&self) -> Result<Option<String>> {
        self.setting("cli_updates_found")
    }

    pub fn set_cli_updates_found(&self, found: &str) -> Result<()> {
        self.set_setting("cli_updates_found", found)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn test_command(&self, project: ProjectId) -> Result<Option<String>> {
        self.setting(&format!("test_command:{project}"))
    }

    pub fn set_test_command(&self, project: ProjectId, command: &str) -> Result<()> {
        self.set_setting(&format!("test_command:{project}"), command)
    }

    /// `None` until someone edits the list: Crew clones what it detects.
    pub fn build_folders(&self, project: ProjectId) -> Result<Option<Vec<String>>> {
        match self.setting(&format!("build_folders:{project}"))? {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    pub fn set_build_folders(&self, project: ProjectId, folders: Option<&[String]>) -> Result<()> {
        let key = format!("build_folders:{project}");
        match folders {
            Some(folders) => self.set_setting(&key, &serde_json::to_string(folders)?),
            None => {
                self.conn
                    .execute("DELETE FROM settings WHERE key = ?1", [key])?;
                Ok(())
            }
        }
    }

    /// `None` until the person accepts or edits the detected checks.
    pub fn checks(&self, project: ProjectId) -> Result<Option<Vec<crate::checks::Check>>> {
        match self.setting(&format!("checks:{project}"))? {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    pub fn set_checks(
        &self,
        project: ProjectId,
        checks: Option<&[crate::checks::Check]>,
    ) -> Result<()> {
        let key = format!("checks:{project}");
        match checks {
            Some(checks) => self.set_setting(&key, &serde_json::to_string(checks)?),
            None => self.delete_setting(&key),
        }
    }

    pub fn agent_checks(&self, agent: AgentId) -> Result<crate::checks::AgentChecks> {
        match self.setting(&format!("agent_checks:{agent}"))? {
            Some(json) => Ok(serde_json::from_str(&json)?),
            None => Ok(Default::default()),
        }
    }

    pub fn set_agent_checks(
        &self,
        agent: AgentId,
        checks: &crate::checks::AgentChecks,
    ) -> Result<()> {
        self.set_setting(
            &format!("agent_checks:{agent}"),
            &serde_json::to_string(checks)?,
        )
    }

    pub fn dismissed_suggestions(&self, project: ProjectId) -> Result<Vec<String>> {
        match self.setting(&format!("checks_dismissed:{project}"))? {
            Some(json) => Ok(serde_json::from_str(&json)?),
            None => Ok(Vec::new()),
        }
    }

    pub fn dismiss_suggestion(&self, project: ProjectId, id: &str) -> Result<()> {
        let mut ids = self.dismissed_suggestions(project)?;
        if !ids.iter().any(|i| i == id) {
            ids.push(id.to_string());
        }
        self.set_setting(
            &format!("checks_dismissed:{project}"),
            &serde_json::to_string(&ids)?,
        )
    }

    pub fn undismiss_suggestion(&self, project: ProjectId, id: &str) -> Result<()> {
        let ids: Vec<String> = self
            .dismissed_suggestions(project)?
            .into_iter()
            .filter(|i| i != id)
            .collect();
        self.set_setting(
            &format!("checks_dismissed:{project}"),
            &serde_json::to_string(&ids)?,
        )
    }

    pub fn clear_dismissed(&self, project: ProjectId) -> Result<()> {
        self.delete_setting(&format!("checks_dismissed:{project}"))
    }

    fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn skill_shown(&self, key: &str) -> Result<bool> {
        Ok(self.setting(&format!("skill_shown:{key}"))?.as_deref() != Some("0"))
    }

    pub fn set_skill_shown(&self, key: &str, shown: bool) -> Result<()> {
        self.set_setting(&format!("skill_shown:{key}"), if shown { "1" } else { "0" })
    }

    pub fn live_limits(&self) -> Result<bool> {
        Ok(self.setting("live_limits")?.as_deref() != Some("0"))
    }

    pub fn set_live_limits(&self, on: bool) -> Result<()> {
        self.set_setting("live_limits", if on { "1" } else { "0" })
    }

    pub fn agent_priority(&self) -> Result<AgentPriority> {
        Ok(match self.setting("agent_priority")?.as_deref() {
            Some("normal") => AgentPriority::Normal,
            Some("background") => AgentPriority::Background,
            _ => AgentPriority::Lower,
        })
    }

    pub fn set_agent_priority(&self, priority: AgentPriority) -> Result<()> {
        let value = match priority {
            AgentPriority::Lower => "lower",
            AgentPriority::Normal => "normal",
            AgentPriority::Background => "background",
        };
        self.set_setting("agent_priority", value)
    }

    pub fn title_settings(&self) -> Result<TitleSettings> {
        let mode = match self.setting("title_mode")?.as_deref() {
            Some("first_line") => TitleMode::FirstLine,
            _ => TitleMode::Generated,
        };
        let model = match self.setting("title_model")?.as_deref() {
            Some("sonnet") => TitleModel::Sonnet,
            Some("codex_cheapest") => TitleModel::CodexCheapest,
            _ => TitleModel::Haiku,
        };
        Ok(TitleSettings { mode, model })
    }

    pub fn set_title_settings(&self, titles: &TitleSettings) -> Result<()> {
        let mode = match titles.mode {
            TitleMode::Generated => "generated",
            TitleMode::FirstLine => "first_line",
        };
        let model = match titles.model {
            TitleModel::Haiku => "haiku",
            TitleModel::Sonnet => "sonnet",
            TitleModel::CodexCheapest => "codex_cheapest",
        };
        let tx = self.conn.unchecked_transaction()?;
        self.set_setting("title_mode", mode)?;
        self.set_setting("title_model", model)?;
        tx.commit()?;
        Ok(())
    }

    /// The last context window seen for `model`, in tokens.
    pub fn context_window(&self, model: &str) -> Result<Option<u64>> {
        Ok(self
            .setting(&format!("context_window:{model}"))?
            .and_then(|raw| raw.parse().ok()))
    }

    pub fn set_context_window(&self, model: &str, tokens: u64) -> Result<()> {
        self.set_setting(&format!("context_window:{model}"), &tokens.to_string())
    }

    /// The limits. A missing or unreadable row gives its default and a
    /// number out of range is clamped, so this never fails on bad data.
    pub fn limits(&self) -> Result<Limits> {
        let d = Limits::default();
        let number = |key: &str, default: u32, range: std::ops::RangeInclusive<u32>| {
            let Some(raw) = self.setting(key)? else {
                return Ok::<u32, StoreError>(default);
            };
            Ok(match raw.parse::<u32>() {
                Ok(n) => n.clamp(*range.start(), *range.end()),
                Err(_) => {
                    eprintln!("crew: ignoring setting {key} = {raw:?}");
                    default
                }
            })
        };
        let paused = match self.setting("paused")?.as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(raw) => {
                eprintln!("crew: ignoring setting paused = {raw:?}");
                d.paused
            }
        };
        let handoff_policy = match self.setting("handoff_policy")?.as_deref() {
            None | Some("ask_first") => HandoffPolicy::AskFirst,
            Some("budget") => HandoffPolicy::Budget,
            Some(raw) => {
                eprintln!("crew: ignoring setting handoff_policy = {raw:?}");
                d.handoff_policy
            }
        };
        Ok(Limits {
            max_runs: number("max_runs", d.max_runs, 1..=8)?,
            paused,
            handoff_policy,
            handoff_budget: number("handoff_budget", d.handoff_budget, 1..=10)?,
        })
    }

    /// The caller validates them first.
    pub fn set_limits(&self, limits: &Limits) -> Result<()> {
        let policy = match limits.handoff_policy {
            HandoffPolicy::Budget => "budget",
            HandoffPolicy::AskFirst => "ask_first",
            HandoffPolicy::PerAgent => {
                return Err(StoreError::Invalid(
                    "the global handoff policy is Ask first or Run with budget".into(),
                ));
            }
        };
        let tx = self.conn.unchecked_transaction()?;
        self.set_setting("max_runs", &limits.max_runs.to_string())?;
        self.set_setting("paused", if limits.paused { "true" } else { "false" })?;
        self.set_setting("handoff_policy", policy)?;
        self.set_setting("handoff_budget", &limits.handoff_budget.to_string())?;
        tx.commit()?;
        Ok(())
    }

    pub fn seed_max_runs(&self, n: u32) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('max_runs', ?1)",
            [n.clamp(1, 8).to_string()],
        )?;
        Ok(())
    }

    pub fn create_project(&self, name: &str, root: &Path, main_branch: &str) -> Result<ProjectId> {
        let id = ProjectId::new();
        self.conn.execute(
            "INSERT INTO projects (id, name, root, main_branch, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                id.to_string(),
                name,
                root.to_string_lossy(),
                main_branch,
                now_ms()
            ],
        )?;
        Ok(id)
    }

    pub fn set_project_setup(
        &self,
        p: ProjectId,
        setup_command: Option<&str>,
        copy_files: &[String],
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET setup_command = ?2, copy_files = ?3 WHERE id = ?1",
            params![
                p.to_string(),
                setup_command,
                serde_json::to_string(copy_files)?
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }

    pub fn set_project_kind(&self, p: ProjectId, kind: &ProjectKind) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET kind = ?2 WHERE id = ?1",
            params![p.to_string(), serde_json::to_string(kind)?],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }

    pub fn set_project_mode(&self, p: ProjectId, mode: WorkMode) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET work_mode = ?2 WHERE id = ?1",
            params![p.to_string(), enum_text(&mode)?],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }

    pub fn rename_project(&self, p: ProjectId, name: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET name = ?2 WHERE id = ?1 AND removed_at IS NULL",
            params![p.to_string(), name],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }

    /// Pinning a pinned project keeps the time it was first pinned.
    pub fn pin_project(&self, p: ProjectId, pinned: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET pinned_at = CASE WHEN ?2 THEN COALESCE(pinned_at, ?3) END
             WHERE id = ?1 AND removed_at IS NULL",
            params![p.to_string(), pinned, now_ms()],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }

    /// Removed projects drop out of projects and the thread searches; their channels, threads and runs stay for history.
    pub fn remove_project(&self, p: ProjectId) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET removed_at = ?2, pinned_at = NULL
             WHERE id = ?1 AND removed_at IS NULL",
            params![p.to_string(), now_ms()],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("project"));
        }
        Ok(())
    }

    pub fn removed_projects(&self) -> Result<Vec<StoredProject>> {
        let mut stmt = self.conn.prepare(&format!(
            "{PROJECT_COLUMNS} WHERE p.removed_at IS NOT NULL
             ORDER BY p.removed_at DESC, p.rowid DESC"
        ))?;
        let rows = stmt.query_map([], read_project)?;
        rows.map(|r| r?).collect()
    }

    pub fn restore_project(&self, p: ProjectId, name: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET removed_at = NULL, name = ?2
             WHERE id = ?1 AND removed_at IS NOT NULL",
            params![p.to_string(), name],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("removed project"));
        }
        Ok(())
    }

    /// Inside another transaction, `f` runs in a savepoint: a failure undoes only its writes.
    pub fn in_transaction<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            self.conn.execute_batch("SAVEPOINT nested")?;
            return match f(self) {
                Ok(out) => {
                    self.conn.execute_batch("RELEASE nested")?;
                    Ok(out)
                }
                Err(e) => {
                    self.conn
                        .execute_batch("ROLLBACK TO nested; RELEASE nested")?;
                    Err(e)
                }
            };
        }
        let tx = self.conn.unchecked_transaction()?;
        let out = f(self)?;
        tx.commit()?;
        Ok(out)
    }

    /// Fails with [`REMOVED`] if the project was removed, so nothing is
    /// written into it. A project that doesn't exist passes: the write
    /// itself says so.
    pub fn ensure_project_open(&self, p: ProjectId) -> Result<()> {
        self.ensure_open(
            "SELECT removed_at FROM projects WHERE id = ?1",
            p.to_string(),
        )
    }

    /// Also fails with [`ARCHIVED`] once the channel is archived.
    pub fn ensure_channel_open(&self, c: ChannelId) -> Result<()> {
        self.ensure_open(
            "SELECT p.removed_at FROM projects p JOIN channels c ON c.project_id = p.id
             WHERE c.id = ?1",
            c.to_string(),
        )?;
        self.ensure_not_archived(
            "SELECT archived_at FROM channels WHERE id = ?1",
            c.to_string(),
        )
    }

    /// [`Self::ensure_thread_open`], and its channel isn't archived: for writes that start work.
    pub fn ensure_thread_live(&self, t: ThreadId) -> Result<()> {
        self.ensure_thread_open(t)?;
        self.ensure_not_archived(
            "SELECT c.archived_at FROM channels c JOIN threads t ON t.channel_id = c.id
             WHERE t.id = ?1",
            t.to_string(),
        )
    }

    fn ensure_not_archived(&self, sql: &str, id: String) -> Result<()> {
        let at: Option<Option<i64>> = self.conn.query_row(sql, [id], |r| r.get(0)).optional()?;
        match at {
            Some(Some(_)) => Err(StoreError::Invalid(ARCHIVED.into())),
            _ => Ok(()),
        }
    }

    pub fn ensure_thread_open(&self, t: ThreadId) -> Result<()> {
        self.ensure_open(
            "SELECT p.removed_at FROM projects p JOIN channels c ON c.project_id = p.id
             JOIN threads t ON t.channel_id = c.id WHERE t.id = ?1",
            t.to_string(),
        )
    }

    fn ensure_open(&self, sql: &str, id: String) -> Result<()> {
        let removed: Option<Option<i64>> =
            self.conn.query_row(sql, [id], |r| r.get(0)).optional()?;
        match removed {
            Some(Some(_)) => Err(StoreError::Invalid(REMOVED.into())),
            _ => Ok(()),
        }
    }

    pub fn all_projects(&self) -> Result<Vec<StoredProject>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{PROJECT_COLUMNS} ORDER BY p.created_at, p.rowid"))?;
        let rows = stmt.query_map([], read_project)?;
        rows.map(|r| r?).collect()
    }

    pub fn projects(&self) -> Result<Vec<StoredProject>> {
        let mut stmt = self.conn.prepare(&format!(
            "{PROJECT_COLUMNS} WHERE p.removed_at IS NULL ORDER BY p.created_at, p.rowid"
        ))?;
        let rows = stmt.query_map([], read_project)?;
        rows.map(|r| r?).collect()
    }

    pub fn project(&self, p: ProjectId) -> Result<StoredProject> {
        let row = self
            .conn
            .query_row(
                &format!("{PROJECT_COLUMNS} WHERE p.id = ?1 AND p.removed_at IS NULL"),
                [p.to_string()],
                read_project,
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("project"))?
    }

    pub fn project_of_thread(&self, t: ThreadId) -> Result<StoredProject> {
        let row = self
            .conn
            .query_row(
                &format!(
                    "{PROJECT_COLUMNS}
                     JOIN channels c ON c.project_id = p.id
                     JOIN threads t ON t.channel_id = c.id
                     WHERE t.id = ?1"
                ),
                [t.to_string()],
                read_project,
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("thread"))?
    }

    pub fn create_channel(&self, p: ProjectId, name: &str) -> Result<ChannelId> {
        let id = ChannelId::new();
        self.conn.execute(
            "INSERT INTO channels (id, project_id, name, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id.to_string(), p.to_string(), name, now_ms()],
        )?;
        Ok(id)
    }

    pub fn channels(&self, p: ProjectId) -> Result<Vec<StoredChannel>> {
        let mut stmt = self.conn.prepare(&format!(
            "{CHANNEL_COLUMNS} WHERE project_id = ?1 ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([p.to_string()], read_channel)?;
        rows.map(|r| r?).collect()
    }

    pub fn channel(&self, c: ChannelId) -> Result<StoredChannel> {
        let row = self
            .conn
            .query_row(
                &format!("{CHANNEL_COLUMNS} WHERE id = ?1"),
                [c.to_string()],
                read_channel,
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("channel"))?
    }

    pub fn create_agent(&self, spec: &AgentSpec) -> Result<AgentId> {
        let id = AgentId::new();
        let result = self.conn.execute(
            "INSERT INTO agents (id, name, spec, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                id.to_string(),
                spec.name,
                serde_json::to_string(spec)?,
                now_ms()
            ],
        );
        result.map_err(|e| name_taken(e, spec))?;
        Ok(id)
    }

    pub fn update_agent(&self, a: AgentId, spec: &AgentSpec) -> Result<()> {
        let changed = self
            .conn
            .execute(
                "UPDATE agents SET name = ?2, spec = ?3 WHERE id = ?1 AND deleted_at IS NULL",
                params![a.to_string(), spec.name, serde_json::to_string(spec)?],
            )
            .map_err(|e| name_taken(e, spec))?;
        if changed == 0 {
            return Err(StoreError::NotFound("agent"));
        }
        Ok(())
    }

    pub fn delete_agent(&self, a: AgentId) -> Result<()> {
        self.in_transaction(|s| {
            let changed = s.conn.execute(
                "UPDATE agents SET deleted_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
                params![a.to_string(), now_ms()],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound("agent"));
            }
            // Agents are soft-deleted, so the foreign keys' cascade never fires.
            s.conn.execute(
                "DELETE FROM library_items WHERE agent_id = ?1",
                [a.to_string()],
            )?;
            s.conn.execute(
                "DELETE FROM channel_agents WHERE agent_id = ?1",
                [a.to_string()],
            )?;
            Ok(())
        })
    }

    pub fn agent(&self, a: AgentId) -> Result<StoredAgent> {
        let row = self
            .conn
            .query_row(
                &format!("{AGENT_COLUMNS} WHERE id = ?1"),
                [a.to_string()],
                read_agent,
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("agent"))?
    }

    pub fn all_agents(&self) -> Result<Vec<StoredAgent>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{AGENT_COLUMNS} ORDER BY created_at, rowid"))?;
        let rows = stmt.query_map([], read_agent)?;
        rows.map(|r| r?).collect()
    }

    pub fn agents(&self) -> Result<Vec<(AgentId, AgentSpec)>> {
        Ok(self
            .all_agents()?
            .into_iter()
            .filter(|a| a.deleted_at.is_none())
            .map(|a| (a.id, a.spec))
            .collect())
    }

    pub fn agents_with_deleted(&self) -> Result<Vec<(AgentId, AgentSpec)>> {
        Ok(self
            .all_agents()?
            .into_iter()
            .map(|a| (a.id, a.spec))
            .collect())
    }

    pub fn create_thread(&self, c: ChannelId, title: &str) -> Result<ThreadId> {
        self.create_thread_titled(c, title, false)
    }

    pub fn create_thread_titled(
        &self,
        c: ChannelId,
        title: &str,
        chosen: bool,
    ) -> Result<ThreadId> {
        let id = ThreadId::new();
        let source = if chosen { "user" } else { "first_line" };
        self.conn.execute(
            "INSERT INTO threads (id, channel_id, title, created_at, title_source)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id.to_string(), c.to_string(), title, now_ms(), source],
        )?;
        Ok(id)
    }

    /// Its first line is its title until one is generated.
    pub fn create_thread_from(
        &self,
        id: ThreadId,
        c: ChannelId,
        title: &str,
        origin: &ThreadOrigin,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO threads (id, channel_id, title, created_at, title_source, origin)
             VALUES (?1, ?2, ?3, ?4, 'first_line', ?5)",
            params![
                id.to_string(),
                c.to_string(),
                title,
                now_ms(),
                serde_json::to_string(origin)?
            ],
        )?;
        Ok(())
    }

    pub fn set_thread_origin(&self, t: ThreadId, origin: &ThreadOrigin) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET origin = ?2 WHERE id = ?1",
            params![t.to_string(), serde_json::to_string(origin)?],
        )?;
        Ok(())
    }

    pub fn thread_ids(&self) -> Result<HashSet<ThreadId>> {
        let mut stmt = self.conn.prepare("SELECT id FROM threads")?;
        let rows = stmt.query_map([], |r| Ok(ThreadId(uuid_col(r, 0)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn thread(&self, t: ThreadId) -> Result<StoredThread> {
        let row = self
            .conn
            .query_row(
                &format!("{THREAD_COLUMNS} WHERE id = ?1"),
                [t.to_string()],
                read_thread,
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("thread"))?
    }

    pub fn threads(&self, c: ChannelId) -> Result<Vec<StoredThread>> {
        let mut stmt = self.conn.prepare(&format!(
            "{THREAD_COLUMNS} WHERE channel_id = ?1 ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([c.to_string()], read_thread)?;
        rows.map(|r| r?).collect()
    }

    pub fn open_threads(&self, p: Option<ProjectId>) -> Result<Vec<StoredThread>> {
        let mut stmt = self.conn.prepare(&format!(
            "{THREAD_COLUMNS} WHERE archived_at IS NULL AND channel_id IN ({OPEN_CHANNELS})
             ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([p.map(|p| p.to_string())], read_thread)?;
        rows.map(|r| r?).collect()
    }

    pub fn project_threads(&self, p: ProjectId) -> Result<Vec<StoredThread>> {
        let mut stmt = self.conn.prepare(&format!(
            "{THREAD_COLUMNS} WHERE channel_id IN (SELECT id FROM channels WHERE project_id = ?1)
             ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([p.to_string()], read_thread)?;
        rows.map(|r| r?).collect()
    }

    /// Threads that aren't archived, of projects that aren't removed, with a message from you or an agent
    /// holding `needle` (lowercase). Only the newest `cap` such messages are read, so the cost stays bounded;
    /// matching folds case for any script.
    pub fn threads_mentioning(
        &self,
        needle: &str,
        p: Option<ProjectId>,
        cap: u32,
    ) -> Result<Vec<ThreadId>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT m.thread_id, m.body FROM messages m JOIN threads t ON t.id = m.thread_id
             WHERE t.archived_at IS NULL AND m.author_kind <> 'system'
               AND t.channel_id IN ({OPEN_CHANNELS})
             ORDER BY m.rowid DESC LIMIT ?2"
        ))?;
        let mut rows = stmt.query(params![p.map(|p| p.to_string()), cap])?;
        let mut found = Vec::new();
        let mut seen = std::collections::HashSet::new();
        while let Some(row) = rows.next()? {
            let body = row.get_ref(1)?.as_str().unwrap_or_default();
            if body.to_lowercase().contains(needle) {
                let thread = ThreadId(uuid_col(row, 0)?);
                if seen.insert(thread) {
                    found.push(thread);
                }
            }
        }
        Ok(found)
    }

    pub fn start_title(&self, t: ThreadId) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE threads SET title_source = 'generating'
             WHERE id = ?1 AND title_source = 'first_line'",
            [t.to_string()],
        )?;
        Ok(changed == 1)
    }

    /// Replaces the first line with a generated title, unless you renamed
    /// the thread meanwhile. True if it was replaced. The first line is
    /// kept for the thread's branch name.
    pub fn set_generated_title(&self, t: ThreadId, title: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE threads SET first_title = title, title = ?2, title_source = 'generated'
             WHERE id = ?1 AND title_source = 'generating'",
            params![t.to_string(), title],
        )?;
        Ok(changed == 1)
    }

    pub fn keep_first_line(&self, t: ThreadId) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE threads SET title_source = 'first_line'
             WHERE id = ?1 AND title_source = 'generating'",
            [t.to_string()],
        )?;
        Ok(changed == 1)
    }

    /// Titles left generating by an earlier crewd stay their first line.
    pub fn end_stale_titles(&self) -> Result<()> {
        self.conn.execute(
            "UPDATE threads SET title_source = 'first_line' WHERE title_source = 'generating'",
            [],
        )?;
        Ok(())
    }

    /// What the thread's branch is named after: the title it had before
    /// one was generated, else its title.
    pub fn branch_title(&self, t: ThreadId) -> Result<String> {
        let row = self
            .conn
            .query_row(
                "SELECT COALESCE(first_title, title) FROM threads WHERE id = ?1",
                [t.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("thread"))
    }

    pub fn rename_thread(&self, t: ThreadId, title: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE threads SET title = ?2, title_source = 'user' WHERE id = ?1",
            params![t.to_string(), title],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("thread"));
        }
        Ok(())
    }

    pub fn set_thread_archived(&self, t: ThreadId, archived: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE threads SET archived_at = ?2 WHERE id = ?1",
            params![t.to_string(), archived.then(now_ms)],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("thread"));
        }
        Ok(())
    }

    pub fn thread_activity(&self, c: ChannelId) -> Result<Vec<ThreadActivity>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id,
               (SELECT COUNT(*) FROM messages m
                 WHERE m.thread_id = t.id AND m.author_kind <> 'system'),
               (SELECT MAX(m.created_at) FROM messages m WHERE m.thread_id = t.id),
               (SELECT m.body FROM messages m
                 WHERE m.thread_id = t.id AND m.author_kind = 'agent'
                 ORDER BY m.ord DESC LIMIT 1),
               (SELECT m.body FROM messages m
                 WHERE m.thread_id = t.id AND m.author_kind = 'you'
                 ORDER BY m.ord LIMIT 1),
               EXISTS(SELECT 1 FROM approvals a
                 WHERE a.thread_id = t.id AND a.status = ?2),
               (SELECT m.body FROM messages m JOIN approvals a ON a.id = m.approval_id
                 WHERE m.thread_id = t.id AND a.status = ?2
                 ORDER BY m.ord DESC LIMIT 1)
             FROM threads t WHERE t.channel_id = ?1 ORDER BY t.created_at, t.rowid",
        )?;
        let pending = enum_text(&ApprovalStatus::Pending)?;
        let rows = stmt.query_map(params![c.to_string(), pending], |r| {
            Ok(ThreadActivity {
                thread: ThreadId(uuid_col(r, 0)?),
                messages: r.get(1)?,
                last_message_at: r.get(2)?,
                latest_agent: r.get(3)?,
                first_you: r.get(4)?,
                needs_you: r.get(5)?,
                pending_ask: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn channel_runs(&self, c: ChannelId) -> Result<Vec<StoredRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "{RUN_COLUMNS} WHERE thread_id IN (SELECT id FROM threads WHERE channel_id = ?1)
             ORDER BY ord"
        ))?;
        let rows = stmt.query_map([c.to_string()], read_run)?;
        rows.map(|r| r?).collect()
    }

    pub fn set_thread_worktree(&self, t: ThreadId, wt: Option<&ThreadWorktree>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE threads SET worktree_path = ?2, worktree_branch = ?3, worktree_base = ?4,
             worktree_ready = ?5, worktree_repos = ?6 WHERE id = ?1",
            params![
                t.to_string(),
                wt.map(|w| w.path.to_string_lossy().into_owned()),
                wt.map(|w| &w.branch),
                wt.map(|w| &w.base),
                wt.is_some_and(|w| w.ready),
                serde_json::to_string(&wt.map_or(&[][..], |w| &w.repos[..]))?
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("thread"));
        }
        Ok(())
    }

    pub fn set_channel_archived(&self, c: ChannelId, archived: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE channels SET archived_at = ?2 WHERE id = ?1",
            params![c.to_string(), archived.then(now_ms)],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("channel"));
        }
        Ok(())
    }

    /// One statement, so two archives can't both take a project's last two channels. False when the
    /// channel is its project's last open one, or already archived.
    pub fn archive_channel_unless_last(&self, c: ChannelId) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE channels SET archived_at = ?2 WHERE id = ?1 AND archived_at IS NULL
             AND (SELECT COUNT(*) FROM channels o
                  WHERE o.project_id = channels.project_id AND o.archived_at IS NULL) > 1",
            params![c.to_string(), now_ms()],
        )?;
        Ok(changed == 1)
    }

    pub fn open_channel_count(&self, p: ProjectId) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM channels WHERE project_id = ?1 AND archived_at IS NULL",
            [p.to_string()],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// The caller checks the name first.
    pub fn update_channel(&self, c: ChannelId, name: &str, description: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE channels SET name = ?2, description = ?3 WHERE id = ?1",
            params![c.to_string(), name, description],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("channel"));
        }
        Ok(())
    }

    pub fn set_channel_handoff(
        &self,
        c: ChannelId,
        policy: Option<HandoffPolicy>,
        budget: Option<u32>,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE channels SET handoff_policy = ?2, handoff_budget = ?3 WHERE id = ?1",
            params![c.to_string(), policy_text(policy)?, budget],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("channel"));
        }
        Ok(())
    }

    pub fn set_thread_handoff(
        &self,
        t: ThreadId,
        policy: Option<HandoffPolicy>,
        budget: Option<u32>,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE threads SET handoff_policy = ?2, handoff_budget = ?3 WHERE id = ?1",
            params![t.to_string(), policy_text(policy)?, budget],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("thread"));
        }
        Ok(())
    }

    pub fn bump_handoffs_used(&self, t: ThreadId) -> Result<u32> {
        let used: Option<u32> = self
            .conn
            .query_row(
                "UPDATE threads SET handoffs_used = handoffs_used + 1 WHERE id = ?1
                 RETURNING handoffs_used",
                [t.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        used.ok_or(StoreError::NotFound("thread"))
    }

    pub fn thread_cwd(&self, t: ThreadId) -> Result<PathBuf> {
        let root: Option<String> = self
            .conn
            .query_row(
                "SELECT COALESCE(t.worktree_path, r.path, p.root) FROM threads t
                 JOIN channels c ON c.id = t.channel_id
                 JOIN projects p ON p.id = c.project_id
                 LEFT JOIN thread_reviews r ON r.thread_id = t.id
                 WHERE t.id = ?1",
                [t.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        root.map(PathBuf::from)
            .ok_or(StoreError::NotFound("thread"))
    }

    pub fn add_message(
        &self,
        t: ThreadId,
        author: Author,
        body: &str,
        run: Option<RunId>,
    ) -> Result<MessageId> {
        self.insert_message(t, author, body, run, None, false)
    }

    pub fn add_job_message(&self, t: ThreadId, body: &str) -> Result<MessageId> {
        self.insert_message(t, Author::You, body, None, None, true)
    }

    pub fn add_approval_message(
        &self,
        t: ThreadId,
        body: &str,
        run: RunId,
        approval: ApprovalId,
    ) -> Result<MessageId> {
        self.insert_message(t, Author::System, body, Some(run), Some(approval), false)
    }

    fn insert_message(
        &self,
        t: ThreadId,
        author: Author,
        body: &str,
        run: Option<RunId>,
        approval: Option<ApprovalId>,
        job_message: bool,
    ) -> Result<MessageId> {
        let id = MessageId::new();
        let (kind, agent) = match author {
            Author::You => ("you", None),
            Author::Agent(a) => ("agent", Some(a.to_string())),
            Author::System => ("system", None),
        };
        self.conn.execute(
            "INSERT INTO messages (id, thread_id, author_kind, author_agent, body, created_at, run_id,
                                   approval_id, job_message, ord)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                     (SELECT COALESCE(MAX(ord) + 1, 0) FROM messages WHERE thread_id = ?2))",
            params![
                id.to_string(),
                t.to_string(),
                kind,
                agent,
                body,
                now_ms(),
                run.map(|r| r.to_string()),
                approval.map(|a| a.to_string()),
                job_message
            ],
        )?;
        Ok(id)
    }

    pub fn set_message_quiet(&self, id: MessageId) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE messages SET quiet = 1 WHERE id = ?1",
            [id.to_string()],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("message"));
        }
        Ok(())
    }

    pub fn delete_quiet_messages_before(&self, ms: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM messages WHERE quiet = 1 AND created_at < ?1",
            [ms],
        )?)
    }

    pub fn messages(&self, t: ThreadId) -> Result<Vec<StoredMessage>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE thread_id = ?1 ORDER BY ord"
        ))?;
        let rows = stmt.query_map([t.to_string()], message_row)?;
        let mut messages: Vec<StoredMessage> = rows.collect::<rusqlite::Result<_>>()?;
        let mut files: HashMap<MessageId, Vec<Attachment>> = HashMap::new();
        for (message, file) in self.attachments("m.thread_id = ?1", t.to_string())? {
            files.entry(message).or_default().push(file);
        }
        if !files.is_empty() {
            for m in &mut messages {
                m.attachments = files.remove(&m.id).unwrap_or_default();
            }
        }
        Ok(messages)
    }

    /// The conversation up to and including `reply`, with what came before its thread.
    pub fn messages_until(&self, reply: MessageId) -> Result<Vec<StoredMessage>> {
        let m = self.message(reply)?;
        let mut all = self.earlier_messages(m.thread)?;
        all.extend(self.thread_until(m.thread, m.id, m.created_at)?);
        Ok(all)
    }

    /// What a thread started from a reply starts with, all the way back.
    pub fn earlier_messages(&self, t: ThreadId) -> Result<Vec<StoredMessage>> {
        let mut parts = Vec::new();
        let mut origin = self.thread(t)?.origin;
        while let Some(o) = origin {
            parts.push(self.thread_until(o.thread, o.message, o.at)?);
            origin = self.thread(o.thread)?.origin;
        }
        Ok(parts.into_iter().rev().flatten().collect())
    }

    /// Leaves out notes, and messages whose runs had not started when the reply came.
    fn thread_until(&self, t: ThreadId, reply: MessageId, at: i64) -> Result<Vec<StoredMessage>> {
        let mut messages = self.messages(t)?;
        match messages.iter().position(|m| m.id == reply) {
            Some(last) => messages.truncate(last + 1),
            None => messages.retain(|m| m.created_at <= at),
        }
        let own = messages
            .last()
            .filter(|m| m.id == reply)
            .and_then(|m| m.run);
        let runs = self.runs(RunFilter {
            status: None,
            thread: Some(t),
        })?;
        let own_ord = runs.iter().find(|r| Some(r.id) == own).map(|r| r.ord);
        // A run that ended without starting keeps the time it was queued. One cut off by a restart
        // ends then too, so only its place among the runs tells.
        let still_queued = |run: &StoredRun| {
            run.session_id.is_empty()
                && match run.status {
                    RunStatus::Interrupted => own_ord.is_none_or(|own| run.ord > own),
                    _ => run.ended_at.is_some_and(|end| end >= at),
                }
        };
        let mut started: HashMap<MessageId, bool> = HashMap::new();
        for run in &runs {
            if let Some(message) = run.message {
                let before = Some(run.id) == own
                    || run.status != RunStatus::Queued && run.started_at < at && !still_queued(run);
                *started.entry(message).or_default() |= before;
            }
        }
        messages
            .retain(|m| m.author != Author::System && started.get(&m.id).copied().unwrap_or(true));
        Ok(messages)
    }

    pub fn message(&self, id: MessageId) -> Result<StoredMessage> {
        let mut message = self
            .conn
            .query_row(
                &format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1"),
                [id.to_string()],
                message_row,
            )
            .optional()?
            .ok_or(StoreError::NotFound("message"))?;
        let files = self.attachments("m.id = ?1", id.to_string())?;
        message.attachments = files.into_iter().map(|(_, file)| file).collect();
        Ok(message)
    }

    fn attachments(&self, of: &str, id: String) -> Result<Vec<(MessageId, Attachment)>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT a.message_id, a.id, a.name, a.path, a.size, a.kind
             FROM attachments a JOIN messages m ON m.id = a.message_id WHERE {of} ORDER BY a.ord"
        ))?;
        let rows = stmt.query_map([id], attachment_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_attachments(&self, message: MessageId, files: &[Attachment]) -> Result<()> {
        for (ord, file) in files.iter().enumerate() {
            self.conn.execute(
                "INSERT INTO attachments (id, message_id, name, path, size, kind, ord)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    file.id.to_string(),
                    message.to_string(),
                    file.name,
                    file.path.to_string_lossy(),
                    file.size as i64,
                    file.kind.as_str(),
                    ord as i64
                ],
            )?;
        }
        Ok(())
    }

    pub fn edit_message(&self, id: MessageId, body: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE messages SET body = ?2, edited = 1 WHERE id = ?1",
            params![id.to_string(), body],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("message"));
        }
        Ok(())
    }

    pub fn delete_message(&self, id: MessageId) -> Result<()> {
        let changed = self
            .conn
            .execute("DELETE FROM messages WHERE id = ?1", [id.to_string()])?;
        if changed == 0 {
            return Err(StoreError::NotFound("message"));
        }
        Ok(())
    }

    /// Only a run that is still queued, so nothing else points to it yet.
    pub fn delete_queued_run(&self, r: RunId) -> Result<()> {
        let changed = self.conn.execute(
            "DELETE FROM runs WHERE id = ?1 AND status = ?2",
            params![r.to_string(), status_text(&RunStatus::Queued)?],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("queued run"));
        }
        Ok(())
    }

    /// What a new run of `a` will run on, so it reads right before it starts.
    pub(crate) fn agent_runtime(&self, a: AgentId) -> Result<Runtime> {
        match self.agent(a) {
            Ok(agent) => Ok(agent.spec.runtime),
            Err(StoreError::NotFound(_)) => Ok(Runtime::ClaudeCode),
            Err(e) => Err(e),
        }
    }

    pub fn create_run(&self, t: ThreadId, a: AgentId) -> Result<RunId> {
        let id = RunId::new();
        self.conn.execute(
            "INSERT INTO runs (id, thread_id, agent_id, session_id, status, started_at, ord, runtime)
             VALUES (?1, ?2, ?3, '', ?4, ?5, (SELECT COALESCE(MAX(ord) + 1, 0) FROM runs), ?6)",
            params![
                id.to_string(),
                t.to_string(),
                a.to_string(),
                status_text(&RunStatus::Queued)?,
                now_ms(),
                runtime_text(&self.agent_runtime(a)?)?
            ],
        )?;
        Ok(id)
    }

    pub fn set_run_skill(&self, r: RunId, skill: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET skill = ?2 WHERE id = ?1",
            params![r.to_string(), skill],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        Ok(())
    }

    pub fn set_run_request(
        &self,
        r: RunId,
        message: MessageId,
        model_override: Option<&str>,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET message_id = ?2, model_override = ?3 WHERE id = ?1",
            params![r.to_string(), message.to_string(), model_override],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        Ok(())
    }

    pub fn create_compact_run(&self, t: ThreadId, a: AgentId) -> Result<RunId> {
        let id = self.create_run(t, a)?;
        self.conn.execute(
            "UPDATE runs SET compact = 1 WHERE id = ?1",
            [id.to_string()],
        )?;
        Ok(id)
    }

    /// The thread's latest run that wasn't only a Compact.
    pub fn last_worked(&self, t: ThreadId) -> Result<Option<StoredRun>> {
        let row = self
            .conn
            .query_row(
                &format!(
                    "{RUN_COLUMNS} WHERE thread_id = ?1 AND compact = 0
                     ORDER BY started_at DESC, ord DESC LIMIT 1"
                ),
                [t.to_string()],
                read_run,
            )
            .optional()?;
        row.transpose()
    }

    /// The agent's latest run in the thread whose session `runtime` can continue: it really started
    /// one. After Start fresh there is none until a message starts one; a job's run doesn't count.
    pub fn resumable_run(
        &self,
        t: ThreadId,
        a: AgentId,
        runtime: &Runtime,
    ) -> Result<Option<StoredRun>> {
        const STARTED: &str = r#"thread_id = ?1 AND agent_id = ?2 AND runtime = ?3
            AND ord > ?4 AND session_id <> '' AND compact = 0
            AND EXISTS (SELECT 1 FROM events e WHERE e.run_id = runs.id
                        AND e.body LIKE '{"type":"session_started"%')"#;
        let after = self.thread(t)?.fresh_after(a);
        let row = self
            .conn
            .query_row(
                &format!(
                    "{RUN_COLUMNS} WHERE {STARTED}
                       AND (?5 OR ord >= (SELECT MIN(ord) FROM runs
                                          WHERE job_id IS NULL AND {STARTED}))
                     ORDER BY ord DESC LIMIT 1"
                ),
                params![
                    t.to_string(),
                    a.to_string(),
                    runtime_text(runtime)?,
                    after.unwrap_or(-1),
                    after.is_none()
                ],
                read_run,
            )
            .optional()?;
        row.transpose()
    }

    /// `after` is the `ord` of the agent's last run here; `None` takes it back.
    pub fn set_fresh_start(&self, t: ThreadId, a: AgentId, after: Option<i64>) -> Result<()> {
        let mut starts = self.thread(t)?.fresh_starts;
        starts.retain(|f| f.agent != a);
        starts.extend(after.map(|after| FreshStart { agent: a, after }));
        self.conn.execute(
            "UPDATE threads SET fresh_starts = ?2 WHERE id = ?1",
            params![t.to_string(), serde_json::to_string(&starts)?],
        )?;
        Ok(())
    }

    /// Of the agent's latest new sessions: the last of each day, newest first, up to three days.
    pub fn starting_contexts(&self, a: AgentId) -> Result<Vec<StartingContext>> {
        let mut runs = self.conn.prepare(
            "SELECT id, started_at, date(started_at / 1000, 'unixepoch', 'localtime') FROM runs
             WHERE agent_id = ?1 AND session_id <> '' AND compact = 0
               AND NOT EXISTS (SELECT 1 FROM runs p
                               WHERE p.session_id = runs.session_id AND p.ord < runs.ord)
             ORDER BY started_at DESC LIMIT 100",
        )?;
        let mut usage = self.conn.prepare(
            r#"SELECT body FROM events WHERE run_id = ?1 AND body LIKE '{"type":"usage"%'
               ORDER BY seq LIMIT 1"#,
        )?;
        let mut rows = runs.query([a.to_string()])?;
        let mut found: Vec<StartingContext> = Vec::new();
        let mut last_day = String::new();
        while found.len() < 3
            && let Some(row) = rows.next()?
        {
            let day: String = row.get(2)?;
            if day == last_day {
                continue;
            }
            let body: Option<String> = usage
                .query_row([row.get::<_, String>(0)?], |r| r.get(0))
                .optional()?;
            let Some(body) = body else { continue };
            if let Event::Usage { context_tokens, .. } = serde_json::from_str(&body)? {
                found.push(StartingContext {
                    started_at: row.get(1)?,
                    tokens: context_tokens,
                });
                last_day = day;
            }
        }
        Ok(found)
    }

    pub fn create_retry_run(&self, t: ThreadId, a: AgentId, of: RunId) -> Result<RunId> {
        let id = self.create_run(t, a)?;
        self.conn.execute(
            "UPDATE runs SET retry_of = ?2, ask = (SELECT ask FROM runs WHERE id = ?2)
             WHERE id = ?1",
            params![id.to_string(), of.to_string()],
        )?;
        Ok(id)
    }

    pub fn create_handoff_run(&self, t: ThreadId, a: AgentId, from: RunId) -> Result<RunId> {
        let id = self.create_run(t, a)?;
        self.conn.execute(
            "UPDATE runs SET handed_from = ?2, ask = (SELECT ask FROM runs WHERE id = ?2)
             WHERE id = ?1",
            params![id.to_string(), from.to_string()],
        )?;
        Ok(id)
    }

    /// `(from, to)` agents of each handoff run created at or after `since`
    /// (Unix ms).
    pub fn handoffs_since(&self, since: i64) -> Result<Vec<(AgentId, AgentId)>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.agent_id, r.agent_id FROM runs r JOIN runs f ON f.id = r.handed_from
             WHERE r.started_at >= ?1 ORDER BY r.ord",
        )?;
        let rows = stmt.query_map([since], |r| {
            Ok((AgentId(uuid_col(r, 0)?), AgentId(uuid_col(r, 1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn project_runs(&self, p: ProjectId) -> Result<Vec<StoredRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "{RUN_COLUMNS} WHERE thread_id IN (SELECT t.id FROM threads t
               JOIN channels c ON c.id = t.channel_id WHERE c.project_id = ?1)
             ORDER BY ord"
        ))?;
        let rows = stmt.query_map([p.to_string()], read_run)?;
        rows.map(|r| r?).collect()
    }

    pub fn agent_runs(&self, a: AgentId) -> Result<Vec<StoredRun>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{RUN_COLUMNS} WHERE agent_id = ?1 ORDER BY ord"))?;
        let rows = stmt.query_map([a.to_string()], read_run)?;
        rows.map(|r| r?).collect()
    }

    pub fn start_run(&self, r: RunId, runtime: &Runtime, session_id: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET session_id = ?2, status = ?3, started_at = ?4, runtime = ?5,
             waiting_for = NULL WHERE id = ?1",
            params![
                r.to_string(),
                session_id,
                status_text(&RunStatus::Working)?,
                now_ms(),
                runtime_text(runtime)?
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        self.started(r);
        Ok(())
    }

    /// Moves a run to `Working` before its CLI starts, as while its
    /// worktree is set up. `started_at` becomes now, so time spent queued
    /// doesn't count. [`Self::start_run`] sets it again once the CLI runs.
    pub fn begin_run(&self, r: RunId) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET status = ?2, started_at = ?3, waiting_for = NULL WHERE id = ?1",
            params![r.to_string(), status_text(&RunStatus::Working)?, now_ms()],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        self.started(r);
        Ok(())
    }

    /// Saves whether a run can write files. Once it could, it stays so.
    pub fn set_run_wrote(&self, r: RunId, wrote: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET wrote = MAX(COALESCE(wrote, 0), ?2) WHERE id = ?1",
            params![r.to_string(), wrote],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        Ok(())
    }

    /// The thread's runs that could not write files. Those from before that was saved aren't in it.
    pub fn read_only_runs(&self, t: ThreadId) -> Result<HashSet<RunId>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM runs WHERE thread_id = ?1 AND wrote = 0")?;
        let rows = stmt.query_map([t.to_string()], |r| Ok(RunId(uuid_col(r, 0)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn has_run_session(&self, session_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE session_id = ?1)",
            params![session_id],
            |r| r.get(0),
        )?)
    }

    pub fn set_run_session(&self, r: RunId, session_id: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET session_id = ?2 WHERE id = ?1",
            params![r.to_string(), session_id],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        Ok(())
    }

    pub fn set_run_spend(&self, r: RunId, spend: &Spend) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET input_tokens = ?2, output_tokens = ?3, cache_read_tokens = ?4,
                 cache_write_tokens = ?5, cost_micros = ?6 WHERE id = ?1",
            params![
                r.to_string(),
                spend.input_tokens as i64,
                spend.output_tokens as i64,
                spend.cache_read_tokens as i64,
                spend.cache_write_tokens as i64,
                spend.cost_micros.map(|c| c as i64),
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        Ok(())
    }

    /// Saves what a run spent from the total its CLI reported. Claude's total covers the whole session,
    /// so what its earlier runs reported, kept in their events, is taken off. Once one of the run's own
    /// totals was below that, the count started again and its later totals are kept whole.
    pub fn save_reported_spend(&self, r: RunId, reported: &Spend) -> Result<()> {
        let run = self.run(r)?;
        if run.runtime != Runtime::ClaudeCode || run.session_id.is_empty() {
            return self.set_run_spend(r, reported);
        }
        let mut stmt = self.conn.prepare_cached(
            r#"SELECT e.body, r.id = ?3 FROM runs r JOIN events e ON e.run_id = r.id
               WHERE r.session_id = ?1 AND r.runtime = ?2
                 AND e.body LIKE '{"type":"spend"%'
               ORDER BY r.id = ?3 DESC, r.started_at DESC, r.ord DESC, e.seq DESC"#,
        )?;
        let mut rows = stmt.query(params![
            run.session_id,
            runtime_text(&run.runtime)?,
            r.to_string()
        ])?;
        let mut own = Vec::new();
        let mut before = Spend::default();
        while let Some(row) = rows.next()? {
            if let Event::Spend { spend } = serde_json::from_str(&row.get::<_, String>(0)?)?
                && !spend.is_empty()
            {
                if row.get(1)? {
                    own.push(spend);
                    continue;
                }
                before = spend;
                break;
            }
        }
        if own.iter().any(|total| total.restarted(&before)) {
            before = Spend::default();
        }
        self.set_run_spend(r, &reported.since(&before))
    }

    pub fn set_run_waiting(&self, r: RunId, waiting_for: Option<RunId>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET waiting_for = ?2 WHERE id = ?1",
            params![r.to_string(), waiting_for.map(|w| w.to_string())],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        Ok(())
    }

    pub fn set_run_status(&self, r: RunId, s: RunStatus) -> Result<()> {
        let ended = is_terminal(&s).then(now_ms);
        let awake = if ended.is_some() {
            let start = self
                .starts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&r);
            start.map(|at| i64::try_from(at.elapsed().as_millis()).unwrap_or(i64::MAX))
        } else {
            None
        };
        let changed = self.conn.execute(
            "UPDATE runs SET status = ?2, ended_at = ?3, awake_ms = ?4,
             waiting_for = CASE WHEN ?2 = 'queued' THEN waiting_for END WHERE id = ?1",
            params![r.to_string(), status_text(&s)?, ended, awake],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("run"));
        }
        Ok(())
    }

    pub fn run(&self, r: RunId) -> Result<StoredRun> {
        let row = self
            .conn
            .query_row(
                &format!("{RUN_COLUMNS} WHERE id = ?1"),
                [r.to_string()],
                read_run,
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("run"))?
    }

    pub fn runs(&self, filter: RunFilter) -> Result<Vec<StoredRun>> {
        let status = filter.status.as_ref().map(status_text).transpose()?;
        let thread = filter.thread.map(|t| t.to_string());
        let mut stmt = self.conn.prepare(&format!(
            "{RUN_COLUMNS} WHERE (?1 IS NULL OR status = ?1) AND (?2 IS NULL OR thread_id = ?2) ORDER BY ord"
        ))?;
        let rows = stmt.query_map(params![status, thread], read_run)?;
        rows.map(|r| r?).collect()
    }

    /// Ended runs that started, newest `ended_at` first. `before` is an inclusive `ended_at` in Unix ms, so
    /// runs sharing the last end time of a page come again on the next and none is lost; callers drop
    /// repeats by id. `limit` is clamped to 1..=200. Runs stopped while queued are left out.
    pub fn run_history(&self, before: Option<i64>, limit: u32) -> Result<Vec<StoredRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "{RUN_COLUMNS} WHERE ended_at IS NOT NULL AND session_id <> ''
             AND (?1 IS NULL OR ended_at <= ?1)
             ORDER BY ended_at DESC, ord DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![before, limit.clamp(1, 200)], read_run)?;
        rows.map(|r| r?).collect()
    }

    /// Runs per runtime ended at or after `since_ms` by full duration, plus live runs by their time so far at
    /// `now_ms`. Queued runs, never-started runs and runtimes with no runs are left out.
    pub fn usage_since(&self, since_ms: i64, now_ms: i64) -> Result<Vec<RuntimeUsage>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{RUN_COLUMNS} WHERE {USAGE_RUNS} ORDER BY ord"))?;
        let working = status_text(&RunStatus::Working)?;
        let runs = stmt.query_map(params![working, since_ms], read_run)?;
        let mut usage: Vec<RuntimeUsage> = Vec::new();
        for run in runs {
            let run = run??;
            let ms = run.took_ms().unwrap_or((now_ms - run.started_at).max(0));
            let runtime = run.runtime;
            match usage.iter_mut().find(|u| u.runtime == runtime) {
                Some(u) => {
                    u.runs += 1;
                    u.total_ms += ms;
                }
                None => usage.push(RuntimeUsage {
                    runtime,
                    runs: 1,
                    total_ms: ms,
                    spend: Spend::default(),
                }),
            }
        }
        let mut stmt = self.conn.prepare(&format!(
            "SELECT runtime, SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                    SUM(cache_write_tokens), SUM(cost_micros)
             FROM runs WHERE {USAGE_RUNS} GROUP BY runtime"
        ))?;
        let sums = stmt.query_map(params![working, since_ms], |r| {
            let n = |i: usize| r.get::<_, i64>(i).map(|n| n.max(0) as u64);
            Ok((
                r.get::<_, String>(0)?,
                Spend {
                    input_tokens: n(1)?,
                    output_tokens: n(2)?,
                    cache_read_tokens: n(3)?,
                    cache_write_tokens: n(4)?,
                    cost_micros: r.get::<_, Option<i64>>(5)?.map(|n| n.max(0) as u64),
                },
            ))
        })?;
        for row in sums {
            let (runtime, spend) = row?;
            let runtime = parse_runtime(&runtime)?;
            if let Some(u) = usage.iter_mut().find(|u| u.runtime == runtime) {
                u.spend = spend;
            }
        }
        usage.sort_by_key(|u| u.runtime != Runtime::ClaudeCode);
        Ok(usage)
    }

    /// Queued or working runs, plus those ended at or after `ended_since` (Unix ms). Runs of removed
    /// projects are left out.
    pub fn recent_runs(&self, ended_since: i64) -> Result<Vec<StoredRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "{RUN_COLUMNS} WHERE (status IN (?1, ?2) OR ended_at >= ?3)
             AND thread_id NOT IN (SELECT t.id FROM threads t
               JOIN channels c ON c.id = t.channel_id
               JOIN projects p ON p.id = c.project_id WHERE p.removed_at IS NOT NULL)
             ORDER BY ord"
        ))?;
        let rows = stmt.query_map(
            params![
                status_text(&RunStatus::Queued)?,
                status_text(&RunStatus::Working)?,
                ended_since
            ],
            read_run,
        )?;
        rows.map(|r| r?).collect()
    }

    /// Appends an event and returns its sequence number (0 for the first of a run).
    pub fn append_event(&self, r: RunId, e: &Event) -> Result<u64> {
        let seq: i64 = self.conn.query_row(
            "INSERT INTO events (run_id, seq, body)
             VALUES (?1, 1 + MAX(
                 COALESCE((SELECT MAX(seq) FROM events WHERE run_id = ?1), -1),
                 COALESCE((SELECT last_seq FROM packed_events WHERE run_id = ?1), -1)
             ), ?2)
             RETURNING seq",
            params![r.to_string(), serde_json::to_string(e)?],
            |row| row.get(0),
        )?;
        Ok(seq as u64)
    }

    pub fn events(&self, r: RunId, from_seq: u64) -> Result<Vec<(u64, Event)>> {
        let mut out = Vec::new();
        self.each_event(r, from_seq, |seq, body| {
            out.push((seq, serde_json::from_str(body)?));
            Ok(())
        })?;
        out.sort_by_key(|(seq, _)| *seq);
        Ok(out)
    }

    /// Marks every `Queued` or `Working` run `Interrupted`, returning how many. Each ends at its last
    /// message or approval, else its start; events carry no time. The time crewd was down never counts.
    pub fn mark_unfinished_runs_interrupted(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE runs SET status = ?1, ended_at = MAX(
                 started_at,
                 COALESCE((SELECT MAX(created_at) FROM messages WHERE run_id = runs.id), 0),
                 COALESCE((SELECT MAX(COALESCE(decided_at, created_at))
                           FROM approvals WHERE run_id = runs.id), 0)
             )
             WHERE status IN (?2, ?3)",
            params![
                status_text(&RunStatus::Interrupted)?,
                status_text(&RunStatus::Queued)?,
                status_text(&RunStatus::Working)?
            ],
        )?)
    }
}

fn name_taken(e: rusqlite::Error, spec: &AgentSpec) -> StoreError {
    match e {
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::ConstraintViolation
                && f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            StoreError::DuplicateAgentName(spec.name.clone())
        }
        e => e.into(),
    }
}

const AGENT_COLUMNS: &str = "SELECT id, spec, created_at, deleted_at FROM agents";

fn read_agent(r: &Row) -> rusqlite::Result<Result<StoredAgent>> {
    let id = AgentId(uuid_col(r, 0)?);
    let spec: String = r.get(1)?;
    let (created_at, deleted_at) = (r.get(2)?, r.get(3)?);
    Ok(serde_json::from_str(&spec)
        .map(|spec| StoredAgent {
            id,
            spec,
            created_at,
            deleted_at,
        })
        .map_err(StoreError::from))
}

/// Channels of projects that aren't removed, narrowed to project `?1`
/// when it is set.
const OPEN_CHANNELS: &str = "SELECT c.id FROM channels c JOIN projects p ON p.id = c.project_id
     WHERE p.removed_at IS NULL AND c.archived_at IS NULL AND (?1 IS NULL OR p.id = ?1)";

const PROJECT_COLUMNS: &str = "SELECT p.id, p.name, p.root, p.main_branch, p.created_at,
     p.setup_command, p.copy_files, p.kind, p.work_mode, p.pinned_at FROM projects p";

fn read_project(r: &Row) -> rusqlite::Result<Result<StoredProject>> {
    let copy_files: String = r.get(6)?;
    let project = StoredProject {
        id: ProjectId(uuid_col(r, 0)?),
        name: r.get(1)?,
        root: PathBuf::from(r.get::<_, String>(2)?),
        main_branch: r.get(3)?,
        created_at: r.get(4)?,
        setup_command: r.get(5)?,
        copy_files: Vec::new(),
        kind: ProjectKind::Repo,
        work_mode: WorkMode::OwnCopy,
        pinned_at: r.get(9)?,
    };
    let (kind, mode): (String, String) = (r.get(7)?, r.get(8)?);
    Ok((|| {
        Ok(StoredProject {
            copy_files: serde_json::from_str(&copy_files)?,
            kind: serde_json::from_str(&kind)?,
            work_mode: parse_enum(&mode)?,
            ..project
        })
    })())
}

const CHANNEL_COLUMNS: &str = "SELECT id, project_id, name, created_at, handoff_policy,
     handoff_budget, description, archived_at, own_agents FROM channels";

fn read_channel(r: &Row) -> rusqlite::Result<Result<StoredChannel>> {
    let channel = StoredChannel {
        id: ChannelId(uuid_col(r, 0)?),
        project: ProjectId(uuid_col(r, 1)?),
        name: r.get(2)?,
        created_at: r.get(3)?,
        handoff_policy: None,
        handoff_budget: r.get(5)?,
        description: r.get(6)?,
        archived_at: r.get(7)?,
        own_agents: r.get(8)?,
    };
    let policy: Option<String> = r.get(4)?;
    Ok(parse_policy(policy).map(|handoff_policy| StoredChannel {
        handoff_policy,
        ..channel
    }))
}

const THREAD_COLUMNS: &str = "SELECT id, channel_id, title, created_at, worktree_path,
     worktree_branch, worktree_base, handoff_policy, handoff_budget, handoffs_used,
     worktree_ready, archived_at, worktree_repos, title_source, fresh_starts, origin, ask
     FROM threads";

fn read_thread(r: &Row) -> rusqlite::Result<Result<StoredThread>> {
    let path: Option<String> = r.get(4)?;
    let branch: Option<String> = r.get(5)?;
    let base: Option<String> = r.get(6)?;
    let worktree = match (path, branch, base) {
        (Some(path), Some(branch), Some(base)) => Some(ThreadWorktree {
            path: PathBuf::from(path),
            branch,
            base,
            ready: r.get(10)?,
            repos: Vec::new(),
        }),
        _ => None,
    };
    let thread = StoredThread {
        id: ThreadId(uuid_col(r, 0)?),
        channel: ChannelId(uuid_col(r, 1)?),
        title: r.get(2)?,
        created_at: r.get(3)?,
        worktree,
        handoff_policy: None,
        handoff_budget: r.get(8)?,
        handoffs_used: r.get(9)?,
        archived_at: r.get(11)?,
        title_source: TitleSource::parse(&r.get::<_, String>(13)?),
        fresh_starts: Vec::new(),
        origin: None,
        ask: ask_col(r, 16)?,
    };
    let fresh: String = r.get(14)?;
    let origin: Option<String> = r.get(15)?;
    let policy: Option<String> = r.get(7)?;
    let repos: String = r.get(12)?;
    Ok((|| {
        let repos: Vec<RepoWorktree> = serde_json::from_str(&repos)?;
        Ok(StoredThread {
            handoff_policy: parse_policy(policy)?,
            fresh_starts: serde_json::from_str(&fresh)?,
            origin: origin.map(|o| serde_json::from_str(&o)).transpose()?,
            worktree: thread
                .worktree
                .clone()
                .map(|w| ThreadWorktree { repos, ..w }),
            ..thread
        })
    })())
}

/// The runs `usage_since` counts, with `?1` the working status and `?2`
/// the start of the span.
const USAGE_RUNS: &str = "(status = ?1 OR (ended_at >= ?2 AND session_id <> ''))";

const RUN_COLUMNS: &str =
    "SELECT id, thread_id, agent_id, session_id, status, started_at, ended_at, runtime,
     waiting_for, skill, model_override, message_id, job_id, found, summary, missed,
     awake_ms, ord, COALESCE(handed_from, retry_of),
     input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_micros,
     compact, ask
     FROM runs";

fn read_run(r: &Row) -> rusqlite::Result<Result<StoredRun>> {
    let status: String = r.get(4)?;
    let run = StoredRun {
        id: RunId(uuid_col(r, 0)?),
        thread: ThreadId(uuid_col(r, 1)?),
        agent: AgentId(uuid_col(r, 2)?),
        session_id: r.get(3)?,
        status: RunStatus::Queued,
        started_at: r.get(5)?,
        ended_at: r.get(6)?,
        runtime: Runtime::ClaudeCode,
        waiting_for: r
            .get::<_, Option<String>>(8)?
            .and_then(|w| Uuid::parse_str(&w).ok())
            .map(RunId),
        skill: r.get(9)?,
        model_override: r.get(10)?,
        message: r
            .get::<_, Option<String>>(11)?
            .and_then(|m| Uuid::parse_str(&m).ok())
            .map(MessageId),
        job: r
            .get::<_, Option<String>>(12)?
            .and_then(|j| Uuid::parse_str(&j).ok())
            .map(JobId),
        found: r.get(13)?,
        summary: r.get(14)?,
        missed: r.get(15)?,
        awake_ms: r.get(16)?,
        ord: r.get(17)?,
        after: r
            .get::<_, Option<String>>(18)?
            .and_then(|a| Uuid::parse_str(&a).ok())
            .map(RunId),
        spend: {
            let n = |i: usize| r.get::<_, i64>(i).map(|n| n.max(0) as u64);
            Spend {
                input_tokens: n(19)?,
                output_tokens: n(20)?,
                cache_read_tokens: n(21)?,
                cache_write_tokens: n(22)?,
                cost_micros: r.get::<_, Option<i64>>(23)?.map(|n| n.max(0) as u64),
            }
        },
        compact: r.get(24)?,
        ask: ask_col(r, 25)?,
    };
    let runtime: String = r.get(7)?;
    Ok(parse_status(&status).and_then(|status| {
        Ok(StoredRun {
            status,
            runtime: parse_runtime(&runtime)?,
            ..run
        })
    }))
}

const MESSAGE_COLUMNS: &str = "id, author_kind, author_agent, body, created_at, run_id, approval_id, quiet, \
     job_message, thread_id, edited, ask";

fn message_row(r: &Row) -> rusqlite::Result<StoredMessage> {
    let id = MessageId(uuid_col(r, 0)?);
    let kind: String = r.get(1)?;
    let author = match kind.as_str() {
        "you" => Author::You,
        "system" => Author::System,
        _ => Author::Agent(AgentId(uuid_col(r, 2)?)),
    };
    Ok(StoredMessage {
        id,
        thread: ThreadId(uuid_col(r, 9)?),
        author,
        body: r.get(3)?,
        created_at: r.get(4)?,
        run: r
            .get::<_, Option<String>>(5)?
            .map(|_| uuid_col(r, 5).map(RunId))
            .transpose()?,
        approval: r
            .get::<_, Option<String>>(6)?
            .map(|_| uuid_col(r, 6).map(ApprovalId))
            .transpose()?,
        quiet: r.get(7)?,
        job_message: r.get(8)?,
        edited: r.get(10)?,
        ask: ask_col(r, 11)?,
        attachments: vec![],
    })
}

fn ask_col(r: &Row, idx: usize) -> rusqlite::Result<Option<AskId>> {
    let text: Option<String> = r.get(idx)?;
    Ok(text.and_then(|t| Uuid::parse_str(&t).ok()).map(AskId))
}

/// Its message's id, then the attachment.
fn attachment_row(r: &Row) -> rusqlite::Result<(MessageId, Attachment)> {
    let attachment = Attachment {
        id: AttachmentId(uuid_col(r, 1)?),
        name: r.get(2)?,
        path: PathBuf::from(r.get::<_, String>(3)?),
        size: r.get::<_, i64>(4)? as u64,
        kind: AttachmentKind::parse(&r.get::<_, String>(5)?),
    };
    Ok((MessageId(uuid_col(r, 0)?), attachment))
}
