//! Lock order: `state`, then `db`, then `terminal`. The change count cache
//! and the file index are each locked on their own, never while taking
//! another lock. No lock is held across an `.await`, nor while git, a
//! setup command or a file read runs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::attachment::Attachment;
use crew_core::build_folders;
use crew_core::claude::{CrewContext, McpWiring, Teammate};
use crew_core::event::{Event, RunStatus, ToolKind};
use crew_core::ids::{AgentId, ApprovalId, ChannelId, MessageId, ProjectId, RunId, ThreadId};
use crew_core::mention::parse_mentions;
use crew_core::project_kind::{NEEDS_REPO, ProjectKind, WorkMode, detect_kind};
use crew_core::scheduler::{Job, Scheduler};
use crew_core::slug::slugify;
use crew_core::store::{
    AgentPriority, ApprovalStatus, Author, RunFilter, Store, StoreError, StoredApproval,
    StoredProject, StoredRun, ThreadOrigin, ThreadWorktree, TitleMode, TitleModel, TitleSettings,
};
use crew_core::worktree::{self, At};
use crew_proto::{
    ConnectScopes, Limits, PermissionAnswer, Request, ServerMsg, SkillInfo, SkillRef, SkillSource,
    skill_key,
};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use uuid::Uuid;

use crate::adapters::{Invocation, RunRequest, adapter_for};
use crate::asks::asks_told;
use crate::attachments::with_files;
use crate::build_folders::for_repo;
use crate::codex_runner::Hooks;
use crate::overview::{ChangeCache, LiveEdit};
use crate::removals::set_aside;
use crate::runner::{RunHandle, RunOutcome, spawn_setup};
use crate::search::FileIndex;
use crate::terminal::{Cmd, TerminalState};

pub const NO_CREW_MCP: &str = "Permission prompts are off: crew-mcp wasn't found next to crewd.";
const YOU_NAME: &str = "You";
const PROJECT_GONE: &str = "Closed because the project was removed.";
const SETUP_ID: &str = "setup";
/// In characters.
const MAX_DESCRIPTION: usize = 280;
const RECENT_RUNS_MS: i64 = 60 * 60 * 1000;

/// With a `thread`, its subscribers get it, and so do `SubscribeAll` clients unless it is an `Event`.
/// Without one, only `SubscribeAll` clients get it. `serial` grows by one per notification, so a
/// subscriber can skip what its backlog already covered.
#[derive(Debug, Clone)]
pub struct Notice {
    pub serial: u64,
    pub thread: Option<ThreadId>,
    pub msg: ServerMsg,
}

pub struct Backlog {
    pub msgs: Vec<ServerMsg>,
    /// Notices with a serial up to this are already in `msgs`.
    pub serial: u64,
}

/// The store plus the serial of the last notice. Notices are sent while
/// this is locked, so a backlog read under the same lock lines up exactly.
pub(crate) struct Db {
    pub(crate) store: Store,
    serial: u64,
}

impl Db {
    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }
}

/// `codex` is `None` when its listing failed and is to be tried again.
#[derive(Clone)]
struct SkillCache {
    claude: Vec<crate::skills::Found>,
    codex: Option<Vec<crate::skills::Found>>,
}

pub(crate) struct Pending {
    pub(crate) skill: Option<SkillRef>,
    pub(crate) model_override: Option<String>,
    pub(crate) message: MessageId,
}

pub(crate) struct State {
    pub(crate) scheduler: Scheduler,
    pub(crate) live: HashMap<RunId, (ThreadId, RunHandle)>,
    pub(crate) pending: HashMap<RunId, Pending>,
    watchers: JoinSet<()>,
    /// Nothing starts after that.
    shutting_down: bool,
    pub(crate) waiting: HashMap<ApprovalId, oneshot::Sender<PermissionAnswer>>,
    /// Agents each live run handed off to with the tool.
    pub(crate) handed: HashMap<RunId, Vec<AgentId>>,
    timers: HashMap<RunId, AbortHandle>,
    /// Limit in minutes.
    timed_out: HashMap<RunId, u32>,
    /// Allow rules a queued run gets for itself only: the call you let a
    /// retry make.
    pub(crate) retry_rules: HashMap<RunId, Vec<String>>,
    /// Live runs stopped to start a queued run now, with that run, and the queued runs to tell so.
    pub(crate) steered: HashMap<RunId, RunId>,
    pub(crate) steering: HashSet<RunId>,
    pub(crate) writers: HashMap<ProjectId, RunId>,
    pub(crate) changing: std::collections::HashSet<ProjectId>,
}

struct Inner {
    db: Mutex<Db>,
    /// A read-only connection for search, so it never holds `db`. `None`
    /// for an in-memory store, where search reads through `db`.
    reader: Option<Mutex<Store>>,
    state: Mutex<State>,
    tx: broadcast::Sender<Notice>,
    bins: CliBins,
    worktrees: PathBuf,
    crew_mcp: Option<(PathBuf, PathBuf)>,
    /// Held while a worktree's slug is picked and the worktree made, so
    /// two threads can't pick the same one.
    slugs: Mutex<()>,
    /// Held while a project is checked against the others and made, so
    /// two can't take one folder at once.
    adding_project: Mutex<()>,
    minute: Duration,
    /// Locked after `db` when both are.
    terminal: Mutex<TerminalState>,
    terminal_cmd: OnceLock<mpsc::UnboundedSender<Cmd>>,
    changes: Mutex<ChangeCache>,
    counted: tokio::sync::Notify,
    /// So git runs a few at a time.
    count_slots: Arc<tokio::sync::Semaphore>,
    /// Extra time each count takes, in ms. Tests set it.
    count_delay_ms: std::sync::atomic::AtomicU64,
    files: Mutex<FileIndex>,
    claude_home: OnceLock<PathBuf>,
    codex_home: OnceLock<PathBuf>,
    grok_home: OnceLock<PathBuf>,
    skills: Mutex<HashMap<ProjectId, SkillCache>>,
    claude_listed: Mutex<HashMap<ProjectId, std::collections::HashSet<String>>>,
    plan_limits: Mutex<Vec<crew_proto::RuntimeLimits>>,
    /// When `agy usage` last ran, in Unix ms.
    gemini_limits_at: Mutex<i64>,
    usage: crate::usage::UsageState,
    /// What crewd keeps about pull requests and `gh`.
    prs: crate::prs::Prs,
    test_builds: crate::test_builds::TestBuilds,
    checks: crate::checks::Checks,
    /// Title runs under way. Shutdown drops them.
    titles: Mutex<JoinSet<()>>,
    clock: crate::jobs::Clock,
    library: OnceLock<crate::library::Library>,
    updates: crate::cli_updates::Updates,
    /// The last full answer to `Runtimes`, so a check needn't probe again.
    runtimes: Mutex<Vec<crew_proto::RuntimeInfo>>,
}

#[derive(Clone)]
pub struct Service(Arc<Inner>);

pub(crate) type Reply = Result<serde_json::Value, String>;

pub const QUICK_ANSWER: Duration = Duration::from_secs(1);

pub(crate) fn json(v: impl Serialize) -> Reply {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

pub(crate) fn log(msg: impl std::fmt::Display) {
    eprintln!("crewd: {msg}");
}

/// `None` means the default: the CLI's `CREW_<NAME>_BIN`, else its name on `PATH`.
#[derive(Debug, Clone, Default)]
pub struct CliBins {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub grok: Option<PathBuf>,
    pub agy: Option<PathBuf>,
    pub runtimes_wait: Option<Duration>,
    /// For tests only: never generate thread titles.
    pub no_title_runs: bool,
    pub latest: crate::cli_updates::Latest,
}

/// What Crew's MCP server is told while controlling Crew is off.
pub const CONTROL_OFF: &str = "Controlling Crew through MCP is turned off. Turn it on in Crew: Settings › General › AI control.";

impl Service {
    /// `bins` overrides the agent CLIs. `crew_mcp` is the crew-mcp binary and crew home passed to every run, if any.
    /// A run's time limit counts in units of `minute`. A subscriber may fall up to `notice_buffer` notifications behind.
    pub fn new(
        store: Store,
        max_runs: usize,
        bins: CliBins,
        worktrees: PathBuf,
        crew_mcp: Option<(PathBuf, PathBuf)>,
        minute: Duration,
        notice_buffer: usize,
    ) -> Service {
        // Nothing waits for permission asks of an earlier crewd any more.
        if let Err(e) = crate::approvals::cancel_stale_permissions(&store) {
            log(format!("couldn't cancel old permission asks: {e}"));
        }
        // Nothing is generating the titles an earlier crewd started.
        if let Err(e) = store.end_stale_titles() {
            log(format!("couldn't end old title runs: {e}"));
        }
        // The run cap from the command line or environment only seeds the
        // setting. Once it is saved, the saved value wins.
        if let Err(e) = store.seed_max_runs(u32::try_from(max_runs).unwrap_or(u32::MAX)) {
            log(format!("couldn't save the run cap: {e}"));
        }
        let limits = store.limits().unwrap_or_else(|e| {
            log(format!("couldn't read the limits: {e}"));
            Limits::default()
        });
        let mut scheduler = Scheduler::new(limits.max_runs as usize);
        scheduler.set_paused(limits.paused);
        let (tx, _) = broadcast::channel(notice_buffer.max(1));
        let reader = store.open_reader().unwrap_or_else(|e| {
            log(format!("couldn't open a reader for search: {e}"));
            None
        });
        Service(Arc::new(Inner {
            reader: reader.map(Mutex::new),
            db: Mutex::new(Db { store, serial: 0 }),
            state: Mutex::new(State {
                scheduler,
                live: HashMap::new(),
                pending: HashMap::new(),
                watchers: JoinSet::new(),
                shutting_down: false,
                waiting: HashMap::new(),
                handed: HashMap::new(),
                timers: HashMap::new(),
                timed_out: HashMap::new(),
                retry_rules: HashMap::new(),
                steered: HashMap::new(),
                steering: HashSet::new(),
                writers: HashMap::new(),
                changing: std::collections::HashSet::new(),
            }),
            tx,
            bins,
            worktrees,
            crew_mcp,
            slugs: Mutex::new(()),
            adding_project: Mutex::new(()),
            minute,
            terminal: Mutex::new(TerminalState::default()),
            terminal_cmd: OnceLock::new(),
            changes: Mutex::new(ChangeCache::default()),
            counted: tokio::sync::Notify::new(),
            count_slots: Arc::new(tokio::sync::Semaphore::new(crate::overview::GIT_AT_ONCE)),
            count_delay_ms: std::sync::atomic::AtomicU64::new(0),
            files: Mutex::new(FileIndex::default()),
            claude_home: OnceLock::new(),
            codex_home: OnceLock::new(),
            grok_home: OnceLock::new(),
            skills: Mutex::new(HashMap::new()),
            claude_listed: Mutex::new(HashMap::new()),
            plan_limits: Mutex::new(Vec::new()),
            gemini_limits_at: Mutex::new(0),
            usage: Default::default(),
            prs: crate::prs::Prs::default(),
            test_builds: crate::test_builds::TestBuilds::default(),
            checks: crate::checks::Checks::default(),
            titles: Mutex::new(JoinSet::new()),
            clock: crate::jobs::Clock::default(),
            library: OnceLock::new(),
            updates: crate::cli_updates::Updates::default(),
            runtimes: Mutex::new(Vec::new()),
        }))
    }

    /// Fills each new agent's MCP servers from its past runs.
    pub(crate) fn migrate_lean(&self) {
        match crate::lean_migration::migrate_lean(&self.db().store) {
            Ok(0) => {}
            Ok(n) => log(format!("kept the MCP servers {n} agents used before")),
            Err(e) => log(format!("couldn't fill the agents' MCP servers: {e}")),
        }
    }

    pub(crate) fn cli_homes(&self) -> crate::mcp_sources::CliHomes {
        crate::mcp_sources::CliHomes {
            claude: self.0.claude_home.get().cloned(),
            codex: self.0.codex_home.get().cloned(),
            grok: self.0.grok_home.get().cloned(),
        }
    }

    pub fn set_codex_home(&self, home: PathBuf) {
        let _ = self.0.codex_home.set(home);
    }

    pub fn set_grok_home(&self, home: PathBuf) {
        let _ = self.0.grok_home.set(home);
    }

    /// Without it, only a project's skills are found.
    pub fn set_claude_home(&self, home: PathBuf) {
        let _ = self.0.claude_home.set(home);
    }

    pub(crate) fn set_library(&self, library: crate::library::Library) {
        let _ = self.0.library.set(library);
    }

    pub(crate) fn library(&self) -> Option<&crate::library::Library> {
        self.0.library.get()
    }

    pub fn notices(&self) -> broadcast::Receiver<Notice> {
        self.0.tx.subscribe()
    }

    /// The file of a skill found earlier in the project, or an empty path
    /// when it hasn't been looked for since crewd started.
    pub(crate) fn cached_skill_path(
        &self,
        project: ProjectId,
        runtime: &Runtime,
        name: &str,
    ) -> String {
        let skills = self.0.skills.lock().unwrap_or_else(PoisonError::into_inner);
        skills
            .get(&project)
            .and_then(|cache| {
                cache
                    .claude
                    .iter()
                    .chain(cache.codex.iter().flatten())
                    .find(|f| f.runtime == *runtime && f.name == name)
                    .map(|f| f.path.clone())
            })
            .unwrap_or_default()
    }

    pub(crate) fn usage(&self) -> &crate::usage::UsageState {
        &self.0.usage
    }

    pub(crate) fn plan_limits_now(&self) -> Vec<crew_proto::RuntimeLimits> {
        self.0.plan_limits.lock().unwrap().clone()
    }

    pub(crate) fn clock(&self) -> &crate::jobs::Clock {
        &self.0.clock
    }

    /// For new runs, setup commands and test builds.
    pub(crate) fn agent_priority(&self) -> AgentPriority {
        self.db().store.agent_priority().unwrap_or_default()
    }

    pub(crate) fn db(&self) -> MutexGuard<'_, Db> {
        self.0.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn minute(&self) -> Duration {
        self.0.minute
    }

    /// Expires old stopped calls now and then every twenty-fourth of
    /// their lifetime, an hour in real time.
    pub(crate) fn sweep_blocked(&self) -> tokio::task::JoinHandle<()> {
        let svc = self.clone();
        let every = (self.blocked_ttl() / 24).max(Duration::from_millis(10));
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            loop {
                tick.tick().await;
                svc.expire_old_blocked();
            }
        })
    }

    /// The live runs whose process started, by process id. Each process
    pub(crate) fn live_run_pids(&self) -> Vec<(i32, RunId)> {
        self.state()
            .live
            .iter()
            .filter_map(|(run, (_, handle))| {
                let pid = i32::try_from(handle.pid()?).ok()?;
                Some((pid, *run))
            })
            .collect()
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn changes(&self) -> MutexGuard<'_, ChangeCache> {
        self.0
            .changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn with_reader<T>(&self, f: impl FnOnce(&Store) -> T) -> T {
        match &self.0.reader {
            Some(reader) => f(&reader.lock().unwrap_or_else(PoisonError::into_inner)),
            None => f(&self.db().store),
        }
    }

    /// The run's events, or none when its packed ones can't be read.
    pub(crate) fn readable_events(
        store: &Store,
        run: RunId,
    ) -> Result<Vec<(u64, Event)>, StoreError> {
        store.events(run, 0).or_else(|e| match e {
            StoreError::PackedEvents { .. } => {
                log(e);
                Ok(Vec::new())
            }
            e => Err(e),
        })
    }

    pub(crate) fn files(&self) -> MutexGuard<'_, FileIndex> {
        self.0.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn changes_may_differ(&self, thread: ThreadId) {
        {
            let mut cache = self.changes();
            cache.invalidate(thread);
            cache.forget_edits(thread);
        }
        self.files_may_differ(thread);
    }

    pub(crate) fn counted(&self) -> tokio::sync::futures::Notified<'_> {
        self.0.counted.notified()
    }

    pub(crate) fn notify_counted(&self) {
        self.0.counted.notify_waiters();
    }

    pub(crate) fn count_slots(&self) -> Arc<tokio::sync::Semaphore> {
        self.0.count_slots.clone()
    }

    pub(crate) fn count_delay(&self) -> Duration {
        Duration::from_millis(
            self.0
                .count_delay_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    pub(crate) fn checks_state(&self) -> &crate::checks::Checks {
        &self.0.checks
    }

    pub fn set_check_reply_deadline(&self, deadline: Option<Duration>) {
        self.0.checks.set_reply_deadline(deadline);
    }

    pub(crate) fn test_builds_state(&self) -> &crate::test_builds::TestBuilds {
        &self.0.test_builds
    }

    pub(crate) fn pr_state(&self) -> &crate::prs::Prs {
        &self.0.prs
    }

    /// Makes each change count take `delay` longer, for tests.
    pub fn set_count_delay(&self, delay: Duration) {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.0
            .count_delay_ms
            .store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// At most once every few seconds.
    fn note_edit(&self, thread: ThreadId, event: &Event) {
        match event {
            Event::ToolCall {
                id,
                kind: ToolKind::Edit | ToolKind::Create,
                ..
            } => {
                self.changes().edit_started(thread, id.clone());
            }
            Event::ToolResult { id, .. } => {
                let live = {
                    let mut cache = self.changes();
                    if !cache.edit_finished(thread, id) {
                        return;
                    }
                    cache.invalidate_live(thread, std::time::Instant::now())
                };
                match live {
                    LiveEdit::Dropped => self.thread_overview_stale(thread),
                    LiveEdit::Held { wait, first: true } => {
                        let svc = self.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(wait).await;
                            let dropped =
                                svc.changes().apply_due(thread, std::time::Instant::now());
                            if dropped {
                                svc.thread_overview_stale(thread);
                            }
                        });
                    }
                    LiveEdit::Held { first: false, .. } => {}
                }
            }
            _ => {}
        }
    }

    pub(crate) fn thread_overview_stale(&self, thread: ThreadId) {
        let channel = match self.db().store.thread(thread) {
            Ok(t) => t.channel,
            Err(e) => {
                log(format!("couldn't read thread {thread}: {e}"));
                return;
            }
        };
        self.overview_stale(channel);
    }

    pub(crate) fn overview_stale(&self, channel: ChannelId) {
        let mut db = self.db();
        self.publish_global(&mut db, ServerMsg::ChannelOverviewStale { channel });
    }

    pub(crate) fn terminal(&self) -> MutexGuard<'_, TerminalState> {
        self.0
            .terminal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set_terminal_cmd(&self, tx: mpsc::UnboundedSender<Cmd>) {
        if self.0.terminal_cmd.set(tx).is_err() {
            log("the terminal session watcher was already started");
        }
    }

    pub(crate) fn send_terminal_cmd(&self, cmd: Cmd) -> Result<(), String> {
        let tx = self
            .0
            .terminal_cmd
            .get()
            .ok_or("Terminal sessions are off.")?;
        tx.send(cmd)
            .map_err(|_| "Terminal sessions stopped.".to_string())
    }

    pub(crate) fn bins(&self) -> &CliBins {
        &self.0.bins
    }

    pub(crate) fn worktrees(&self) -> &Path {
        &self.0.worktrees
    }

    pub(crate) fn is_crew_session(&self, session: &str) -> bool {
        self.db()
            .store
            .has_run_session(session)
            .unwrap_or_else(|e| {
                log(format!("couldn't look up session {session}: {e}"));
                false
            })
    }

    /// Everything except `Hello`, `Subscribe`, `SubscribeAll` and `PermissionAsk`, which belong to the connection.
    /// `ThreadDiff`, `Commit`, `Discard`, `ChannelOverview`, `Runtimes`, `RunJobNow` and `TestJob` can take a while.
    pub async fn handle(&self, req: Request) -> Reply {
        self.refuse_removed(&req)?;
        match req {
            Request::ThreadDiff { thread } => self.thread_changes(thread).await,
            Request::CheckPrs => {
                self.check_prs(true).await;
                Ok(serde_json::Value::Null)
            }
            Request::OpenPr {
                thread,
                title,
                base,
                repos,
                body,
            } => self.open_pr(thread, title, base, repos, body).await,
            Request::SuggestCommitMessage { thread } => self.suggest_commit(thread).await,
            Request::SuggestPr { thread } => self.suggest_pr(thread).await,
            Request::CleanUp { thread, force } => self.clean_up(thread, force).await,
            Request::DiskUsage => self.disk_usage().await,
            Request::BuildFolders { project } => self.build_folders(project).await,
            Request::SetBuildFolders { project, folders } => {
                self.set_build_folders(project, folders)
            }
            Request::PrsToTry { project } => self.prs_to_try(project).await,
            Request::StartTestBuild {
                project,
                prs,
                command,
            } => self.start_test_build(project, prs, command).await,
            Request::StopTestBuild { project } => self.stop_test_build(project).await,
            Request::TestBuilds => self.list_test_builds(),
            Request::FreeDisk { path, what } => self.free_disk(path, what).await,
            Request::PrDetails { thread, repo } => self.pr_details(thread, repo).await,
            Request::PrThreads { thread, repo } => self.pr_threads(thread, repo).await,
            Request::PrAct {
                thread,
                repo,
                action,
            } => self.pr_act(thread, repo, action).await,
            Request::LookUpPr { channel, pr } => self.look_up_pr(channel, pr).await,
            Request::StartReview {
                channel,
                pr,
                message,
            } => self.start_review(channel, pr, message).await,
            Request::UpdateReview { thread } => self.update_review(thread).await,
            Request::SendFindings { thread } => self.send_findings(thread),
            Request::FindingsTarget { thread } => self.findings_target_of(thread),
            Request::SetAutoFix { thread, repo, on } => self.set_auto_fix(thread, &repo, on),
            Request::EditQueued { run, body } => {
                self.edit_queued(run, &body)?;
                Ok(serde_json::Value::Null)
            }
            Request::TakeBack { run } => json(self.take_back(run)?),
            Request::SteerNow { run } => {
                self.steer_now(run)?;
                Ok(serde_json::Value::Null)
            }
            Request::ReviewTool { run, tool, args } => self.review_tool(run, &tool, args).await,
            req @ (Request::LibraryIndex { .. }
            | Request::LibraryItem { .. }
            | Request::AddLibraryAgent { .. }
            | Request::LibraryUpdates
            | Request::ApplyLibraryUpdate { .. }
            | Request::KeepLibraryVersion { .. }
            | Request::LibrarySkillFolders
            | Request::TeamTemplates
            | Request::AddLibraryTeam { .. }
            | Request::ResolveTeam { .. }) => self.library_request(req).await,
            // A connection sends this one with its progress; here nobody hears the progress.
            Request::InstallLibrarySkill {
                slug,
                runtimes,
                name,
                replace,
                hash,
            } => {
                let (tx, _) = tokio::sync::mpsc::channel(1);
                self.install_library_skill(slug, runtimes, name, replace, hash, tx)
                    .await
            }
            req @ (Request::UsageSummary { .. }
            | Request::UsageFirst
            | Request::UsageLimits
            | Request::SetLiveLimits { .. }) => self.usage_request(req).await,
            req @ (Request::AddDraft { .. }
            | Request::EditDraft { .. }
            | Request::DropDraft { .. }
            | Request::ApproveDraft { .. }
            | Request::SetReviewVerdict { .. }
            | Request::ApproveReview { .. }
            | Request::SetAutoSend { .. }
            | Request::SendReview { .. }
            | Request::SetAiApproval { .. }) => self.draft_request(req, None).await,
            Request::Commit {
                thread,
                repo,
                message,
            } => self.commit_in(thread, repo, &message).await,
            Request::Discard {
                thread,
                repos,
                delete_branch,
            } => self.discard_in(thread, repos, delete_branch).await,
            Request::ArchiveChannel { channel, stop_runs } => {
                self.archive_channel(channel, stop_runs).await
            }
            Request::RestorePreview { run } => self.restore_preview(run).await,
            Request::RestoreRun { run } => self.restore_run(run).await,
            Request::RunCheck {
                run,
                tool,
                name,
                filter,
                package,
            } => json(self.run_check(run, &tool, name, filter, package).await?),
            Request::TryCheck { project, check } => json(self.try_check(project, check).await?),
            Request::InstallSuggestion {
                project,
                id,
                command,
            } => json(self.install_suggestion(project, id, command).await?),
            Request::ViewImage { run, path, crop } => {
                json(self.view_image(run, &path, crop).await?)
            }
            Request::UndoRestore { thread } => self.undo_restore(thread).await,
            Request::InspectFolder { path } => self.inspect_folder(path).await,
            Request::CreateProject {
                name,
                root,
                main_branch,
                work_mode,
                copy_files,
                setup_command,
            } => {
                let svc = self.clone();
                let made = blocking(move || {
                    svc.create_project(NewProject {
                        name: &name,
                        root: Path::new(&root),
                        main: &main_branch,
                        work_mode,
                        copy_files: &copy_files,
                        setup_command: setup_command.as_deref(),
                    })
                })
                .await?;
                json(made)
            }
            Request::ChannelOverview { channel } => self.channel_overview(channel).await,
            Request::ThreadSummaries { project, channels } => {
                self.thread_summaries(project, channels).await
            }
            Request::Runtimes => self.runtimes().await,
            Request::RuntimeConnections => json(self.runtime_connections().await),
            Request::CheckUpdates => json(self.check_updates().await),
            Request::ConnectCli { runtime, scopes } => {
                self.connect_cli(runtime, Some(scopes)).await
            }
            Request::DisconnectCli { runtime } => self.connect_cli(runtime, None).await,
            Request::Skills {
                project,
                force_reload,
            } => self.skills(project, force_reload).await,
            Request::Search {
                query,
                project,
                limit,
            } => self.search(query, project, limit).await,
            Request::ProjectOverview { project, light } => {
                self.project_overview(project, light).await
            }
            Request::AgentProfile { agent } => self.agent_profile(agent).await,
            Request::RunJobNow { job } => json(self.run_job_now(job).await?),
            Request::TestJob { job } => json(self.test_job(job).await?),
            Request::CheckFile { path } => {
                json(blocking(move || crate::attachments::check_file(&path)).await?)
            }
            Request::StartFromReply {
                message,
                title,
                body,
                skill,
                model_override,
                attachments,
            } => {
                self.start_from_reply(message, title, body, skill, model_override, attachments)
                    .await
            }
            Request::ReplyFiles { message } => self.reply_files(message).await,
            Request::EarlierMessages { message, thread } => self.earlier_of(message, thread),
            Request::PostMessage {
                thread,
                body,
                skill,
                model_override,
                attachments,
            } if !attachments.is_empty() => {
                let dir = self.attachments_of(thread);
                let files = blocking(move || crate::attachments::store(&dir, &attachments)).await?;
                let posted =
                    self.post_as(thread, Author::You, &body, skill, model_override, &files);
                if posted.is_err() {
                    crate::attachments::discard(&files);
                }
                json(posted?)
            }
            other => self.handle_now(other),
        }
    }

    /// Refuses a write into a removed project. The writes that start runs
    /// check again under the lock they write with.
    fn refuse_removed(&self, req: &Request) -> Result<(), String> {
        let db = self.db();
        let open = match req {
            Request::PostMessage { thread, .. }
            | Request::RenameThread { thread, .. }
            | Request::ArchiveThread { thread, .. }
            | Request::SetThreadHandoff { thread, .. }
            | Request::AllowMoreHandoffs { thread, .. }
            | Request::Commit { thread, .. }
            | Request::Discard { thread, .. } => db.store.ensure_thread_open(*thread),
            Request::CreateThread { channel, .. }
            | Request::UpdateChannel { channel, .. }
            | Request::AddChannelAgents { channel, .. }
            | Request::SetChannelHandoff { channel, .. } => db.store.ensure_channel_open(*channel),
            Request::CreateChannel { project, .. }
            | Request::UpdateProject { project, .. }
            | Request::RenameProject { project, .. }
            | Request::RemoveProject { project }
            | Request::StartTestBuild { project, .. }
            | Request::SetAsksOn { project, .. }
            | Request::ForgetAllowed { project, .. }
            | Request::SetAnswerer { project, .. }
            | Request::PinProject { project, .. } => db.store.ensure_project_open(*project),
            _ => Ok(()),
        };
        open.map_err(|e| e.to_string())
    }

    fn handle_now(&self, req: Request) -> Reply {
        match req {
            Request::UpgradeCli { runtime } => self.upgrade_cli(runtime),
            Request::ConnectCommand { runtime, scopes } => match scopes {
                Some(scopes) => {
                    let (bin, home) = self.connect_target()?;
                    json(crate::cli_connect::connect_argv(
                        &runtime,
                        &bin,
                        home.as_deref(),
                        &scopes,
                    ))
                }
                None => json(crate::cli_connect::disconnect_command(&runtime)),
            },
            Request::Hello { .. }
            | Request::Subscribe { .. }
            | Request::SubscribeAll
            | Request::SubscribeTerminal { .. }
            | Request::UnsubscribeTerminal { .. }
            | Request::PermissionAsk { .. } => {
                Err("This request is handled by the connection.".into())
            }
            Request::CreateChannel {
                project,
                name,
                agents,
                own_agents,
            } => {
                let listed = !agents.is_empty();
                let mut db = self.db();
                db.store
                    .ensure_project_open(project)
                    .map_err(|e| e.to_string())?;
                let channel = db
                    .store
                    .in_transaction(|s| {
                        let channel = s.create_channel(project, &name)?;
                        let live: Vec<AgentId> = agents
                            .into_iter()
                            .filter(|a| s.agent(*a).is_ok_and(|a| a.deleted_at.is_none()))
                            .collect();
                        if own_agents || listed {
                            s.set_channel_agents(channel, &live)?;
                        }
                        Ok(channel)
                    })
                    .map_err(|e| e.to_string())?;
                self.channel_changed(&mut db, channel)?;
                json(channel)
            }
            Request::ChannelAgents { channel } => {
                let db = self.db();
                db.store.channel(channel).map_err(|e| e.to_string())?;
                let agents: Vec<AgentId> = db
                    .store
                    .channel_agents(channel)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .filter(|a| db.store.agent(*a).is_ok_and(|a| a.deleted_at.is_none()))
                    .collect();
                json(agents)
            }
            Request::AddChannelAgents { channel, agents } => {
                let mut db = self.db();
                let all = db
                    .store
                    .in_transaction(|s| {
                        let mut all = s.channel_agents(channel)?;
                        if !s.channel(channel)?.own_agents {
                            return Ok(all);
                        }
                        for agent in agents {
                            if !all.contains(&agent)
                                && s.agent(agent).is_ok_and(|a| a.deleted_at.is_none())
                            {
                                all.push(agent);
                            }
                        }
                        s.set_channel_agents(channel, &all)?;
                        Ok(all)
                    })
                    .map_err(|e| e.to_string())?;
                self.channel_changed(&mut db, channel)?;
                let live = all
                    .into_iter()
                    .filter(|a| db.store.agent(*a).is_ok_and(|a| a.deleted_at.is_none()))
                    .collect::<Vec<_>>();
                json(live)
            }
            Request::CreateAgent { spec } => {
                let mut db = self.db();
                let agent = db.store.create_agent(&spec).map_err(|e| e.to_string())?;
                self.agent_changed(&mut db, agent)?;
                json(agent)
            }
            Request::UpdateAgent { agent, spec } => {
                let mut db = self.db();
                db.store
                    .update_agent(agent, &spec)
                    .map_err(|e| e.to_string())?;
                self.agent_changed(&mut db, agent)?;
                Ok(serde_json::Value::Null)
            }
            Request::DeleteAgent { agent } => {
                self.delete_agent(agent)?;
                Ok(serde_json::Value::Null)
            }
            Request::CreateThread {
                channel,
                title,
                first_line,
            } => json(
                self.create_thread(channel, &title, !first_line)
                    .map_err(|e| e.to_string())?,
            ),
            Request::RenameThread { thread, title } => {
                let title = title.trim();
                if title.is_empty() {
                    return Err("Give the thread a title.".into());
                }
                let mut db = self.db();
                db.store
                    .rename_thread(thread, title)
                    .map_err(|e| e.to_string())?;
                self.thread_changed(&mut db, thread)?;
                Ok(serde_json::Value::Null)
            }
            Request::ArchiveThread { thread, archived } => {
                self.archive_thread(thread, archived)?;
                if archived {
                    self.sweep_scratch();
                }
                Ok(serde_json::Value::Null)
            }
            Request::RestoreChannel { channel } => self.restore_channel(channel),
            Request::UpdateChannel {
                channel,
                name,
                description,
            } => {
                self.update_channel(channel, &name, description.trim())?;
                Ok(serde_json::Value::Null)
            }
            Request::PostMessage {
                thread,
                body,
                skill,
                model_override,
                attachments: _,
            } => json(self.post_message(thread, &body, skill, model_override)?),
            Request::CheckFile { .. }
            | Request::StartFromReply { .. }
            | Request::ReplyFiles { .. }
            | Request::EarlierMessages { .. } => unreachable!("handled in `handle`"),
            Request::SetSkillShown {
                runtime,
                source,
                name,
                shown,
                project,
            } => {
                let key = match (&source, project) {
                    (SkillSource::Project, None) => {
                        return Err("Say which project the skill is in.".into());
                    }
                    // Only a project's own skill's key holds the project.
                    (_, project) => {
                        skill_key(&runtime, &source, &name, project.unwrap_or_default())
                    }
                };
                self.db()
                    .store
                    .set_skill_shown(&key, shown)
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::StopRun { run } => {
                self.stop_run(run)?;
                Ok(serde_json::Value::Null)
            }
            Request::StopThread { thread } => {
                self.stop_thread(thread).map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::StopAll => {
                self.stop_all().map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::SetLimits { limits } => {
                self.set_limits(limits)?;
                Ok(serde_json::Value::Null)
            }
            Request::SetTitleSettings { titles } => {
                let mut db = self.db();
                db.store
                    .set_title_settings(&titles)
                    .map_err(|e| e.to_string())?;
                self.publish_global(&mut db, ServerMsg::TitleSettingsChanged { titles });
                Ok(serde_json::Value::Null)
            }
            Request::ListMcpServers { runtime, project } => {
                let root = match project {
                    Some(p) => Some(self.db().store.project(p).map_err(|e| e.to_string())?.root),
                    None => None,
                };
                json(crate::mcp_sources::list(
                    &runtime,
                    root.as_deref(),
                    &self.cli_homes(),
                ))
            }
            Request::CompactContext { thread, agent } => json(self.compact_context(thread, agent)?),
            Request::StartFresh { thread, agent } => json(self.start_fresh(thread, agent)?),
            Request::UndoStartFresh { thread, agent } => {
                json(self.undo_start_fresh(thread, agent)?)
            }
            Request::StartingContext { agent } => json(
                self.with_reader(|store| store.starting_contexts(agent))
                    .map_err(|e| e.to_string())?,
            ),
            Request::AgentTools { agent } => json(
                &self
                    .db()
                    .store
                    .agent_tools(agent)
                    .map_err(|e| e.to_string())?,
            ),
            Request::SetAgentTools { agent, tools } => {
                let db = self.db();
                db.store.agent(agent).map_err(|e| e.to_string())?;
                let tools = crew_core::agent::AgentTools {
                    migrated: true,
                    ..tools
                };
                db.store
                    .set_agent_tools(agent, &tools)
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::SetAgentPriority { priority } => {
                let mut db = self.db();
                db.store
                    .set_agent_priority(priority)
                    .map_err(|e| e.to_string())?;
                self.publish_global(&mut db, ServerMsg::AgentPriorityChanged { priority });
                Ok(serde_json::Value::Null)
            }
            Request::CheckPrs => unreachable!("handled in `handle`"),
            Request::LibraryIndex { .. }
            | Request::LibraryItem { .. }
            | Request::AddLibraryAgent { .. }
            | Request::LibraryUpdates
            | Request::ApplyLibraryUpdate { .. }
            | Request::KeepLibraryVersion { .. }
            | Request::InstallLibrarySkill { .. }
            | Request::LibrarySkillFolders
            | Request::TeamTemplates
            | Request::AddLibraryTeam { .. }
            | Request::ResolveTeam { .. } => unreachable!("handled in `handle`"),
            Request::UsageSummary { .. }
            | Request::UsageFirst
            | Request::UsageLimits
            | Request::SetLiveLimits { .. } => unreachable!("handled in `handle`"),
            Request::OpenPr { .. }
            | Request::SuggestCommitMessage { .. }
            | Request::SuggestPr { .. } => unreachable!("handled in `handle`"),
            Request::CleanUp { .. } => unreachable!("handled in `handle`"),
            Request::DiskUsage
            | Request::BuildFolders { .. }
            | Request::SetBuildFolders { .. }
            | Request::FreeDisk { .. }
            | Request::PrsToTry { .. }
            | Request::StartTestBuild { .. }
            | Request::StopTestBuild { .. }
            | Request::TestBuilds => unreachable!("handled in `handle`"),
            Request::PrDetails { .. } | Request::PrThreads { .. } => {
                unreachable!("handled in `handle`")
            }
            Request::PrAct { .. } => unreachable!("handled in `handle`"),
            Request::LookUpPr { .. } => unreachable!("handled in `handle`"),
            Request::StartReview { .. }
            | Request::SendFindings { .. }
            | Request::FindingsTarget { .. }
            | Request::SetAutoFix { .. } => {
                unreachable!("handled in `handle`")
            }
            Request::UpdateReview { .. } | Request::ReviewTool { .. } => {
                unreachable!("handled in `handle`")
            }
            Request::EditQueued { .. } | Request::TakeBack { .. } | Request::SteerNow { .. } => {
                unreachable!("handled in `handle`")
            }
            Request::AddDraft { .. }
            | Request::EditDraft { .. }
            | Request::DropDraft { .. }
            | Request::ApproveDraft { .. }
            | Request::SetReviewVerdict { .. }
            | Request::ApproveReview { .. }
            | Request::SetAutoSend { .. }
            | Request::SendReview { .. }
            | Request::SetAiApproval { .. } => unreachable!("handled in `handle`"),
            Request::SetControl { on } => {
                let mut db = self.db();
                db.store.set_control(on).map_err(|e| e.to_string())?;
                self.publish_global(&mut db, ServerMsg::ControlChanged { on });
                Ok(serde_json::Value::Null)
            }
            // Not knowing the setting is not a yes.
            Request::ControlHello => match self.db().store.control() {
                Ok(true) => Ok(serde_json::Value::Null),
                _ => Err(CONTROL_OFF.into()),
            },
            Request::SetPrSettings { settings } => {
                let mut db = self.db();
                db.store
                    .set_auto_cleanup(settings.auto_cleanup)
                    .map_err(|e| e.to_string())?;
                self.publish_global(&mut db, ServerMsg::PrSettingsChanged { settings });
                Ok(serde_json::Value::Null)
            }
            Request::RunHistory { before, limit } => json(
                self.db()
                    .store
                    .run_history(before, limit)
                    .map_err(|e| e.to_string())?,
            ),
            Request::PlanLimits => json(self.0.plan_limits.lock().unwrap().clone()),
            Request::UsageSince { since_ms } => json(
                self.db()
                    .store
                    .usage_since(since_ms, now_ms())
                    .map_err(|e| e.to_string())?,
            ),
            Request::ListRuns { status } => {
                let filter = RunFilter {
                    status,
                    thread: None,
                };
                json(self.db().store.runs(filter).map_err(|e| e.to_string())?)
            }
            Request::ListAgents { include_deleted } => {
                let agents = self.db().store.all_agents().map_err(|e| e.to_string())?;
                json(
                    agents
                        .into_iter()
                        .filter(|a| include_deleted || a.deleted_at.is_none())
                        .collect::<Vec<_>>(),
                )
            }
            Request::ListProjects => json(self.db().store.projects().map_err(|e| e.to_string())?),
            Request::ListChannels { project } => json(
                self.db()
                    .store
                    .channels(project)
                    .map_err(|e| e.to_string())?,
            ),
            Request::ListThreads { channel } => json(
                self.db()
                    .store
                    .threads(channel)
                    .map_err(|e| e.to_string())?,
            ),
            Request::UpdateProject {
                project,
                setup_command,
                copy_files,
            } => {
                let mut db = self.db();
                db.store
                    .set_project_setup(project, setup_command.as_deref(), &copy_files)
                    .map_err(|e| e.to_string())?;
                self.project_changed(&mut db, project)?;
                Ok(serde_json::Value::Null)
            }
            Request::ThreadDiff { .. }
            | Request::CreateProject { .. }
            | Request::InspectFolder { .. }
            | Request::Commit { .. }
            | Request::Discard { .. }
            | Request::RestorePreview { .. }
            | Request::ArchiveChannel { .. }
            | Request::RestoreRun { .. }
            | Request::RunCheck { .. }
            | Request::TryCheck { .. }
            | Request::InstallSuggestion { .. }
            | Request::ViewImage { .. }
            | Request::UndoRestore { .. }
            | Request::ChannelOverview { .. }
            | Request::ThreadSummaries { .. }
            | Request::Search { .. }
            | Request::ProjectOverview { .. }
            | Request::AgentProfile { .. }
            | Request::RunJobNow { .. }
            | Request::TestJob { .. }
            | Request::Skills { .. }
            | Request::Runtimes
            | Request::RuntimeConnections
            | Request::CheckUpdates
            | Request::ConnectCli { .. }
            | Request::DisconnectCli { .. } => {
                Err("This request is slow and is handled elsewhere.".into())
            }
            Request::RenameProject { project, name } => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("Give the project a name.".into());
                }
                let mut db = self.db();
                db.store
                    .rename_project(project, name)
                    .map_err(|e| e.to_string())?;
                self.project_changed(&mut db, project)?;
                Ok(serde_json::Value::Null)
            }
            Request::RemoveProject { project } => {
                self.remove_project(project)?;
                self.sweep_scratch();
                let svc = self.clone();
                tokio::spawn(async move { svc.end_project_test_build(project).await });
                Ok(serde_json::Value::Null)
            }
            Request::PinProject { project, pinned } => {
                let mut db = self.db();
                db.store
                    .pin_project(project, pinned)
                    .map_err(|e| e.to_string())?;
                self.project_changed(&mut db, project)?;
                Ok(serde_json::Value::Null)
            }
            Request::CreateJob { job } => json(self.create_job(job)?),
            Request::UpdateJob { job, patch } => {
                self.update_job(job, patch)?;
                Ok(serde_json::Value::Null)
            }
            Request::DeleteJob { job } => {
                self.delete_job(job)?;
                Ok(serde_json::Value::Null)
            }
            Request::SetJobEnabled { job, enabled } => {
                self.set_job_enabled(job, enabled)?;
                Ok(serde_json::Value::Null)
            }
            Request::Report {
                run,
                found,
                summary,
            } => {
                self.report(run, found, summary)?;
                Ok(serde_json::Value::Null)
            }
            Request::Handoff { run, agent, brief } => json(self.handoff(run, &agent, brief)?),
            Request::AskProject { .. }
            | Request::AnswerAsk { .. }
            | Request::RetryAsk { .. }
            | Request::ProjectAsks { .. }
            | Request::SetAsksOn { .. }
            | Request::ForgetAllowed { .. }
            | Request::SetAnswerer { .. } => self.handle_ask(req),
            Request::AttachImage { run, path, caption } => {
                json(self.attach_image(run, &path, caption)?)
            }
            Request::ProjectChecks { project } => json(self.project_checks(project)?),
            Request::StopCheck { thread, check } => {
                self.checks().stop_check(thread, &check);
                Ok(serde_json::Value::Null)
            }
            Request::Savings { from_ms, to_ms } => json(self.savings(from_ms, to_ms)?),
            Request::StopInstall { project } => {
                self.stop_install(project);
                Ok(serde_json::Value::Null)
            }
            Request::UndoInstall { project, id } => {
                self.undo_install(project, &id)?;
                Ok(serde_json::Value::Null)
            }
            Request::DismissSuggestion { project, id } => {
                self.dismiss_suggestion(project, &id, true)?;
                Ok(serde_json::Value::Null)
            }
            Request::UndismissSuggestion { project, id } => {
                self.dismiss_suggestion(project, &id, false)?;
                Ok(serde_json::Value::Null)
            }
            Request::AgentChecks { agent } => json(
                self.db()
                    .store
                    .agent_checks(agent)
                    .map_err(|e| e.to_string())?,
            ),
            Request::SetAgentChecks { agent, checks } => {
                self.db()
                    .store
                    .set_agent_checks(agent, &checks)
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::ClearDismissed { project } => {
                self.db()
                    .store
                    .clear_dismissed(project)
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::SetProjectChecks { project, checks } => {
                self.db()
                    .store
                    .set_checks(project, checks.as_deref())
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::ListApprovals { thread } => json(
                self.db()
                    .store
                    .pending_approvals(thread)
                    .map_err(|e| e.to_string())?,
            ),
            Request::Decide {
                approval,
                approve,
                brief,
            } => {
                self.decide(approval, approve, brief)?;
                Ok(serde_json::Value::Null)
            }
            Request::AskAnotherWay { approval } => {
                self.ask_another_way(approval)?;
                Ok(serde_json::Value::Null)
            }
            Request::AllowMoreHandoffs { thread, n } => {
                self.allow_more_handoffs(thread, n)
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::SetThreadHandoff {
                thread,
                policy,
                budget,
            } => {
                let mut db = self.db();
                db.store
                    .set_thread_handoff(thread, policy, budget)
                    .map_err(|e| e.to_string())?;
                self.thread_changed(&mut db, thread)?;
                Ok(serde_json::Value::Null)
            }
            Request::SetChannelHandoff {
                channel,
                policy,
                budget,
            } => {
                let mut db = self.db();
                db.store
                    .set_channel_handoff(channel, policy, budget)
                    .map_err(|e| e.to_string())?;
                self.channel_changed(&mut db, channel)?;
                Ok(serde_json::Value::Null)
            }
        }
    }

    pub(crate) fn project_changed(&self, db: &mut Db, project: ProjectId) -> Result<(), String> {
        let project = db.store.project(project).map_err(|e| e.to_string())?;
        self.publish_global(db, ServerMsg::ProjectChanged { project });
        // Sessions may belong to it now.
        self.rescan_terminal();
        Ok(())
    }

    /// A check that takes longer than the wait (default [`QUICK_ANSWER`]) is answered with what was found on `PATH`;
    /// `SubscribeAll` clients get the whole of it once it ends.
    async fn runtimes(&self) -> Reply {
        let (tx, rx) = oneshot::channel();
        let service = self.clone();
        tokio::spawn(async move {
            let full = crate::runtimes::detect(&service.0.bins).await;
            let full = service.remember_runtimes(full);
            if let Err(full) = tx.send(full) {
                let mut db = service.db();
                service.publish_global(&mut db, ServerMsg::RuntimesChanged { runtimes: full });
            }
        });
        let wait = self.0.bins.runtimes_wait.unwrap_or(QUICK_ANSWER);
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(full)) => json(full),
            _ => {
                let mut found = crate::runtimes::found(&self.0.bins);
                self.0.updates.apply(&mut found);
                self.keep_crew_mcp(&mut found);
                json(found)
            }
        }
    }

    /// The crew-mcp Connect adds, and Crew's home when it isn't `~/.crew`.
    fn connect_target(&self) -> Result<(PathBuf, Option<PathBuf>), String> {
        let Some((bin, home)) = self.0.crew_mcp.clone() else {
            return Err("Crew's MCP server isn't installed beside crewd.".into());
        };
        let default = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".crew"));
        let home = (default.as_deref() != Some(home.as_path())).then_some(home);
        Ok((bin, home))
    }

    async fn runtime_connections(&self) -> Vec<crew_proto::RuntimeInfo> {
        let mut infos = crate::runtimes::detect(&self.0.bins).await;
        self.fill_crew_mcp(&mut infos).await;
        let infos = self.remember_runtimes(infos);
        let mut db = self.db();
        self.publish_global(
            &mut db,
            ServerMsg::RuntimesChanged {
                runtimes: infos.clone(),
            },
        );
        infos
    }

    /// Keeps what the last `mcp list` said, which plain detection doesn't ask.
    fn keep_crew_mcp(&self, infos: &mut [crew_proto::RuntimeInfo]) {
        let known = self.0.runtimes.lock().unwrap();
        let unknown = |i: &&mut crew_proto::RuntimeInfo| {
            i.installed && i.crew_mcp == crew_proto::CrewMcp::Unknown
        };
        for info in infos.iter_mut().filter(unknown) {
            if let Some(k) = known.iter().find(|k| k.runtime == info.runtime) {
                info.crew_mcp = k.crew_mcp;
            }
        }
    }

    /// Asks each installed CLI's `mcp list` at once.
    pub(crate) async fn fill_crew_mcp(&self, infos: &mut [crew_proto::RuntimeInfo]) {
        let ours = self.0.crew_mcp.as_ref().map(|(bin, _)| bin.clone());
        let mut asks = JoinSet::new();
        for (i, info) in infos.iter().enumerate() {
            let Some(path) = info.path.clone().filter(|_| info.installed) else {
                continue;
            };
            let (runtime, ours) = (info.runtime.clone(), ours.clone());
            asks.spawn(async move {
                let state =
                    crate::cli_connect::crew_mcp_state(&runtime, Path::new(&path), ours.as_deref())
                        .await;
                (i, state)
            });
        }
        while let Some(Ok((i, state))) = asks.join_next().await {
            infos[i].crew_mcp = state;
        }
    }

    /// Connects with `scopes`, or disconnects without, then tells clients.
    async fn connect_cli(&self, runtime: Runtime, scopes: Option<ConnectScopes>) -> Reply {
        let bin = crate::runtimes::find_bin(&crate::runtimes::bin_of(&runtime, &self.0.bins))
            .ok_or_else(|| format!("{} isn't installed.", runtime.label()))?;
        match scopes {
            Some(scopes) => {
                let (crew_mcp, home) = self.connect_target()?;
                crate::cli_connect::connect(&runtime, &bin, &crew_mcp, home.as_deref(), &scopes)
                    .await?
            }
            None => crate::cli_connect::disconnect(&runtime, &bin).await?,
        }
        let mut infos = self.known_runtimes();
        if infos.is_empty() {
            infos = crate::runtimes::found(&self.0.bins);
        }
        if let Some(info) = infos.iter_mut().find(|i| i.runtime == runtime) {
            let ours = self.0.crew_mcp.as_ref().map(|(b, _)| b.as_path());
            info.crew_mcp = crate::cli_connect::crew_mcp_state(&runtime, &bin, ours).await;
        }
        let infos = self.remember_runtimes(infos);
        let mut db = self.db();
        self.publish_global(
            &mut db,
            ServerMsg::RuntimesChanged {
                runtimes: infos.clone(),
            },
        );
        json(infos)
    }

    /// Keeps what the checks and upgrades found for the next start.
    pub(crate) fn save_updates(&self) {
        let db = self.db();
        if let Some(at) = self.0.updates.last_checked()
            && let Err(e) = db.store.set_cli_updates_checked_at(at)
        {
            log(e);
        }
        if let Err(e) = db.store.set_cli_updates_found(&self.0.updates.saved()) {
            log(e);
        }
    }

    pub(crate) fn updates(&self) -> &crate::cli_updates::Updates {
        &self.0.updates
    }

    pub(crate) fn known_runtimes(&self) -> Vec<crew_proto::RuntimeInfo> {
        self.0.runtimes.lock().unwrap().clone()
    }

    pub(crate) fn remember_runtimes(
        &self,
        mut infos: Vec<crew_proto::RuntimeInfo>,
    ) -> Vec<crew_proto::RuntimeInfo> {
        self.0.updates.apply(&mut infos);
        self.keep_crew_mcp(&mut infos);
        *self.0.runtimes.lock().unwrap() = infos.clone();
        infos
    }

    /// Checks each installed CLI that can check without installing, all at
    /// once, then tells clients.
    pub(crate) async fn check_updates(&self) -> Vec<crew_proto::RuntimeInfo> {
        // Before the first probe, the paths are enough: a full probe here
        // would run every CLI at launch just for one check.
        let known = self.known_runtimes();
        let targets = if known.is_empty() {
            crate::runtimes::found(&self.0.bins)
        } else {
            known
        };
        let mut checks = JoinSet::new();
        for info in targets.iter().filter(|i| i.installed) {
            let spec = crate::runtimes::spec(&info.runtime);
            let (Some(bin), Some(_)) = (info.path.clone(), spec.update_check) else {
                continue;
            };
            let (version, latest) = (info.version.clone(), self.0.bins.latest.clone());
            checks.spawn(async move {
                let state =
                    crate::cli_updates::check(spec, Path::new(&bin), version.as_deref(), &latest)
                        .await;
                (spec.runtime.clone(), state)
            });
        }
        let now = chrono::Utc::now().timestamp_millis();
        while let Some(done) = checks.join_next().await {
            if let Ok((runtime, state)) = done {
                self.0.updates.record(&runtime, state, now);
            }
        }
        self.save_updates();
        let mut db = self.db();
        // Still nothing probed: the probe applies these when it lands.
        let known = self.known_runtimes();
        if known.is_empty() {
            let mut targets = targets;
            self.0.updates.apply(&mut targets);
            return targets;
        }
        let infos = self.remember_runtimes(known);
        self.publish_global(
            &mut db,
            ServerMsg::RuntimesChanged {
                runtimes: infos.clone(),
            },
        );
        infos
    }

    /// At launch and every six hours, skipped while on battery below 20%.
    pub(crate) fn watch_updates(&self) -> tokio::task::JoinHandle<()> {
        let seeded = {
            let db = self.db();
            if let Ok(Some(found)) = db.store.cli_updates_found() {
                self.0.updates.restore(&found);
            }
            db.store.cli_updates_checked_at().ok().flatten()
        };
        if let Some(at) = seeded {
            self.0.updates.seed(at);
        }
        let now = chrono::Utc::now().timestamp_millis();
        let svc = self.clone();
        tokio::spawn(crate::cli_updates::every_on(
            crate::cli_updates::EVERY,
            crate::cli_updates::first_wait(seeded, now),
            tokio::time::sleep,
            move || {
                let svc = svc.clone();
                async move {
                    if crate::power::low_battery() {
                        return;
                    }
                    svc.check_updates().await;
                }
            },
        ))
    }

    /// Found once and kept until `force_reload`. Codex ones are left out if it isn't installed or signed in; a listing
    /// that failed or timed out isn't kept. Claude Code plugin skills a run's init line didn't list are left out, once a run has told.
    pub(crate) async fn skills(&self, project: ProjectId, force_reload: bool) -> Reply {
        let cached = (!force_reload)
            .then(|| self.0.skills.lock().unwrap().get(&project).cloned())
            .flatten();
        let root = {
            let db = self.db();
            db.store.project(project).map_err(|e| e.to_string())?.root
        };
        let claude = match &cached {
            Some(cached) => cached.claude.clone(),
            None => {
                let home = self.0.claude_home.get().cloned();
                let scan_root = root.clone();
                let mut found = tokio::task::spawn_blocking(move || {
                    crate::skills::scan_claude(home.as_deref(), &scan_root)
                })
                .await
                .map_err(|e| e.to_string())?;
                let others: Vec<Runtime> = [Runtime::Grok, Runtime::Gemini]
                    .into_iter()
                    .filter(|r| {
                        crate::runtimes::find_bin(&crate::runtimes::bin_of(r, &self.0.bins))
                            .is_some()
                    })
                    .collect();
                found.extend(crate::skills::for_other_clis(&found, &others));
                if others.contains(&Runtime::Gemini)
                    && let Some(root) = self.library().map(|l| l.gemini_root().to_path_buf())
                {
                    let listed = found.clone();
                    let own = tokio::task::spawn_blocking(move || {
                        crate::skills::scan_gemini(&root, &listed)
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                    found.extend(own);
                }
                found
            }
        };
        let codex = match cached.and_then(|c| c.codex) {
            Some(codex) => Some(codex),
            None => {
                let bin = crate::runtimes::codex_bin(&self.0.bins);
                match crate::runtimes::find_bin(&bin) {
                    // Not installed: a definitive answer.
                    None => Some(vec![]),
                    Some(path) => match crate::runtimes::codex_signed_in(&path).await {
                        Ok(Some(true)) => {
                            crate::skills::scan_codex(&bin, &root, force_reload).await
                        }
                        // Signed out: a definitive answer.
                        Ok(Some(false)) => Some(vec![]),
                        // Couldn't tell: try again next time.
                        _ => None,
                    },
                }
            }
        };
        self.0.skills.lock().unwrap().insert(
            project,
            SkillCache {
                claude: claude.clone(),
                codex: codex.clone(),
            },
        );
        let listed = self.0.claude_listed.lock().unwrap().get(&project).cloned();
        let db = self.db();
        let list: Vec<SkillInfo> = claude
            .iter()
            .filter(|f| match (&f.source, &listed) {
                (SkillSource::Plugin(_), Some(listed)) => listed.contains(&f.name),
                _ => true,
            })
            .chain(codex.iter().flatten())
            .map(|f| {
                let key = skill_key(&f.runtime, &f.source, &f.name, project);
                f.info(db.store.skill_shown(&key).unwrap_or(true))
            })
            .collect();
        json(list)
    }

    /// Leaves the scratch sweep to the caller, so archiving many sweeps once.
    pub(crate) fn archive_thread(&self, thread: ThreadId, archived: bool) -> Result<(), String> {
        self.archive_thread_with(thread, archived, true)
    }

    /// `drop_job` false keeps the thread's scheduled job, as archiving its channel pauses it instead.
    pub(crate) fn archive_thread_with(
        &self,
        thread: ThreadId,
        archived: bool,
        drop_job: bool,
    ) -> Result<(), String> {
        let mut db = self.db();
        db.store
            .set_thread_archived(thread, archived)
            .map_err(|e| e.to_string())?;
        self.thread_changed(&mut db, thread)?;
        if !archived {
            return Ok(());
        }
        if drop_job {
            self.delete_thread_job(&mut db, thread)?;
        }
        self.drop_files(&db, thread);
        drop(db);
        {
            let mut state = self.state();
            self.close_asks(&mut state, |a| a.from_thread == thread);
            self.conclude_in(&mut state, &mut self.db(), thread);
        }
        self.start_ready();
        self.forget_thread_snapshots(thread);
        // A review's checkout goes with it.
        let svc = self.clone();
        tokio::spawn(async move { svc.remove_review_checkout(thread, None).await });
        Ok(())
    }

    fn channel_changed(&self, db: &mut Db, channel: ChannelId) -> Result<(), String> {
        let channel = db.store.channel(channel).map_err(|e| e.to_string())?;
        self.publish_global(db, ServerMsg::ChannelChanged { channel });
        Ok(())
    }

    fn update_channel(
        &self,
        channel: ChannelId,
        name: &str,
        description: &str,
    ) -> Result<(), String> {
        if description.chars().count() > MAX_DESCRIPTION {
            return Err(format!(
                "Keep the description under {MAX_DESCRIPTION} characters."
            ));
        }
        let mut db = self.db();
        let stored = db.store.channel(channel).map_err(|e| e.to_string())?;
        // A name kept as it is stays valid, even one from before the rules.
        let typed = name.trim();
        let name = if typed.strip_prefix('#').unwrap_or(typed) == stored.name {
            stored.name.clone()
        } else {
            crew_core::slug::channel_name(name)?
        };
        let project = db
            .store
            .project(stored.project)
            .map_err(|e| e.to_string())?;
        let taken = db
            .store
            .channels(stored.project)
            .map_err(|e| e.to_string())?
            .iter()
            .any(|c| c.id != channel && c.name.eq_ignore_ascii_case(&name));
        if taken {
            return Err(format!("#{name} already exists in {}.", project.name));
        }
        db.store
            .update_channel(channel, &name, description)
            .map_err(|e| e.to_string())?;
        self.channel_changed(&mut db, channel)
    }

    pub(crate) fn agent_changed(&self, db: &mut Db, agent: AgentId) -> Result<(), String> {
        let agent = db.store.agent(agent).map_err(|e| e.to_string())?;
        self.publish_global(db, ServerMsg::AgentChanged { agent });
        Ok(())
    }

    pub(crate) fn thread_changed(&self, db: &mut Db, thread: ThreadId) -> Result<(), String> {
        let thread = db.store.thread(thread).map_err(|e| e.to_string())?;
        self.publish_global(db, ServerMsg::ThreadChanged { thread });
        Ok(())
    }

    /// A `chosen` title is never replaced by a generated one.
    pub(crate) fn create_thread(
        &self,
        channel: ChannelId,
        title: &str,
        chosen: bool,
    ) -> Result<ThreadId, StoreError> {
        let mut db = self.db();
        db.store.ensure_channel_open(channel)?;
        let id = db.store.create_thread_titled(channel, title, chosen)?;
        let thread = db.store.thread(id)?;
        self.publish_global(&mut db, ServerMsg::ThreadCreated { channel, thread });
        Ok(id)
    }

    fn delete_agent(&self, agent: AgentId) -> Result<(), String> {
        // The state lock keeps a run from being queued meanwhile.
        let state = self.state();
        let mut db = self.db();
        let stored = db.store.agent(agent).map_err(|e| e.to_string())?;
        let busy = db
            .store
            .runs(RunFilter::default())
            .map_err(|e| e.to_string())?
            .iter()
            .any(|r| {
                r.agent == agent && matches!(r.status, RunStatus::Queued | RunStatus::Working)
            });
        if busy {
            return Err(format!("Stop {}'s runs first.", stored.spec.name));
        }
        db.store.delete_agent(agent).map_err(|e| e.to_string())?;
        self.agent_changed(&mut db, agent)?;
        // The agent is gone already, so this doesn't fail the delete. A
        // job left on just logs that its agent is gone at each slot.
        if let Err(e) = self.pause_agent_jobs(&mut db, agent) {
            log(format!("couldn't pause the jobs of agent {agent}: {e}"));
        }
        drop(db);
        drop(state);
        self.asks_of_deleted(agent, &stored.spec.name);
        Ok(())
    }

    /// A removed project with the folder comes back instead, the most recently removed one, with its channels
    /// and threads. Folders are compared with links resolved, which reads the disk, so not under a lock.
    fn create_project(&self, new: NewProject) -> Result<ProjectId, String> {
        let NewProject {
            name,
            root,
            main,
            work_mode,
            copy_files,
            setup_command,
        } = new;
        if !root.is_dir() {
            return Err("Folder not found.".into());
        }
        let kind = detect_kind(root);
        let mode = work_mode.unwrap_or_else(|| kind.default_mode());
        kind.allows(mode)?;
        let main = if !main.is_empty() || kind != ProjectKind::Repo {
            main.to_string()
        } else {
            worktree::current_branch(root).unwrap_or_else(|| "HEAD".into())
        };
        let setup_command = setup_command.map(str::trim).filter(|c| !c.is_empty());
        let err = |e: StoreError| e.to_string();
        let _adding = self
            .0
            .adding_project
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let wanted = same_folder(root);
        let (active, removed) = {
            let db = self.db();
            (
                db.store.projects().map_err(err)?,
                db.store.removed_projects().map_err(err)?,
            )
        };
        if let Some(taken) = active.iter().find(|p| same_folder(&p.root) == wanted) {
            return Err(format!("{} already uses this folder.", taken.name));
        }
        let revived = removed.iter().find(|p| same_folder(&p.root) == wanted);
        let mut db = self.db();
        let Some(old) = revived else {
            let project = db
                .store
                .in_transaction(|s| {
                    let project = s.create_project(name, root, &main)?;
                    s.set_project_kind(project, &kind)?;
                    s.set_project_mode(project, mode)?;
                    s.set_project_setup(project, setup_command, copy_files)?;
                    Ok(project)
                })
                .map_err(err)?;
            self.project_changed(&mut db, project)?;
            return Ok(project);
        };
        db.store
            .in_transaction(|s| {
                s.restore_project(old.id, name)?;
                s.set_project_kind(old.id, &kind)?;
                if work_mode.is_some() {
                    s.set_project_mode(old.id, mode)?;
                }
                Ok(())
            })
            .map_err(err)?;
        self.project_changed(&mut db, old.id)?;
        for channel in db.store.channels(old.id).map_err(err)? {
            self.channel_changed(&mut db, channel.id)?;
        }
        for thread in db.store.project_threads(old.id).map_err(err)? {
            self.publish_global(&mut db, ServerMsg::ThreadChanged { thread });
        }
        let since = now_ms() - RECENT_RUNS_MS;
        for run in db.store.project_runs(old.id).map_err(err)? {
            if run.ended_at.is_some_and(|e| e >= since) {
                self.publish_status(&mut db, run.thread, run.id, run.status.clone());
            }
        }
        Ok(old.id)
    }

    /// Refused while one of its runs is live or a worktree change is under way. One transaction: queued runs are
    /// dropped with a note, pending approvals closed with a note, the project marked removed. Threads and runs
    /// stay for history. Nothing on disk is touched.
    fn remove_project(&self, project: ProjectId) -> Result<(), String> {
        let err = |e: StoreError| e.to_string();
        let (dirs, threads) = {
            let mut state = self.state();
            let mut db = self.db();
            let stored = db.store.project(project).map_err(err)?;
            let threads = db.store.project_threads(project).map_err(err)?;
            let ids: std::collections::HashSet<ThreadId> = threads.iter().map(|t| t.id).collect();
            if state.live.values().any(|(t, _)| ids.contains(t)) {
                return Err(format!("Stop the agents in {} first.", stored.name));
            }
            if ids.iter().any(|t| state.scheduler.is_active(*t)) {
                return Err(format!(
                    "Wait for the worktree change in {} to finish.",
                    stored.name
                ));
            }
            let pending: Vec<StoredApproval> = db
                .store
                .pending_approvals(None)
                .map_err(err)?
                .into_iter()
                .filter(|a| ids.contains(&a.thread))
                .collect();
            let queue = state.scheduler.clear();
            let dropped: Vec<&Job> = queue.iter().filter(|j| ids.contains(&j.thread)).collect();
            let saved = db.store.in_transaction(|s| {
                let mut notes = Vec::new();
                let mut noted = Vec::new();
                for job in &dropped {
                    s.set_run_status(job.run, RunStatus::Stopped)?;
                    if !noted.contains(&job.thread) {
                        noted.push(job.thread);
                    }
                }
                for thread in noted {
                    let body = "Stopped before starting.";
                    notes.push((thread, s.add_message(thread, Author::System, body, None)?));
                }
                let mut closed = Vec::new();
                for a in &pending {
                    closed.push(s.decide_approval(a.id, ApprovalStatus::Cancelled, None)?);
                    let id = s.add_message(a.thread, Author::System, PROJECT_GONE, Some(a.run))?;
                    notes.push((a.thread, id));
                }
                s.remove_project(project)?;
                Ok((notes, closed))
            });
            let (notes, closed) = match saved {
                Ok(saved) => saved,
                Err(e) => {
                    for job in queue {
                        state.scheduler.enqueue(job);
                    }
                    return Err(e.to_string());
                }
            };
            let dropped: Vec<Job> = dropped.into_iter().cloned().collect();
            for job in queue {
                if !ids.contains(&job.thread) {
                    state.scheduler.enqueue(job);
                }
            }
            for job in &dropped {
                state.pending.remove(&job.run);
                state.retry_rules.remove(&job.run);
                self.publish_status(&mut db, job.thread, job.run, RunStatus::Stopped);
            }
            for approval in closed {
                let thread = approval.thread;
                self.publish(&mut db, thread, ServerMsg::Approval { thread, approval });
            }
            for (thread, id) in notes {
                if let Err(e) = self.publish_message(&mut db, thread, id) {
                    log(format!("couldn't send a note of thread {thread}: {e}"));
                }
            }
            let mut terminal = self.terminal();
            for id in terminal.remove_project(project) {
                self.publish_global(&mut db, ServerMsg::TerminalSessionRemoved { id });
            }
            drop(terminal);
            self.publish_global(&mut db, ServerMsg::ProjectRemoved { project });
            for thread in &threads {
                if let Err(e) = self.delete_thread_job(&mut db, thread.id) {
                    log(format!(
                        "couldn't delete the job of thread {}: {e}",
                        thread.id
                    ));
                }
            }
            let mut dirs: Vec<PathBuf> = crate::folders::project_checkouts(&stored)
                .into_iter()
                .map(|(dir, _)| dir)
                .collect();
            for wt in threads.iter().filter_map(|t| t.worktree.as_ref()) {
                dirs.extend(
                    crate::folders::worktree_checkouts(wt)
                        .into_iter()
                        .map(|(dir, _)| dir),
                );
            }
            (dirs, ids)
        };
        {
            let mut index = self.files();
            for dir in &dirs {
                index.forget(dir);
            }
        }
        {
            let mut cache = self.changes();
            for thread in threads {
                cache.invalidate(thread);
                cache.forget_edits(thread);
            }
        }
        self.asks_of_removed(project);
        self.rescan_terminal();
        Ok(())
    }

    /// Its branch goes too, unless it has commits beyond the worktree's base and `delete_branch` is off: then it is
    /// kept and the thread is told. The thread is claimed by the caller, which releases it.
    pub(crate) async fn discard_claimed(
        &self,
        thread: ThreadId,
        wt: ThreadWorktree,
        delete_branch: bool,
    ) -> Result<(), String> {
        let root = self
            .db()
            .store
            .project_of_thread(thread)
            .map_err(|e| e.to_string())?
            .root;
        let (path, branch) = (wt.path.clone(), wt.branch.clone());
        let own = self.worktrees().to_path_buf();
        let result = blocking(move || {
            let keep = !delete_branch
                && worktree::branch_exists(&root, &wt.branch)?
                && worktree::has_commits_beyond(&root, &wt.branch, &wt.base)?;
            set_aside(&own, &root, &wt.path, At::Branch(&wt.branch));
            worktree::remove(&root, &wt.path, &wt.branch, !keep)?;
            Ok::<_, worktree::WorktreeError>(keep)
        })
        .await;
        self.changes_may_differ(thread);
        // A worktree that is gone is cleared even if deleting the branch failed.
        let cleared = if result.is_ok() || !path.exists() {
            let mut db = self.db();
            let mut cleared = db.store.set_thread_worktree(thread, None);
            if cleared.is_ok() {
                self.thread_changed_or_log(&mut db, thread);
                self.remove_scratch(&db, thread);
            }
            if cleared.is_ok() && result == Ok(true) {
                let body =
                    format!("Kept branch {branch} because it has commits that aren't merged.");
                cleared = self
                    .add_message(&mut db, thread, Author::System, &body, None)
                    .map(|_| ());
            }
            cleared.map_err(|e| e.to_string())
        } else {
            Ok(())
        };
        result.map_err(|e| e.to_string())?;
        cleared
    }

    /// Holds the thread so no run starts there meanwhile. Refuses while a run in the thread is live, saying `busy`
    /// of its agent's name.
    pub(crate) fn claim_for_change(
        &self,
        thread: ThreadId,
        busy: impl FnOnce(&str) -> String,
    ) -> Result<Option<ThreadWorktree>, String> {
        let mut state = self.state();
        let db = self.db();
        let live = state
            .live
            .iter()
            .find(|(_, (t, _))| *t == thread)
            .map(|(run, _)| *run);
        if let Some(run) = live {
            let agents = db.store.agents_with_deleted().map_err(|e| e.to_string())?;
            let agent = db.store.run(run).map_err(|e| e.to_string())?.agent;
            let name = agents
                .iter()
                .find(|(id, _)| *id == agent)
                .map_or("the agent", |(_, spec)| spec.name.as_str());
            return Err(busy(name));
        }
        let wt = db.store.thread(thread).map_err(|e| e.to_string())?.worktree;
        if !state.scheduler.claim(thread) {
            return Err("Another change to this thread's worktree is in progress.".into());
        }
        Ok(wt)
    }

    pub(crate) fn release_change(&self, thread: ThreadId) {
        self.state().scheduler.finished(thread);
        self.start_ready();
    }

    pub fn subscribe(&self, thread: ThreadId) -> Result<Backlog, StoreError> {
        let db = self.db();
        db.store.thread_cwd(thread)?;
        let mut msgs = Vec::new();
        let filter = RunFilter {
            status: None,
            thread: Some(thread),
        };
        for run in db.store.runs(filter)? {
            let events = match db.store.events(run.id, 0) {
                // The rest of the thread still opens. No stored event has this number.
                Err(e @ StoreError::PackedEvents { .. }) => {
                    log(&e);
                    let message = e.to_string();
                    vec![(u64::MAX, Event::Error { message })]
                }
                events => events?,
            };
            for (seq, event) in events {
                msgs.push(ServerMsg::Event {
                    thread,
                    run: run.id,
                    seq,
                    event,
                });
            }
            msgs.push(ServerMsg::RunStatus {
                thread,
                run: run.id,
                status: run.status.clone(),
                details: Box::new(run),
            });
        }
        for ask in db.store.asks_about(thread)? {
            let ask = Box::new(ask);
            msgs.push(ServerMsg::Ask { ask });
        }
        // Each approval comes just before the first message about it, as
        // it does live. Approvals no message is about come last.
        let mut approvals: Vec<Option<StoredApproval>> =
            db.store.approvals(thread)?.into_iter().map(Some).collect();
        for message in db.store.messages(thread)? {
            if let Some(id) = message.approval {
                let found = approvals
                    .iter_mut()
                    .find(|a| a.as_ref().is_some_and(|a| a.id == id));
                if let Some(approval) = found.and_then(Option::take) {
                    msgs.push(ServerMsg::Approval { thread, approval });
                }
            }
            msgs.push(ServerMsg::Message { thread, message });
        }
        for approval in approvals.into_iter().flatten() {
            msgs.push(ServerMsg::Approval { thread, approval });
        }
        Ok(Backlog {
            msgs,
            serial: db.serial,
        })
    }

    pub fn snapshot(&self) -> Result<(ServerMsg, u64), StoreError> {
        let db = self.db();
        let projects = db.store.projects()?;
        let mut channels = Vec::new();
        for project in &projects {
            channels.extend(db.store.channels(project.id)?);
        }
        let mut threads = Vec::new();
        for channel in &channels {
            threads.extend(db.store.threads(channel.id)?);
        }
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
            - RECENT_RUNS_MS;
        let approvals = db.store.pending_approvals(None)?;
        let runs = with_asked_runs(db.store.recent_runs(since)?, &approvals, |r| {
            db.store.run(r)
        })?;
        let jobs = db.store.jobs()?;
        let mut job_runs = Vec::new();
        let mut job_notes = Vec::new();
        for job in &jobs {
            let runs = db.store.job_runs(job.id, crew_proto::SNAPSHOT_JOB_RUNS)?;
            let ids: HashSet<RunId> = runs.iter().map(|r| r.id).collect();
            if !ids.is_empty() {
                job_notes.extend(db.store.messages(job.thread)?.into_iter().filter(|m| {
                    m.author == Author::System && m.run.is_some_and(|r| ids.contains(&r))
                }));
            }
            job_runs.extend(runs);
        }
        let msg = ServerMsg::Snapshot {
            projects,
            channels,
            threads,
            agents: db.store.all_agents()?,
            runs,
            approvals,
            terminal_sessions: self.terminal().sessions(),
            limits: db.store.limits()?,
            titles: db.store.title_settings()?,
            agent_priority: db.store.agent_priority()?,
            jobs,
            pulls: Box::new(crew_proto::PrSnapshot {
                prs: db.store.thread_prs()?,
                pr_settings: crew_proto::PrSettings {
                    auto_cleanup: db.store.auto_cleanup()?,
                },
                gh: self.gh_status(),
                control: db.store.control()?,
                reviews: db.store.thread_reviews()?,
                drafts: db.store.all_drafts()?,
                verdicts: db.store.all_verdict_drafts()?,
                ai_approval: db.store.ai_approval()?,
            }),
            job_history: Box::new(crew_proto::JobHistory {
                job_runs,
                job_notes,
            }),
        };
        Ok((msg, db.serial))
    }

    /// A message that mentions no one goes to the agent that ran last in the thread, if none is queued or working
    /// there; otherwise it is context for the next run.
    pub fn post_message(
        &self,
        thread: ThreadId,
        body: &str,
        skill: Option<SkillRef>,
        model_override: Option<String>,
    ) -> Result<MessageId, String> {
        self.post_as(thread, Author::You, body, skill, model_override, &[])
    }

    /// [`Service::post_message`] by `author`: crewd posts as `Author::System` to wake an agent.
    pub(crate) fn post_as(
        &self,
        thread: ThreadId,
        author: Author,
        body: &str,
        skill: Option<SkillRef>,
        model_override: Option<String>,
        files: &[Attachment],
    ) -> Result<MessageId, String> {
        self.post_in(thread, author, body, skill, model_override, files, None)
    }

    /// With `start` the thread is made along with the message.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn post_in(
        &self,
        thread: ThreadId,
        author: Author,
        body: &str,
        skill: Option<SkillRef>,
        model_override: Option<String>,
        files: &[Attachment],
        start: Option<Start>,
    ) -> Result<MessageId, String> {
        let model_override = tidy_model_override(model_override)?;
        let (id, title_run) = {
            let mut state = self.state();
            let mut db = self.db();
            match &start {
                Some(start) => db.store.ensure_channel_open(start.channel),
                None => db.store.ensure_thread_live(thread),
            }
            .map_err(|e| e.to_string())?;
            // A cleanup may have run since they were stored.
            if files.iter().any(|f| !f.path.is_file()) {
                return Err("Couldn't keep the files. Send the message again.".into());
            }
            let earlier = db.store.messages(thread).map_err(|e| e.to_string())?;
            let agents = db.store.agents().map_err(|e| e.to_string())?;

            let names: Vec<&str> = agents.iter().map(|(_, a)| a.name.as_str()).collect();
            let (known, unknown) = parse_mentions(body, &names);
            let mut called: Vec<AgentId> = known
                .iter()
                .filter_map(|name| agents.iter().find(|(_, a)| a.name == *name))
                .map(|(agent, _)| *agent)
                .collect();
            // A skill picked to run with one agent goes to it alone; the
            // agents mentioned stay mentioned.
            if let Some(agent) = skill.as_ref().and_then(|s| s.agent) {
                if !agents.iter().any(|(id, _)| *id == agent) {
                    return Err("That agent no longer exists. Pick another.".into());
                }
                called = vec![agent];
            } else if called.is_empty() && unknown.is_empty() {
                // A reply to nobody in particular goes to whoever answered
                // last, unless someone is still at work.
                called.extend(match &start {
                    Some(start) => Some(start.origin.agent)
                        .filter(|agent| agents.iter().any(|(id, _)| id == agent)),
                    None => self
                        .last_agent(&db, thread, &agents)
                        .map_err(|e| e.to_string())?,
                });
            }
            // A skill goes to an agent that uses its CLI. Nothing is saved
            // otherwise.
            if let Some(skill) = &skill {
                let runtime = skill.runtime.label();
                if called.is_empty() {
                    return Err(format!(
                        "Mention an agent that uses {runtime} to run /{}.",
                        skill.name
                    ));
                }
                let wrong = called.iter().any(|agent| {
                    agents
                        .iter()
                        .any(|(id, a)| id == agent && a.runtime != skill.runtime)
                });
                if wrong {
                    return Err(format!(
                        "/{} runs on {runtime}. Pick an agent that uses it.",
                        skill.name
                    ));
                }
            }
            let id = db
                .store
                .in_transaction(|store| {
                    if let Some(s) = &start {
                        store.create_thread_from(thread, s.channel, &s.title, &s.origin)?;
                    }
                    let id = store.add_message(thread, author, body, None)?;
                    store.add_attachments(id, files)?;
                    Ok(id)
                })
                .and_then(|id| {
                    if let Some(Start { channel, .. }) = start {
                        let thread = db.store.thread(thread)?;
                        self.publish_global(&mut db, ServerMsg::ThreadCreated { channel, thread });
                    }
                    self.publish_message(&mut db, thread, id)
                })
                .map_err(|e| e.to_string())?;
            let title_run = if earlier.is_empty() {
                self.start_title(&mut db, thread, body)
            } else {
                None
            };
            for agent in &called {
                let run = db
                    .store
                    .create_run(thread, *agent)
                    .map_err(|e| e.to_string())?;
                if let Some(skill) = &skill {
                    db.store
                        .set_run_skill(run, &skill.name)
                        .map_err(|e| e.to_string())?;
                }
                db.store
                    .set_run_request(run, id, model_override.as_deref())
                    .map_err(|e| e.to_string())?;
                self.publish_status(&mut db, thread, run, RunStatus::Queued);
                state.scheduler.enqueue(Job {
                    run,
                    thread,
                    agent: *agent,
                    prompt: body.to_string(),
                });
                state.pending.insert(
                    run,
                    Pending {
                        skill: skill.clone(),
                        model_override: model_override.clone(),
                        message: id,
                    },
                );
            }
            for name in unknown {
                self.add_message(
                    &mut db,
                    thread,
                    Author::System,
                    &format!("No agent named @{name}."),
                    None,
                )
                .map_err(|e| e.to_string())?;
            }
            (id, title_run)
        };
        if let Some(model) = title_run {
            self.spawn_title(thread, body.to_string(), model);
        }
        self.start_ready();
        Ok(id)
    }

    /// A message with no text, such as a skill alone, keeps its title.
    fn start_title(&self, db: &mut Db, thread: ThreadId, body: &str) -> Option<TitleModel> {
        if body.trim().is_empty() || self.0.bins.no_title_runs {
            return None;
        }
        let started = db.store.title_settings().and_then(|titles| {
            Ok(match titles {
                TitleSettings {
                    mode: TitleMode::Generated,
                    model,
                } => db.store.start_title(thread)?.then_some(model),
                _ => None,
            })
        });
        match started {
            Ok(Some(model)) => {
                self.thread_changed_or_log(db, thread);
                Some(model)
            }
            Ok(None) => None,
            Err(e) => {
                log(format!("couldn't start a title run: {e}"));
                None
            }
        }
    }

    /// The first line stays if it fails or you renamed the thread meanwhile.
    fn spawn_title(&self, thread: ThreadId, message: String, model: TitleModel) {
        let svc = self.clone();
        let mut titles = self.0.titles.lock().unwrap_or_else(PoisonError::into_inner);
        while titles.try_join_next().is_some() {}
        titles.spawn(async move {
            let title = crate::titles::generate(&svc.0.bins, model, &message).await;
            let mut db = svc.db();
            let changed = match &title {
                Some(title) => db.store.set_generated_title(thread, title),
                None => db.store.keep_first_line(thread),
            };
            match changed {
                Ok(true) => svc.thread_changed_or_log(&mut db, thread),
                Ok(false) => {}
                Err(e) => log(format!("couldn't save the thread's title: {e}")),
            }
        });
    }

    fn last_agent(
        &self,
        db: &Db,
        thread: ThreadId,
        agents: &[(AgentId, AgentSpec)],
    ) -> Result<Option<AgentId>, StoreError> {
        let mut runs = db.store.runs(RunFilter {
            status: None,
            thread: Some(thread),
        })?;
        runs.retain(|r| !r.compact);
        if runs
            .iter()
            .any(|r| matches!(r.status, RunStatus::Queued | RunStatus::Working))
        {
            return Ok(None);
        }
        Ok(runs
            .iter()
            .rev()
            .map(|r| r.agent)
            .find(|agent| agents.iter().any(|(id, _)| id == agent)))
    }

    fn stop_run(&self, run: RunId) -> Result<(), String> {
        {
            let mut state = self.state();
            if state.live.contains_key(&run) {
                self.close_asks(&mut state, |a| a.from_run == run);
                self.stop_live(&mut state, run);
                return Ok(());
            }
            let Some(job) = state.scheduler.remove(run) else {
                return Err(format!("Run {run} isn't queued or running."));
            };
            state.pending.remove(&run);
            state.retry_rules.remove(&run);
            state.steering.remove(&run);
            let dropped = [job];
            self.note_dropped(&dropped, RunStatus::Stopped)
                .map_err(|e| e.to_string())?;
            self.answers_dropped(&mut state, &dropped);
        }
        self.start_ready();
        Ok(())
    }

    pub(crate) fn stop_thread(&self, thread: ThreadId) -> Result<(), StoreError> {
        let mut state = self.state();
        self.close_asks(&mut state, |a| a.from_thread == thread);
        let live: Vec<RunId> = state
            .live
            .iter()
            .filter(|(_, (t, _))| *t == thread)
            .map(|(run, _)| *run)
            .collect();
        for run in live {
            self.stop_live(&mut state, run);
        }
        let jobs = state.scheduler.clear();
        let (dropped, kept): (Vec<Job>, Vec<Job>) =
            jobs.into_iter().partition(|j| j.thread == thread);
        for job in kept {
            state.scheduler.enqueue(job);
        }
        for job in &dropped {
            state.pending.remove(&job.run);
            state.retry_rules.remove(&job.run);
            state.steering.remove(&job.run);
        }
        self.note_dropped(&dropped, RunStatus::Stopped)?;
        self.answers_dropped(&mut state, &dropped);
        drop(state);
        if !dropped.is_empty() {
            self.start_ready();
        }
        Ok(())
    }

    fn stop_all(&self) -> Result<(), StoreError> {
        let mut state = self.state();
        self.close_asks(&mut state, |_| true);
        let live: Vec<RunId> = state.live.keys().copied().collect();
        for run in live {
            self.stop_live(&mut state, run);
        }
        let dropped = state.scheduler.clear();
        state.pending.clear();
        state.retry_rules.clear();
        state.steering.clear();
        self.note_dropped(&dropped, RunStatus::Stopped)
    }

    /// Live runs end as `Interrupted`, and so do queued ones. Runs stop at the same time, so this takes at most one
    /// stop escalation.
    pub async fn shutdown(&self) {
        let mut watchers = {
            let mut state = self.state();
            state.shutting_down = true;
            let live: Vec<RunId> = state.live.keys().copied().collect();
            for run in live {
                self.stop_live(&mut state, run);
            }
            let dropped = state.scheduler.clear();
            state.pending.clear();
            state.retry_rules.clear();
            if let Err(e) = self.note_dropped(&dropped, RunStatus::Interrupted) {
                log(format!("couldn't record the queued runs: {e}"));
            }
            std::mem::take(&mut state.watchers)
        };
        self.0
            .titles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .abort_all();
        self.end_all_test_builds().await;
        while watchers.join_next().await.is_some() {}
    }

    /// Denies its pending permission asks at once, so nobody decides them while the run winds down.
    pub(crate) fn stop_live(&self, state: &mut State, run: RunId) {
        if let Some((_, handle)) = state.live.get(&run) {
            handle.stop();
        }
        self.0.checks.stop_run(run);
        let mut db = self.db();
        self.cancel_permissions(state, &mut db, run);
    }

    /// Counts from now: the moment its `claude` process starts, after any worktree setup. No limit, no timer.
    fn start_timer(&self, state: &mut State, job: &Job) {
        let minutes = self
            .db()
            .store
            .agents()
            .ok()
            .and_then(|agents| agents.into_iter().find(|(id, _)| *id == job.agent))
            .map_or(crew_core::agent::DEFAULT_MAX_RUN_MINUTES, |(_, spec)| {
                spec.max_run_minutes
            });
        // 0 is no limit.
        if minutes == 0 {
            return;
        }
        let limit = self.0.minute.saturating_mul(minutes);
        let (svc, run) = (self.clone(), job.run);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(limit).await;
            let mut state = svc.state();
            // A run you already stopped ends as stopped by you.
            if state
                .live
                .get(&run)
                .is_some_and(|(_, handle)| !handle.is_stopped())
            {
                state.timed_out.insert(run, minutes);
                svc.stop_live(&mut state, run);
            }
        });
        state.timers.insert(job.run, timer.abort_handle());
    }

    fn end_live(state: &mut State, run: RunId) {
        state.live.remove(&run);
        state.writers.retain(|_, writer| *writer != run);
        if let Some(timer) = state.timers.remove(&run) {
            timer.abort();
        }
    }

    /// Callers hold the state lock.
    pub(crate) fn note_dropped(
        &self,
        dropped: &[Job],
        status: RunStatus,
    ) -> Result<(), StoreError> {
        let mut db = self.db();
        let mut threads: Vec<ThreadId> = Vec::new();
        for job in dropped {
            db.store.set_run_status(job.run, status.clone())?;
            self.publish_status(&mut db, job.thread, job.run, status.clone());
            if !threads.contains(&job.thread) && !db.store.run(job.run)?.compact {
                threads.push(job.thread);
            }
        }
        if status == RunStatus::Stopped {
            for thread in threads {
                self.add_message(
                    &mut db,
                    thread,
                    Author::System,
                    "Stopped before starting.",
                    None,
                )?;
            }
        }
        Ok(())
    }

    /// Live runs are never stopped by a lower cap or a pause.
    pub(crate) fn set_limits(&self, limits: Limits) -> Result<(), String> {
        limits.validate()?;
        {
            let mut state = self.state();
            let mut db = self.db();
            db.store.set_limits(&limits).map_err(|e| e.to_string())?;
            state.scheduler.set_cap(limits.max_runs as usize);
            state.scheduler.set_paused(limits.paused);
            self.publish_global(&mut db, ServerMsg::LimitsChanged { limits });
        }
        self.start_ready();
        Ok(())
    }

    pub(crate) fn start_ready(&self) {
        let mut state = self.state();
        if state.shutting_down {
            return;
        }
        self.start_due_upgrades(&state);
        let mut held = Vec::new();
        loop {
            // In place, one agent writes in a folder at a time.
            let job = {
                let State {
                    scheduler,
                    writers,
                    changing,
                    ..
                } = &mut *state;
                let db = self.db();
                scheduler.next_ready_where(|job| {
                    if let Some(runtime) = self.held_for_upgrade(&db, job) {
                        held.push((job.clone(), runtime));
                        return false;
                    }
                    self.may_write(&db, writers, changing, job)
                })
            };
            let Some(mut job) = job else { break };
            let pending = state.pending.remove(&job.run);
            if state.steering.remove(&job.run) {
                let ask = self.asked_of(job.run);
                crate::queued::tell_steered(&mut job, ask.map(|a| a.from_name));
            }
            let writes_in = self.in_place_writer(&self.db(), &job);
            if let Some(project) = writes_in {
                state.writers.insert(project, job.run);
            }
            while state.watchers.try_join_next().is_some() {}
            // A run that writes in place first notes what the folder holds.
            if self.needs_worktree(&job) || self.ready_copy(&job).is_some() || writes_in.is_some() {
                self.begin_setup(&mut state, job, pending);
            } else if let Some(watch) = self.launch(&mut state, job, pending, true) {
                state.watchers.spawn(watch);
            }
        }
        if !held.is_empty() {
            self.tell_held(&mut self.db(), held);
        }
        self.update_waiting(&state);
    }

    /// Whether the job's agent may write, its project gives each thread its own copy, and the thread has no
    /// worktree or one whose setup didn't finish. Store errors say no, so `prepare` reports them.
    fn needs_worktree(&self, job: &Job) -> bool {
        let db = self.db();
        // A review thread needs its checkout, whoever runs.
        if let Ok(Some(review)) = db.store.thread_review(job.thread) {
            return !(review.checked_out && review.path.is_dir());
        }
        let writes = !crate::asks::only_answers(&db.store, job.run)
            && db.store.agents().is_ok_and(|agents| {
                agents.iter().any(|(id, spec)| {
                    *id == job.agent && spec.permission_mode != PermissionMode::ReadOnly
                })
            });
        let own_copy = db
            .store
            .project_of_thread(job.thread)
            .is_ok_and(|p| p.work_mode == WorkMode::OwnCopy);
        db.store.thread(job.thread).is_ok_and(|t| {
            // Files kept from a reply are for a read-only agent too, and always in a worktree.
            let kept = t.origin.is_some_and(|o| !o.pins.is_empty());
            (writes && own_copy || kept) && t.worktree.is_none_or(|wt| !wt.ready)
        })
    }

    /// The thread's own worktree, set up already, when the job's agent may
    /// write in it. Its runs start once a restore point is saved.
    fn ready_copy(&self, job: &Job) -> Option<ThreadWorktree> {
        let db = self.db();
        if db.store.thread_review(job.thread).ok()?.is_some()
            || db.store.run(job.run).is_ok_and(|r| r.compact)
            || crate::asks::only_answers(&db.store, job.run)
        {
            return None;
        }
        let writes =
            db.store.agents().ok()?.iter().any(|(id, spec)| {
                *id == job.agent && spec.permission_mode != PermissionMode::ReadOnly
            });
        let own_copy = db.store.project_of_thread(job.thread).ok()?.work_mode == WorkMode::OwnCopy;
        let wt = db.store.thread(job.thread).ok()?.worktree?;
        (writes && own_copy && wt.ready).then_some(wt)
    }

    /// The run counts as live, so it can be stopped meanwhile.
    fn begin_setup(&self, state: &mut State, job: Job, pending: Option<Pending>) {
        let (handle, stop_rx) = RunHandle::idle();
        {
            let mut db = self.db();
            match db.store.begin_run(job.run) {
                Ok(()) => self.publish_status(&mut db, job.thread, job.run, RunStatus::Working),
                Err(e) => log(format!("couldn't mark run {} working: {e}", job.run)),
            }
        }
        state.live.insert(job.run, (job.thread, handle));
        let svc = self.clone();
        state
            .watchers
            .spawn(svc.set_up_then_run(job, pending, stop_rx));
    }

    fn codex_hooks(&self, thread: ThreadId, run: RunId) -> Hooks {
        let (asks, notes) = (self.clone(), self.clone());
        Hooks {
            ask: Box::new(move |tool, input, item| {
                asks.ask_permission(run, tool, input, item)
                    .map(|wait| wait.answer)
            }),
            note: Box::new(move |body| {
                let mut db = notes.db();
                if let Err(e) = notes.add_message(&mut db, thread, Author::System, body, Some(run))
                {
                    log(format!("couldn't post a note of run {run}: {e}"));
                }
            }),
        }
    }

    /// `None` if it couldn't start, in which case the run is marked failed. `announce` publishes `Working`,
    /// which a run that was set up did already.
    fn launch(
        &self,
        state: &mut State,
        job: Job,
        pending: Option<Pending>,
        announce: bool,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        let extra = state.retry_rules.remove(&job.run).unwrap_or_default();
        let scratch = match self.make_scratch(job.thread) {
            Ok(dir) => Some(dir),
            Err(e) => {
                log(format!(
                    "couldn't make the scratch folder of thread {}: {e}",
                    job.thread
                ));
                None
            }
        };
        // Detects before the database is locked, for a project without saved checks.
        let unsaved = {
            let db = self.db();
            db.store
                .project_of_thread(job.thread)
                .ok()
                .filter(|p| matches!(db.store.checks(p.id), Ok(None)))
                .map(|p| p.root)
        };
        if let Some(root) = unsaved {
            self.checks().detect(&root);
        }
        let mut db = self.db();
        match self.prepare(&mut db, &job, pending, announce, &extra, scratch.as_deref()) {
            Ok((name, mut inv)) => {
                let priority = db.store.agent_priority().unwrap_or_default();
                drop(db);
                // So the user's hooks can tell a Crew run apart.
                inv.push_env("CREW_RUN_ID", job.run.to_string());
                if let Some(dir) = &scratch {
                    inv.push_env("TMPDIR", format!("{}/", dir.display()));
                }
                let mut files = scratch
                    .as_deref()
                    .map(|dir| inv.files_in(dir))
                    .unwrap_or_default();
                let record = self.run_record(job.run);
                files.extend(record.clone());
                let files = RemoveOnDrop(files);
                let gemini = matches!(inv, crate::adapters::Invocation::Gemini(..));
                let (handle, rx, join) = inv.spawn(self.codex_hooks(job.thread, job.run), priority);
                if let Some(record) = record {
                    handle.record_in(record);
                }
                // The files go when the process ends, before its end is told.
                let join = tokio::spawn(async move {
                    let outcome = join
                        .await
                        .unwrap_or_else(|e| RunOutcome::Failed(format!("The run task ended: {e}")));
                    drop(files);
                    outcome
                });
                state.live.insert(job.run, (job.thread, handle));
                self.start_timer(state, &job);
                let watch = self
                    .clone()
                    .watch(job.thread, job.run, job.agent, name, rx, join);
                let service = self.clone();
                Some(async move {
                    watch.await;
                    // agy's stream has no plan limits, so they're asked for after a run.
                    if gemini {
                        service.check_gemini_limits(job.run).await;
                    }
                })
            }
            Err(e) => {
                log(format!(
                    "couldn't start a run in thread {}: {e}",
                    job.thread
                ));
                Self::end_live(state, job.run);
                state.scheduler.finished(job.thread);
                match db.store.set_run_status(job.run, RunStatus::Failed) {
                    Ok(()) => self.publish_status(&mut db, job.thread, job.run, RunStatus::Failed),
                    Err(e) => log(e),
                }
                let body = format!("Couldn't start the run: {e}");
                let run = Some(job.run);
                if let Err(e) = self.add_message(&mut db, job.thread, Author::System, &body, run) {
                    log(e);
                }
                self.answer_ended(state, &mut db, job.run, false);
                None
            }
        }
    }

    /// A failed or stopped setup ends the run.
    async fn set_up_then_run(
        self,
        job: Job,
        pending: Option<Pending>,
        stop_rx: watch::Receiver<bool>,
    ) {
        let in_place = self.in_place_writer(&self.db(), &job).is_some();
        let prepared = if in_place {
            self.take_snapshot(&job).await;
            Ok(())
        } else if let Some(wt) = self.ready_copy(&job) {
            self.take_checkpoint(job.run, &wt).await;
            Ok(())
        } else {
            self.set_up_worktree(&job, stop_rx).await
        };
        let next = match prepared {
            Ok(()) => {
                let mut state = self.state();
                let stopped = state
                    .live
                    .get(&job.run)
                    .is_none_or(|(_, handle)| handle.is_stopped());
                if stopped || state.shutting_down {
                    Err(RunOutcome::Stopped)
                } else {
                    Ok(self.launch(&mut state, job.clone(), pending, false))
                }
            }
            Err(outcome) => Err(outcome),
        };
        match next {
            Ok(Some(watch)) => watch.await,
            Ok(None) => self.start_ready(),
            Err(outcome) => {
                let name = self.agent_name(job.agent);
                if let Err(e) = self.finish(
                    job.thread,
                    job.run,
                    job.agent,
                    &name,
                    outcome,
                    String::new(),
                ) {
                    log(format!("couldn't record the end of run {}: {e}", job.run));
                }
                self.start_ready();
            }
        }
    }

    pub(crate) fn agent_name(&self, agent: AgentId) -> String {
        let agents = self.db().store.agents_with_deleted().unwrap_or_default();
        agents
            .into_iter()
            .find(|(id, _)| *id == agent)
            .map_or_else(|| "The agent".to_string(), |(_, spec)| spec.name)
    }

    /// Only then is the worktree marked ready. The setup command's output becomes run events.
    async fn set_up_worktree(
        &self,
        job: &Job,
        stop_rx: watch::Receiver<bool>,
    ) -> Result<(), RunOutcome> {
        let failed =
            |what: &str, e: &dyn std::fmt::Display| RunOutcome::Failed(format!("{what}: {e}"));
        let review = self.db().store.thread_review(job.thread);
        if let Ok(Some(_)) = review {
            return self
                .check_out_review(job.thread)
                .await
                .map(drop)
                .map_err(|e| failed("Couldn't check the pull request out", &e));
        }
        let (project, project_slug, thread) = {
            let db = self.db();
            let found = db.store.project_of_thread(job.thread).and_then(|project| {
                // Removed ones too, so slugs stay as they were.
                let projects = db.store.all_projects()?;
                let mut thread = db.store.thread(job.thread)?;
                // The branch keeps the name of the first line, even once
                // a title was generated.
                thread.title = db.store.branch_title(job.thread)?;
                let slug = project_slug(&projects, project.id);
                Ok((project, slug, thread))
            });
            found.map_err(|e| failed("Couldn't make the worktree", &e))?
        };

        // A retry copies only the files that are missing, so edits stay.
        let retry = thread.worktree.is_some();
        // Nor are those a reply's files brought along replaced.
        let kept = thread.origin.as_ref().is_some_and(|o| !o.pins.is_empty());
        let wt = match thread.worktree {
            Some(wt) => wt,
            None => {
                let dir = self.0.worktrees.join(project_slug);
                let svc = self.clone();
                let new = job.thread;
                let pins = thread.origin.map(|o| o.pins).unwrap_or_default();
                let (id, root, main, title) = (
                    project.id,
                    project.root.clone(),
                    project.main_branch.clone(),
                    thread.title,
                );
                let wt = blocking(move || {
                    // A fresh look, so a repo added since is in.
                    let kind = svc.refresh_kind(id).unwrap_or_default();
                    let repos = match &kind {
                        ProjectKind::Plain => return Err(NEEDS_REPO.to_string()),
                        ProjectKind::Repo => vec![String::new()],
                        ProjectKind::MultiRepo { repos } => repos.clone(),
                    };
                    let _held = svc.0.slugs.lock().unwrap_or_else(PoisonError::into_inner);
                    let taken = |slug: &str| {
                        dir.join(slug).exists()
                            || repos.iter().any(|repo| {
                                worktree::branch_exists(&root.join(repo), &format!("crew/{slug}"))
                                    .unwrap_or(false)
                            })
                    };
                    let slug = slugify(&title, &taken);
                    let path = dir.join(&slug);
                    let branch = format!("crew/{slug}");
                    let start = |repo: &str| {
                        let pinned = pins.iter().find(|p| p.repo == repo)?;
                        Some((new, pinned))
                    };
                    if kind != ProjectKind::Repo {
                        return crate::folders::make_repo_worktrees(
                            &root, &repos, &path, &branch, start,
                        );
                    }
                    let base =
                        crate::from_reply::make_worktree(&root, &main, &path, &branch, start(""))
                            .map_err(|e| e.to_string())?;
                    Ok(ThreadWorktree {
                        path,
                        branch,
                        base,
                        ready: false,
                        repos: Vec::new(),
                    })
                })
                .await
                .map_err(|e| failed("Couldn't make the worktree", &e))?;
                self.save_worktree(job.thread, &wt)
                    .map_err(|e| failed("Couldn't save the worktree", &e))?;
                wt
            }
        };
        // On a retry too: crewd may have died before it got here.
        self.drop_pins(job.thread, project.root.clone()).await;

        if !wt.path.is_dir() {
            let msg = format!("The worktree folder {} is missing.", wt.path.display());
            return Err(RunOutcome::Failed(msg));
        }
        let (root, dest, files) = (project.root.clone(), wt.path.clone(), project.copy_files);
        let repos: Vec<String> = wt.repos.iter().map(|r| r.repo.clone()).collect();
        let chosen = self.chosen_build_folders(project.id);
        let skipped = blocking(move || {
            let files: Vec<String> = if retry || kept {
                files
                    .into_iter()
                    .filter(|f| !dest.join(f).exists())
                    .collect()
            } else {
                files
            };
            let skipped = worktree::copy_files(&root, &dest, &files)?;
            if !retry {
                let repos = if repos.is_empty() {
                    vec![String::new()]
                } else {
                    repos
                };
                for repo in &repos {
                    let (from, to) = (root.join(repo), dest.join(repo));
                    let folders = for_repo(&from, chosen.as_deref(), repo);
                    build_folders::clone(&from, &to, &folders);
                }
            }
            Ok::<_, worktree::WorktreeError>(skipped)
        })
        .await
        .map_err(|e| failed("Couldn't copy files into the worktree", &e))?;
        if !skipped.is_empty() {
            let body = format!("Skipped missing files: {}.", skipped.join(", "));
            let mut db = self.db();
            let run = Some(job.run);
            if let Err(e) = self.add_message(&mut db, job.thread, Author::System, &body, run) {
                log(e);
            }
        }

        if let Some(command) = project.setup_command.filter(|c| !c.trim().is_empty()) {
            self.run_setup(job, &command, &wt.path, stop_rx).await?;
        }
        let ready = ThreadWorktree { ready: true, ..wt };
        self.take_checkpoint(job.run, &ready).await;
        self.save_worktree(job.thread, &ready)
            .map_err(|e| failed("Couldn't save the worktree", &e))
    }

    fn save_worktree(&self, thread: ThreadId, wt: &ThreadWorktree) -> Result<(), StoreError> {
        self.changes_may_differ(thread);
        let mut db = self.db();
        db.store.set_thread_worktree(thread, Some(wt))?;
        self.thread_changed_or_log(&mut db, thread);
        Ok(())
    }

    /// Like `thread_changed`, logging instead of failing: the change it
    /// reports is already saved.
    pub(crate) fn thread_changed_or_log(&self, db: &mut Db, thread: ThreadId) {
        if let Err(e) = self.thread_changed(db, thread) {
            log(format!("couldn't tell clients about thread {thread}: {e}"));
        }
    }

    async fn run_setup(
        &self,
        job: &Job,
        command: &str,
        cwd: &Path,
        stop_rx: watch::Receiver<bool>,
    ) -> Result<(), RunOutcome> {
        if *stop_rx.borrow() || stop_rx.has_changed().is_err() {
            return Err(RunOutcome::Stopped);
        }
        let result = |output: String, is_error: bool| Event::ToolResult {
            id: SETUP_ID.into(),
            is_error,
            output,
        };
        self.record_event(
            job.thread,
            job.run,
            Event::ToolCall {
                id: SETUP_ID.into(),
                name: "Setup".into(),
                kind: ToolKind::Run,
                target: Some(command.to_string()),
                input: serde_json::json!({ "command": command }),
            },
        );
        let scratch = self.make_scratch(job.thread).ok();
        let (mut lines, join) = spawn_setup(
            command,
            cwd,
            stop_rx,
            self.agent_priority(),
            scratch.as_deref(),
        );
        while let Some(output) = lines.recv().await {
            self.record_event(job.thread, job.run, result(output, false));
        }
        let outcome = join
            .await
            .unwrap_or_else(|e| RunOutcome::Failed(format!("The setup task ended: {e}")));
        match outcome {
            RunOutcome::Done => Ok(()),
            RunOutcome::Failed(msg) => {
                let first = msg.lines().next().unwrap_or_default().to_string();
                self.record_event(job.thread, job.run, result(first, true));
                Err(RunOutcome::Failed(msg))
            }
            RunOutcome::Stopped => Err(RunOutcome::Stopped),
        }
    }

    fn prepare(
        &self,
        db: &mut Db,
        job: &Job,
        pending: Option<Pending>,
        announce: bool,
        extra_allowed: &[String],
        scratch: Option<&Path>,
    ) -> Result<(String, Invocation), StoreError> {
        db.store.ensure_thread_live(job.thread)?;
        let agents = db.store.agents_with_deleted()?;
        let spec = db.store.agent(job.agent)?;
        if spec.deleted_at.is_some() {
            return Err(StoreError::NotFound("agent"));
        }
        let mut spec = spec.spec;
        let question = crate::asks::only_answers(&db.store, job.run);
        if question {
            spec.permission_mode = PermissionMode::ReadOnly;
            spec.allowed_tools.clear();
        }
        let extra_allowed = if question { &[] } else { extra_allowed };
        // The override is for this run alone; the agent keeps its model.
        let skill = pending.as_ref().and_then(|p| p.skill.clone());
        if let Some(model) = pending.as_ref().and_then(|p| p.model_override.clone()) {
            spec.model = model;
        }
        let cwd = db.store.thread_cwd(job.thread)?;
        let project = db.store.project_of_thread(job.thread)?;
        // A thread folder of repo worktrees leaves plain files out; the
        // agent may read them in the original folder.
        let worktree = db.store.thread(job.thread)?.worktree;
        let read_only_root = worktree
            .as_ref()
            .is_some_and(|wt| !wt.repos.is_empty())
            .then(|| project.root.clone());
        // A review thread works in its checkout, not the project folder.
        let reviews = db.store.thread_review(job.thread)?.is_some();
        let in_place = worktree.is_none() && project.work_mode == WorkMode::InPlace && !reviews;
        // A run that failed before its CLI came up has nothing to resume, and one CLI can't resume
        // another's session. A job's run always starts a session of its own.
        let this = db.store.run(job.run)?;
        let job_run = this.job.is_some();
        let previous = if job_run {
            None
        } else {
            db.store
                .resumable_run(job.thread, job.agent, &spec.runtime)?
        };
        if this.compact && previous.is_none() {
            return Err(StoreError::Invalid(crate::context::NO_SESSION.into()));
        }
        let attached = match &pending {
            Some(p) if !job_run && !this.compact => db.store.message(p.message)?.attachments,
            _ => Vec::new(),
        };
        let view_image = self.0.crew_mcp.is_some() && spec.runtime != Runtime::Codex;
        let prompt = with_files(&job.prompt, &attached, view_image);
        // Read now, so a message taken back or edited since is told as it is.
        let fresh = match &pending {
            _ if job_run => job.prompt.clone(),
            Some(p) => {
                let mut earlier = self.earlier_messages(db, job.thread)?;
                let messages = db.store.messages(job.thread)?;
                earlier.extend(messages.into_iter().take_while(|m| m.id != p.message));
                let earlier = asks_told(&db.store, earlier, job.agent, false)?;
                match render_context(&earlier, &agents, view_image) {
                    context if context.is_empty() => prompt.clone(),
                    context => format!("{context}\n\n{prompt}"),
                }
            }
            None => {
                let mut messages = self.earlier_messages(db, job.thread)?;
                messages.extend(db.store.messages(job.thread)?);
                let messages = asks_told(&db.store, messages, job.agent, false)?;
                with_context(&messages, &agents, &prompt, view_image)
            }
        };
        // After a shell test run, the agent's next prompt says to use the tool.
        let reminder = (!this.compact && !question)
            .then(|| self.0.checks.take_reminder(job.thread, job.agent))
            .flatten();
        let remind = |prompt: String| match &reminder {
            Some(line) => format!("{line}\n\n{prompt}"),
            None => prompt,
        };
        let fresh = remind(fresh);
        let resume = match previous {
            Some(run) if this.compact => Some((run.session_id, job.prompt.clone())),
            Some(run) => {
                let messages = db.store.messages(job.thread)?;
                let missed = missed_messages(
                    &messages,
                    run.started_at,
                    pending.as_ref().map(|p| p.message),
                    job.agent,
                );
                let missed = asks_told(&db.store, missed, job.agent, true)?;
                Some((
                    run.session_id,
                    remind(with_context(&missed, &agents, &prompt, view_image)),
                ))
            }
            None => None,
        };
        let adapter = adapter_for(&spec.runtime);
        let new_session = Uuid::new_v4();
        let session_id =
            adapter.session_id(resume.as_ref().map(|(id, _)| id.as_str()), new_session);
        db.store.start_run(job.run, &spec.runtime, &session_id)?;
        let writes = spec.permission_mode != PermissionMode::ReadOnly;
        db.store.set_run_wrote(job.run, writes)?;
        if announce {
            self.publish_status(db, job.thread, job.run, RunStatus::Working);
        }
        if self.0.crew_mcp.is_none()
            && !this.compact
            && spec.permission_mode.edits()
            && adapter.asks_through_crew_mcp()
        {
            self.add_message(db, job.thread, Author::System, NO_CREW_MCP, Some(job.run))?;
        }
        let reviewing = db.store.thread_review(job.thread)?;
        let wired = if question {
            None
        } else {
            self.checks_wiring(db, job.agent, &spec.runtime, project.id, &project.root)
        };
        let (checks, block) = match wired {
            Some((secs, block)) => (Some(secs), block),
            None => (None, Vec::new()),
        };
        let can_ask = self.can_ask(db, project.id, &this)?;
        let wiring = self.0.crew_mcp.as_ref().map(|(bin, home)| McpWiring {
            crew_mcp_bin: bin.clone(),
            run: job.run,
            crew_home: home.clone(),
            report: job_run,
            review: reviewing.is_some(),
            approve_drafts: db.store.ai_approval().unwrap_or(false),
            checks,
            block,
            view_image,
            ask: can_ask,
            question,
        });
        let files_dir = Some(self.attachments_of(job.thread)).filter(|dir| dir.is_dir());
        let context = CrewContext {
            review: reviewing.map(|r| crew_core::claude::command::Reviewing {
                number: r.number,
                title: r.title,
                author: r.author,
                head: r.head_ref,
                base: r.base,
            }),
            in_place,
            project: project.name.clone(),
            team: db
                .store
                .agents()?
                .into_iter()
                .filter(|(id, _)| *id != job.agent && !question)
                .map(|(_, a)| Teammate {
                    edits: a.permission_mode.edits(),
                    name: a.name,
                    role: a.role,
                })
                .collect(),
        };
        let mut inv = adapter
            .prepare(RunRequest {
                agent: &spec,
                prompt: fresh,
                cwd,
                resume,
                new_session,
                skill,
                mcp: wiring,
                context: &context,
                extra_allowed,
                question,
                read_only_root: read_only_root.as_deref(),
                files_dir: files_dir.as_deref(),
                project_root: Some(&project.root),
                bins: &self.0.bins,
                tools: &db.store.agent_tools(job.agent)?,
                scratch,
                homes: &self.cli_homes(),
            })
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        if let Invocation::Codex(codex, _) = &mut inv {
            codex.compact = this.compact;
            codex.images = crate::attachments::native_images(&attached);
        }
        Ok((spec.name, inv))
    }

    async fn watch(
        self,
        thread: ThreadId,
        run: RunId,
        agent: AgentId,
        name: String,
        mut rx: mpsc::Receiver<Event>,
        join: JoinHandle<RunOutcome>,
    ) {
        let mut summary = String::new();
        let mut texts: Vec<String> = Vec::new();
        let mut answered = false;
        let mut model = String::new();
        let mut background = crate::background::Background::default();
        let mut last_call = None;
        while let Some(mut event) = rx.recv().await {
            if let Event::PlanLimits { windows } = event {
                self.note_plan_limits(run, windows);
                self.publish_usage_limits_if_changed();
                continue;
            }
            match &event {
                // A resumed session can print an empty result before the
                // one for its prompt. The last result that counts wins.
                Event::TurnEnd { ok, summary: s, .. } if !event.is_empty_turn_end() => {
                    summary = s.clone();
                    answered = *ok;
                    background.turn_ended();
                }
                Event::Raw { line } => background.line(line),
                Event::ToolCall { id, name, .. } => background.tool_call(id, name),
                Event::Message { text } => texts.push(text.clone()),
                Event::SkillsListed { skills } => {
                    let project = self.db().store.project_of_thread(thread).map(|p| p.id);
                    if let Ok(project) = project {
                        self.0
                            .claude_listed
                            .lock()
                            .unwrap()
                            .insert(project, skills.iter().cloned().collect());
                    }
                }
                Event::SessionStarted {
                    session_id,
                    model: started,
                    ..
                } => {
                    model.clone_from(started);
                    self.name_session(run, session_id);
                }
                _ => {}
            }
            if let Event::Usage {
                context_tokens,
                context_window,
                cache_ttl,
                at,
            } = &mut event
            {
                self.remember_window(&model, context_window);
                // The turn's end repeats its last call's size.
                let made = match last_call {
                    Some((tokens, made)) if tokens == *context_tokens => made,
                    _ => now_ms(),
                };
                last_call = Some((*context_tokens, made));
                *at = cache_ttl.map(|_| made);
            }
            if let Event::Spend { spend } = &event
                && let Err(e) = self.db().store.save_reported_spend(run, spend)
            {
                log(format!("couldn't save what run {run} spent: {e}"));
            }
            let denied = match &event {
                Event::PermissionDenied {
                    tool,
                    input,
                    reason,
                } => Some((tool.clone(), input.clone(), reason.clone())),
                _ => None,
            };
            self.record_event(thread, run, event);
            // Only a refusal by the safety check, with its reason, is put to
            // you. Any other denial is just a call that wasn't allowed.
            if let Some((tool, input, Some(reason))) = denied {
                self.note_blocked(run, &tool, input, reason);
            }
        }
        let outcome = join
            .await
            .unwrap_or_else(|e| RunOutcome::Failed(format!("The run task ended: {e}")));
        // In place: what the run left, so its changes can be undone.
        self.record_end(thread, run).await;
        let reply = if !answered && outcome != RunOutcome::Done {
            // A run stopped before it answered has nothing to post.
            String::new()
        } else if summary.is_empty() {
            texts.join("\n")
        } else {
            summary
        };
        if let Err(e) = self.finish(thread, run, agent, &name, outcome, reply) {
            log(format!("couldn't record the end of run {run}: {e}"));
        }
        if let Some(note) = background.note(&name) {
            self.note(thread, &note);
        }
        self.start_ready();
    }

    /// Keeps the context window `model` reported, or fills it in from the
    /// last one kept when the event has none, as Claude's usage lines don't.
    fn remember_window(&self, model: &str, window: &mut Option<u64>) {
        if model.is_empty() {
            return;
        }
        let db = self.db();
        match *window {
            Some(tokens) => {
                if db.store.context_window(model).ok().flatten() == Some(tokens) {
                    return;
                }
                if let Err(e) = db.store.set_context_window(model, tokens) {
                    log(format!("couldn't save the context window of {model}: {e}"));
                }
            }
            None => *window = db.store.context_window(model).ok().flatten(),
        }
    }

    /// Saves the session a run started if it had none yet, as a Codex run
    /// hasn't: Codex names its threads, and a resume may start a new one.
    /// A later run resumes it.
    fn name_session(&self, run: RunId, session_id: &str) {
        let db = self.db();
        let unnamed = db.store.run(run).is_ok_and(|r| r.session_id.is_empty());
        if unnamed
            && !session_id.is_empty()
            && let Err(e) = db.store.set_run_session(run, session_id)
        {
            log(format!("couldn't save the session of run {run}: {e}"));
        }
    }

    /// `reply` is its answer, empty if it gave none.
    fn finish(
        &self,
        thread: ThreadId,
        run: RunId,
        agent: AgentId,
        name: &str,
        outcome: RunOutcome,
        reply: String,
    ) -> Result<(), StoreError> {
        self.changes_may_differ(thread);
        let mut state = self.state();
        // The process is gone, so dropping the handle does nothing more.
        Self::end_live(&mut state, run);
        // A run that ended in its worktree setup never used its rule.
        state.retry_rules.remove(&run);
        let limit = state.timed_out.remove(&run);
        let steered = match state.steered.remove(&run) {
            Some(next) if matches!(outcome, RunOutcome::Stopped) => {
                if let Err(e) = self.db().store.pass_ask(run, next) {
                    log(format!("couldn't pass on what run {run} was asked: {e}"));
                }
                true
            }
            // It ended on its own first: the next run wasn't anything's interruption.
            Some(next) => {
                state.steering.remove(&next);
                false
            }
            None => false,
        };
        let handed = state.handed.remove(&run).unwrap_or_default();
        state.scheduler.finished(thread);
        let mut db = self.db();
        self.cancel_permissions(&mut state, &mut db, run);
        let done = matches!(outcome, RunOutcome::Done);
        let stored = db.store.run(run).ok();
        let compact = stored.as_ref().is_some_and(|r| r.compact);
        if !compact {
            self.expire_blocked_after(&mut db, thread, agent, run);
        }
        let reply = if compact { String::new() } else { reply };
        let grok = stored
            .as_ref()
            .is_some_and(|r| r.runtime == crew_core::agent::Runtime::Grok);
        // Grok answers some prompts itself; only a turn that reached xAI says the limit is back.
        let reached = stored
            .as_ref()
            .is_some_and(|r| r.spend.input_tokens + r.spend.output_tokens > 0);
        let used_up = grok
            && matches!(&outcome, RunOutcome::Failed(msg) if crate::adapters::grok::used_up(msg));
        // A run stopped after it answered still posts its answer, ahead of
        // the note that it stopped.
        if matches!(outcome, RunOutcome::Stopped) && !state.shutting_down && !reply.is_empty() {
            self.add_message(&mut db, thread, Author::Agent(agent), &reply, Some(run))?;
        }
        let (status, author, body) = match outcome {
            RunOutcome::Stopped if state.shutting_down => (
                RunStatus::Interrupted,
                Author::System,
                format!("{name} was interrupted because crewd stopped."),
            ),
            RunOutcome::Stopped if limit.is_some() => (
                RunStatus::Stopped,
                Author::System,
                format!(
                    "{name} hit its {} min limit and was stopped. Its changes are kept.",
                    limit.unwrap_or_default()
                ),
            ),
            RunOutcome::Stopped if steered => (
                RunStatus::Stopped,
                Author::System,
                crate::queued::STEERED_AWAY.to_string(),
            ),
            RunOutcome::Done => (RunStatus::Done, Author::Agent(agent), reply.clone()),
            RunOutcome::Failed(_) if used_up => (
                RunStatus::Failed,
                Author::System,
                format!(
                    "{name} couldn't run: Grok's usage limit is used up. It resets when xAI says."
                ),
            ),
            RunOutcome::Failed(msg) => (
                RunStatus::Failed,
                Author::System,
                format!("{name} failed: {msg}"),
            ),
            RunOutcome::Stopped if compact => (RunStatus::Stopped, Author::System, String::new()),
            RunOutcome::Stopped => (
                RunStatus::Stopped,
                Author::System,
                format!("{name} stopped."),
            ),
        };
        db.store.set_run_status(run, status.clone())?;
        if !body.is_empty() {
            let id = db.store.add_message(thread, author, &body, Some(run))?;
            // Quiet before anyone hears of it, so it never notifies.
            if crate::jobs::quiet_reply(&db, run, &status) {
                db.store.set_message_quiet(id)?;
            }
            self.publish_message(&mut db, thread, id)?;
        }
        self.publish_status(&mut db, thread, run, status.clone());
        self.job_run_ended(&mut db, run);
        let answers = crate::asks::only_answers(&db.store, run);
        let handed_on = if done && !answers && !state.shutting_down {
            self.reply_handoffs(&mut state, &mut db, run, agent, &reply, &handed)
        } else {
            Ok(())
        };
        if !state.shutting_down {
            self.answer_ended(&mut state, &mut db, run, limit.is_some());
        }
        handed_on?;
        let archived = db
            .store
            .thread(thread)
            .is_ok_and(|t| t.archived_at.is_some());
        if archived {
            self.drop_files(&db, thread);
        }
        drop(db);
        drop(state);
        if grok && ((done && reached) || used_up) {
            self.note_grok_limit(used_up);
        }
        if archived {
            self.sweep_scratch();
        }
        Ok(())
    }

    /// The picture at `path`, read with the checks attach_image has always
    /// made: a regular file, 10 MB at most, PNG or JPEG.
    pub(crate) fn read_picture(
        &self,
        run: RunId,
        path: &str,
        verb: &str,
    ) -> Result<(ThreadId, Vec<u8>, &'static str), String> {
        const MAX_BYTES: u64 = 10 * 1024 * 1024;
        use std::io::Read as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let not_picture = || format!("Only PNG and JPEG pictures can be {verb}.");
        let unread = |e: std::io::Error| format!("Couldn't read {path}: {e}");
        let thread = self.db().store.run(run).map_err(|e| e.to_string())?.thread;
        let mut src = PathBuf::from(path);
        if src.is_relative() {
            src = self
                .db()
                .store
                .thread_cwd(thread)
                .map_err(|e| e.to_string())?
                .join(src);
        }
        // A pipe or a device would never end: only regular files are read,
        // opened without waiting and never past the limit.
        if !std::fs::metadata(&src).map_err(unread)?.is_file() {
            return Err(not_picture());
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&src)
            .map_err(unread)?;
        if !file.metadata().map_err(unread)?.is_file() {
            return Err(not_picture());
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(unread)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("Pictures are 10 MB at most.".into());
        }
        let ext = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "png"
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            "jpg"
        } else {
            return Err(not_picture());
        };
        Ok((thread, bytes, ext))
    }

    fn attach_image(
        &self,
        run: RunId,
        path: &str,
        caption: String,
    ) -> Result<&'static str, String> {
        const MAX_PER_RUN: usize = 20;
        static ATTACHING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let (thread, bytes, ext) = self.read_picture(run, path, "attached")?;
        let dir = self.images_dir().join(run.to_string());
        std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't keep the picture: {e}"))?;
        // Each tool call comes on its own connection, so attaches can race.
        let _one_at_a_time = ATTACHING.lock().unwrap_or_else(|e| e.into_inner());
        let n = std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0);
        if n >= MAX_PER_RUN {
            return Err(format!("This run already has {MAX_PER_RUN} pictures."));
        }
        let dest = dir.join(format!("{}.{ext}", n + 1));
        std::fs::write(&dest, &bytes).map_err(|e| format!("Couldn't keep the picture: {e}"))?;
        let path = dest.to_string_lossy().into_owned();
        self.record_event(
            thread,
            run,
            Event::Image {
                path,
                caption: caption.trim().to_string(),
            },
        );
        Ok("Attached.")
    }

    fn images_dir(&self) -> PathBuf {
        self.0.worktrees.parent().map_or_else(
            || self.0.worktrees.join("images"),
            |home| home.join("images"),
        )
    }

    pub(crate) fn record_event(&self, thread: ThreadId, run: RunId, event: Event) {
        self.note_edit(thread, &event);
        let shell = self.note_shell(run, &event);
        {
            let mut db = self.db();
            match db.store.append_event(run, &event) {
                Ok(seq) => self.publish(
                    &mut db,
                    thread,
                    ServerMsg::Event {
                        thread,
                        run,
                        seq,
                        event,
                    },
                ),
                Err(e) => log(format!("couldn't save an event of run {run}: {e}")),
            }
        }
        if let Some(record) = shell {
            self.keep_shell_run(&record);
        }
    }

    /// The run must be saved with that status first.
    pub(crate) fn publish_status(
        &self,
        db: &mut Db,
        thread: ThreadId,
        run: RunId,
        status: RunStatus,
    ) {
        let details = match db.store.run(run) {
            Ok(details) => details,
            Err(e) => {
                log(format!("couldn't read run {run}: {e}"));
                return;
            }
        };
        let ended = !matches!(status, RunStatus::Queued | RunStatus::Working);
        self.publish(
            db,
            thread,
            ServerMsg::RunStatus {
                thread,
                run,
                status,
                details: Box::new(details),
            },
        );
        if ended {
            self.rescan_usage();
        }
    }

    /// `run` is the run it is about, if any.
    pub(crate) fn add_message(
        &self,
        db: &mut Db,
        thread: ThreadId,
        author: Author,
        body: &str,
        run: Option<RunId>,
    ) -> Result<MessageId, StoreError> {
        let id = db.store.add_message(thread, author, body, run)?;
        self.publish_message(db, thread, id)
    }

    pub(crate) fn add_approval_message(
        &self,
        db: &mut Db,
        thread: ThreadId,
        body: &str,
        run: RunId,
        approval: ApprovalId,
    ) -> Result<MessageId, StoreError> {
        let id = db.store.add_approval_message(thread, body, run, approval)?;
        self.publish_message(db, thread, id)
    }

    pub(crate) fn publish_message(
        &self,
        db: &mut Db,
        thread: ThreadId,
        id: MessageId,
    ) -> Result<MessageId, StoreError> {
        let message = db
            .store
            .messages(thread)?
            .into_iter()
            .rev()
            .find(|m| m.id == id)
            .ok_or(StoreError::NotFound("message"))?;
        self.publish(db, thread, ServerMsg::Message { thread, message });
        Ok(id)
    }

    pub(crate) fn publish(&self, db: &mut Db, thread: ThreadId, msg: ServerMsg) {
        self.send_notice(db, Some(thread), msg);
    }

    /// Runs `agy usage` at most every 10 minutes. It starts no conversation and spends no quota.
    async fn check_gemini_limits(&self, run: RunId) {
        const EVERY_MS: i64 = 10 * 60 * 1000;
        {
            let mut at = self.0.gemini_limits_at.lock().unwrap();
            if now_ms() - *at < EVERY_MS {
                return;
            }
            *at = now_ms();
        }
        let bin = crate::runtimes::bin_of(&Runtime::Gemini, &self.0.bins);
        let out = tokio::process::Command::new(bin)
            .arg("usage")
            .env("CREW_RUN_ID", run.to_string())
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = match tokio::time::timeout(Duration::from_secs(30), out).await {
            Ok(Ok(out)) if out.status.success() => out,
            Ok(Ok(out)) => return log(format!("`agy usage` failed: {}", out.status)),
            Ok(Err(e)) => return log(format!("couldn't run `agy usage`: {e}")),
            Err(_) => return log("`agy usage` took over 30 s".to_string()),
        };
        let windows = crew_core::gemini::plan_windows(&String::from_utf8_lossy(&out.stdout));
        if !windows.is_empty() {
            self.note_plan_limits(run, windows);
        }
    }

    /// Kept in memory only: the next run of that runtime reports them again.
    fn note_plan_limits(&self, run: RunId, windows: Vec<crew_core::event::PlanWindow>) {
        let mut db = self.db();
        let Ok(stored) = db.store.run(run) else {
            return;
        };
        let limits = {
            let mut all = self.0.plan_limits.lock().unwrap();
            let Some(i) = all.iter().position(|l| l.runtime == stored.runtime) else {
                let mut limits = crew_proto::RuntimeLimits {
                    runtime: stored.runtime,
                    windows: vec![],
                    at_ms: 0,
                };
                limits.merge(windows, now_ms());
                all.push(limits.clone());
                drop(all);
                self.publish_global(&mut db, ServerMsg::PlanLimitsChanged { limits });
                drop(db);
                // Usage › Plan limits reads the same windows.
                self.publish_usage_limits_if_changed();
                return;
            };
            let before = all[i].windows.clone();
            all[i].merge(windows, now_ms());
            if all[i].windows == before {
                return;
            }
            all[i].clone()
        };
        self.publish_global(&mut db, ServerMsg::PlanLimitsChanged { limits });
        drop(db);
        self.publish_usage_limits_if_changed();
    }

    pub(crate) fn publish_global(&self, db: &mut Db, msg: ServerMsg) {
        self.send_notice(db, None, msg);
    }

    fn send_notice(&self, db: &mut Db, thread: Option<ThreadId>, msg: ServerMsg) {
        db.serial += 1;
        // No receivers is fine: nobody is listening.
        let _ = self.0.tx.send(Notice {
            serial: db.serial,
            thread,
            msg,
        });
    }
}

/// A folder as compared between projects: links resolved when it exists,
/// trailing slashes dropped.
pub(crate) fn same_folder(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.components().collect())
}

struct NewProject<'a> {
    name: &'a str,
    root: &'a Path,
    main: &'a str,
    work_mode: Option<WorkMode>,
    copy_files: &'a [String],
    setup_command: Option<&'a str>,
}

pub(crate) async fn blocking<T, E>(
    f: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, String>
where
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(e) => Err(format!("The task ended: {e}")),
    }
}

/// The folder name of a project's worktrees: its name as a slug, with
/// `-2`, `-3`, ... for projects made later under the same slug.
pub(crate) fn project_slug(projects: &[StoredProject], id: ProjectId) -> String {
    let mut taken: Vec<String> = Vec::new();
    for project in projects {
        let slug = slugify(&project.name, &|s| taken.iter().any(|t| t == s));
        if project.id == id {
            return slug;
        }
        taken.push(slug);
    }
    slugify("project", &|_| false)
}

/// Messages an agent hasn't seen since its last run started: those after
/// `since` (Unix ms) and before the one that asked for this run, minus the
/// agent's own. One it asked from another project was never told here.
fn missed_messages(
    messages: &[crew_core::store::StoredMessage],
    since: i64,
    asked_by: Option<MessageId>,
    agent: AgentId,
) -> Vec<crew_core::store::StoredMessage> {
    messages
        .iter()
        .take_while(|m| Some(m.id) != asked_by)
        .filter(|m| m.created_at > since && (m.author != Author::Agent(agent) || m.ask.is_some()))
        .cloned()
        .collect()
}

/// `messages` as context, then `prompt`. A prompt that is the last
/// message from you or an agent, as a reply handed on is, isn't repeated.
fn with_context(
    messages: &[crew_core::store::StoredMessage],
    agents: &[(AgentId, AgentSpec)],
    prompt: &str,
    view_image: bool,
) -> String {
    let context = render_context(messages, agents, view_image);
    let repeated = messages
        .iter()
        .rev()
        .find(|m| m.author != Author::System)
        .is_some_and(|m| m.body == prompt);
    if context.is_empty() {
        prompt.to_string()
    } else if repeated {
        context
    } else {
        format!("{context}\n\n{prompt}")
    }
}

fn render_context(
    messages: &[crew_core::store::StoredMessage],
    agents: &[(AgentId, AgentSpec)],
    view_image: bool,
) -> String {
    messages
        .iter()
        // A note for you, not for the agents.
        .filter(|m| !(m.author == Author::System && m.body == NO_CREW_MCP))
        .map(|m| {
            let who = match &m.author {
                Author::You => YOU_NAME,
                Author::System => "System",
                Author::Agent(id) => agents
                    .iter()
                    .find(|(a, _)| a == id)
                    .map(|(_, spec)| spec.name.as_str())
                    .unwrap_or("Agent"),
            };
            format!("{who}: {}", with_files(&m.body, &m.attachments, view_image))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `runs` plus the run each approval points to, when it isn't among them
/// already, so every pending approval can name its run and agent.
fn with_asked_runs(
    mut runs: Vec<StoredRun>,
    approvals: &[StoredApproval],
    run: impl Fn(RunId) -> Result<StoredRun, StoreError>,
) -> Result<Vec<StoredRun>, StoreError> {
    for approval in approvals {
        if !runs.iter().any(|r| r.id == approval.run) {
            runs.push(run(approval.run)?);
        }
    }
    Ok(runs)
}

/// A model override with blanks trimmed, none for an empty one. It goes
/// to the CLI as an argument: anything that could pass for a flag or break
/// the value is refused.
pub(crate) fn tidy_model_override(model: Option<String>) -> Result<Option<String>, String> {
    let model = model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    if let Some(m) = &model
        && (m.starts_with('-')
            || m.chars().any(|c| c.is_whitespace() || c.is_control())
            || m.chars().count() > 128)
    {
        return Err("That model name isn't valid. Pick one from the list.".into());
    }
    Ok(model)
}

/// Unix ms.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A thread to make with its first message.
pub(crate) struct Start {
    pub(crate) channel: ChannelId,
    pub(crate) title: String,
    pub(crate) origin: ThreadOrigin,
}

/// The kept servers' file holds their secrets, so it goes with the run, even on a panic.
struct RemoveOnDrop(Vec<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = if file.is_dir() {
                std::fs::remove_dir_all(file)
            } else {
                std::fs::remove_file(file)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::with_asked_runs;
    use crew_core::event::RunStatus;
    use crew_core::ids::{AgentId, ApprovalId, RunId, ThreadId};
    use crew_core::store::{ApprovalKind, ApprovalStatus, StoreError, StoredApproval, StoredRun};

    fn run(status: RunStatus) -> StoredRun {
        StoredRun {
            id: RunId::new(),
            thread: ThreadId::new(),
            agent: AgentId::new(),
            session_id: String::new(),
            status,
            started_at: 1,
            ended_at: None,
            runtime: crew_core::agent::Runtime::ClaudeCode,
            waiting_for: None,
            skill: None,
            model_override: None,
            message: None,
            job: None,
            found: None,
            summary: None,
            missed: 0,
            awake_ms: None,
            ord: 0,
            after: None,
            spend: Default::default(),
            compact: false,
            ask: None,
        }
    }

    fn ask(run: &StoredRun) -> StoredApproval {
        StoredApproval {
            id: ApprovalId::new(),
            thread: run.thread,
            run: run.id,
            kind: ApprovalKind::Permission {
                tool: "Bash".into(),
                input: serde_json::json!({}),
                tool_use_id: None,
            },
            status: ApprovalStatus::Pending,
            created_at: 1,
            decided_at: None,
        }
    }

    fn git_repo(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        }
    }

    #[tokio::test]
    async fn a_retry_that_never_launches_forgets_its_rule() {
        use super::{CliBins, Service};
        use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
        use crew_core::scheduler::Job;
        use crew_core::store::Store;
        use std::time::{Duration, Instant};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        git_repo(&root);
        let svc = Service::new(
            Store::open_in_memory().unwrap(),
            2,
            CliBins {
                claude: Some("/usr/bin/false".into()),
                ..Default::default()
            },
            tmp.path().join("worktrees"),
            None,
            Duration::from_secs(60),
            64,
        );
        let (thread, agent) = {
            let db = svc.db();
            let p = db.store.create_project("demo", &root, "main").unwrap();
            db.store.set_project_setup(p, Some("exit 1"), &[]).unwrap();
            let c = db.store.create_channel(p, "general").unwrap();
            let t = db.store.create_thread(c, "work").unwrap();
            let a = db
                .store
                .create_agent(&AgentSpec {
                    name: "Forge".into(),
                    role: String::new(),
                    runtime: Runtime::ClaudeCode,
                    model: "sonnet".into(),
                    instructions: String::new(),
                    permission_mode: PermissionMode::Auto,
                    allowed_tools: vec![],
                    handoff_policy: None,
                    handoff_budget: None,
                    max_run_minutes: 0,
                    effort: None,
                    compact_at: None,
                })
                .unwrap();
            (t, a)
        };
        let queue = |svc: &Service| {
            let run = svc.db().store.create_run(thread, agent).unwrap();
            let mut state = svc.state();
            state.scheduler.enqueue(Job {
                run,
                thread,
                agent,
                prompt: "go".into(),
            });
            state.retry_rules.insert(run, vec!["Bash(ls)".into()]);
            run
        };

        let stopped = queue(&svc);
        svc.stop_run(stopped).unwrap();
        assert!(svc.state().retry_rules.is_empty());

        let failed = queue(&svc);
        svc.start_ready();
        let started = Instant::now();
        while svc.db().store.run(failed).unwrap().status != RunStatus::Failed {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the run never failed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(svc.state().retry_rules.is_empty());
    }

    #[test]
    fn the_snapshot_brings_the_runs_approvals_point_to() {
        let recent = run(RunStatus::Working);
        let mut old = run(RunStatus::Done);
        old.ended_at = Some(2);
        let approvals = [ask(&recent), ask(&old), ask(&old)];
        let store = [old.clone()];
        let runs = with_asked_runs(vec![recent.clone()], &approvals, |id| {
            store
                .iter()
                .find(|r| r.id == id)
                .cloned()
                .ok_or(StoreError::NotFound("run"))
        })
        .unwrap();
        assert_eq!(runs, [recent, old], "each run once");
    }
}
