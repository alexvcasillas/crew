//! What the app knows about crewd, built only from what crewd sends. Pure:
//! no IO and no UI types, so it is tested on its own.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use crew_core::agent::PermissionMode;
use crew_core::ask::StoredAsk;
use crew_core::claude::transcript::TranscriptItem;
use crew_core::event::{Event, RunStatus, ToolKind};
use crew_core::ids::{
    AgentId, ApprovalId, AskId, ChannelId, JobId, MessageId, ProjectId, RunId, ThreadId,
};
use crew_core::policy::HandoffPolicy;
use crew_core::store::{
    AgentPriority, ApprovalKind, ApprovalStatus, Author, Cleanup, Limits, PrState, StoredAgent,
    StoredApproval, StoredChannel, StoredJob, StoredMessage, StoredProject, StoredRun,
    StoredThread, ThreadPr, TitleSettings, TitleSource,
};
use crew_proto::{GhStatus, PrSettings, ProjectAsks, ServerMsg, TerminalSession};

use crate::check_tags::{CheckTags, Tag};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connected,
    Reconnecting,
    NotRunning,
    VersionMismatch { theirs: u32, ours: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThreadStatus {
    Idle,
    Queued,
    Working,
    NeedsYou,
}

/// How many lines of an install the dialog can show.
const INSTALL_LINES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]

pub struct ProjectFacts {
    pub status: ThreadStatus,
    /// Unix ms; `None` for a project without threads.
    pub activity: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThreadFacts {
    pub status: ThreadStatus,
    pub last_run: Option<RunStatus>,
    pub runtime: Option<crew_core::agent::Runtime>,
    /// Unix ms.
    pub working_since: Option<i64>,
    /// Unix ms.
    pub activity: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeedsYou<'a> {
    pub approval: &'a StoredApproval,
}

/// How far back Running now lists finished runs.
const HOUR_MS: i64 = 60 * 60 * 1000;

#[derive(Debug, Default)]
pub struct RunningNow<'a> {
    /// Pending approvals, oldest first.
    pub needs_you: Vec<&'a StoredApproval>,
    /// Working runs that don't wait on you, by start time.
    pub working: Vec<&'a StoredRun>,
    /// Queued runs, by start time.
    pub queued: Vec<&'a StoredRun>,
    /// Runs that ended in the last hour, newest first.
    pub finished: Vec<&'a StoredRun>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoggedEvent {
    pub run: RunId,
    pub seq: u64,
    pub event: Event,
    /// Added and removed line counts, computed once rather than per redraw.
    pub lines: Option<(u32, u32)>,
}

impl LoggedEvent {
    pub fn new(run: RunId, seq: u64, event: Event) -> Self {
        let lines = match &event {
            Event::ToolCall { kind, input, .. } => changed_lines(kind, input),
            _ => None,
        };
        Self {
            run,
            seq,
            event,
            lines,
        }
    }
}

pub use crew_core::edits::{PatchMark, changed_lines, patch_lines, patch_marks};

#[derive(Debug, Default)]
struct EventLog {
    events: Vec<LoggedEvent>,
    seen: HashSet<(RunId, u64)>,
    checks: HashMap<RunId, CheckTags>,
}

pub const TERMINAL_ITEMS_MAX: usize = 2000;

#[derive(Debug, Default)]
struct TerminalLog {
    items: BTreeMap<u64, TranscriptItem>,
    /// Counts changes, so views redo their rows only when it moves.
    version: u64,
    /// Counts clears. After one, crewd may number items from 0 again,
    /// so a seq can hold other text than before.
    generation: u64,
}

impl TerminalLog {
    fn add(&mut self, seq: u64, item: TranscriptItem) {
        let full = self.items.len() >= TERMINAL_ITEMS_MAX;
        if full
            && self
                .items
                .first_key_value()
                .is_some_and(|(&first, _)| seq < first)
        {
            return;
        }
        if self.items.contains_key(&seq) {
            return;
        }
        self.items.insert(seq, item);
        while self.items.len() > TERMINAL_ITEMS_MAX {
            self.items.pop_first();
        }
        self.version += 1;
    }

    fn clear(&mut self) {
        self.items.clear();
        self.version += 1;
        self.generation += 1;
    }
}

#[derive(Debug, Default)]
pub struct State {
    /// `None` until the client first reports.
    connection: Option<ConnectionState>,
    projects: HashMap<ProjectId, StoredProject>,
    channels: HashMap<ChannelId, StoredChannel>,
    threads: HashMap<ThreadId, StoredThread>,
    agents: HashMap<AgentId, StoredAgent>,
    /// Each channel's own agents, in order, once read.
    channel_agents: HashMap<ChannelId, Vec<AgentId>>,
    runs: HashMap<RunId, StoredRun>,
    /// Sorted by `created_at`, ties in arrival order. Complete only for
    /// watched threads: other threads have what arrived since connecting.
    messages: HashMap<ThreadId, Vec<StoredMessage>>,
    /// Pending ones and those decided since connecting.
    approvals: HashMap<ApprovalId, StoredApproval>,
    /// Those from or to threads watched since connecting.
    asks: HashMap<AskId, StoredAsk>,
    project_asks: HashMap<ProjectId, ProjectAsks>,
    logs: HashMap<ThreadId, EventLog>,
    /// Handoff settings sent to crewd and not yet reported back.
    sent_channel_handoffs: HashMap<ChannelId, Handoff>,
    sent_thread_handoffs: HashMap<ThreadId, Handoff>,
    /// Claude Code sessions run in a terminal, by id.
    terminal: HashMap<String, TerminalSession>,
    jobs: HashMap<JobId, StoredJob>,
    terminal_logs: HashMap<String, TerminalLog>,
    limits: Limits,
    /// The newest plan limits each runtime reported.
    plan_limits: Vec<crew_proto::RuntimeLimits>,
    test_builds: Vec<crew_proto::TestBuild>,
    /// The newest lines of a suggestion's install, by project and suggestion.
    install_lines: std::collections::HashMap<(ProjectId, String), Vec<String>>,
    /// Counts what crewd sent, so views can tell when to rebuild.
    revision: u64,
    /// Limits sent to crewd and not yet reported back.
    sent_limits: Option<Limits>,
    /// How new threads get their titles, as last reported, and as sent
    /// but not yet reported back.
    titles: TitleSettings,
    sent_titles: Option<TitleSettings>,
    agent_priority: AgentPriority,
    sent_agent_priority: Option<AgentPriority>,
    /// When a generated title replaced each thread's first line, and that
    /// first line, for the cross-fade.
    titles_landed: HashMap<ThreadId, (std::time::Instant, String)>,
    prs: HashMap<ThreadId, Vec<ThreadPr>>,
    reviews: HashMap<ThreadId, crew_core::store::ThreadReview>,
    drafts: HashMap<ThreadId, Vec<crew_core::store::ReviewDraft>>,
    verdicts: HashMap<ThreadId, crew_core::store::ReviewVerdictDraft>,
    pub ai_approval: bool,
    /// As last reported, and as sent but not yet reported back.
    pr_settings: PrSettings,
    sent_pr_settings: Option<PrSettings>,
    gh: GhStatus,
    control: bool,
    /// `None` until crewd answers.
    usage_limits: Option<crew_proto::UsageLimitsView>,
    /// A first scan's progress per tool; empty once it ends.
    usage_scan: Vec<crew_core::store::ScanProgress>,
    sent_live_limits: Option<bool>,
    /// Each thread's placement and the revision it was worked out at.
    placements: RefCell<HashMap<ThreadId, (u64, Rc<Placement>)>>,
    placements_built: Cell<usize>,
}

/// Where a thread's runs go.
#[derive(Debug, Default)]
struct Placement {
    /// Each run's message: the one that asked for it, or for the run it
    /// follows on from.
    message: HashMap<RunId, MessageId>,
    /// What each message asked for, as crewd made them.
    asked: HashMap<MessageId, Vec<RunId>>,
    /// By when their message was posted, then as crewd made them. A
    /// queued run's start is reset when it leaves the queue, so start
    /// time can't order them.
    order: Vec<RunId>,
}

const TITLE_LANDING: std::time::Duration = std::time::Duration::from_secs(1);

/// A handoff policy and budget, `None` for "fall back".
pub type Handoff = (Option<HandoffPolicy>, Option<u32>);

impl State {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn connection(&self) -> Option<&ConnectionState> {
        self.connection.as_ref()
    }

    pub fn set_connection(&mut self, state: ConnectionState) {
        self.connection = Some(state);
    }

    /// Takes in one message from crewd. Copies of what is already known,
    /// as crewd may resend after a subscribe, change nothing.
    pub fn apply(&mut self, msg: ServerMsg) {
        self.revision += 1;
        match msg {
            ServerMsg::Snapshot {
                projects,
                channels,
                threads,
                agents,
                runs,
                approvals,
                terminal_sessions,
                limits,
                titles,
                agent_priority,
                jobs,
                pulls,
                job_history,
            } => {
                let crew_proto::PrSnapshot {
                    prs,
                    pr_settings,
                    gh,
                    control,
                    reviews,
                    drafts,
                    verdicts,
                    ai_approval,
                } = *pulls;
                self.control = control;
                self.ai_approval = ai_approval;
                self.drafts.clear();
                for d in drafts {
                    self.drafts.entry(d.thread).or_default().push(d);
                }
                self.verdicts = verdicts.into_iter().map(|v| (v.thread, v)).collect();
                self.reviews = reviews.into_iter().map(|r| (r.thread, r)).collect();
                self.prs.clear();
                for pr in prs {
                    self.pr_changed(pr);
                }
                self.pr_settings = pr_settings;
                self.sent_pr_settings = None;
                self.gh = gh;
                self.jobs = jobs.into_iter().map(|j| (j.id, j)).collect();
                self.reset_from_snapshot(projects, channels, threads, agents, runs, approvals);
                // Jobs' older runs and crewd's notes about them, for the
                // Scheduled page; what the snapshot already has wins.
                let crew_proto::JobHistory {
                    job_runs,
                    job_notes,
                } = *job_history;
                for run in job_runs {
                    self.runs.entry(run.id).or_insert(run);
                }
                for note in job_notes {
                    self.add_message(note.thread, note);
                }
                self.limits_changed(limits);
                self.titles_changed(titles);
                self.agent_priority_changed(agent_priority);
                self.terminal = terminal_sessions
                    .into_iter()
                    .map(|s| (s.id.clone(), s))
                    .collect();
                // Watched sessions fill again from their backlog.
                for log in self.terminal_logs.values_mut() {
                    log.clear();
                }
            }
            ServerMsg::JobChanged { job } => {
                self.jobs.insert(job.id, *job);
            }
            ServerMsg::JobRemoved { job } => {
                self.jobs.remove(&job);
            }
            ServerMsg::TerminalSessionChanged { session } => {
                self.terminal.insert(session.id.clone(), session);
            }
            ServerMsg::TerminalSessionRemoved { id } => {
                self.terminal.remove(&id);
            }
            ServerMsg::TerminalSessionReset { session } => {
                if let Some(log) = self.terminal_logs.get_mut(&session) {
                    log.clear();
                }
            }
            ServerMsg::TerminalEvent { session, seq, item } => {
                if let Some(log) = self.terminal_logs.get_mut(&session) {
                    log.add(seq, item);
                }
            }
            ServerMsg::ProjectChanged { project } => {
                self.projects.insert(project.id, project);
            }
            ServerMsg::ProjectRemoved { project } => self.remove_project(project),
            ServerMsg::ChannelArchived { channel } | ServerMsg::ChannelRestored { channel } => {
                self.channels.insert(channel.id, channel);
            }
            ServerMsg::ChannelChanged { channel } => {
                let reported = (channel.handoff_policy, channel.handoff_budget);
                if self.sent_channel_handoffs.get(&channel.id) == Some(&reported) {
                    self.sent_channel_handoffs.remove(&channel.id);
                }
                self.channels.insert(channel.id, channel);
            }
            ServerMsg::ThreadCreated { thread, .. } | ServerMsg::ThreadChanged { thread } => {
                let first_line = self
                    .threads
                    .get(&thread.id)
                    .filter(|t| t.title_source == TitleSource::Generating)
                    .map(|t| t.title.clone());
                if let Some(first_line) = first_line
                    && thread.title_source == TitleSource::Generated
                {
                    self.titles_landed
                        .retain(|_, (at, _)| at.elapsed() < TITLE_LANDING);
                    self.titles_landed
                        .insert(thread.id, (std::time::Instant::now(), first_line));
                }
                let reported = (thread.handoff_policy, thread.handoff_budget);
                if self.sent_thread_handoffs.get(&thread.id) == Some(&reported) {
                    self.sent_thread_handoffs.remove(&thread.id);
                }
                self.threads.insert(thread.id, thread);
            }
            ServerMsg::AgentChanged { agent } => {
                self.agents.insert(agent.id, agent);
            }
            ServerMsg::RunStatus { details, .. } => self.run_changed(*details),
            ServerMsg::Message { thread, message } => self.add_message(thread, message),
            ServerMsg::MessageRemoved { thread, message } => {
                if let Some(messages) = self.messages.get_mut(&thread) {
                    messages.retain(|m| m.id != message);
                }
            }
            ServerMsg::RunRemoved { run, .. } => {
                self.runs.remove(&run);
            }
            ServerMsg::Approval { approval, .. } => self.add_approval(approval),
            ServerMsg::Ask { ask } => {
                self.asks.insert(ask.id, *ask);
            }
            ServerMsg::ProjectAsksChanged { project, asks } => {
                self.project_asks.insert(project, asks);
            }
            ServerMsg::Event {
                thread,
                run,
                seq,
                event,
            } => {
                if let Some(log) = self.logs.get_mut(&thread)
                    && log.seen.insert((run, seq))
                {
                    if let Event::Check { check } = &event {
                        log.checks.entry(run).or_default().add(check);
                    }
                    log.events.push(LoggedEvent::new(run, seq, event));
                }
            }
            ServerMsg::LimitsChanged { limits } => self.limits_changed(limits),
            ServerMsg::PlanLimitsChanged { limits } => self.set_plan_limits(vec![limits]),
            ServerMsg::UsageLimitsChanged { limits } => self.set_usage_limits(limits),
            // The Usage tab asks for a new summary itself.
            ServerMsg::UsageChanged { scan } => self.usage_scan = scan,
            ServerMsg::TestBuildChanged { build } => self.set_test_build(*build),
            ServerMsg::TestBuildGone { project } => {
                self.test_builds.retain(|b| b.project != project);
            }
            ServerMsg::InstallProgress { project, id, line } => {
                let lines = self.install_lines.entry((project, id)).or_default();
                lines.push(line);
                if lines.len() > INSTALL_LINES {
                    lines.remove(0);
                }
            }
            // The install dialog takes its answer itself.
            ServerMsg::InstallDone { .. } => {}
            ServerMsg::TitleSettingsChanged { titles } => self.titles_changed(titles),
            ServerMsg::AgentPriorityChanged { priority } => self.agent_priority_changed(priority),
            ServerMsg::ThreadPrChanged { pr } => self.pr_changed(*pr),
            ServerMsg::PrSettingsChanged { settings } => {
                self.sent_pr_settings = None;
                self.pr_settings = settings;
            }
            ServerMsg::GhStatusChanged { status } => self.gh = status,
            ServerMsg::ControlChanged { on } => self.control = on,
            ServerMsg::ThreadReviewChanged { review } => {
                self.reviews.insert(review.thread, *review);
            }
            ServerMsg::DraftsChanged {
                thread,
                drafts,
                verdict,
            } => {
                self.drafts.insert(thread, drafts);
                match verdict {
                    Some(v) => self.verdicts.insert(thread, v),
                    None => self.verdicts.remove(&thread),
                };
            }
            ServerMsg::AiApprovalChanged { on } => self.ai_approval = on,
            // The workspace keeps the runtimes and refetches overviews.
            ServerMsg::Response { .. }
            | ServerMsg::LibrarySkillFile { .. }
            | ServerMsg::LibraryUpdatesReady
            | ServerMsg::Resync
            | ServerMsg::RuntimesChanged { .. }
            | ServerMsg::UpgradeOutput { .. }
            | ServerMsg::UpgradeDone { .. }
            | ServerMsg::ChannelOverviewStale { .. } => {}
        }
    }

    fn remove_project(&mut self, project: ProjectId) {
        self.projects.remove(&project);
        self.test_builds.retain(|b| b.project != project);
        self.channels.retain(|_, c| c.project != project);
        let channels = &self.channels;
        self.threads
            .retain(|_, t| channels.contains_key(&t.channel));
        let threads = &self.threads;
        self.runs.retain(|_, r| threads.contains_key(&r.thread));
        self.approvals
            .retain(|_, a| threads.contains_key(&a.thread));
        self.messages.retain(|t, _| threads.contains_key(t));
        self.logs.retain(|t, _| threads.contains_key(t));
        self.sent_thread_handoffs
            .retain(|t, _| threads.contains_key(t));
        self.sent_channel_handoffs
            .retain(|c, _| channels.contains_key(c));
        self.terminal.retain(|_, s| s.project != project);
        self.project_asks.remove(&project);
        self.asks.retain(|_, a| {
            threads.contains_key(&a.from_thread)
                || a.to_thread.is_some_and(|t| threads.contains_key(&t))
        });
    }

    /// Watched threads stay watched with empty logs, for their backlog to
    /// fill again.
    fn reset_from_snapshot(
        &mut self,
        projects: Vec<StoredProject>,
        channels: Vec<StoredChannel>,
        threads: Vec<StoredThread>,
        agents: Vec<StoredAgent>,
        runs: Vec<StoredRun>,
        approvals: Vec<StoredApproval>,
    ) {
        self.projects = projects.into_iter().map(|p| (p.id, p)).collect();
        self.channels = channels.into_iter().map(|c| (c.id, c)).collect();
        self.threads = threads.into_iter().map(|t| (t.id, t)).collect();
        self.agents = agents.into_iter().map(|a| (a.id, a)).collect();
        self.runs = runs.into_iter().map(|r| (r.id, r)).collect();
        self.messages.clear();
        self.approvals = approvals.into_iter().map(|a| (a.id, a)).collect();
        for log in self.logs.values_mut() {
            *log = EventLog::default();
        }
        let channels = &self.channels;
        self.sent_channel_handoffs.retain(|id, sent| {
            channels
                .get(id)
                .is_some_and(|c| (c.handoff_policy, c.handoff_budget) != *sent)
        });
        let threads = &self.threads;
        self.sent_thread_handoffs.retain(|id, sent| {
            threads
                .get(id)
                .is_some_and(|t| (t.handoff_policy, t.handoff_budget) != *sent)
        });
    }

    /// crewd reports every change in order, so its next word follows anything sent before.
    fn limits_changed(&mut self, limits: Limits) {
        self.sent_limits = None;
        self.limits = limits;
    }

    fn pr_changed(&mut self, pr: ThreadPr) {
        let prs = self.prs.entry(pr.thread).or_default();
        match prs.binary_search_by(|known| known.repo.cmp(&pr.repo)) {
            Ok(at) => prs[at] = pr,
            Err(at) => prs.insert(at, pr),
        }
    }

    fn agent_priority_changed(&mut self, priority: AgentPriority) {
        self.sent_agent_priority = None;
        self.agent_priority = priority;
    }

    fn titles_changed(&mut self, titles: TitleSettings) {
        self.sent_titles = None;
        self.titles = titles;
    }

    /// Keeps the run as sent, unless a further-along copy is known.
    fn run_changed(&mut self, run: StoredRun) {
        let stale = self
            .runs
            .get(&run.id)
            .is_some_and(|known| stage(&run.status) < stage(&known.status));
        if !stale {
            self.runs.insert(run.id, run);
        }
    }

    fn add_message(&mut self, thread: ThreadId, message: StoredMessage) {
        let messages = self.messages.entry(thread).or_default();
        if let Some(known) = messages.iter_mut().find(|m| m.id == message.id) {
            *known = message;
            return;
        }
        let at = messages.partition_point(|m| m.created_at <= message.created_at);
        messages.insert(at, message);
    }

    fn add_approval(&mut self, approval: StoredApproval) {
        let stale = self.approvals.get(&approval.id).is_some_and(|known| {
            known.status != ApprovalStatus::Pending && approval.status == ApprovalStatus::Pending
        });
        if !stale {
            self.approvals.insert(approval.id, approval);
        }
    }

    pub fn watch(&mut self, thread: ThreadId) {
        self.logs.entry(thread).or_default();
    }

    pub fn unwatch(&mut self, thread: ThreadId) {
        self.logs.remove(&thread);
    }

    pub fn is_watched(&self, thread: ThreadId) -> bool {
        self.logs.contains_key(&thread)
    }

    pub fn watch_terminal(&mut self, session: &str) {
        self.terminal_logs.entry(session.to_string()).or_default();
    }

    pub fn unwatch_terminal(&mut self, session: &str) {
        self.terminal_logs.remove(session);
    }

    pub fn is_terminal_watched(&self, session: &str) -> bool {
        self.terminal_logs.contains_key(session)
    }

    pub fn terminal_session(&self, session: &str) -> Option<&TerminalSession> {
        self.terminal.get(session)
    }

    /// The project's terminal sessions: live ones first, then the most
    /// recently active.
    pub fn terminal_sessions(&self, project: ProjectId) -> Vec<&TerminalSession> {
        terminal_order(self.terminal.values().filter(|s| s.project == project))
    }

    /// Live terminal sessions in every project, most recently active
    /// first.
    pub fn live_terminal_sessions(&self) -> Vec<&TerminalSession> {
        terminal_order(self.terminal.values().filter(|s| s.live))
    }

    /// The watched session's items with their seqs, oldest first. Empty
    /// if it isn't watched.
    pub fn terminal_items(&self, session: &str) -> impl Iterator<Item = (u64, &TranscriptItem)> {
        self.terminal_logs
            .get(session)
            .into_iter()
            .flat_map(|log| log.items.iter().map(|(seq, item)| (*seq, item)))
    }

    pub fn terminal_version(&self, session: &str) -> u64 {
        self.terminal_logs.get(session).map_or(0, |log| log.version)
    }

    /// Moves whenever the watched session's items are dropped for a new
    /// backlog, after which a seq may name another item.
    pub fn terminal_generation(&self, session: &str) -> u64 {
        self.terminal_logs
            .get(session)
            .map_or(0, |log| log.generation)
    }

    /// Projects, oldest first.
    pub fn projects(&self) -> Vec<&StoredProject> {
        sorted(self.projects.values(), |p| (p.created_at, p.id.0))
    }

    /// The project's channels that aren't archived, oldest first.
    pub fn channels(&self, project: ProjectId) -> Vec<&StoredChannel> {
        sorted(
            self.channels
                .values()
                .filter(|c| c.project == project && c.archived_at.is_none()),
            |c| (c.created_at, c.id.0),
        )
    }

    /// Runs queued or working in the channel's threads.
    pub fn live_runs_in(&self, channel: ChannelId) -> usize {
        self.runs
            .values()
            .filter(|r| matches!(r.status, RunStatus::Queued | RunStatus::Working))
            .filter(|r| {
                self.threads
                    .get(&r.thread)
                    .is_some_and(|t| t.channel == channel)
            })
            .count()
    }

    /// The project's archived channels, oldest first.
    pub fn archived_channels(&self, project: ProjectId) -> Vec<&StoredChannel> {
        sorted(
            self.channels
                .values()
                .filter(|c| c.project == project && c.archived_at.is_some()),
            |c| (c.created_at, c.id.0),
        )
    }

    /// Names a new channel can't take: archived ones are kept for their restore.
    pub fn channel_names(&self, project: ProjectId) -> Vec<&str> {
        sorted(
            self.channels.values().filter(|c| c.project == project),
            |c| (c.created_at, c.id.0),
        )
        .into_iter()
        .map(|c| c.name.as_str())
        .collect()
    }

    /// The channel's threads that aren't archived, oldest first.
    pub fn threads(&self, channel: ChannelId) -> Vec<&StoredThread> {
        sorted(
            self.threads
                .values()
                .filter(|t| t.channel == channel && t.archived_at.is_none()),
            |t| (t.created_at, t.id.0),
        )
    }

    /// The channel's threads, archived ones included, oldest first.
    pub fn threads_with_archived(&self, channel: ChannelId) -> Vec<&StoredThread> {
        sorted(
            self.threads.values().filter(|t| t.channel == channel),
            |t| (t.created_at, t.id.0),
        )
    }

    /// Every known run, in no order.
    pub fn all_runs(&self) -> impl Iterator<Item = &StoredRun> {
        self.runs.values()
    }

    /// Every channel, in no order.
    pub fn all_channels(&self) -> impl Iterator<Item = &StoredChannel> {
        self.channels.values()
    }

    /// Every thread that isn't archived, in no order.
    pub fn all_threads(&self) -> impl Iterator<Item = &StoredThread> {
        self.threads.values().filter(|t| t.archived_at.is_none())
    }

    /// Every terminal session, in no order.
    pub fn all_terminal_sessions(&self) -> impl Iterator<Item = &TerminalSession> {
        self.terminal.values()
    }

    pub fn run(&self, run: RunId) -> Option<&StoredRun> {
        self.runs.get(&run)
    }

    pub fn project(&self, project: ProjectId) -> Option<&StoredProject> {
        self.projects.get(&project)
    }

    pub fn channel(&self, channel: ChannelId) -> Option<&StoredChannel> {
        self.channels.get(&channel)
    }

    pub fn thread(&self, thread: ThreadId) -> Option<&StoredThread> {
        self.threads.get(&thread)
    }

    /// The channel's own handoff setting: the last one sent, until crewd
    /// reports it, else crewd's.
    pub fn channel_handoff(&self, channel: ChannelId) -> Handoff {
        self.sent_channel_handoffs
            .get(&channel)
            .copied()
            .unwrap_or_else(|| {
                self.channels
                    .get(&channel)
                    .map_or((None, None), |c| (c.handoff_policy, c.handoff_budget))
            })
    }

    /// The thread's own handoff setting, as for [`Self::channel_handoff`].
    pub fn thread_handoff(&self, thread: ThreadId) -> Handoff {
        self.sent_thread_handoffs
            .get(&thread)
            .copied()
            .unwrap_or_else(|| {
                self.threads
                    .get(&thread)
                    .map_or((None, None), |t| (t.handoff_policy, t.handoff_budget))
            })
    }

    pub fn expect_channel_handoff(&mut self, channel: ChannelId, handoff: Handoff) {
        self.sent_channel_handoffs.insert(channel, handoff);
    }

    pub fn expect_thread_handoff(&mut self, thread: ThreadId, handoff: Handoff) {
        self.sent_thread_handoffs.insert(thread, handoff);
    }

    pub fn drop_channel_handoff(&mut self, channel: ChannelId) {
        self.sent_channel_handoffs.remove(&channel);
    }

    pub fn drop_thread_handoff(&mut self, thread: ThreadId) {
        self.sent_thread_handoffs.remove(&thread);
    }

    /// The global limits: the last ones sent, until crewd reports them,
    /// else crewd's.
    pub fn limits(&self) -> &Limits {
        self.sent_limits.as_ref().unwrap_or(&self.limits)
    }

    pub fn pr_thread(&self, project: ProjectId, number: u64) -> Option<ThreadId> {
        self.prs
            .iter()
            .find(|(thread, prs)| {
                self.thread_project(**thread) == Some(project)
                    && prs.iter().any(|p| p.number == number)
            })
            .map(|(thread, _)| *thread)
    }

    pub fn test_builds(&self) -> &[crew_proto::TestBuild] {
        &self.test_builds
    }

    pub fn install_lines(&self, project: ProjectId, id: &str) -> &[String] {
        self.install_lines
            .get(&(project, id.to_string()))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn clear_install_lines(&mut self, project: ProjectId, id: &str) {
        self.install_lines.remove(&(project, id.to_string()));
    }

    pub fn test_build(&self, project: ProjectId) -> Option<&crew_proto::TestBuild> {
        self.test_builds.iter().find(|b| b.project == project)
    }

    pub fn set_test_build(&mut self, build: crew_proto::TestBuild) {
        match self
            .test_builds
            .iter_mut()
            .find(|b| b.project == build.project)
        {
            Some(old) => *old = build,
            None => self.test_builds.push(build),
        }
    }

    pub fn replace_test_builds(&mut self, builds: Vec<crew_proto::TestBuild>) {
        self.test_builds = builds;
    }

    pub fn plan_limits(&self) -> &[crew_proto::RuntimeLimits] {
        &self.plan_limits
    }

    /// Each runtime's report replaces its last one.
    pub fn set_plan_limits(&mut self, reports: Vec<crew_proto::RuntimeLimits>) {
        for report in reports {
            match self
                .plan_limits
                .iter_mut()
                .find(|l| l.runtime == report.runtime)
            {
                Some(old) if old.at_ms > report.at_ms => {}
                Some(old) => *old = report,
                None => self.plan_limits.push(report),
            }
        }
    }

    /// crewd's whole list, asked for at `asked_at`. What came in after
    /// asking is newer and stays; anything older that crewd no longer has
    /// was the old daemon's.
    pub fn replace_plan_limits(&mut self, reports: Vec<crew_proto::RuntimeLimits>, asked_at: i64) {
        self.plan_limits
            .retain(|l| l.at_ms >= asked_at || reports.iter().any(|r| r.runtime == l.runtime));
        self.set_plan_limits(reports);
    }

    pub fn expect_limits(&mut self, limits: Limits) {
        self.sent_limits = Some(limits);
    }

    pub fn tab_prs(&self, thread: ThreadId) -> Vec<ThreadPr> {
        let own = self.thread_prs(thread);
        if !own.is_empty() {
            return own.to_vec();
        }
        self.thread_review(thread)
            .map(|r| ThreadPr {
                thread,
                repo: r.repo.clone(),
                branch: r.head_ref.clone(),
                number: r.number,
                url: r.url.clone(),
                state: r.state,
                base: r.base.clone(),
                title: r.title.clone(),
                head_sha: r.head_sha.clone(),
                seen_open: true,
                cleanup: None,
                checked_at: r.checked_at,
                watch: Default::default(),
            })
            .into_iter()
            .collect()
    }

    pub fn thread_review(&self, thread: ThreadId) -> Option<&crew_core::store::ThreadReview> {
        self.reviews.get(&thread)
    }

    pub fn drafts(&self, thread: ThreadId) -> &[crew_core::store::ReviewDraft] {
        self.drafts
            .get(&thread)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn verdict_draft(&self, thread: ThreadId) -> Option<&crew_core::store::ReviewVerdictDraft> {
        self.verdicts.get(&thread)
    }

    pub fn thread_prs(&self, thread: ThreadId) -> &[ThreadPr] {
        self.prs.get(&thread).map_or(&[], Vec::as_slice)
    }

    pub fn cleanups(&self) -> Vec<(ThreadId, i64)> {
        self.prs
            .iter()
            .filter(|(_, prs)| prs.iter().all(|pr| pr.state != PrState::Open))
            .filter_map(|(thread, prs)| {
                let mut newest: Option<i64> = None;
                for pr in prs.iter().filter(|pr| pr.state == PrState::Merged) {
                    let Some(Cleanup::Done { at }) = pr.cleanup else {
                        return None;
                    };
                    newest = Some(newest.map_or(at, |n| n.max(at)));
                }
                Some((*thread, newest?))
            })
            .collect()
    }

    /// `Some` holds why crewd left it, if it said.
    pub fn cleanup_waiting(&self, thread: ThreadId) -> Option<Option<String>> {
        let waiting: Vec<&ThreadPr> = self
            .thread_prs(thread)
            .iter()
            .filter(|pr| pr.state == PrState::Merged)
            .filter(|pr| !matches!(pr.cleanup, Some(Cleanup::Done { .. })))
            .collect();
        if waiting.is_empty() {
            return None;
        }
        let reasons: Vec<&str> = waiting
            .iter()
            .filter_map(|pr| match &pr.cleanup {
                Some(Cleanup::Skipped { reason }) => Some(reason.as_str()),
                _ => None,
            })
            .collect();
        Some((!reasons.is_empty()).then(|| reasons.join("; ")))
    }

    /// The settings last sent, until crewd reports them, else crewd's.
    pub fn pr_settings(&self) -> PrSettings {
        self.sent_pr_settings.unwrap_or(self.pr_settings)
    }

    pub fn expect_pr_settings(&mut self, settings: PrSettings) {
        self.sent_pr_settings = Some(settings);
    }

    pub fn drop_pr_settings(&mut self) {
        self.sent_pr_settings = None;
    }

    pub fn gh(&self) -> GhStatus {
        self.gh
    }

    pub fn usage_limits(&self) -> Option<&crew_proto::UsageLimitsView> {
        self.usage_limits.as_ref()
    }

    pub fn usage_scan(&self) -> &[crew_core::store::ScanProgress] {
        &self.usage_scan
    }

    pub fn set_usage_scan(&mut self, scan: Vec<crew_core::store::ScanProgress>) {
        self.usage_scan = scan;
    }

    pub fn set_usage_limits(&mut self, limits: crew_proto::UsageLimitsView) {
        self.sent_live_limits = None;
        self.usage_limits = Some(limits);
    }

    /// The setting is on until crewd says otherwise.
    pub fn live_limits(&self) -> bool {
        self.sent_live_limits
            .or(self.usage_limits.as_ref().map(|v| v.live))
            .unwrap_or(true)
    }

    pub fn expect_live_limits(&mut self, on: bool) {
        self.sent_live_limits = Some(on);
    }

    pub fn drop_live_limits(&mut self) {
        self.sent_live_limits = None;
    }

    pub fn control(&self) -> bool {
        self.control
    }

    /// How new threads get their titles: the settings last sent, until
    /// crewd reports them, else crewd's.
    pub fn titles(&self) -> TitleSettings {
        self.sent_titles.unwrap_or(self.titles)
    }

    /// The first line a generated title replaced in the last second, so
    /// the two cross-fade.
    pub fn title_replaced(&self, thread: ThreadId) -> Option<&str> {
        self.titles_landed
            .get(&thread)
            .filter(|(at, _)| at.elapsed() < TITLE_LANDING)
            .map(|(_, first_line)| first_line.as_str())
    }

    /// The priority last sent, until crewd reports it, else crewd's.
    pub fn agent_priority(&self) -> AgentPriority {
        self.sent_agent_priority.unwrap_or(self.agent_priority)
    }

    pub fn expect_agent_priority(&mut self, priority: AgentPriority) {
        self.sent_agent_priority = Some(priority);
    }

    pub fn drop_agent_priority(&mut self) {
        self.sent_agent_priority = None;
    }

    pub fn expect_titles(&mut self, titles: TitleSettings) {
        self.sent_titles = Some(titles);
    }

    pub fn drop_titles(&mut self) {
        self.sent_titles = None;
    }

    pub fn drop_limits(&mut self) {
        self.sent_limits = None;
    }

    /// Any agent, deleted ones included, so old messages can name them.
    pub fn agent(&self, agent: AgentId) -> Option<&StoredAgent> {
        self.agents.get(&agent)
    }

    /// Agents that aren't deleted, oldest first.
    /// The channel's own agents, in order, without deleted ones.
    pub fn channel_agents(&self, channel: ChannelId) -> Vec<AgentId> {
        self.channel_agents
            .get(&channel)
            .map(|ids| {
                ids.iter()
                    .copied()
                    .filter(|id| self.agent(*id).is_some_and(|a| a.deleted_at.is_none()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The channel's own agents, or every agent for a channel without a list of its own.
    pub fn channel_members(&self, channel: ChannelId) -> Vec<AgentId> {
        match self.channel(channel) {
            Some(c) if !c.own_agents => self.agents().iter().map(|a| a.id).collect(),
            _ => self.channel_agents(channel),
        }
    }

    pub fn knows_channel_agents(&self, channel: ChannelId) -> bool {
        self.channel_agents.contains_key(&channel)
    }

    pub fn set_channel_agents(&mut self, channel: ChannelId, agents: Vec<AgentId>) {
        self.channel_agents.insert(channel, agents);
    }

    pub fn agents(&self) -> Vec<&StoredAgent> {
        sorted(
            self.agents.values().filter(|a| a.deleted_at.is_none()),
            |a| (a.created_at, a.id.0),
        )
    }

    /// The thread's messages, oldest first.
    pub fn messages(&self, thread: ThreadId) -> &[StoredMessage] {
        self.messages.get(&thread).map_or(&[], Vec::as_slice)
    }

    /// The watched thread's events in arrival order. Empty if it isn't
    /// watched.
    pub fn events(&self, thread: ThreadId) -> &[LoggedEvent] {
        self.logs
            .get(&thread)
            .map_or(&[], |log| log.events.as_slice())
    }

    /// The tags under `run`'s reply, one per check.
    pub fn check_tags(&self, thread: ThreadId, run: RunId) -> Vec<Tag> {
        self.logs
            .get(&thread)
            .and_then(|log| log.checks.get(&run))
            .map(CheckTags::tags)
            .unwrap_or_default()
    }

    /// Pending approvals, oldest first.
    pub fn needs_you(&self) -> Vec<NeedsYou<'_>> {
        sorted(
            self.approvals
                .values()
                .filter(|a| a.status == ApprovalStatus::Pending),
            |a| (a.created_at, a.id.0),
        )
        .into_iter()
        .map(|approval| NeedsYou { approval })
        .collect()
    }

    /// Queued and working runs, by start time.
    pub fn running(&self) -> Vec<&StoredRun> {
        sorted(self.runs.values().filter(|r| is_live(&r.status)), |r| {
            (r.started_at, r.id.0)
        })
    }

    pub fn thread_status(&self, thread: ThreadId) -> ThreadStatus {
        self.status_of(|t| t == thread)
    }

    pub fn project_status(&self, project: ProjectId) -> ThreadStatus {
        let channels: HashSet<ChannelId> = self
            .channels
            .values()
            .filter(|c| c.project == project)
            .map(|c| c.id)
            .collect();
        let threads: HashSet<ThreadId> = self
            .threads
            .values()
            .filter(|t| channels.contains(&t.channel))
            .map(|t| t.id)
            .collect();
        self.status_of(|t| threads.contains(&t))
    }

    pub fn channel_status(&self, channel: ChannelId) -> ThreadStatus {
        let threads = self.thread_ids(|c| c == channel);
        self.status_of(|t| threads.contains(&t))
    }

    /// Whether the agent waits on you, works, waits for a slot, or none.
    pub fn agent_status(&self, agent: AgentId) -> ThreadStatus {
        let asks = self.approvals.values().any(|a| {
            a.status == ApprovalStatus::Pending
                && self.runs.get(&a.run).is_some_and(|r| r.agent == agent)
        });
        if asks {
            return ThreadStatus::NeedsYou;
        }
        run_status(self.runs.values().filter(|r| r.agent == agent))
    }

    /// Messages in the channel's threads after `since` (Unix ms) that you
    /// didn't write. Archived threads don't count, and neither do `shown` ones.
    pub fn unread(&self, channel: ChannelId, since: i64, shown: &[ThreadId]) -> usize {
        let threads = self.thread_ids(|c| c == channel);
        threads
            .iter()
            .filter(|t| !shown.contains(t))
            .filter(|t| self.threads.get(t).is_some_and(|t| t.archived_at.is_none()))
            .flat_map(|t| self.messages(*t))
            .filter(|m| m.created_at > since && m.author != Author::You && !m.quiet)
            .count()
    }

    pub fn jobs(&self) -> Vec<&StoredJob> {
        sorted(self.jobs.values(), |j| (j.created_at, j.id.0))
    }

    pub fn job(&self, job: JobId) -> Option<&StoredJob> {
        self.jobs.get(&job)
    }

    /// The job whose thread `thread` is, if it is one's.
    pub fn thread_job(&self, thread: ThreadId) -> Option<&StoredJob> {
        self.jobs.values().find(|j| j.thread == thread)
    }

    pub fn jobs_on(&self) -> usize {
        self.jobs.values().filter(|j| j.enabled).count()
    }

    /// The job's known runs, oldest first.
    pub fn job_runs(&self, job: JobId) -> Vec<&StoredRun> {
        sorted(self.runs.values().filter(|r| r.job == Some(job)), |r| {
            (r.started_at, r.id.0)
        })
    }

    pub fn job_waiting(&self, job: JobId) -> bool {
        let waiting = self.waiting_runs();
        self.job_runs(job)
            .last()
            .is_some_and(|r| waiting.contains(&r.id))
    }

    /// Whether `run` of `job` found something: it said so, or its job
    /// tells you after every run and it ended done.
    pub fn job_run_found(job: &StoredJob, run: &StoredRun) -> bool {
        run.found == Some(true)
            || (job.tell == crew_core::store::Tell::EveryRun && run.status == RunStatus::Done)
    }

    /// When the job's latest run that found something ended, in Unix ms.
    pub fn job_found_at(&self, job: JobId) -> Option<i64> {
        let stored = self.jobs.get(&job)?;
        self.job_runs(job)
            .into_iter()
            .rev()
            .find(|r| Self::job_run_found(stored, r))
            .map(|r| r.ended_at.unwrap_or(r.started_at))
    }

    /// The Scheduled row's counts: jobs that found something since
    /// `seen` says you last looked at their thread, and jobs waiting on
    /// you.
    pub fn scheduled_counts(&self, seen: impl Fn(ThreadId) -> i64) -> (usize, usize) {
        let mut found = 0;
        let mut waiting = 0;
        for job in self.jobs.values() {
            if self.job_waiting(job.id) {
                waiting += 1;
            } else if self
                .job_found_at(job.id)
                .is_some_and(|at| at > seen(job.thread))
            {
                found += 1;
            }
        }
        (found, waiting)
    }

    /// What counts as running everywhere: every working run, by start
    /// time, even one waiting on you. Queued runs don't count.
    pub fn working_runs(&self) -> Vec<&StoredRun> {
        self.running()
            .into_iter()
            .filter(|r| r.status == RunStatus::Working)
            .collect()
    }

    /// The slots runs hold under the limit on agents at once: every working run, and how many of
    /// them wait on you to answer a permission ask.
    pub fn slots_held(&self) -> (usize, usize) {
        let asking: HashSet<RunId> = self
            .approvals
            .values()
            .filter(|a| {
                a.status == ApprovalStatus::Pending
                    && matches!(a.kind, crew_core::store::ApprovalKind::Permission { .. })
            })
            .map(|a| a.run)
            .collect();
        let working = self.working_runs();
        let waiting = working.iter().filter(|r| asking.contains(&r.id)).count();
        (working.len(), waiting)
    }

    /// Working runs that wait on you to answer an ask. A call the safety
    /// check stopped doesn't hold its run up.
    fn waiting_runs(&self) -> HashSet<RunId> {
        self.approvals
            .values()
            .filter(|a| {
                a.status == ApprovalStatus::Pending
                    && !matches!(
                        a.kind,
                        ApprovalKind::Blocked { .. } | ApprovalKind::Ask { .. }
                    )
            })
            .map(|a| a.run)
            .collect()
    }

    pub fn ask(&self, id: AskId) -> Option<&StoredAsk> {
        self.asks.get(&id)
    }

    /// `None` until crewd is asked.
    pub fn project_asks(&self, project: ProjectId) -> Option<&ProjectAsks> {
        self.project_asks.get(&project)
    }

    pub fn working_agents(&self) -> Vec<AgentId> {
        let mut agents: Vec<AgentId> = Vec::new();
        for run in self.working_runs() {
            if !agents.contains(&run.agent) {
                agents.push(run.agent);
            }
        }
        agents
    }

    /// The thread's queued and working runs, in the order they were asked for.
    pub fn live_runs(&self, thread: ThreadId) -> Vec<&StoredRun> {
        let placement = self.placement(thread);
        placement
            .order
            .iter()
            .filter_map(|r| self.runs.get(r))
            .filter(|r| is_live(&r.status))
            .collect()
    }

    /// The message `run` sits under: the one that asked for it, or for the
    /// run it follows on from.
    pub fn run_message(&self, run: RunId) -> Option<MessageId> {
        let thread = self.runs.get(&run)?.thread;
        self.placement(thread).message.get(&run).copied()
    }

    /// The runs `message` asked for, as crewd made them.
    pub fn asked_by(&self, thread: ThreadId, message: MessageId) -> Vec<&StoredRun> {
        let placement = self.placement(thread);
        placement
            .asked
            .get(&message)
            .into_iter()
            .flatten()
            .filter_map(|r| self.runs.get(r))
            .collect()
    }

    /// The thread's run of a `known` agent crewd made last: a reply
    /// without a mention goes to its agent, as crewd picks it.
    pub fn last_made_run(
        &self,
        thread: ThreadId,
        known: impl Fn(AgentId) -> bool,
    ) -> Option<&StoredRun> {
        self.runs
            .values()
            .filter(|r| r.thread == thread && !r.compact && known(r.agent))
            .max_by_key(|r| (r.ord, r.id.0))
    }

    /// How many runs of its agent wait ahead of queued `run`.
    pub fn queue_place(&self, run: &StoredRun) -> usize {
        self.runs
            .values()
            .filter(|r| {
                r.thread == run.thread
                    && r.agent == run.agent
                    && r.status == RunStatus::Queued
                    && r.ord < run.ord
            })
            .count()
    }

    fn placement(&self, thread: ThreadId) -> Rc<Placement> {
        if let Some((revision, placement)) = self.placements.borrow().get(&thread)
            && *revision == self.revision
        {
            return placement.clone();
        }
        self.placements_built.set(self.placements_built.get() + 1);
        let posted: HashMap<MessageId, i64> = self
            .messages(thread)
            .iter()
            .map(|m| (m.id, m.created_at))
            .collect();
        let mut runs: Vec<&StoredRun> = self.runs.values().filter(|r| r.thread == thread).collect();
        runs.sort_by_key(|r| (r.ord, r.id.0));
        let mut placement = Placement::default();
        for run in &runs {
            let mut at = Some(*run);
            // Handoffs and retries lead back to a run a message asked for.
            for _ in 0..runs.len() {
                let Some(r) = at else { break };
                if let Some(m) = r.message.filter(|m| posted.contains_key(m)) {
                    placement.message.insert(run.id, m);
                    if r.id == run.id {
                        placement.asked.entry(m).or_default().push(run.id);
                    }
                    break;
                }
                at = r.after.and_then(|a| self.runs.get(&a));
            }
        }
        let key = |r: &StoredRun| {
            let posted = placement.message.get(&r.id).map(|m| posted[m]);
            (posted.unwrap_or(r.started_at), r.ord, r.id.0)
        };
        runs.sort_by_cached_key(|r| key(r));
        placement.order = runs.iter().map(|r| r.id).collect();
        let placement = Rc::new(placement);
        self.placements
            .borrow_mut()
            .insert(thread, (self.revision, placement.clone()));
        placement
    }

    #[cfg(test)]
    fn placements_built(&self) -> usize {
        self.placements_built.get()
    }

    /// The thread's pending approvals, oldest first.
    pub fn pending_approvals(&self, thread: ThreadId) -> Vec<&StoredApproval> {
        sorted(
            self.approvals
                .values()
                .filter(|a| a.thread == thread && a.status == ApprovalStatus::Pending),
            |a| (a.created_at, a.id.0),
        )
    }

    /// Every known run of the thread, in the order they were asked for.
    /// Watching the thread brings its past runs.
    pub fn thread_runs(&self, thread: ThreadId) -> Vec<&StoredRun> {
        let placement = self.placement(thread);
        placement
            .order
            .iter()
            .filter_map(|r| self.runs.get(r))
            .collect()
    }

    /// The thread's latest run that wasn't only a Compact.
    pub fn last_worked(&self, thread: ThreadId) -> Option<&StoredRun> {
        self.thread_runs(thread).into_iter().rfind(|r| !r.compact)
    }

    /// The thread's latest run that may have changed files: its agent can
    /// edit, or it made an edit that worked. Needs the thread watched to
    /// see edits.
    pub fn editing_run(&self, thread: ThreadId) -> Option<&StoredRun> {
        let events = self.events(thread);
        let edited = |run: RunId| {
            events.iter().any(|call| {
                let Event::ToolCall { id, kind, .. } = &call.event else {
                    return false;
                };
                call.run == run
                    && matches!(kind, ToolKind::Edit | ToolKind::Create)
                    && events.iter().any(|done| {
                        done.run == run
                            && matches!(&done.event, Event::ToolResult { id: got, is_error: false, .. } if got == id)
                    })
            })
        };
        self.thread_runs(thread).into_iter().rev().find(|run| {
            let edits = self
                .agent(run.agent)
                .is_some_and(|a| a.spec.permission_mode != PermissionMode::ReadOnly);
            !run.compact && (edits || edited(run.id))
        })
    }

    pub fn approval(&self, approval: ApprovalId) -> Option<&StoredApproval> {
        self.approvals.get(&approval)
    }

    /// The thread's known approvals, pending and decided, oldest first.
    pub fn thread_approvals(&self, thread: ThreadId) -> Vec<&StoredApproval> {
        sorted(
            self.approvals.values().filter(|a| a.thread == thread),
            |a| (a.created_at, a.id.0),
        )
    }

    pub fn last_message(&self, thread: ThreadId) -> Option<&StoredMessage> {
        self.messages(thread).last()
    }

    pub fn thread_project(&self, thread: ThreadId) -> Option<ProjectId> {
        let channel = self.threads.get(&thread)?.channel;
        self.channels.get(&channel).map(|c| c.project)
    }

    pub fn running_now(&self, project: Option<ProjectId>, now: i64) -> RunningNow<'_> {
        let here = |thread: ThreadId| project.is_none() || self.thread_project(thread) == project;
        let needs_you: Vec<&StoredApproval> = self
            .needs_you()
            .into_iter()
            .map(|n| n.approval)
            .filter(|a| here(a.thread))
            .collect();
        // A run waiting on you is listed with its ask, not again here.
        let waiting = self.waiting_runs();
        let working = self
            .working_runs()
            .into_iter()
            .filter(|r| here(r.thread) && !waiting.contains(&r.id))
            .collect();
        let queued = self
            .running()
            .into_iter()
            .filter(|r| r.status == RunStatus::Queued && here(r.thread))
            .collect();
        let since = now - HOUR_MS;
        let mut finished: Vec<&StoredRun> = self
            .runs
            .values()
            .filter(|r| stage(&r.status) == 2 && here(r.thread))
            .filter(|r| r.ended_at.is_some_and(|end| end >= since))
            .collect();
        finished.sort_by_key(|r| (std::cmp::Reverse(r.ended_at), r.id.0));
        RunningNow {
            needs_you,
            working,
            queued,
            finished,
        }
    }

    pub fn project_facts(&self) -> HashMap<ProjectId, ProjectFacts> {
        let mut facts: HashMap<ProjectId, ProjectFacts> = self
            .projects
            .values()
            .map(|p| {
                let facts = ProjectFacts {
                    status: ThreadStatus::Idle,
                    activity: None,
                };
                (p.id, facts)
            })
            .collect();
        let mut bump = |project: Option<ProjectId>, at: i64, status: ThreadStatus| {
            if let Some(f) = project.and_then(|p| facts.get_mut(&p)) {
                f.activity = Some(f.activity.map_or(at, |a| a.max(at)));
                f.status = f.status.max(status);
            }
        };
        for t in self.threads.values() {
            bump(self.thread_project(t.id), t.created_at, ThreadStatus::Idle);
        }
        for r in self.runs.values() {
            let status = match r.status {
                RunStatus::Working => ThreadStatus::Working,
                RunStatus::Queued => ThreadStatus::Queued,
                _ => ThreadStatus::Idle,
            };
            let at = r.ended_at.unwrap_or(r.started_at).max(r.started_at);
            bump(self.thread_project(r.thread), at, status);
        }
        for a in self.approvals.values() {
            if a.status == ApprovalStatus::Pending {
                bump(
                    self.thread_project(a.thread),
                    a.created_at,
                    ThreadStatus::NeedsYou,
                );
            }
        }
        for (thread, messages) in &self.messages {
            if let Some(last) = messages.last() {
                bump(
                    self.thread_project(*thread),
                    last.created_at,
                    ThreadStatus::Idle,
                );
            }
        }
        facts
    }

    pub fn thread_facts(&self) -> HashMap<ThreadId, ThreadFacts> {
        let mut facts: HashMap<ThreadId, ThreadFacts> = self
            .threads
            .values()
            .map(|t| {
                let facts = ThreadFacts {
                    status: ThreadStatus::Idle,
                    last_run: None,
                    runtime: None,
                    working_since: None,
                    activity: t.created_at,
                };
                (t.id, facts)
            })
            .collect();
        let mut latest: HashMap<ThreadId, (i64, u128)> = HashMap::new();
        for r in self.runs.values() {
            let Some(f) = facts.get_mut(&r.thread) else {
                continue;
            };
            let status = match r.status {
                RunStatus::Working => ThreadStatus::Working,
                RunStatus::Queued => ThreadStatus::Queued,
                _ => ThreadStatus::Idle,
            };
            f.status = f.status.max(status);
            if r.status == RunStatus::Working {
                f.working_since = Some(
                    f.working_since
                        .map_or(r.started_at, |s| s.min(r.started_at)),
                );
            }
            let at = r.ended_at.unwrap_or(r.started_at).max(r.started_at);
            f.activity = f.activity.max(at);
            let order = (r.started_at, r.id.0.as_u128());
            if !r.compact && latest.get(&r.thread).is_none_or(|l| order > *l) {
                latest.insert(r.thread, order);
                f.last_run = Some(r.status.clone());
                f.runtime = Some(r.runtime.clone());
            }
        }
        for a in self.approvals.values() {
            if a.status != ApprovalStatus::Pending {
                continue;
            }
            if let Some(f) = facts.get_mut(&a.thread) {
                f.status = ThreadStatus::NeedsYou;
                f.activity = f.activity.max(a.created_at);
            }
        }
        for (thread, messages) in &self.messages {
            if let (Some(f), Some(last)) = (facts.get_mut(thread), messages.last()) {
                f.activity = f.activity.max(last.created_at);
            }
        }
        facts
    }

    fn thread_ids(&self, matches: impl Fn(ChannelId) -> bool) -> HashSet<ThreadId> {
        self.threads
            .values()
            .filter(|t| matches(t.channel))
            .map(|t| t.id)
            .collect()
    }

    fn status_of(&self, matches: impl Fn(ThreadId) -> bool) -> ThreadStatus {
        let asks = self
            .approvals
            .values()
            .any(|a| a.status == ApprovalStatus::Pending && matches(a.thread));
        if asks {
            return ThreadStatus::NeedsYou;
        }
        run_status(self.runs.values().filter(|r| matches(r.thread)))
    }
}

fn run_status<'a>(runs: impl Iterator<Item = &'a StoredRun>) -> ThreadStatus {
    runs.fold(ThreadStatus::Idle, |most, run| {
        let this = match run.status {
            RunStatus::Working => ThreadStatus::Working,
            RunStatus::Queued => ThreadStatus::Queued,
            _ => ThreadStatus::Idle,
        };
        most.max(this)
    })
}

/// How far along a run is. Statuses never move back a stage.
fn stage(status: &RunStatus) -> u8 {
    match status {
        RunStatus::Queued => 0,
        RunStatus::Working => 1,
        RunStatus::Done | RunStatus::Failed | RunStatus::Stopped | RunStatus::Interrupted => 2,
    }
}

fn is_live(status: &RunStatus) -> bool {
    matches!(status, RunStatus::Queued | RunStatus::Working)
}

/// Live sessions first, then the most recently active, then by id.
fn terminal_order<'a>(
    sessions: impl Iterator<Item = &'a TerminalSession>,
) -> Vec<&'a TerminalSession> {
    let mut sessions: Vec<&TerminalSession> = sessions.collect();
    sessions.sort_by(|a, b| {
        b.live
            .cmp(&a.live)
            .then(b.last_active_at.cmp(&a.last_active_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    sessions
}

/// `items` sorted by `key`, which must be unique so the order is stable.
fn sorted<'a, T, K: Ord>(items: impl Iterator<Item = &'a T>, key: impl Fn(&T) -> K) -> Vec<&'a T> {
    let mut items: Vec<&T> = items.collect();
    items.sort_by_key(|item| key(item));
    items
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
    use crew_core::store::ApprovalKind;
    use std::path::PathBuf;

    pub(crate) fn project(created_at: i64) -> StoredProject {
        StoredProject {
            id: ProjectId::new(),
            name: "demo".into(),
            root: PathBuf::from("/work/demo"),
            main_branch: "main".into(),
            created_at,
            setup_command: None,
            copy_files: vec![],
            kind: Default::default(),
            work_mode: Default::default(),
            pinned_at: None,
        }
    }

    pub(crate) fn channel(project: ProjectId) -> StoredChannel {
        StoredChannel {
            id: ChannelId::new(),
            project,
            name: "general".into(),
            created_at: 1,
            handoff_policy: None,
            handoff_budget: None,
            description: String::new(),
            archived_at: None,
            own_agents: false,
        }
    }

    pub(crate) fn thread(channel: ChannelId, title: &str, created_at: i64) -> StoredThread {
        StoredThread {
            id: ThreadId::new(),
            channel,
            title: title.into(),
            created_at,
            worktree: None,
            handoff_policy: None,
            handoff_budget: None,
            handoffs_used: 0,
            archived_at: None,
            title_source: Default::default(),
            fresh_starts: Vec::new(),
            origin: None,
            ask: None,
        }
    }

    pub(crate) fn agent(name: &str) -> StoredAgent {
        StoredAgent {
            id: AgentId::new(),
            spec: AgentSpec {
                name: name.into(),
                role: String::new(),
                runtime: Runtime::ClaudeCode,
                model: "claude-haiku-4-5".into(),
                instructions: String::new(),
                permission_mode: PermissionMode::ReadOnly,
                allowed_tools: vec![],
                handoff_policy: None,
                handoff_budget: None,
                max_run_minutes: 20,
                effort: None,
                compact_at: None,
            },
            created_at: 1,
            deleted_at: None,
        }
    }

    pub(crate) fn run(thread: ThreadId, status: RunStatus, started_at: i64) -> StoredRun {
        StoredRun {
            id: RunId::new(),
            thread,
            agent: AgentId::new(),
            session_id: String::new(),
            status,
            started_at,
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

    pub(crate) fn message(thread: ThreadId, body: &str, created_at: i64) -> StoredMessage {
        StoredMessage {
            id: crew_core::ids::MessageId::new(),
            thread,
            author: Author::You,
            body: body.into(),
            created_at,
            run: None,
            approval: None,
            quiet: false,
            job_message: false,
            edited: false,
            attachments: vec![],
            ask: None,
        }
    }

    pub(crate) fn ask_kind(work: bool) -> ApprovalKind {
        ApprovalKind::Ask {
            ask: AskId::new(),
            from: AgentId::new(),
            to: AgentId::new(),
            project: "supakit".into(),
            body: "Is the day in UTC?\nOr local?".into(),
            work,
            asked: 0,
            agents: vec![],
        }
    }

    fn approval(thread: ThreadId, created_at: i64) -> StoredApproval {
        StoredApproval {
            id: ApprovalId::new(),
            thread,
            run: RunId::new(),
            kind: ApprovalKind::Permission {
                tool: "Bash".into(),
                input: serde_json::json!({ "command": "touch x.txt" }),
                tool_use_id: None,
            },
            status: ApprovalStatus::Pending,
            created_at,
            decided_at: None,
        }
    }

    fn event(thread: ThreadId, run: RunId, seq: u64, text: &str) -> ServerMsg {
        ServerMsg::Event {
            thread,
            run,
            seq,
            event: Event::Message { text: text.into() },
        }
    }

    pub(crate) fn status(run: &StoredRun) -> ServerMsg {
        ServerMsg::RunStatus {
            thread: run.thread,
            run: run.id,
            status: run.status.clone(),
            details: Box::new(run.clone()),
        }
    }

    /// `run` after it moved to `status`. A terminal status ends it at 99.
    fn moved(run: &StoredRun, status: RunStatus) -> StoredRun {
        let ended = !matches!(status, RunStatus::Queued | RunStatus::Working);
        StoredRun {
            status,
            ended_at: ended.then_some(99),
            ..run.clone()
        }
    }

    pub(crate) fn one_thread() -> (State, StoredProject, StoredChannel, StoredThread) {
        let p = project(1);
        let c = channel(p.id);
        let t = thread(c.id, "fix the login", 1);
        let mut state = State::default();
        state.apply(ServerMsg::Snapshot {
            projects: vec![p.clone()],
            channels: vec![c.clone()],
            threads: vec![t.clone()],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: Default::default(),
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        (state, p, c, t)
    }

    #[test]
    fn archived_channels_leave_the_list_but_keep_their_names() {
        let (mut state, p, c, _) = one_thread();
        let ops = StoredChannel {
            id: ChannelId::new(),
            name: "ops".into(),
            created_at: 2,
            ..c.clone()
        };
        state.apply(ServerMsg::ChannelChanged {
            channel: ops.clone(),
        });
        state.apply(ServerMsg::ChannelArchived {
            channel: StoredChannel {
                archived_at: Some(5),
                ..c.clone()
            },
        });
        let ids = |v: Vec<&StoredChannel>| v.iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(state.channels(p.id)), [ops.id]);
        assert_eq!(ids(state.archived_channels(p.id)), [c.id]);
        assert_eq!(state.channel_names(p.id), ["general", "ops"]);

        state.apply(ServerMsg::ChannelRestored { channel: c.clone() });
        assert_eq!(ids(state.channels(p.id)), [c.id, ops.id]);
        assert!(state.archived_channels(p.id).is_empty());
    }

    #[test]
    fn slots_count_working_runs_and_those_waiting_on_an_ask() {
        let (mut state, _, _, t) = one_thread();
        let asking = run(t.id, RunStatus::Working, 1);
        for r in [
            &asking,
            &run(t.id, RunStatus::Working, 2),
            &run(t.id, RunStatus::Queued, 3),
        ] {
            state.apply(status(r));
        }
        assert_eq!(state.slots_held(), (2, 0));
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: StoredApproval {
                run: asking.id,
                ..approval(t.id, 4)
            },
        });
        assert_eq!(state.slots_held(), (2, 1));
    }

    #[test]
    fn asking_another_project_holds_no_run_up() {
        let (mut state, _, _, t) = one_thread();
        let asking = run(t.id, RunStatus::Working, 1);
        state.apply(status(&asking));
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: StoredApproval {
                run: asking.id,
                kind: ask_kind(false),
                ..approval(t.id, 4)
            },
        });
        let now = state.running_now(None, 5);
        assert_eq!(now.needs_you.len(), 1);
        assert_eq!(now.working.len(), 1, "it still works");
    }

    #[test]
    fn an_ask_stays_while_either_of_its_projects_does() {
        let (mut state, from, _, asking) = one_thread();
        let to = project(2);
        let there = channel(to.id);
        let answering = thread(there.id, "Question from supapulse", 2);
        state.apply(ServerMsg::ProjectChanged {
            project: to.clone(),
        });
        state.apply(ServerMsg::ChannelChanged {
            channel: there.clone(),
        });
        state.apply(ServerMsg::ThreadCreated {
            channel: there.id,
            thread: answering.clone(),
        });
        let ask = StoredAsk {
            id: AskId::new(),
            from_project: from.id,
            from_name: "supapulse".into(),
            from_thread: asking.id,
            from_title: asking.title.clone(),
            from_run: RunId::new(),
            from_agent: AgentId::new(),
            to_project: to.id,
            to_name: "supakit".into(),
            to_agent: AgentId::new(),
            work: false,
            body: "q".into(),
            state: crew_core::ask::AskState::Answered,
            approval: None,
            to_thread: Some(answering.id),
            to_run: None,
            reason: None,
            reply_run: None,
            outcome: None,
            retried: false,
            created_at: 1,
            sent_at: None,
            ended_at: None,
            took_ms: None,
            cost_micros: None,
        };
        let id = ask.id;
        state.apply(ServerMsg::Ask { ask: Box::new(ask) });
        state.apply(ServerMsg::ProjectRemoved { project: from.id });
        assert!(state.ask(id).is_some());
        state.apply(ServerMsg::ProjectRemoved { project: to.id });
        assert!(state.ask(id).is_none());
    }

    #[test]
    fn project_facts_take_the_latest_activity_and_most_urgent_status() {
        let (mut state, p, c, t) = one_thread();
        assert_eq!(
            state.project_facts()[&p.id],
            ProjectFacts {
                status: ThreadStatus::Idle,
                activity: Some(1),
            }
        );
        let working = run(t.id, RunStatus::Working, 50);
        state.apply(status(&working));
        let m = message(t.id, "hello", 70);
        state.apply(ServerMsg::Message {
            thread: t.id,
            message: m,
        });
        assert_eq!(
            state.project_facts()[&p.id],
            ProjectFacts {
                status: ThreadStatus::Working,
                activity: Some(70),
            }
        );
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: approval(t.id, 90),
        });
        let facts = state.project_facts()[&p.id];
        assert_eq!(facts.status, ThreadStatus::NeedsYou);
        assert_eq!(facts.activity, Some(90));

        let empty = project(500);
        state.apply(ServerMsg::ProjectChanged {
            project: empty.clone(),
        });
        state.apply(ServerMsg::ChannelChanged {
            channel: StoredChannel {
                id: ChannelId::new(),
                project: empty.id,
                created_at: 600,
                ..c
            },
        });
        assert_eq!(
            state.project_facts()[&empty.id],
            ProjectFacts {
                status: ThreadStatus::Idle,
                activity: None,
            }
        );
    }

    #[test]
    fn thread_facts_say_what_each_thread_does_and_when_it_last_did() {
        let (mut state, _, _, t) = one_thread();
        assert_eq!(
            state.thread_facts()[&t.id],
            ThreadFacts {
                status: ThreadStatus::Idle,
                last_run: None,
                runtime: None,
                working_since: None,
                activity: 1,
            }
        );
        let mut done = run(t.id, RunStatus::Done, 10);
        done.ended_at = Some(20);
        state.apply(status(&done));
        let facts = state.thread_facts()[&t.id].clone();
        assert_eq!(facts.last_run, Some(RunStatus::Done));
        assert_eq!(facts.activity, 20);
        let queued = run(t.id, RunStatus::Queued, 30);
        state.apply(status(&queued));
        assert_eq!(state.thread_facts()[&t.id].status, ThreadStatus::Queued);
        let working = run(t.id, RunStatus::Working, 40);
        state.apply(status(&working));
        let facts = state.thread_facts()[&t.id].clone();
        assert_eq!(facts.status, ThreadStatus::Working);
        assert_eq!(facts.working_since, Some(40));
        assert_eq!(facts.last_run, Some(RunStatus::Working));
        state.apply(ServerMsg::Message {
            thread: t.id,
            message: message(t.id, "hello", 70),
        });
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: approval(t.id, 60),
        });
        let facts = state.thread_facts()[&t.id].clone();
        assert_eq!(facts.status, ThreadStatus::NeedsYou);
        assert_eq!(facts.activity, 70);
    }

    fn texts(state: &State, thread: ThreadId) -> Vec<String> {
        state
            .events(thread)
            .iter()
            .map(|e| match &e.event {
                Event::Message { text } => text.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_removed_project_takes_its_channels_threads_and_runs_along() {
        let (mut state, p, c, t) = one_thread();
        let keep = project(2);
        let kept_channel = channel(keep.id);
        let kept_thread = thread(kept_channel.id, "kept", 2);
        state.apply(ServerMsg::ProjectChanged {
            project: keep.clone(),
        });
        state.apply(ServerMsg::ChannelChanged {
            channel: kept_channel.clone(),
        });
        state.apply(ServerMsg::ThreadCreated {
            channel: kept_channel.id,
            thread: kept_thread.clone(),
        });
        let r = run(t.id, RunStatus::Done, 3);
        state.apply(status(&r));
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: approval(t.id, 4),
        });
        state.apply(ServerMsg::ProjectRemoved { project: p.id });
        assert!(state.project(p.id).is_none());
        assert!(state.channel(c.id).is_none());
        assert!(state.thread(t.id).is_none());
        assert!(state.runs.is_empty());
        assert!(state.approvals.is_empty());
        assert!(state.project(keep.id).is_some());
        assert!(state.thread(kept_thread.id).is_some());
    }

    #[test]
    fn events_are_kept_once_per_run_and_seq() {
        let (mut state, _, _, t) = one_thread();
        let r = RunId::new();
        state.watch(t.id);
        state.apply(event(t.id, r, 1, "a"));
        state.apply(event(t.id, r, 2, "b"));
        state.apply(event(t.id, r, 1, "a"));
        state.apply(event(t.id, r, 2, "b"));
        let other = RunId::new();
        state.apply(event(t.id, other, 1, "c"));
        assert_eq!(texts(&state, t.id), ["a", "b", "c"]);
    }

    #[test]
    fn events_of_unwatched_threads_are_dropped() {
        let (mut state, _, _, t) = one_thread();
        let r = RunId::new();
        state.apply(event(t.id, r, 1, "before"));
        assert!(state.events(t.id).is_empty());
        state.watch(t.id);
        state.apply(event(t.id, r, 2, "during"));
        state.unwatch(t.id);
        state.apply(event(t.id, r, 3, "after"));
        assert!(state.events(t.id).is_empty());
        state.watch(t.id);
        state.apply(event(t.id, r, 1, "before"));
        state.apply(event(t.id, r, 2, "during"));
        state.apply(event(t.id, r, 3, "after"));
        assert_eq!(texts(&state, t.id), ["before", "during", "after"]);
    }

    #[test]
    fn run_status_moves_forward_only() {
        let (mut state, _, _, t) = one_thread();
        let queued = run(t.id, RunStatus::Queued, 5);
        state.apply(status(&queued));
        assert_eq!(state.thread_status(t.id), ThreadStatus::Queued);
        let working = moved(&queued, RunStatus::Working);
        state.apply(status(&working));
        assert_eq!(state.running(), [&working]);
        assert_eq!(state.thread_status(t.id), ThreadStatus::Working);
        let done = moved(&working, RunStatus::Done);
        state.apply(status(&done));
        assert!(state.running().is_empty());
        assert_eq!(state.thread_status(t.id), ThreadStatus::Idle);
        // A late copy of an older status, as after a resubscribe, is ignored.
        state.apply(status(&working));
        assert!(state.running().is_empty());
        assert_eq!(state.thread_status(t.id), ThreadStatus::Idle);
    }

    #[test]
    fn a_run_status_brings_the_whole_run() {
        let (mut state, _, _, t) = one_thread();
        let queued = run(t.id, RunStatus::Queued, 5);
        state.apply(status(&queued));
        assert_eq!(state.running(), [&queued], "known from its first status");
        let done = moved(&queued, RunStatus::Done);
        state.apply(status(&done));
        assert_eq!(state.run(queued.id), Some(&done));
        assert_eq!(state.run(queued.id).unwrap().ended_at, Some(99));
    }

    #[test]
    fn agent_changes_bring_the_agent() {
        let (mut state, _, _, _) = one_thread();
        let forge = agent("Forge");
        state.apply(ServerMsg::AgentChanged {
            agent: forge.clone(),
        });
        assert_eq!(state.agents(), [&forge]);
        let mut deleted = forge.clone();
        deleted.deleted_at = Some(9);
        state.apply(ServerMsg::AgentChanged {
            agent: deleted.clone(),
        });
        assert!(state.agents().is_empty());
        assert_eq!(
            state.agent(forge.id),
            Some(&deleted),
            "still names old messages"
        );
    }

    #[test]
    fn approvals_go_from_pending_to_decided() {
        let (mut state, _, _, t) = one_thread();
        let first = approval(t.id, 10);
        let second = approval(t.id, 5);
        for a in [&first, &second] {
            state.apply(ServerMsg::Approval {
                thread: t.id,
                approval: a.clone(),
            });
        }
        let ids: Vec<ApprovalId> = state.needs_you().iter().map(|n| n.approval.id).collect();
        assert_eq!(ids, [second.id, first.id], "oldest first");
        assert_eq!(state.thread_status(t.id), ThreadStatus::NeedsYou);

        let mut decided = first.clone();
        decided.status = ApprovalStatus::Approved;
        decided.decided_at = Some(20);
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: decided.clone(),
        });
        // A late pending copy doesn't bring it back.
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: first.clone(),
        });
        let ids: Vec<ApprovalId> = state.needs_you().iter().map(|n| n.approval.id).collect();
        assert_eq!(ids, [second.id]);

        let mut cancelled = second.clone();
        cancelled.status = ApprovalStatus::Cancelled;
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: cancelled,
        });
        assert!(state.needs_you().is_empty());
        assert_eq!(state.thread_status(t.id), ThreadStatus::Idle);
    }

    #[test]
    fn messages_are_ordered_by_time_and_kept_once() {
        let (mut state, _, _, t) = one_thread();
        let late = message(t.id, "late", 30);
        let early = message(t.id, "early", 10);
        let tie_a = message(t.id, "tie a", 20);
        let tie_b = message(t.id, "tie b", 20);
        for m in [&late, &early, &tie_a, &tie_b, &late, &early] {
            state.apply(ServerMsg::Message {
                thread: t.id,
                message: m.clone(),
            });
        }
        let bodies: Vec<&str> = state
            .messages(t.id)
            .iter()
            .map(|m| m.body.as_str())
            .collect();
        assert_eq!(bodies, ["early", "tie a", "tie b", "late"]);
    }

    #[test]
    fn project_status_is_its_most_urgent_thread() {
        let (mut state, p, c, t) = one_thread();
        let other_project = project(2);
        let other_channel = channel(other_project.id);
        let busy = thread(c.id, "busy", 2);
        let elsewhere = thread(other_channel.id, "elsewhere", 3);
        state.apply(ServerMsg::ProjectChanged {
            project: other_project.clone(),
        });
        state.apply(ServerMsg::ChannelChanged {
            channel: other_channel.clone(),
        });
        for th in [&busy, &elsewhere] {
            state.apply(ServerMsg::ThreadCreated {
                channel: th.channel,
                thread: th.clone(),
            });
        }
        assert_eq!(state.project_status(p.id), ThreadStatus::Idle);
        state.apply(status(&run(busy.id, RunStatus::Queued, 5)));
        assert_eq!(state.project_status(p.id), ThreadStatus::Queued);
        assert_eq!(state.thread_status(busy.id), ThreadStatus::Queued);
        state.apply(status(&run(busy.id, RunStatus::Working, 1)));
        assert_eq!(state.project_status(p.id), ThreadStatus::Working);
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: approval(t.id, 1),
        });
        assert_eq!(state.project_status(p.id), ThreadStatus::NeedsYou);
        assert_eq!(state.project_status(other_project.id), ThreadStatus::Idle);
    }

    #[test]
    fn running_is_sorted_by_start_time() {
        let (mut state, _, _, t) = one_thread();
        let b = run(t.id, RunStatus::Working, 20);
        let a = run(t.id, RunStatus::Queued, 10);
        let done = run(t.id, RunStatus::Done, 5);
        for r in [&b, &done, &a] {
            state.apply(status(r));
        }
        let ids: Vec<RunId> = state.running().iter().map(|r| r.id).collect();
        assert_eq!(ids, [a.id, b.id]);
    }

    #[test]
    fn threads_are_sorted_and_follow_renames() {
        let (mut state, _, c, t) = one_thread();
        let newer = thread(c.id, "newer", 5);
        state.apply(ServerMsg::ThreadCreated {
            channel: c.id,
            thread: newer.clone(),
        });
        let mut renamed = t.clone();
        renamed.title = "fix the login page".into();
        state.apply(ServerMsg::ThreadChanged { thread: renamed });
        let titles: Vec<&str> = state
            .threads(c.id)
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, ["fix the login page", "newer"]);
    }

    #[test]
    fn archived_threads_leave_the_list_and_the_unread_count() {
        let (mut state, _, c, t) = one_thread();
        let mut reply = message(t.id, "done", 10);
        reply.author = Author::System;
        state.apply(ServerMsg::Message {
            thread: t.id,
            message: reply,
        });
        assert_eq!(state.unread(c.id, 0, &[]), 1);
        let mut archived = t.clone();
        archived.archived_at = Some(20);
        state.apply(ServerMsg::ThreadChanged { thread: archived });
        assert!(state.threads(c.id).is_empty());
        assert_eq!(state.threads_with_archived(c.id).len(), 1);
        assert_eq!(state.unread(c.id, 0, &[]), 0);
        state.apply(ServerMsg::ThreadChanged { thread: t.clone() });
        assert_eq!(state.threads(c.id).len(), 1, "unarchived");
        assert_eq!(state.unread(c.id, 0, &[]), 1);
    }

    #[test]
    fn a_snapshot_replaces_everything_and_empties_watched_logs() {
        let (mut state, _, c, t) = one_thread();
        let r = RunId::new();
        state.watch(t.id);
        state.apply(event(t.id, r, 1, "old"));
        state.apply(ServerMsg::Message {
            thread: t.id,
            message: message(t.id, "old", 1),
        });
        state.apply(status(&run(t.id, RunStatus::Working, 1)));
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: approval(t.id, 1),
        });

        let p2 = project(9);
        let c2 = channel(p2.id);
        let t2 = thread(c2.id, "after restart", 9);
        let r2 = run(t2.id, RunStatus::Working, 9);
        state.apply(ServerMsg::Snapshot {
            projects: vec![p2],
            channels: vec![c2.clone()],
            threads: vec![t2.clone()],
            agents: vec![],
            runs: vec![r2.clone()],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: Default::default(),
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        assert!(state.threads(c.id).is_empty());
        assert_eq!(state.threads(c2.id)[0].id, t2.id);
        assert!(state.messages(t.id).is_empty());
        assert!(state.needs_you().is_empty());
        assert_eq!(state.running()[0].id, r2.id);
        assert_eq!(state.thread_status(t.id), ThreadStatus::Idle);
        assert!(state.events(t.id).is_empty());
        state.apply(event(t.id, r, 1, "old"));
        assert_eq!(texts(&state, t.id), ["old"]);
    }

    #[test]
    fn channel_status_follows_its_threads_only() {
        let (mut state, p, c, t) = one_thread();
        let other = channel(p.id);
        let elsewhere = thread(other.id, "elsewhere", 2);
        state.apply(ServerMsg::ChannelChanged {
            channel: other.clone(),
        });
        state.apply(ServerMsg::ThreadCreated {
            channel: other.id,
            thread: elsewhere.clone(),
        });
        state.apply(status(&run(elsewhere.id, RunStatus::Working, 1)));
        assert_eq!(state.channel_status(c.id), ThreadStatus::Idle);
        assert_eq!(state.channel_status(other.id), ThreadStatus::Working);
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: approval(t.id, 1),
        });
        assert_eq!(state.channel_status(c.id), ThreadStatus::NeedsYou);
    }

    #[test]
    fn agent_status_comes_from_its_runs_and_their_asks() {
        let (mut state, _, _, t) = one_thread();
        let forge = agent("Forge");
        state.apply(ServerMsg::AgentChanged {
            agent: forge.clone(),
        });
        assert_eq!(state.agent_status(forge.id), ThreadStatus::Idle);
        let mut queued = run(t.id, RunStatus::Queued, 1);
        queued.agent = forge.id;
        state.apply(status(&queued));
        assert_eq!(state.agent_status(forge.id), ThreadStatus::Queued);
        let mut working = run(t.id, RunStatus::Working, 1);
        working.agent = forge.id;
        state.apply(status(&working));
        assert_eq!(state.agent_status(forge.id), ThreadStatus::Working);
        let mut ask = approval(t.id, 2);
        ask.run = working.id;
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: ask,
        });
        assert_eq!(state.agent_status(forge.id), ThreadStatus::NeedsYou);
        assert_eq!(state.agent_status(AgentId::new()), ThreadStatus::Idle);
    }

    #[test]
    fn unread_counts_others_messages_after_a_time() {
        let (mut state, _, c, t) = one_thread();
        let mut reply = message(t.id, "done", 20);
        reply.author = Author::Agent(AgentId::new());
        let mut note = message(t.id, "Forge stopped.", 30);
        note.author = Author::System;
        for m in [message(t.id, "mine", 10), reply, note] {
            state.apply(ServerMsg::Message {
                thread: t.id,
                message: m,
            });
        }
        assert_eq!(
            state.unread(c.id, 0, &[]),
            2,
            "your own message doesn't count"
        );
        assert_eq!(state.unread(c.id, 20, &[]), 1);
        assert_eq!(state.unread(ChannelId::new(), 0, &[]), 0);
        assert_eq!(state.last_message(t.id).unwrap().body, "Forge stopped.");
    }

    #[test]
    fn working_agents_are_counted_once_and_queued_runs_not() {
        let (mut state, _, c, t) = one_thread();
        let other = thread(c.id, "other", 2);
        let forge = AgentId::new();
        let scout = AgentId::new();
        let mut a = run(t.id, RunStatus::Working, 1);
        a.agent = forge;
        let mut b = run(other.id, RunStatus::Working, 2);
        b.agent = forge;
        let mut q = run(t.id, RunStatus::Queued, 3);
        q.agent = scout;
        for r in [&a, &b, &q] {
            state.apply(status(r));
        }
        assert_eq!(state.working_agents(), [forge]);
        assert_eq!(state.working_runs().len(), 2);

        let prism = AgentId::new();
        let mut w = run(t.id, RunStatus::Working, 4);
        w.agent = prism;
        state.apply(status(&w));
        assert_eq!(state.working_agents(), [forge, prism]);
        let mut ask = approval(t.id, 5);
        ask.run = w.id;
        state.apply(ServerMsg::Approval {
            thread: t.id,
            approval: ask,
        });
        assert_eq!(state.working_agents(), [forge, prism]);
        assert_eq!(state.working_runs().len(), 3);
        assert_eq!(
            state.running_now(None, 0).working.len(),
            2,
            "listed by its ask"
        );
    }

    /// A run of `agent` asked for by `asked`, made `ord`-th by crewd.
    fn asked(t: ThreadId, agent: AgentId, asked: Option<MessageId>, ord: i64) -> StoredRun {
        StoredRun {
            agent,
            message: asked,
            ord,
            ..run(t, RunStatus::Queued, 100 - ord)
        }
    }

    fn post(state: &mut State, t: ThreadId, body: &str, at: i64) -> MessageId {
        let m = message(t, body, at);
        let id = m.id;
        state.apply(ServerMsg::Message {
            thread: t,
            message: m,
        });
        id
    }

    #[test]
    fn runs_one_message_asked_for_keep_the_order_crewd_made_them_in() {
        let (mut state, _, _, t) = one_thread();
        let m = post(&mut state, t.id, "@Forge @Scout look", 10);
        let (forge, scout) = (AgentId::new(), AgentId::new());
        // Random ids must not decide it.
        for round in 0..50 {
            let first = asked(t.id, forge, Some(m), 2 * round);
            let second = asked(t.id, scout, Some(m), 2 * round + 1);
            state.apply(status(&second));
            state.apply(status(&first));
            let live: Vec<RunId> = state.live_runs(t.id).iter().map(|r| r.id).collect();
            assert_eq!(live[live.len() - 2..], [first.id, second.id]);
            assert_eq!(
                state.last_made_run(t.id, |_| true).map(|r| r.agent),
                Some(scout)
            );
            for r in [&first, &second] {
                state.apply(status(&moved(r, RunStatus::Stopped)));
            }
        }
    }

    #[test]
    fn a_compact_run_isnt_the_one_a_reply_goes_to() {
        let (mut state, _, _, t) = one_thread();
        let (forge, scout) = (AgentId::new(), AgentId::new());
        let first = asked(t.id, forge, None, 1);
        let compact = StoredRun {
            compact: true,
            ..asked(t.id, scout, None, 2)
        };
        state.apply(status(&first));
        state.apply(status(&compact));
        let last = state.last_made_run(t.id, |_| true).map(|r| r.id);
        assert_eq!(last, Some(first.id));
    }

    #[test]
    fn a_failed_compact_isnt_how_the_thread_ended() {
        let (mut state, _, _, t) = one_thread();
        let done = run(t.id, RunStatus::Done, 10);
        let compact = |status| StoredRun {
            compact: true,
            ..run(t.id, status, 20)
        };
        state.apply(status(&done));
        state.apply(status(&compact(RunStatus::Failed)));
        assert_eq!(state.thread_facts()[&t.id].last_run, Some(RunStatus::Done));
        assert_eq!(state.last_worked(t.id).map(|r| r.id), Some(done.id));
        state.apply(status(&compact(RunStatus::Working)));
        assert_eq!(state.thread_facts()[&t.id].status, ThreadStatus::Working);
    }

    #[test]
    fn handoff_and_retry_runs_sit_under_the_message_of_the_run_they_follow() {
        let (mut state, _, _, t) = one_thread();
        let m1 = post(&mut state, t.id, "@Forge one", 10);
        let m2 = post(&mut state, t.id, "@Forge two", 20);
        let forge = AgentId::new();
        let first = asked(t.id, forge, Some(m1), 1);
        let second = asked(t.id, forge, Some(m2), 2);
        let handoff = StoredRun {
            after: Some(first.id),
            ..asked(t.id, AgentId::new(), None, 3)
        };
        let retry = StoredRun {
            after: Some(handoff.id),
            ..asked(t.id, forge, None, 4)
        };
        for r in [&first, &second, &handoff, &retry] {
            state.apply(status(r));
        }
        assert_eq!(state.run_message(first.id), Some(m1));
        assert_eq!(state.run_message(handoff.id), Some(m1));
        assert_eq!(state.run_message(retry.id), Some(m1));
        assert_eq!(state.run_message(second.id), Some(m2));
        let live: Vec<RunId> = state.live_runs(t.id).iter().map(|r| r.id).collect();
        assert_eq!(live, [first.id, handoff.id, retry.id, second.id]);
    }

    #[test]
    fn a_queued_run_counts_only_its_own_agents_queue() {
        let (mut state, _, _, t) = one_thread();
        let (forge, scout) = (AgentId::new(), AgentId::new());
        let working = StoredRun {
            status: RunStatus::Working,
            ..asked(t.id, forge, None, 1)
        };
        let scouts = asked(t.id, scout, None, 2);
        let forges = asked(t.id, forge, None, 3);
        let forges_next = asked(t.id, forge, None, 4);
        for r in [&working, &scouts, &forges, &forges_next] {
            state.apply(status(r));
        }
        assert_eq!(state.queue_place(&scouts), 0);
        assert_eq!(state.queue_place(&forges), 0, "Scout's run isn't Forge's");
        assert_eq!(state.queue_place(&forges_next), 1);
    }

    #[test]
    fn where_runs_go_is_worked_out_once_per_change() {
        let (mut state, _, _, t) = one_thread();
        let forge = AgentId::new();
        for ix in 0..300 {
            let m = post(&mut state, t.id, "@Forge go", ix);
            state.apply(status(&StoredRun {
                status: RunStatus::Done,
                ended_at: Some(ix + 1),
                ..asked(t.id, forge, Some(m), ix)
            }));
        }
        let before = state.placements_built();
        for message in state.messages(t.id).to_vec() {
            // What drawing one message asks.
            let _ = state.thread_runs(t.id);
            let _ = state.live_runs(t.id);
            let _ = message.run.map(|r| state.run_message(r));
        }
        assert_eq!(
            state.placements_built() - before,
            1,
            "built once for 300 messages"
        );
        post(&mut state, t.id, "and one more", 400);
        let _ = state.thread_runs(t.id);
        let _ = state.thread_runs(t.id);
        assert_eq!(
            state.placements_built() - before,
            2,
            "and again after a change"
        );
    }

    #[test]
    fn live_runs_and_pending_approvals_are_per_thread() {
        let (mut state, _, c, t) = one_thread();
        let other = thread(c.id, "other", 2);
        state.apply(ServerMsg::ThreadCreated {
            channel: c.id,
            thread: other.clone(),
        });
        let later = run(t.id, RunStatus::Queued, 20);
        let first = run(t.id, RunStatus::Working, 10);
        for r in [
            &later,
            &first,
            &run(t.id, RunStatus::Done, 5),
            &run(other.id, RunStatus::Working, 1),
        ] {
            state.apply(status(r));
        }
        let ids: Vec<RunId> = state.live_runs(t.id).iter().map(|r| r.id).collect();
        assert_eq!(ids, [first.id, later.id]);

        // Leaving the queue sets a run's start to now; it keeps its place
        // by the message that asked for it.
        let mut asked: Vec<StoredRun> = Vec::new();
        for (at, body) in [(30, "@Forge one"), (40, "@Forge two")] {
            let m = message(other.id, body, at);
            state.apply(ServerMsg::Message {
                thread: other.id,
                message: m.clone(),
            });
            asked.push(StoredRun {
                message: Some(m.id),
                ..run(other.id, RunStatus::Queued, at + 1)
            });
        }
        state.apply(status(&asked[1]));
        state.apply(status(&StoredRun {
            started_at: 90,
            ..moved(&asked[0], RunStatus::Working)
        }));
        let ids: Vec<RunId> = state.live_runs(other.id).iter().map(|r| r.id).collect();
        assert_eq!(ids[1..], [asked[0].id, asked[1].id]);

        let ask = approval(t.id, 3);
        let mut decided = approval(t.id, 1);
        decided.status = ApprovalStatus::Declined;
        for a in [&ask, &decided, &approval(other.id, 1)] {
            state.apply(ServerMsg::Approval {
                thread: a.thread,
                approval: a.clone(),
            });
        }
        let ids: Vec<ApprovalId> = state.pending_approvals(t.id).iter().map(|a| a.id).collect();
        assert_eq!(ids, [ask.id]);
    }

    #[test]
    fn a_threads_runs_and_approvals_include_finished_ones() {
        let (mut state, _, c, t) = one_thread();
        let other = thread(c.id, "other", 2);
        let late = run(t.id, RunStatus::Working, 20);
        let early = run(t.id, RunStatus::Done, 10);
        for r in [&late, &early, &run(other.id, RunStatus::Done, 1)] {
            state.apply(status(r));
        }
        let ids: Vec<RunId> = state.thread_runs(t.id).iter().map(|r| r.id).collect();
        assert_eq!(ids, [early.id, late.id]);

        let mut decided = approval(t.id, 1);
        decided.status = ApprovalStatus::Approved;
        let pending = approval(t.id, 2);
        for a in [&pending, &decided, &approval(other.id, 0)] {
            state.apply(ServerMsg::Approval {
                thread: a.thread,
                approval: a.clone(),
            });
        }
        let ids: Vec<ApprovalId> = state.thread_approvals(t.id).iter().map(|a| a.id).collect();
        assert_eq!(ids, [decided.id, pending.id]);
        assert_eq!(state.approval(decided.id), Some(&decided));
    }

    #[test]
    fn reconnecting_is_its_own_state() {
        let mut state = State::default();
        state.set_connection(ConnectionState::Reconnecting);
        assert_eq!(state.connection(), Some(&ConnectionState::Reconnecting));
    }

    #[test]
    fn connection_is_unknown_until_reported() {
        let mut state = State::default();
        assert_eq!(state.connection(), None);
        state.set_connection(ConnectionState::Connected);
        assert_eq!(state.connection(), Some(&ConnectionState::Connected));
    }

    #[test]
    fn running_now_groups_runs_across_projects() {
        let (mut state, p, _, t) = one_thread();
        let other_p = project(2);
        let other_c = channel(other_p.id);
        let other_t = thread(other_c.id, "add search", 2);
        state.apply(ServerMsg::ProjectChanged {
            project: other_p.clone(),
        });
        state.apply(ServerMsg::ChannelChanged {
            channel: other_c.clone(),
        });
        state.apply(ServerMsg::ThreadCreated {
            channel: other_c.id,
            thread: other_t.clone(),
        });
        let now = 10_000_000;
        let working = run(t.id, RunStatus::Working, now - 50);
        let asking = run(other_t.id, RunStatus::Working, now - 40);
        let queued = run(t.id, RunStatus::Queued, now - 30);
        let mut done = run(other_t.id, RunStatus::Done, now - 600_000);
        done.ended_at = Some(now - 500_000);
        let mut stopped = run(t.id, RunStatus::Stopped, now - 400_000);
        stopped.ended_at = Some(now - 100_000);
        let mut old = run(t.id, RunStatus::Done, now - 5_000_000);
        old.ended_at = Some(now - 4_000_000);
        for r in [&working, &asking, &queued, &done, &stopped, &old] {
            state.apply(status(r));
        }
        let mut ask = approval(other_t.id, now - 10);
        ask.run = asking.id;
        state.apply(ServerMsg::Approval {
            thread: other_t.id,
            approval: ask.clone(),
        });

        let ids = |runs: &[&StoredRun]| runs.iter().map(|r| r.id).collect::<Vec<_>>();
        let all = state.running_now(None, now);
        assert_eq!(
            all.needs_you.iter().map(|a| a.id).collect::<Vec<_>>(),
            [ask.id]
        );
        assert_eq!(
            ids(&all.working),
            [working.id],
            "the asking run waits on you"
        );
        assert_eq!(ids(&all.queued), [queued.id]);
        assert_eq!(
            ids(&all.finished),
            [stopped.id, done.id],
            "newest first, last hour only"
        );

        let mine = state.running_now(Some(p.id), now);
        assert!(mine.needs_you.is_empty());
        assert_eq!(ids(&mine.working), [working.id]);
        assert_eq!(ids(&mine.finished), [stopped.id]);
        let theirs = state.running_now(Some(other_p.id), now);
        assert_eq!(theirs.needs_you.len(), 1);
        assert!(theirs.working.is_empty() && theirs.queued.is_empty());
        assert_eq!(ids(&theirs.finished), [done.id]);
        assert_eq!(state.thread_project(t.id), Some(p.id));
        assert_eq!(state.thread_project(other_t.id), Some(other_p.id));
    }

    #[test]
    fn a_sent_handoff_setting_shows_until_crewd_reports_it() {
        use crew_core::policy::HandoffPolicy::{AskFirst, Budget};
        let (mut state, _, c, t) = one_thread();
        assert_eq!(state.channel_handoff(c.id), (None, None));
        state.expect_channel_handoff(c.id, (Some(Budget), Some(5)));
        assert_eq!(state.channel_handoff(c.id), (Some(Budget), Some(5)));
        // An earlier click comes back first: the newer setting still shows.
        let mut seen = c.clone();
        seen.handoff_policy = Some(Budget);
        seen.handoff_budget = Some(4);
        state.apply(ServerMsg::ChannelChanged {
            channel: seen.clone(),
        });
        assert_eq!(state.channel_handoff(c.id), (Some(Budget), Some(5)));
        seen.handoff_budget = Some(5);
        state.apply(ServerMsg::ChannelChanged { channel: seen });
        assert_eq!(state.channel_handoff(c.id), (Some(Budget), Some(5)));
        let mut other = c.clone();
        other.handoff_policy = Some(AskFirst);
        state.apply(ServerMsg::ChannelChanged { channel: other });
        assert_eq!(state.channel_handoff(c.id), (Some(AskFirst), None));

        state.expect_thread_handoff(t.id, (Some(Budget), Some(2)));
        assert_eq!(state.thread_handoff(t.id), (Some(Budget), Some(2)));
        state.drop_thread_handoff(t.id);
        assert_eq!(state.thread_handoff(t.id), (None, None));
        state.expect_thread_handoff(t.id, (Some(Budget), Some(2)));
        let mut done = t.clone();
        done.handoff_policy = Some(Budget);
        done.handoff_budget = Some(2);
        state.apply(ServerMsg::ThreadChanged { thread: done });
        let mut later = t.clone();
        later.handoff_budget = Some(9);
        state.apply(ServerMsg::ThreadChanged { thread: later });
        assert_eq!(state.thread_handoff(t.id), (None, Some(9)));
    }

    #[test]
    fn limits_come_from_the_snapshot_and_follow_crewd() {
        use crew_core::policy::HandoffPolicy;
        use crew_core::store::Limits;
        let mut state = State::default();
        assert_eq!(*state.limits(), Limits::default());
        let stored = Limits {
            max_runs: 2,
            paused: true,
            handoff_policy: HandoffPolicy::Budget,
            handoff_budget: 5,
        };
        state.apply(ServerMsg::Snapshot {
            projects: vec![],
            channels: vec![],
            threads: vec![],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: stored,
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        assert_eq!(*state.limits(), stored);

        let sent = Limits {
            max_runs: 6,
            ..stored
        };
        state.expect_limits(sent);
        assert_eq!(*state.limits(), sent);
        state.apply(ServerMsg::LimitsChanged { limits: sent });
        assert_eq!(*state.limits(), sent);
        // crewd's word wins, even when it differs from what was sent.
        state.expect_limits(Limits {
            max_runs: 8,
            ..sent
        });
        let other = Limits {
            paused: false,
            ..sent
        };
        state.apply(ServerMsg::LimitsChanged { limits: other });
        assert_eq!(*state.limits(), other);
        state.expect_limits(Limits::default());
        state.apply(ServerMsg::Snapshot {
            projects: vec![],
            channels: vec![],
            threads: vec![],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: other,
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        assert_eq!(*state.limits(), other);
        state.expect_limits(Limits::default());
        state.drop_limits();
        assert_eq!(*state.limits(), other);
    }

    #[test]
    fn a_newer_plan_limit_report_replaces_the_runtimes_last() {
        use crew_core::agent::Runtime;
        use crew_core::event::PlanWindow;
        let mut state = State::default();
        let report = |runtime: Runtime, used: u8| crew_proto::RuntimeLimits {
            runtime,
            windows: vec![PlanWindow {
                minutes: 300,
                used_percent: used,
                resets_at_ms: None,
            }],
            at_ms: 1,
        };
        state.apply(ServerMsg::PlanLimitsChanged {
            limits: report(Runtime::ClaudeCode, 37),
        });
        state.apply(ServerMsg::PlanLimitsChanged {
            limits: report(Runtime::Codex, 3),
        });
        state.apply(ServerMsg::PlanLimitsChanged {
            limits: report(Runtime::ClaudeCode, 41),
        });
        let used: Vec<u8> = state
            .plan_limits()
            .iter()
            .map(|l| l.windows[0].used_percent)
            .collect();
        assert_eq!(used, [41, 3]);
    }

    #[test]
    fn a_reply_older_than_a_push_does_not_replace_it() {
        use crew_core::agent::Runtime;
        use crew_core::event::PlanWindow;
        let report = |used: u8, at_ms: i64| crew_proto::RuntimeLimits {
            runtime: Runtime::ClaudeCode,
            windows: vec![PlanWindow {
                minutes: 300,
                used_percent: used,
                resets_at_ms: None,
            }],
            at_ms,
        };
        let mut state = State::default();
        state.apply(ServerMsg::PlanLimitsChanged {
            limits: report(40, 20),
        });
        state.replace_plan_limits(vec![report(37, 10)], 5);
        assert_eq!(state.plan_limits()[0].windows[0].used_percent, 40);

        // A fresh crewd knows nothing yet: what the old one said goes.
        state.replace_plan_limits(vec![], 30);
        assert!(state.plan_limits().is_empty());
    }

    #[test]
    fn agent_priority_shows_what_was_sent_until_crewd_says() {
        let mut state = State::default();
        assert_eq!(state.agent_priority(), AgentPriority::Lower);
        state.expect_agent_priority(AgentPriority::Background);
        assert_eq!(state.agent_priority(), AgentPriority::Background);
        state.drop_agent_priority();
        assert_eq!(state.agent_priority(), AgentPriority::Lower);
        state.expect_agent_priority(AgentPriority::Normal);
        state.apply(ServerMsg::AgentPriorityChanged {
            priority: AgentPriority::Background,
        });
        assert_eq!(state.agent_priority(), AgentPriority::Background);
    }

    #[test]
    fn live_limits_show_on_until_crewd_says_and_follow_what_was_sent() {
        let mut state = State::default();
        assert!(state.usage_limits().is_none());
        assert!(state.live_limits());
        let view = |live| crew_proto::UsageLimitsView {
            live,
            providers: vec![],
        };
        state.apply(ServerMsg::UsageLimitsChanged { limits: view(true) });
        state.expect_live_limits(false);
        assert!(!state.live_limits());
        state.drop_live_limits();
        assert!(state.live_limits());
        state.expect_live_limits(false);
        state.apply(ServerMsg::UsageLimitsChanged {
            limits: view(false),
        });
        assert!(!state.live_limits());
        assert_eq!(state.usage_limits(), Some(&view(false)));
    }

    #[test]
    fn edit_lines_are_counted_once_per_event() {
        let call = |input: serde_json::Value| {
            LoggedEvent::new(
                crew_core::ids::RunId::new(),
                0,
                crew_core::event::Event::ToolCall {
                    id: "t".into(),
                    name: "Edit".into(),
                    kind: crew_core::event::ToolKind::Edit,
                    target: None,
                    input,
                },
            )
        };
        let claude = call(serde_json::json!({"old_string": "a", "new_string": "b\nc"}));
        assert_eq!(claude.lines, Some((2, 1)));
        // Headers only count as headers before the first hunk.
        let codex = call(
            serde_json::json!({"diff": "--- a/x\n+++ b/x\n@@ -1 +1 @@\n--- note\n+++ more\n-y\n"}),
        );
        assert_eq!(codex.lines, Some((1, 2)));
        assert_eq!(patch_lines("-a\n+b\n"), (1, 1), "no headers at all");
    }

    fn session(project: ProjectId, id: &str, last_active_at: i64, live: bool) -> TerminalSession {
        TerminalSession {
            id: id.into(),
            project,
            cwd: "/work/demo".into(),
            title: format!("session {id}"),
            started_at: 1,
            last_active_at,
            live,
        }
    }

    fn said(session: &str, seq: u64, text: &str) -> ServerMsg {
        ServerMsg::TerminalEvent {
            session: session.into(),
            seq,
            item: TranscriptItem::Event(Event::Message { text: text.into() }),
        }
    }

    fn terminal_texts(state: &State, session: &str) -> Vec<(u64, String)> {
        state
            .terminal_items(session)
            .map(|(seq, item)| {
                let text = match item {
                    TranscriptItem::UserPrompt(text) => text.clone(),
                    TranscriptItem::Event(Event::Message { text }) => text.clone(),
                    other => format!("{other:?}"),
                };
                (seq, text)
            })
            .collect()
    }

    #[test]
    fn terminal_sessions_come_per_project_live_first_then_latest() {
        let (mut state, p, _, _) = one_thread();
        let other = ProjectId::new();
        state.apply(ServerMsg::Snapshot {
            projects: vec![p.clone()],
            channels: vec![],
            threads: vec![],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![
                session(p.id, "old", 10, false),
                session(p.id, "new", 30, false),
                session(other, "elsewhere", 50, true),
            ],
            limits: Default::default(),
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        state.apply(ServerMsg::TerminalSessionChanged {
            session: session(p.id, "busy", 20, true),
        });
        let ids = |list: Vec<&TerminalSession>| -> Vec<String> {
            list.into_iter().map(|s| s.id.clone()).collect()
        };
        assert_eq!(ids(state.terminal_sessions(p.id)), ["busy", "new", "old"]);
        assert_eq!(ids(state.live_terminal_sessions()), ["elsewhere", "busy"]);

        state.apply(ServerMsg::TerminalSessionChanged {
            session: session(p.id, "busy", 40, false),
        });
        assert_eq!(ids(state.terminal_sessions(p.id)), ["busy", "new", "old"]);
        assert_eq!(ids(state.live_terminal_sessions()), ["elsewhere"]);
        assert!(!state.terminal_session("busy").unwrap().live);

        state.apply(ServerMsg::TerminalSessionRemoved { id: "new".into() });
        assert_eq!(ids(state.terminal_sessions(p.id)), ["busy", "old"]);
        assert!(state.terminal_session("new").is_none());
    }

    #[test]
    fn terminal_items_are_kept_once_in_order_for_the_watched_session_only() {
        let (mut state, _, _, _) = one_thread();
        state.apply(said("s1", 0, "dropped, not watched yet"));
        state.watch_terminal("s1");
        state.apply(said("s1", 2, "two"));
        state.apply(said("s1", 1, "one"));
        state.apply(said("s1", 2, "two again"));
        state.apply(said("s2", 3, "another session"));
        assert_eq!(
            terminal_texts(&state, "s1"),
            [(1, "one".to_string()), (2, "two".to_string())]
        );
        assert_eq!(terminal_texts(&state, "s2"), []);
        let before = state.terminal_version("s1");
        state.apply(said("s1", 2, "a copy"));
        assert_eq!(
            state.terminal_version("s1"),
            before,
            "a copy changes nothing"
        );

        state.unwatch_terminal("s1");
        assert_eq!(terminal_texts(&state, "s1"), []);
        state.apply(said("s1", 4, "four"));
        assert_eq!(terminal_texts(&state, "s1"), []);
    }

    #[test]
    fn terminal_items_are_capped_dropping_the_oldest() {
        let (mut state, _, _, _) = one_thread();
        state.watch_terminal("s1");
        for seq in 0..(TERMINAL_ITEMS_MAX as u64 + 5) {
            state.apply(said("s1", seq, "x"));
        }
        let items = terminal_texts(&state, "s1");
        assert_eq!(items.len(), TERMINAL_ITEMS_MAX);
        assert_eq!(items[0].0, 5);
        // An old item crewd sends again doesn't come back.
        state.apply(said("s1", 0, "x"));
        assert_eq!(terminal_texts(&state, "s1")[0].0, 5);
    }

    #[test]
    fn a_terminal_reset_or_snapshot_empties_the_log_for_its_backlog() {
        let (mut state, p, _, _) = one_thread();
        state.watch_terminal("s1");
        state.apply(said("s1", 1, "one"));
        state.apply(ServerMsg::TerminalSessionReset {
            session: "s2".into(),
        });
        assert_eq!(terminal_texts(&state, "s1").len(), 1, "another session");
        state.apply(ServerMsg::TerminalSessionReset {
            session: "s1".into(),
        });
        assert_eq!(terminal_texts(&state, "s1"), []);
        assert!(state.is_terminal_watched("s1"));
        assert_eq!(state.terminal_generation("s1"), 1);
        state.apply(said("s1", 7, "after"));
        assert_eq!(terminal_texts(&state, "s1"), [(7, "after".to_string())]);

        state.apply(ServerMsg::Snapshot {
            projects: vec![p],
            channels: vec![],
            threads: vec![],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: Default::default(),
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        assert_eq!(terminal_texts(&state, "s1"), []);
        assert!(state.is_terminal_watched("s1"), "still watched");
        assert_eq!(state.terminal_generation("s1"), 2);
        state.apply(said("s1", 7, "after"));
        assert_eq!(terminal_texts(&state, "s1").len(), 1);
    }

    fn pr(thread: ThreadId, repo: &str, state: crew_core::store::PrState) -> ThreadPr {
        ThreadPr {
            thread,
            repo: repo.into(),
            branch: "crew/fix-the-login".into(),
            number: 42,
            url: "https://github.com/demo/demo/pull/42".into(),
            state,
            base: "development".into(),
            title: "Fix the login".into(),
            head_sha: "abc".into(),
            seen_open: true,
            cleanup: None,
            checked_at: 1,
            watch: Default::default(),
        }
    }

    #[test]
    fn prs_come_with_the_snapshot_and_change() {
        use crew_core::store::PrState;
        let (mut state, p, c, t) = one_thread();
        assert!(state.thread_prs(t.id).is_empty());
        assert!(state.pr_settings().auto_cleanup);
        assert_eq!(state.gh(), GhStatus::Unknown);
        state.apply(ServerMsg::Snapshot {
            projects: vec![p],
            channels: vec![c],
            threads: vec![t.clone()],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: Limits::default(),
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Box::new(crew_proto::PrSnapshot {
                prs: vec![
                    pr(t.id, "web", PrState::Open),
                    pr(t.id, "api", PrState::Open),
                ],
                pr_settings: PrSettings {
                    auto_cleanup: false,
                },
                gh: GhStatus::Ready,
                control: false,
                reviews: Vec::new(),
                drafts: Vec::new(),
                verdicts: Vec::new(),
                ai_approval: false,
            }),
            job_history: Default::default(),
        });
        let repos: Vec<&str> = state
            .thread_prs(t.id)
            .iter()
            .map(|pr| pr.repo.as_str())
            .collect();
        assert_eq!(repos, ["api", "web"], "by repo");
        assert!(!state.pr_settings().auto_cleanup);
        assert_eq!(state.gh(), GhStatus::Ready);

        assert_eq!(state.thread_review(t.id), None);

        let before = state.revision();
        state.apply(ServerMsg::ThreadPrChanged {
            pr: Box::new(pr(t.id, "api", PrState::Merged)),
        });
        assert_eq!(state.thread_prs(t.id).len(), 2);
        assert_eq!(state.thread_prs(t.id)[0].state, PrState::Merged);
        assert!(state.revision() > before);

        state.apply(ServerMsg::PrSettingsChanged {
            settings: PrSettings { auto_cleanup: true },
        });
        assert!(state.pr_settings().auto_cleanup);
        state.apply(ServerMsg::GhStatusChanged {
            status: GhStatus::SignedOut,
        });
        assert_eq!(state.gh(), GhStatus::SignedOut);
    }

    #[test]
    fn cleanups_are_threads_whose_merges_are_all_cleaned() {
        use crew_core::store::{Cleanup, PrState};
        let (mut state, _p, _c, t) = one_thread();
        let change = |state: &mut State, pr: ThreadPr| {
            state.apply(ServerMsg::ThreadPrChanged { pr: Box::new(pr) });
        };
        let with = |repo: &str, pr_state: PrState, cleanup: Option<Cleanup>| ThreadPr {
            cleanup,
            ..pr(t.id, repo, pr_state)
        };
        change(&mut state, with("api", PrState::Open, None));
        assert_eq!(state.cleanups(), []);
        assert_eq!(state.cleanup_waiting(t.id), None);

        change(&mut state, with("api", PrState::Merged, None));
        assert_eq!(state.cleanups(), []);
        assert_eq!(state.cleanup_waiting(t.id), Some(None));
        let skipped = Cleanup::Skipped {
            reason: "1 uncommitted file".into(),
        };
        change(&mut state, with("api", PrState::Merged, Some(skipped)));
        assert_eq!(
            state.cleanup_waiting(t.id),
            Some(Some("1 uncommitted file".to_string()))
        );

        change(
            &mut state,
            with("api", PrState::Merged, Some(Cleanup::Done { at: 50 })),
        );
        assert_eq!(state.cleanups(), [(t.id, 50)]);
        assert_eq!(state.cleanup_waiting(t.id), None);

        // Another repo's is still open: the thread isn't done yet.
        change(&mut state, with("web", PrState::Open, None));
        assert_eq!(state.cleanups(), []);
        assert_eq!(state.cleanup_waiting(t.id), None);

        // A second merge waits: the thread isn't all cleaned any more.
        change(&mut state, with("web", PrState::Merged, None));
        assert_eq!(state.cleanups(), []);
        change(
            &mut state,
            with("web", PrState::Merged, Some(Cleanup::Done { at: 70 })),
        );
        assert_eq!(state.cleanups(), [(t.id, 70)], "the newest");
    }

    #[test]
    fn a_reviews_drafts_follow_crewd() {
        let (mut state, _p, _c, t) = one_thread();
        let draft = crew_core::store::ReviewDraft {
            id: crew_core::ids::DraftId::new(),
            thread: t.id,
            repo: String::new(),
            path: "a.rs".into(),
            line: 3,
            side: crew_core::store::Side::Right,
            reply_to: None,
            body: "Why?".into(),
            agent: None,
            approved: false,
            changed_by_agent: false,
            head_sha: "abc".into(),
            outdated: false,
            created_at: 1,
            updated_at: 1,
        };
        let before = state.revision();
        state.apply(ServerMsg::DraftsChanged {
            thread: t.id,
            drafts: vec![draft.clone()],
            verdict: Some(crew_core::store::ReviewVerdictDraft {
                thread: t.id,
                verdict: crew_core::store::ReviewVerdict::Approve,
                summary: String::new(),
                approved: false,
                auto_send: false,
                updated_at: 1,
            }),
        });
        assert!(state.revision() > before);
        assert_eq!(state.drafts(t.id), [draft]);
        assert!(state.verdict_draft(t.id).is_some());
        state.apply(ServerMsg::DraftsChanged {
            thread: t.id,
            drafts: Vec::new(),
            verdict: None,
        });
        assert!(state.drafts(t.id).is_empty());
        assert!(state.verdict_draft(t.id).is_none());
        state.apply(ServerMsg::AiApprovalChanged { on: true });
        assert!(state.ai_approval);
    }

    #[test]
    fn a_review_is_known_from_the_snapshot_and_its_changes() {
        let (mut state, _p, _c, t) = one_thread();
        let review = |head: &str| crew_core::store::ThreadReview {
            thread: t.id,
            repo: String::new(),
            number: 1766,
            url: "https://github.com/a/b/pull/1766".into(),
            title: "Fix flaky sync".into(),
            author: "nick".into(),
            base: "main".into(),
            head_ref: "nick/fix-sync".into(),
            head_sha: head.into(),
            latest_sha: None,
            new_commits: 0,
            state: PrState::Open,
            path: "/w/review-1766".into(),
            checked_out: true,
            checked_at: 1,
        };
        let before = state.revision();
        state.apply(ServerMsg::ThreadReviewChanged {
            review: Box::new(review("4f2c9a1")),
        });
        assert_eq!(state.thread_review(t.id).map(|r| r.number), Some(1766));
        assert!(state.revision() > before);
        state.apply(ServerMsg::ThreadReviewChanged {
            review: Box::new(review("9b1e0c2")),
        });
        assert_eq!(
            state.thread_review(t.id).map(|r| r.head_sha.as_str()),
            Some("9b1e0c2")
        );
        let snapshot = |reviews| ServerMsg::Snapshot {
            projects: Vec::new(),
            channels: Vec::new(),
            threads: Vec::new(),
            agents: Vec::new(),
            runs: Vec::new(),
            approvals: Vec::new(),
            terminal_sessions: Vec::new(),
            limits: Default::default(),
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: Vec::new(),
            pulls: Box::new(crew_proto::PrSnapshot {
                reviews,
                ..Default::default()
            }),
            job_history: Default::default(),
        };
        state.apply(snapshot(Vec::new()));
        assert_eq!(state.thread_review(t.id), None);
        state.apply(snapshot(vec![review("4f2c9a1")]));
        assert!(state.thread_review(t.id).is_some());
    }
}
