//! Each frame is a big-endian `u32` length followed by that many bytes of JSON.

use std::io;
use std::path::PathBuf;

pub use crew_core::agent::AgentTools;
use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::ask::StoredAsk;
use crew_core::claude::transcript::TranscriptItem;
use crew_core::event::{Event, PlanWindow, RunStatus};
use crew_core::ids::{
    AgentId, ApprovalId, AskId, ChannelId, DraftId, JobId, MessageId, ProjectId, RunId, ThreadId,
};
use crew_core::policy::HandoffPolicy;
pub use crew_core::project_kind::{ProjectKind, WorkMode};
pub use crew_core::store::ScanProgress;
pub use crew_core::store::{
    AgentPriority, Cleanup, Limits, PrState, ReviewDraft, ReviewVerdict, ReviewVerdictDraft,
    RuntimeUsage, Side, ThreadPr, ThreadReview, TitleMode, TitleModel, TitleSettings, TitleSource,
};
use crew_core::store::{
    JobPatch, NewJob, StoredAgent, StoredApproval, StoredChannel, StoredJob, StoredMessage,
    StoredProject, StoredRun, StoredThread,
};
pub use crew_core::usage::{
    LimitProblem, LimitSource, LimitWindow, ProviderLimits, Tool, UsageQuery, UsageSummary,
};
pub use crew_core::worktree::{Clash, Diff, FileChange, RootInfo};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTO_VERSION: u32 = 33;
/// In bytes.
pub const MAX_FRAME: u32 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Request { id: u64, req: Request },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Hello {
        version: u32,
    },
    /// Answered with the project's id. Refused if another project uses the folder; a removed one
    /// with the folder comes back instead. `main_branch` empty means the repo's current branch;
    /// `work_mode` unset means the default for what the folder holds.
    CreateProject {
        name: String,
        root: String,
        #[serde(default)]
        main_branch: String,
        #[serde(default)]
        work_mode: Option<WorkMode>,
        #[serde(default)]
        copy_files: Vec<String>,
        #[serde(default)]
        setup_command: Option<String>,
    },
    /// Answered with a [`FolderInfo`] for the Add project dialog. Never changes the folder.
    InspectFolder {
        path: String,
    },
    /// `agents` are the channel's own agents, in order; ids of agents that are gone are skipped.
    /// With no agents and no `own_agents`, the channel has every agent, as channels always had.
    CreateChannel {
        project: ProjectId,
        name: String,
        #[serde(default)]
        agents: Vec<AgentId>,
        /// The list is the channel's own even when empty: "Start empty".
        #[serde(default)]
        own_agents: bool,
    },
    /// Answered with `Vec<AgentId>`: the channel's own agents, in order, without deleted ones.
    ChannelAgents {
        channel: ChannelId,
    },
    /// Appends `agents` to the channel's own, skipping ones it has and ones that are gone. A
    /// channel with every agent has them already and is left as it is. Answered like
    /// [`Request::ChannelAgents`].
    AddChannelAgents {
        channel: ChannelId,
        agents: Vec<AgentId>,
    },
    CreateAgent {
        spec: AgentSpec,
    },
    UpdateAgent {
        agent: AgentId,
        spec: AgentSpec,
    },
    /// Deletes an agent that has no queued or working runs. Its messages
    /// and runs stay.
    DeleteAgent {
        agent: AgentId,
    },
    /// A `title` you chose is never replaced. With `first_line`, it is the first line of the message
    /// the thread starts with: when titles are generated, a short run replaces it after that message;
    /// `title_source` reads `generating` meanwhile and a [`ServerMsg::ThreadChanged`] tells each step.
    CreateThread {
        channel: ChannelId,
        title: String,
        #[serde(default)]
        first_line: bool,
    },
    /// Sets the title. A title being generated no longer replaces it.
    RenameThread {
        thread: ThreadId,
        title: String,
    },
    /// Its worktree and any live run are left alone. Answered with null; every client gets a
    /// [`ServerMsg::ThreadChanged`].
    ArchiveThread {
        thread: ThreadId,
        archived: bool,
    },
    /// The name is lowercase letters, numbers and dashes, and new in its project. Answered with
    /// null; every client gets a [`ServerMsg::ChannelChanged`].
    UpdateChannel {
        channel: ChannelId,
        name: String,
        description: String,
    },
    /// Archives the channel and its threads, and frees each thread's worktree that has no
    /// uncommitted files. Branches always stay. A project's last open channel can't be archived.
    /// Refused while runs are queued or working in it, unless `stop_runs`. Answered with null;
    /// every client gets a [`ServerMsg::ChannelArchived`].
    ArchiveChannel {
        channel: ChannelId,
        #[serde(default)]
        stop_runs: bool,
    },
    /// Its threads stay archived. Answered with null; every client gets a
    /// [`ServerMsg::ChannelRestored`].
    RestoreChannel {
        channel: ChannelId,
    },
    /// Answered with a [`ChannelOverview`]: stats and one summary per thread, archived ones included.
    ChannelOverview {
        channel: ChannelId,
    },
    /// Posts a message. With `skill`, the run it starts runs that skill on
    /// the called agent, which must use the skill's runtime. With
    /// `model_override`, that one run uses the model instead of the
    /// agent's own, which stays as it is. crewd checks and copies the files
    /// at `attachments` first, and refuses the message if it can't take one.
    PostMessage {
        thread: ThreadId,
        body: String,
        #[serde(default)]
        skill: Option<SkillRef>,
        #[serde(default)]
        model_override: Option<String>,
        #[serde(default)]
        attachments: Vec<PathBuf>,
    },
    /// Starts a thread from an agent's reply and posts its first message, as [`Request::PostMessage`]
    /// does. Answered with the thread's id; when refused there is no thread.
    StartFromReply {
        message: MessageId,
        title: String,
        body: String,
        #[serde(default)]
        skill: Option<SkillRef>,
        #[serde(default)]
        model_override: Option<String>,
        #[serde(default)]
        attachments: Vec<PathBuf>,
    },
    /// The files a thread started from the reply would get now. Answered with an `OriginFiles`.
    ReplyFiles {
        message: MessageId,
    },
    /// The conversation up to and including the reply, for `thread` when it was started from it.
    /// Answered with [`StoredMessage`]s.
    EarlierMessages {
        message: MessageId,
        #[serde(default)]
        thread: Option<ThreadId>,
    },
    /// Whether a message may carry the file. Answered with a [`CheckedFile`],
    /// or refused with the reason to show.
    CheckFile {
        path: PathBuf,
    },
    Subscribe {
        thread: ThreadId,
    },
    /// Answered first, then a [`ServerMsg::Snapshot`], then every
    /// `RunStatus`, `Message` and `Approval` of all threads, plus
    /// `ThreadCreated` and `AgentChanged`. Events stay per thread: use
    /// `Subscribe` for those. Also `TerminalSessionChanged`.
    SubscribeAll,
    StopRun {
        run: RunId,
    },
    /// Changes the text of the message a queued run of yours waits on, and what each of its queued
    /// runs will be told. Answered with null; the message comes again, marked edited. These three
    /// are refused once the run started.
    EditQueued {
        run: RunId,
        body: String,
    },
    /// Removes the message a queued run waits on with its queued runs, as if never sent. Answered
    /// with the message's text; clients get a [`ServerMsg::RunRemoved`] per run and a
    /// [`ServerMsg::MessageRemoved`].
    TakeBack {
        run: RunId,
    },
    /// Stops the live run of the queued run's agent in its thread, keeping its changes, and starts
    /// this one right after in the same session. Only the agent's next queued run may. Answered
    /// with null.
    SteerNow {
        run: RunId,
    },
    StopThread {
        thread: ThreadId,
    },
    StopAll,
    /// Saves the global limits and applies them at once. Answered with
    /// null; every client gets a [`ServerMsg::LimitsChanged`].
    SetLimits {
        limits: Limits,
    },
    /// Saves how new threads get their titles. Answered with null; every
    /// client gets a [`ServerMsg::TitleSettingsChanged`].
    SetTitleSettings {
        titles: TitleSettings,
    },
    /// Saves the priority new runs, setup commands and test builds start at. Answered with null;
    /// every client gets a [`ServerMsg::AgentPriorityChanged`].
    SetAgentPriority {
        priority: AgentPriority,
    },
    /// The MCP servers an agent on `runtime` could keep: names and sources, never their
    /// settings. Answered with `Vec<McpServerInfo>`.
    ListMcpServers {
        runtime: Runtime,
        #[serde(default)]
        project: Option<ProjectId>,
    },
    /// Starts a run that only compacts the agent's session in the thread. This and `StartFresh` are
    /// refused while the agent has a run working or queued there. All three are answered with null.
    CompactContext {
        thread: ThreadId,
        agent: AgentId,
    },
    /// The agent's next run in the thread opens a new session.
    StartFresh {
        thread: ThreadId,
        agent: AgentId,
    },
    /// Refused once a run started since.
    UndoStartFresh {
        thread: ThreadId,
        agent: AgentId,
    },
    /// Answered with a `Vec<StartingContext>`: the latest new session of each of up to three days.
    StartingContext {
        agent: AgentId,
    },
    /// Answered with the agent's [`AgentTools`].
    AgentTools {
        agent: AgentId,
    },
    /// Saves what a lean run of the agent loads. Answered with null.
    SetAgentTools {
        agent: AgentId,
        tools: AgentTools,
    },
    /// Checks every thread's pull request now, however lately it was
    /// checked. Answered with null once the round is done.
    CheckPrs,
    /// Commits what is uncommitted, pushes the thread's branch and opens
    /// a pull request into `base`, per repo in `repos` (those with
    /// changes or commits if `None`). Answered with the `Vec<ThreadPr>`.
    /// Refused while a run in the thread is live.
    OpenPr {
        thread: ThreadId,
        title: String,
        base: String,
        #[serde(default)]
        repos: Option<Vec<String>>,
        /// The description; `None` lists the branch's commits.
        #[serde(default)]
        body: Option<String>,
    },
    /// A commit message per repo with uncommitted changes, written by the
    /// model picked for thread titles. Answered with a list of
    /// [`SuggestedMessage`], empty when no model could write one.
    SuggestCommitMessage {
        thread: ThreadId,
    },
    /// A title and description for the thread's pull request, written
    /// like [`Request::SuggestCommitMessage`]. Answered with a
    /// [`SuggestedPr`], or null.
    SuggestPr {
        thread: ThreadId,
    },
    /// Removes what a thread with a merged pull request left on disk:
    /// its worktree, its branch and what is remembered of the branch on
    /// the remote. Without `force`, nothing is removed where work would
    /// be lost. Answered with a [`CleanUpAnswer`]. Refused while a run in
    /// the thread is live.
    CleanUp {
        thread: ThreadId,
        #[serde(default)]
        force: bool,
    },
    /// What GitHub tells about a thread's pull request right now, read
    /// with `gh`. `repo` is empty when the thread's worktree is the repo.
    /// Answered with a [`PrDetails`]. Refused when the thread has no
    /// pull request there, or `gh` can't be used.
    PrDetails {
        thread: ThreadId,
        #[serde(default)]
        repo: String,
    },
    /// The comment threads on the lines of a thread's pull request in
    /// `repo`, read from GitHub. Answered with a list of [`PrThread`].
    PrThreads {
        thread: ThreadId,
        #[serde(default)]
        repo: String,
    },
    /// Does something to a thread's pull request on GitHub, as the
    /// person signed in to `gh`. Answered with null. Refused when the
    /// thread has no pull request there, `gh` can't be used, or GitHub
    /// says no; then the error is what GitHub said.
    PrAct {
        thread: ThreadId,
        #[serde(default)]
        repo: String,
        action: PrAction,
    },
    /// What GitHub says of the pull request `pr` names (a link, or
    /// `#1766` in the repo of `channel`'s project), before a review of it
    /// starts. Answered with a [`PrLookup`], or refused with why: an
    /// issue, no such pull request, another repo, GitLab, `gh` not ready.
    LookUpPr {
        channel: ChannelId,
        pr: String,
    },
    /// Starts a thread in `channel` that reviews the pull request `pr`
    /// names: checks its code out read-only, then posts `message` as you.
    /// Answered with the new thread's id; refused as [`Request::LookUpPr`]
    /// is, with no thread made.
    StartReview {
        channel: ChannelId,
        pr: String,
        message: String,
    },
    /// Moves a review thread's checkout to its pull request's newest
    /// head, or checks it out again if it was removed. Answered with
    /// null. Refused while a run in the thread is live.
    UpdateReview {
        thread: ThreadId,
    },
    /// Drafts a comment on a line of a review thread's pull request, or,
    /// with `reply_to`, a reply to one of its threads on GitHub. Answered
    /// with the draft's id.
    AddDraft {
        thread: ThreadId,
        #[serde(default)]
        repo: String,
        path: String,
        line: u32,
        #[serde(default)]
        side: Side,
        #[serde(default)]
        reply_to: Option<String>,
        body: String,
    },
    /// Changes a draft's text. An approved draft becomes a draft again.
    EditDraft {
        draft: DraftId,
        body: String,
    },
    DropDraft {
        draft: DraftId,
    },
    /// Whether the PR watch wakes the thread's agent, rather than only leaving a note.
    SetAutoFix {
        thread: ThreadId,
        repo: String,
        on: bool,
    },
    /// Where [`Request::SendFindings`] would post: a [`FindingsTarget`], or null.
    FindingsTarget {
        thread: ThreadId,
    },
    /// Posts a review thread's drafts in the thread that opened the PR, waking its agent.
    SendFindings {
        thread: ThreadId,
    },
    ApproveDraft {
        draft: DraftId,
        approved: bool,
        /// When the draft you approve last changed, as you saw it: a draft
        /// changed since is refused.
        #[serde(default)]
        seen: Option<i64>,
    },
    /// Sets what the review says of the pull request as a whole. Takes
    /// back its approval when it changes.
    SetReviewVerdict {
        thread: ThreadId,
        verdict: ReviewVerdict,
        #[serde(default)]
        summary: String,
    },
    ApproveReview {
        thread: ThreadId,
        approved: bool,
    },
    SetAutoSend {
        thread: ThreadId,
        on: bool,
    },
    /// Sends the approved drafts, verdict and summary as one review on
    /// GitHub. Answered with null; refused when nothing went.
    SendReview {
        thread: ThreadId,
    },
    /// A review tool an agent run called through crew-mcp, for the
    /// pull request its thread reviews: `pr_files`, `pr_threads`,
    /// `draft_comment`, `draft_reply`, `drafts`, `edit_draft`,
    /// `drop_draft`, `set_review`, `send_review` or `approve_draft`, with
    /// the tool's arguments. Answered with text for the agent.
    ReviewTool {
        run: RunId,
        tool: String,
        args: serde_json::Value,
    },
    /// Lets AI approve review drafts, or stops that. Only from Crew
    /// itself: refused from AI tools and agents.
    SetAiApproval {
        on: bool,
    },
    /// Lets AI tools control Crew through its MCP server, or stops
    /// that. Off unless turned on. Answered with null; every client gets
    /// a [`ServerMsg::ControlChanged`].
    SetControl {
        on: bool,
    },
    /// What Crew's MCP server sends first on each connection it makes to
    /// control Crew. Answered with null, or refused while that is off.
    ControlHello,
    /// Saves the pull request settings. Answered with null; every client
    /// gets a [`ServerMsg::PrSettingsChanged`].
    SetPrSettings {
        settings: PrSettings,
    },
    /// Ended runs that started (any final status), newest first. `before`
    /// is an inclusive `ended_at` in Unix ms, so a page repeats the runs
    /// that end at its bound; drop them by id. `limit` is clamped to 1..=200.
    /// Answered with `Vec<StoredRun>`.
    RunHistory {
        before: Option<i64>,
        limit: u32,
    },
    /// Runs per runtime that ended at or after `since_ms`, plus live runs
    /// by their time so far. Answered with `Vec<RuntimeUsage>`.
    UsageSince {
        since_ms: i64,
    },
    /// The newest plan limits each runtime reported. Answered with `Vec<RuntimeLimits>`.
    PlanLimits,
    /// Usage from the CLIs' logs on this Mac over the local days whose
    /// starts are given, the last ending at `until_ms`. Answered with
    /// `UsageSummary`.
    UsageSummary {
        day_starts_ms: Vec<i64>,
        until_ms: i64,
    },
    /// The start of the first 15 minutes with any usage, or the end of the
    /// first finished Crew run if that is older. Answered with
    /// `Option<i64>`.
    UsageFirst,
    /// Answered with `UsageLimitsView`. Refreshes live limits when they are stale.
    UsageLimits,
    /// Answered with [`LibraryIndexInfo`]: the library at one commit of `main`, from the cache when
    /// it is under an hour old and `refresh` is false, or when GitHub can't be reached. Fails with
    /// [`LIBRARY_UNREACHABLE`] with neither.
    LibraryIndex {
        #[serde(default)]
        refresh: bool,
    },
    /// Answered with [`LibraryContents`], every file checked against the index. Fails with
    /// "Couldn't download <name>, try again." when a file is missing, unsafe or doesn't match.
    LibraryItem {
        kind: LibraryKind,
        slug: String,
    },
    /// Answered with the new agent's id. crewd writes the library's name, role and instructions
    /// with the runtime, model and permission chosen here, and remembers where they came from.
    /// `bundled` takes a starter's text from Crew itself, without the network. Fails with
    /// [`LIBRARY_NAME_TAKEN`] and writes nothing when the name is taken.
    AddLibraryAgent {
        slug: String,
        #[serde(default)]
        name: Option<String>,
        runtime: Runtime,
        model: String,
        permission_mode: PermissionMode,
        #[serde(default)]
        bundled: bool,
        /// The hash the user previewed; a different one fails with [`LIBRARY_CHANGED`].
        hash: String,
    },
    /// Answered with `Vec<LibraryUpdate>`, from the saved index, without the network.
    LibraryUpdates,
    /// Answered with null. Replaces only the instructions. Refused when the user has edited them,
    /// unless `replace_edits`.
    ApplyLibraryUpdate {
        agent: AgentId,
        #[serde(default)]
        replace_edits: bool,
        /// [`LibraryUpdate::hash`] as shown; a different one fails with [`LIBRARY_CHANGED`].
        hash: String,
    },
    /// Answered with null. Hides the update until the library changes again.
    KeepLibraryVersion {
        agent: AgentId,
        /// [`LibraryUpdate::hash`] as shown; a different one fails with [`LIBRARY_CHANGED`].
        hash: String,
    },
    /// Answered with `Vec<InstalledSkill>` after a [`ServerMsg::LibrarySkillFile`] per file. Installs
    /// into each CLI's global skills folder, under `name` when given. Fails with
    /// [`LIBRARY_SKILL_EXISTS`] and writes nothing when a folder of that name is there, unless
    /// `replace` and Crew made it.
    InstallLibrarySkill {
        slug: String,
        runtimes: Vec<Runtime>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        replace: bool,
        /// The hash the user previewed; a different one fails with [`LIBRARY_CHANGED`].
        hash: String,
    },
    /// Answered with `Vec<SkillFolder>`: where a library skill installs for each CLI.
    LibrarySkillFolders,
    /// Answered with `Vec<TeamTemplateInfo>`: the three that come with Crew, then the ones added.
    TeamTemplates,
    /// Answered with the team's agents in order. Adds each member not in the crew yet, as its
    /// `members` choice says; a team from the library is remembered as a template. All or nothing.
    AddLibraryTeam {
        slug: String,
        #[serde(default)]
        members: Vec<MemberChoice>,
    },
    /// Answered with a `Vec<TeamMember>`, one per slug: the agent added from that slug, else one
    /// with the library's name, else none.
    ResolveTeam {
        agents: Vec<String>,
    },
    /// Answered with null; every client gets a [`ServerMsg::UsageLimitsChanged`].
    SetLiveLimits {
        on: bool,
    },
    ListRuns {
        status: Option<RunStatus>,
    },
    /// Answered with `Vec<StoredAgent>`. Deleted agents only come with
    /// `include_deleted`, for naming their past messages.
    ListAgents {
        #[serde(default)]
        include_deleted: bool,
    },
    /// Answered with `Vec<StoredProject>`.
    ListProjects,
    /// Answered with `Vec<StoredChannel>`.
    ListChannels {
        project: ProjectId,
    },
    /// Answered with `Vec<StoredThread>`.
    ListThreads {
        channel: ChannelId,
    },
    /// Sets what a new worktree of the project gets before its first run.
    UpdateProject {
        project: ProjectId,
        setup_command: Option<String>,
        copy_files: Vec<String>,
    },
    /// Answered with [`BuildFolders`].
    BuildFolders {
        project: ProjectId,
    },
    /// `None` goes back to cloning what Crew detects.
    SetBuildFolders {
        project: ProjectId,
        folders: Option<Vec<String>>,
    },
    /// Answered with [`ProjectChecks`].
    ProjectChecks {
        project: ProjectId,
    },
    /// `None` goes back to what Crew detects.
    SetProjectChecks {
        project: ProjectId,
        checks: Option<Vec<crew_core::checks::Check>>,
    },
    /// Runs `check` once on the project folder, as an agent would. Answered
    /// with a [`TriedCheck`].
    TryCheck {
        project: ProjectId,
        check: crew_core::checks::Check,
    },
    /// Stops a check while it runs, from Activity.
    StopCheck {
        thread: ThreadId,
        check: String,
    },
    /// Answered with [`Savings`]: what checks and smaller pictures kept out
    /// of agents' context between the two times.
    Savings {
        from_ms: i64,
        to_ms: i64,
    },
    /// Runs a suggestion's command in the project folder, after the person's
    /// click. Lines come as [`ServerMsg::InstallProgress`]; answered with an
    /// [`Installed`], also sent as [`ServerMsg::InstallDone`].
    InstallSuggestion {
        project: ProjectId,
        id: String,
        /// The command the person saw; crewd refuses if it would run another.
        command: Vec<String>,
    },
    /// Stops the project's install while it runs.
    StopInstall {
        project: ProjectId,
    },
    /// Puts back the files an install changed, and the check as it was.
    UndoInstall {
        project: ProjectId,
        id: String,
    },
    DismissSuggestion {
        project: ProjectId,
        id: String,
    },
    UndismissSuggestion {
        project: ProjectId,
        id: String,
    },
    /// Answered with the agent's [`crew_core::checks::AgentChecks`].
    AgentChecks {
        agent: AgentId,
    },
    SetAgentChecks {
        agent: AgentId,
        checks: crew_core::checks::AgentChecks,
    },
    /// Brings every dismissed suggestion of the project back.
    ClearDismissed {
        project: ProjectId,
    },
    /// Answered with [`ThreadChanges`]: the uncommitted changes of the
    /// thread, per repo. Empty if it has none.
    ThreadDiff {
        thread: ThreadId,
    },
    /// Commits the thread's changes in one repo, `None` being the only
    /// one. In a copy per thread that is everything in the repo's
    /// worktree; in place, only the files the thread's runs changed, on
    /// the repo's current branch. Answered with the sha. Nothing is pushed.
    Commit {
        thread: ThreadId,
        #[serde(default)]
        repo: Option<String>,
        message: String,
    },
    /// Drops the thread's changes in `repos`, all of them if `None`.
    ///
    /// In a copy per thread: removes each repo's worktree, changes
    /// included, and its branch unless the branch has commits beyond the
    /// worktree's base (with `delete_branch`, the branch goes even then).
    /// The thread folder goes once no repo is left.
    ///
    /// In place: puts back only the tracked files the thread's runs
    /// changed. Files git doesn't have are never touched.
    ///
    /// Refused while a run in the thread is live.
    Discard {
        thread: ThreadId,
        #[serde(default)]
        repos: Option<Vec<String>>,
        #[serde(default)]
        delete_branch: bool,
    },
    /// What restoring the worktree to before `run` would undo. Answered
    /// with `SinceCheckpoint`.
    RestorePreview {
        run: RunId,
    },
    /// Puts the thread's worktree back to before `run`. Refused while a
    /// run in the thread is live.
    RestoreRun {
        run: RunId,
    },
    /// Undoes the thread's last restore.
    UndoRestore {
        thread: ThreadId,
    },
    /// From crew-mcp: the agent of `run` hands work to `agent`. Answered
    /// with a text for the agent.
    Handoff {
        run: RunId,
        agent: String,
        brief: String,
    },
    /// From crew-mcp: the agent of `run` asks another project a question, or gives it work.
    /// Answered with a text for the agent.
    AskProject {
        run: RunId,
        /// Its name or folder.
        project: String,
        text: String,
        #[serde(default)]
        changes_files: bool,
        /// Only when the user named one.
        #[serde(default)]
        agent: Option<String>,
    },
    /// Allows or denies what an agent wants to ask another project.
    AnswerAsk {
        approval: ApprovalId,
        allow: bool,
        /// Questions from this project to that one need no card from now on.
        #[serde(default)]
        always: bool,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        agent: Option<AgentId>,
    },
    /// Asks again what got no answer.
    RetryAsk {
        ask: AskId,
    },
    /// Answered with a [`ProjectAsks`].
    ProjectAsks {
        project: ProjectId,
    },
    /// Off also forgets what was always allowed.
    SetAsksOn {
        project: ProjectId,
        on: bool,
    },
    ForgetAllowed {
        project: ProjectId,
        to: ProjectId,
    },
    SetAnswerer {
        project: ProjectId,
        agent: AgentId,
    },
    /// From crew-mcp: the agent of `run` calls `run_tests`, `run_build` or
    /// `run_check`. Answered with the text for the agent, a refusal included.
    RunCheck {
        run: RunId,
        tool: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        filter: Option<String>,
        #[serde(default)]
        package: Option<String>,
    },
    /// From crew-mcp: the agent of `run` looks at the picture at `path`, at
    /// its agent's size. Answered with a [`ViewedImage`].
    ViewImage {
        run: RunId,
        path: String,
        #[serde(default)]
        crop: Option<ImageCrop>,
    },
    /// From crew-mcp: the agent of `run` attaches the picture at `path`.
    AttachImage {
        run: RunId,
        path: String,
        caption: String,
    },
    /// Answered with the new job's `JobId`.
    CreateJob {
        job: NewJob,
    },
    UpdateJob {
        job: JobId,
        patch: JobPatch,
    },
    DeleteJob {
        job: JobId,
    },
    SetJobEnabled {
        job: JobId,
        enabled: bool,
    },
    RunJobNow {
        job: JobId,
    },
    /// Creates the job turned off and runs it once. Answered with its
    /// `JobId`.
    TestJob {
        job: NewJob,
    },
    /// From crew-mcp: the job run `run` reports whether it found
    /// something.
    Report {
        run: RunId,
        found: bool,
        #[serde(default)]
        summary: Option<String>,
    },
    /// From crew-mcp: the agent of `run` wants to use `tool`. Answered with
    /// a [`PermissionAnswer`] once someone decides.
    PermissionAsk {
        run: RunId,
        tool: String,
        input: serde_json::Value,
        /// Claude's id for the tool call, if it sent one.
        #[serde(default)]
        tool_use_id: Option<String>,
    },
    /// Answered with the pending `Vec<StoredApproval>`, for one thread or
    /// all of them.
    ListApprovals {
        thread: Option<ThreadId>,
    },
    /// Approves or declines a pending approval. `brief` replaces a
    /// handoff's brief.
    Decide {
        approval: ApprovalId,
        approve: bool,
        brief: Option<String>,
    },
    /// Asks the stopped call's agent in the thread to find another way,
    /// and closes the card.
    AskAnotherWay {
        approval: ApprovalId,
    },
    /// Lets `n` more handoffs run in the thread on their own.
    AllowMoreHandoffs {
        thread: ThreadId,
        n: u32,
    },
    /// Sets the thread's own handoff policy and budget. `None` falls back
    /// to the agent or channel.
    SetThreadHandoff {
        thread: ThreadId,
        policy: Option<HandoffPolicy>,
        budget: Option<u32>,
    },
    /// Sets the channel's handoff policy and budget. `None` falls back to
    /// the global default.
    SetChannelHandoff {
        channel: ChannelId,
        policy: Option<HandoffPolicy>,
        budget: Option<u32>,
    },
    /// Answered with `Vec<RuntimeInfo>`. Runs each CLI's `--version` and
    /// sign-in status command, and asks Codex for its models. If they take
    /// over a second, the answer says only which CLIs were found, and
    /// `ServerMsg::RuntimesChanged` follows with the rest.
    Runtimes,
    /// What `Runtimes` answers, plus whether each installed CLI has Crew's
    /// MCP server, read from its own `mcp list`. Only the Runtimes page
    /// asks, since that runs one more process per CLI.
    RuntimeConnections,
    /// Checks every installed CLI for updates now. Answered with
    /// `Vec<RuntimeInfo>`, which `RuntimesChanged` also carries.
    CheckUpdates,
    /// Runs the CLI's own updater once no run uses it. Answered with
    /// [`UpgradeAnswer`]; `UpgradeOutput` and `UpgradeDone` follow.
    UpgradeCli {
        runtime: Runtime,
    },
    /// The exact command Connect runs, or Disconnect without `scopes`,
    /// for the dialog to show. Answered with `Vec<String>`.
    ConnectCommand {
        runtime: Runtime,
        scopes: Option<ConnectScopes>,
    },
    /// Adds Crew's MCP server to the CLI's own config with its `mcp add`,
    /// replacing an old `crew` entry. Answered with `Vec<RuntimeInfo>`.
    ConnectCli {
        runtime: Runtime,
        scopes: ConnectScopes,
    },
    /// Removes it with the CLI's `mcp remove`. Answered like `ConnectCli`.
    DisconnectCli {
        runtime: Runtime,
    },
    /// The project's open pull requests as GitHub lists them, and the test
    /// command saved for it. Answered with [`PrsToTry`].
    PrsToTry {
        project: ProjectId,
    },
    /// Checks out the project's main branch in a folder of its own, merges
    /// `prs` into it in that order, then runs `command` there. Nothing is
    /// pushed. Replaces the project's earlier test build. Saves `command`
    /// for the project. Answered with null; [`ServerMsg::TestBuildChanged`]
    /// follows as it goes.
    StartTestBuild {
        project: ProjectId,
        prs: Vec<u64>,
        command: String,
    },
    /// Ends a live test build and everything its command started, and
    /// removes its folder. One that already ended is forgotten. Answered
    /// with null.
    StopTestBuild {
        project: ProjectId,
    },
    /// Answered with every project's `Vec<TestBuild>`.
    TestBuilds,
    /// What each worktree and review checkout under crewd's home takes on
    /// disk, largest first. Slow: every folder is measured. Answered with
    /// a `Vec<DiskEntry>`.
    DiskUsage,
    /// Frees disk under crewd's home. `BuildFolders` deletes the build
    /// folders inside `path`, which the next build makes again; `Folder`
    /// deletes a leftover folder no thread owns. Refused for a thread
    /// with a live run, and for a `Folder` some thread still owns.
    /// Answered with null.
    FreeDisk {
        path: PathBuf,
        what: FreeWhat,
    },
    /// The skills Claude Code and Codex can run in the project: answered
    /// with `Vec<SkillInfo>`, hidden ones included with `shown: false`.
    /// Skills are found once per project and kept; `force_reload` looks
    /// again. Codex ones are left out if Codex isn't installed or signed in.
    Skills {
        project: ProjectId,
        #[serde(default)]
        force_reload: bool,
    },
    /// Shows or hides a skill in the "/" menu. Answered with null. A
    /// project's own skill needs its `project`: hiding it there leaves a
    /// skill of that name in other projects alone.
    SetSkillShown {
        runtime: Runtime,
        source: SkillSource,
        name: String,
        shown: bool,
        #[serde(default)]
        project: Option<ProjectId>,
    },
    /// Answered first, then the session's last items as
    /// [`ServerMsg::TerminalEvent`]s, then new ones as they are written.
    /// After a [`ServerMsg::TerminalSessionReset`], send it again. Terminal
    /// sessions are read-only.
    SubscribeTerminal {
        session: String,
    },
    UnsubscribeTerminal {
        session: String,
    },
    /// Finds threads, channels, agents and files whose name holds `query`,
    /// ignoring case. Answered with [`SearchResults`]: each section best
    /// first, at most `limit` (1 to 200) long. `project` narrows it to one
    /// project; agents are found in any.
    Search {
        query: String,
        #[serde(default)]
        project: Option<ProjectId>,
        #[serde(default = "default_search_limit")]
        limit: u32,
    },
    /// Answered with a [`ProjectOverview`]. `light` skips looking at the
    /// folder: `root` and `setup_files` come back empty, for a client
    /// that keeps them from a full answer.
    ProjectOverview {
        project: ProjectId,
        #[serde(default)]
        light: bool,
    },
    /// Answered with an [`AgentProfile`]. Deleted agents have one too.
    AgentProfile {
        agent: AgentId,
    },
    /// Answered with null; every client gets a [`ServerMsg::ProjectChanged`].
    RenameProject {
        project: ProjectId,
        name: String,
    },
    /// Removes the project from Crew. It leaves the snapshot, search and
    /// overviews; its runs stay in the run history. Its folder, branches
    /// and worktrees stay on disk. Refused while one of its runs is live;
    /// queued ones are dropped and pending approvals closed, each with a
    /// note. Adding its folder again brings it back with its channels and
    /// threads. Answered with null; every client gets a
    /// [`ServerMsg::ProjectRemoved`].
    RemoveProject {
        project: ProjectId,
    },
    /// Pins the project to the top of the sidebar, or unpins it. Answered
    /// with null; every client gets a [`ServerMsg::ProjectChanged`].
    PinProject {
        project: ProjectId,
        pinned: bool,
    },
    /// Answered with one [`ThreadSummary`] per thread that isn't
    /// archived, in `project` or in every project, and only in
    /// `channels` when given. Counts come from the channel overviews'
    /// cache; a [`ServerMsg::ChannelOverviewStale`] follows for a channel
    /// whose counts were still being worked out.
    ThreadSummaries {
        #[serde(default)]
        project: Option<ProjectId>,
        #[serde(default)]
        channels: Option<Vec<ChannelId>>,
    },
}

fn default_search_limit() -> u32 {
    50
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ThreadState {
    #[default]
    Idle,
    NeedsYou,
    Working {
        agent: AgentId,
    },
    Queued {
        agent: AgentId,
    },
    Done,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchResults {
    /// Archived threads are left out. Title matches come first, then
    /// threads whose messages hold the query.
    pub threads: Vec<ThreadHit>,
    pub channels: Vec<ChannelId>,
    /// Deleted agents are left out.
    pub agents: Vec<AgentId>,
    /// From git: tracked files and new ones that aren't ignored, in each
    /// project root and each worktree of a thread that isn't archived. A
    /// file that is unchanged in a worktree comes once per project.
    pub files: Vec<FileHit>,
    /// How many matched in each section before `limit`.
    pub totals: SearchTotals,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchTotals {
    pub threads: u32,
    pub channels: u32,
    pub agents: u32,
    pub files: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadHit {
    pub thread: ThreadId,
    pub title: String,
    pub channel: ChannelId,
    #[serde(default)]
    pub state: ThreadState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileHit {
    pub project: ProjectId,
    /// The thread whose worktree holds it. `None` is the project root.
    pub thread: Option<ThreadId>,
    /// Relative to the root or worktree.
    pub path: String,
    /// It has uncommitted changes there, or is new.
    #[serde(default)]
    pub changed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectOverview {
    /// The project's own folder. When it no longer exists, only `exists`
    /// is set.
    pub root: RootInfo,
    pub worktrees: u32,
    /// One per channel, in sidebar order.
    pub channels: Vec<ChannelRow>,
    /// The 10 threads with the latest activity, archived ones left out.
    pub recent_threads: Vec<RecentThread>,
    /// Agents with runs in the project, most runs this week first.
    /// Deleted agents included.
    pub agents: Vec<AgentUse>,
    /// The project's `copy_files`, as found in its folder.
    pub setup_files: Vec<SetupFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelRow {
    pub channel: ChannelId,
    #[serde(default)]
    pub stats: ChannelStats,
    /// Change counts are still being worked out; a
    /// [`ServerMsg::ChannelOverviewStale`] follows once they are.
    #[serde(default)]
    pub counting: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentThread {
    pub thread: ThreadId,
    pub channel: ChannelId,
    /// Agents with runs there, in the order they first ran.
    #[serde(default)]
    pub agents: Vec<AgentId>,
    /// Unix milliseconds.
    #[serde(default)]
    pub last_activity_at: i64,
    #[serde(default)]
    pub state: ThreadState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUse {
    pub agent: AgentId,
    #[serde(default)]
    pub runs_week: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupFile {
    /// As set in `copy_files`, relative to the project folder.
    pub path: String,
    #[serde(default)]
    pub size: SetupFileSize,
    #[serde(default)]
    pub ignored: bool,
    /// Looks like it holds secrets, so it starts left out.
    #[serde(default)]
    pub looks_secret: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderInfo {
    /// Whether the path is a folder. When not, the rest stays empty.
    pub exists: bool,
    /// The folder to add: the repo's top folder when the path is a
    /// folder inside a repo, else the path itself.
    pub root: String,
    pub kind: ProjectKind,
    pub name_suggestion: String,
    /// For a repo: its checked out branch and where `origin` points.
    pub branch: Option<String>,
    pub remote: Option<String>,
    /// Files and folders git ignores at the top of each repo, which a
    /// copy per thread would miss.
    pub setup_files: Vec<SetupFile>,
    pub already_added: Option<ProjectId>,
}

/// `files` and `patch` cover every repo, paths relative to the project (or thread) folder, so a
/// client that knows one repo reads them as before. `repos` splits them per repo.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadChanges {
    pub files: Vec<FileChange>,
    pub patch: String,
    pub repos: Vec<RepoChanges>,
    /// Files the thread's runs changed outside any repo. Git can't show
    /// or undo them.
    pub outside_git: Vec<OutsideFile>,
    /// What the thread's branch holds since it was made: the files of
    /// its commits, paths as in `files`. Not what `files` lists: those
    /// aren't committed yet.
    pub committed: Vec<FileChange>,
    /// Set when these are a reviewed pull request's changes, by its
    /// number: the pull request's diff against its base.
    pub review: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoChanges {
    /// Relative to the project folder; empty when the project is the repo.
    pub repo: String,
    /// Where a commit lands.
    pub branch: Option<String>,
    /// Paths relative to the repo. The patch names them under the repo.
    pub diff: Diff,
    /// In place: files of `diff` the thread's runs didn't touch, changed
    /// outside this thread. Commit and discard leave them alone.
    pub outside_thread: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutsideFile {
    /// Relative to the project folder.
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SetupFileSize {
    #[default]
    Missing,
    File {
        bytes: u64,
    },
    Folder {
        files: u32,
    },
}

/// The answer to [`Request::AgentProfile`]. "Week" means the last 7
/// days, "last week" the 7 before.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentProfile {
    pub stats: AgentStats,
    /// Projects it has runs in, removed ones left out.
    pub projects: u32,
    /// Its 20 latest runs that started, newest first. Runs in removed
    /// projects stay here.
    pub recent_runs: Vec<RunRow>,
    /// Threads it has runs in that aren't archived, of projects that
    /// aren't removed, latest activity first.
    pub threads: Vec<ThreadId>,
}

/// Runs count once they started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentStats {
    /// Runs that ended this week or are working.
    pub runs_week: u32,
    pub runs_last_week: u32,
    /// Runs that ended this week, and those of them that ended `Done`.
    pub finished_week: u32,
    pub clean_week: u32,
    /// Average time of the runs that ended this week, in ms.
    pub avg_run_ms: i64,
    /// What this week's runs edited, by their tool calls.
    pub files_week: u32,
    pub added_week: u32,
    pub removed_week: u32,
    /// Handoffs this week from this agent, and to it.
    pub handoffs_sent_week: u32,
    pub handoffs_received_week: u32,
}

/// A project's settings for asking other projects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectAsks {
    pub on: bool,
    /// Asked without a card.
    pub allowed: Vec<ProjectId>,
    /// Who answers questions here, and who could.
    pub answerer: Option<AgentId>,
    pub agents: Vec<AgentId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRow {
    pub run: StoredRun,
    /// How long it ran, or has run so far.
    #[serde(default)]
    pub ms: i64,
    /// What its edit and write calls touched. All zero for a run that
    /// only answered.
    #[serde(default)]
    pub files: u32,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub removed: u32,
    #[serde(default)]
    pub waiting: bool,
    /// For a run in a removed project, where it ran, which clients no
    /// longer know. `None` otherwise.
    #[serde(default)]
    pub removed_project: Option<RunPlace>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunPlace {
    pub project: String,
    pub channel: String,
    pub thread_title: String,
}

/// Run in their own terminal; Crew only reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalSession {
    pub id: String,
    pub project: ProjectId,
    pub cwd: String,
    /// The first line of the first prompt, at most 80 characters. Empty
    /// until there is one.
    pub title: String,
    /// Unix milliseconds.
    pub started_at: i64,
    /// Unix milliseconds of the last write to its file.
    pub last_active_at: i64,
    pub live: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelOverview {
    pub stats: ChannelStats,
    /// One per thread of the channel, archived ones included, oldest first.
    pub threads: Vec<ThreadSummary>,
}

/// Numbers for a channel's header. Archived threads don't count. "Week"
/// means the last 7 days.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelStats {
    pub threads: u32,
    pub threads_week: u32,
    pub active: u32,
    pub needs_you: u32,
    /// Time of runs that ended this week or are working, in ms.
    pub agent_ms_week: i64,
    pub runs_week: u32,
    /// Changes of threads active this week.
    pub files_week: u32,
    pub added_week: u32,
    pub removed_week: u32,
}

/// `files`, `added` and `removed` are the thread's whole work: its
/// worktree against the base it started from, commits included. Review
/// changes (`ThreadDiff`) shows only what isn't committed yet, so after a
/// commit the card still counts files that Review changes no longer lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub thread: ThreadId,
    /// Messages from you and agents. System notes don't count.
    #[serde(default)]
    pub messages: u32,
    /// One per run, oldest first.
    #[serde(default)]
    pub runs: Vec<RunBar>,
    #[serde(default)]
    pub handoffs: u32,
    /// Agents with runs here, in the order they first ran.
    #[serde(default)]
    pub participants: Vec<AgentId>,
    /// Plain text, at most 240 characters: the pending ask, else the
    /// latest agent reply, else your first message.
    #[serde(default)]
    pub excerpt: String,
    /// Unix milliseconds.
    #[serde(default)]
    pub last_activity_at: i64,
    #[serde(default)]
    pub worktree: WorktreeState,
    /// Files changed against the worktree's base, commits included.
    #[serde(default)]
    pub files: u32,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub removed: u32,
    /// Time of all its runs, live ones so far, in ms.
    #[serde(default)]
    pub agent_ms: i64,
    /// The counts are still being worked out: `files`, `added` and
    /// `removed` are their last known values, or zeros.
    #[serde(default)]
    pub counting: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunBar {
    pub status: RunStatus,
    /// How long it ran, or has run so far. 0 if it never started.
    pub ms: i64,
}

/// Where a thread's worktree stands. A worktree whose folder is gone, or
/// that git can't read, is `Clean`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorktreeState {
    #[default]
    None,
    Clean,
    Committed,
    Uncommitted {
        files: u32,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GhStatus {
    /// Not looked at yet.
    #[default]
    Unknown,
    Ready,
    Missing,
    SignedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSettings {
    /// A thread is cleaned up by itself once its pull request is merged.
    pub auto_cleanup: bool,
}

impl Default for PrSettings {
    fn default() -> Self {
        Self { auto_cleanup: true }
    }
}

/// Plan limits for Claude Code, then Codex. `live` is the Live plan limits setting.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsView {
    pub live: bool,
    pub providers: Vec<ProviderLimits>,
}

/// What a runtime last said about its plan's limits, and when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeLimits {
    pub runtime: Runtime,
    pub windows: Vec<PlanWindow>,
    pub at_ms: i64,
}

impl RuntimeLimits {
    /// Reports can be sparse: a window they leave out keeps its last value.
    pub fn merge(&mut self, windows: Vec<PlanWindow>, at_ms: i64) {
        for w in windows {
            match self.windows.iter_mut().find(|old| old.minutes == w.minutes) {
                Some(old) => *old = w,
                None => self.windows.push(w),
            }
        }
        self.windows.sort_by_key(|w| w.minutes);
        self.at_ms = at_ms;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSnapshot {
    #[serde(default)]
    pub prs: Vec<ThreadPr>,
    #[serde(default)]
    pub pr_settings: PrSettings,
    #[serde(default)]
    pub gh: GhStatus,
    /// Whether AI tools may control Crew through its MCP server. Not
    /// about pull requests: it rides here to keep the snapshot small.
    #[serde(default)]
    pub control: bool,
    #[serde(default)]
    pub reviews: Vec<ThreadReview>,
    #[serde(default)]
    pub drafts: Vec<ReviewDraft>,
    #[serde(default)]
    pub verdicts: Vec<ReviewVerdictDraft>,
    #[serde(default)]
    pub ai_approval: bool,
}

/// The thread that opened a reviewed PR, where its findings go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingsTarget {
    pub thread: ThreadId,
    pub agent: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrLookup {
    /// The repo it is in, relative to the project folder; empty when the
    /// project is the repo.
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub author: String,
    /// open, merged or closed.
    pub state: String,
    pub draft: bool,
    pub base: String,
    pub head_ref: String,
    pub changed_files: u32,
    pub additions: u32,
    pub deletions: u32,
    /// Its checks in a line, `3 passed · 1 failed`; empty with none.
    pub checks: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum PrAction {
    /// Merges it, or with `auto` once its checks pass and its reviews
    /// are in. `head` is the commit you looked at: GitHub refuses if the
    /// branch moved since.
    Merge {
        method: MergeMethod,
        #[serde(default)]
        auto: bool,
        #[serde(default)]
        head: String,
    },
    UpdateBranch {
        #[serde(default)]
        rebase: bool,
    },
    Ready,
    Draft,
    /// Leaves a review. Requesting changes and commenting need `body`.
    Review {
        verdict: ReviewVerdict,
        #[serde(default)]
        body: String,
    },
    Comment {
        body: String,
    },
    RerunFailed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    #[default]
    Squash,
    Merge,
    Rebase,
}

/// The answer to [`Request::PrDetails`]: a pull request as GitHub has
/// it. Times are Unix ms.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrDetails {
    pub number: u64,
    pub url: String,
    pub title: String,
    /// `open`, `merged` or `closed`.
    pub state: String,
    pub draft: bool,
    pub author: String,
    pub base: String,
    pub head: String,
    pub body: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub merged_at: Option<i64>,
    pub merged_by: Option<String>,
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
    /// Oldest first.
    pub commits: Vec<PrCommit>,
    pub checks: Vec<PrCheck>,
    /// Each reviewer's latest review.
    pub reviews: Vec<PrReview>,
    /// Who was asked for a review and hasn't given one.
    pub review_requests: Vec<String>,
    /// What the reviews add up to, where the repo asks for reviews.
    pub review_decision: Option<ReviewDecision>,
    pub mergeable: Mergeable,
    /// GitHub's own word for whether it can merge: `CLEAN`, `UNSTABLE`,
    /// `BLOCKED`, `BEHIND`, `DIRTY`, `DRAFT`, `HAS_HOOKS` or `UNKNOWN`.
    pub merge_state: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub milestone: Option<String>,
    /// Oldest first.
    pub comments: Vec<PrComment>,
    /// When crewd read this.
    pub fetched_at: i64,
    /// The login of who is signed in to `gh`: GitHub lets nobody
    /// approve their own pull request. Empty when crewd couldn't tell.
    pub viewer: String,
    /// The head commit, to merge exactly what was looked at.
    pub head_sha: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrCommit {
    pub sha: String,
    /// The first line of its message.
    pub headline: String,
    pub at: i64,
}

/// A CI check or a commit status of a pull request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrCheck {
    pub name: String,
    /// The workflow it belongs to, if it is a workflow's job.
    pub workflow: String,
    pub state: CheckState,
    /// Its page on GitHub.
    pub url: String,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SuggestedMessage {
    /// Empty when the thread's worktree is the repo.
    pub repo: String,
    /// A subject, then a blank line and a body if there is one.
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SuggestedPr {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Passed,
    Failed,
    Running,
    /// Waiting to start.
    #[default]
    Queued,
    Cancelled,
    Skipped,
    /// Ended without passing or failing.
    Neutral,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrReview {
    pub author: String,
    pub state: ReviewState,
    pub body: String,
    pub at: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    #[default]
    Commented,
    Dismissed,
    /// Started and not sent yet.
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// Whether a pull request merges without conflicts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mergeable {
    Yes,
    Conflicts,
    /// GitHub hasn't worked it out yet.
    #[default]
    Unknown,
}

/// A comment thread on lines of a pull request's diff, as GitHub keeps
/// it. The answer to [`Request::PrThreads`] is a list of these.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrThread {
    pub id: String,
    pub path: String,
    /// The line it is on; when outdated, the line it was on. None when
    /// GitHub knows no line.
    pub line: Option<u32>,
    pub side: Side,
    /// The code it is on changed since.
    pub outdated: bool,
    pub resolved: bool,
    /// Oldest first.
    pub comments: Vec<PrComment>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrComment {
    /// GitHub's id, when known.
    pub id: String,
    pub author: String,
    pub body: String,
    pub at: i64,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanUpAnswer {
    /// What would be lost, when nothing was removed because of it.
    #[serde(default)]
    pub blocked: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrsToTry {
    pub prs: Vec<PrToTry>,
    /// The project's saved test command; empty when none was saved.
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrToTry {
    pub number: u64,
    pub title: String,
    pub draft: bool,
    /// `None` without checks.
    pub ci: Option<CheckState>,
    pub review: Option<ReviewDecision>,
    /// The Crew thread that opened it.
    pub thread: Option<ThreadId>,
    #[serde(default)]
    pub from_fork: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestBuild {
    pub project: ProjectId,
    pub base: String,
    pub prs: Vec<TestBuildPr>,
    pub command: String,
    pub folder: PathBuf,
    pub state: TestBuildState,
    pub steps: Vec<TestBuildStep>,
    /// The command's last lines of output.
    pub output: Vec<String>,
    /// Unix ms.
    pub started_at: i64,
    pub clash: Option<Clash>,
    /// Why it failed before the command ran, or how the command ended.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestBuildPr {
    pub number: u64,
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestBuildState {
    Building,
    Running,
    /// The command exited 0.
    Passed,
    Clashed,
    Failed,
    Stopped,
}

impl TestBuildState {
    pub fn is_live(self) -> bool {
        matches!(self, TestBuildState::Building | TestBuildState::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestBuildStep {
    pub text: String,
    pub state: StepState,
    /// Unix ms.
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Working,
    Done,
    Failed,
}

/// Paths relative to the project folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildFolders {
    pub detected: Vec<String>,
    /// `None` while the project clones what Crew detects.
    pub chosen: Option<Vec<String>>,
}

/// An area of a picture, in pixels of the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageCrop {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckedFile {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedImage {
    /// `image/jpeg` or `image/png`.
    pub mime: String,
    /// Base64.
    pub data: String,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
}

/// A project's checks: the stored ones, or what detection finds until the
/// person accepts or edits them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectChecks {
    pub checks: Vec<crew_core::checks::Check>,
    /// The person accepted or edited them.
    pub stored: bool,
    /// Suggestions not dismissed.
    pub suggestions: Vec<crew_core::checks::Suggestion>,
    #[serde(default)]
    pub dismissed: Vec<String>,
    /// What changed since the stored checks, when the manifests did.
    #[serde(default)]
    pub changes: Vec<CheckChange>,
    /// The newest run of each check.
    #[serde(default)]
    pub last_runs: Vec<crew_core::checks::CheckRun>,
    /// The last seven days.
    #[serde(default)]
    pub week: crew_core::store::CheckSavings,
    /// What detection finds now, for applying `changes`.
    #[serde(default)]
    pub detected: Vec<crew_core::checks::Check>,
    /// Scripts that look like servers, which stay off.
    #[serde(default)]
    pub servers: Vec<crew_core::checks::Server>,
    /// The manifest the checks came from, such as `package.json`.
    #[serde(default)]
    pub manifest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckChange {
    Added {
        check: crew_core::checks::Check,
    },
    Removed {
        id: String,
    },
    RunnerChanged {
        id: String,
        from: crew_core::checks::Runner,
        to: crew_core::checks::Runner,
    },
}

impl From<crew_core::checks::Change> for CheckChange {
    fn from(c: crew_core::checks::Change) -> Self {
        use crew_core::checks::Change;
        match c {
            Change::Added(check) => CheckChange::Added { check },
            Change::Removed(id) => CheckChange::Removed { id },
            Change::RunnerChanged { id, from, to } => CheckChange::RunnerChanged { id, from, to },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriedCheck {
    /// What an agent would get back.
    pub text: String,
    pub passed: bool,
    pub secs: u64,
    pub log_lines: u64,
    pub reading: crew_core::checks::Reading,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Savings {
    pub totals: crew_core::store::CheckSavings,
    pub by_project: Vec<crew_core::store::ProjectSaved>,
    pub by_check: Vec<crew_core::store::CheckSaved>,
    /// A suggestion that would save more, for the project that saves most.
    #[serde(default)]
    pub hint: Option<SavingsHint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavingsHint {
    pub project: ProjectId,
    pub text: String,
}

/// How an install went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub ok: bool,
    /// Files it changed that were clean before, relative to the project.
    pub changed: Vec<String>,
    /// How the check reads now; `None` when the install failed.
    pub reading_after: Option<crew_core::checks::Reading>,
    /// The check's one try after a good install.
    pub tried: Option<TriedCheck>,
    /// Why it failed, such as "pnpm exited with code 1".
    pub error: Option<String>,
}

/// One folder in [`Request::DiskUsage`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskEntry {
    pub path: PathBuf,
    pub kind: DiskKind,
    /// The project's name, or the folder's parent's name for a leftover.
    pub project: String,
    #[serde(default)]
    pub thread: Option<ThreadId>,
    /// The thread's title, or the folder's name for a leftover.
    pub title: String,
    pub state: DiskState,
    /// Everything in the folder. A cloned build folder counts in full,
    /// though it shares blocks with the one it was cloned from.
    pub bytes: u64,
    /// The build folders inside, such as `target` and `node_modules`.
    pub build_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskKind {
    Worktree,
    Review,
    /// A folder no thread owns any more.
    Leftover,
    /// Where PRs were tried together.
    TestBuild,
    /// A thread's scratch folder: its runs' `TMPDIR`.
    Scratch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskState {
    /// A run is live in the thread.
    Working,
    Active,
    Archived,
    Leftover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreeWhat {
    BuildFolders,
    Folder,
}

/// One agent CLI crewd can find. The answer to [`Request::Runtimes`] is a
/// `Vec` of these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub runtime: Runtime,
    pub installed: bool,
    /// As the CLI reports it, such as `2.1.0`.
    pub version: Option<String>,
    /// From the CLI's own status command. `None` if it has none or it
    /// couldn't tell.
    pub signed_in: Option<bool>,
    pub path: Option<String>,
    /// Models an agent of this runtime can use. Fixed for Claude Code,
    /// asked of the CLI for Codex. Empty if unknown.
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    /// `None` until the first check.
    #[serde(default)]
    pub update: Option<UpdateState>,
    /// When it was last checked for updates, in Unix ms.
    #[serde(default)]
    pub checked_at: Option<i64>,
    #[serde(default)]
    pub crew_mcp: CrewMcp,
    #[serde(default)]
    pub install_url: String,
    /// Whether the CLI can check for updates without installing one.
    #[serde(default)]
    pub checks_updates: bool,
    /// The CLI's command name, such as `agy`.
    #[serde(default)]
    pub cli: String,
    /// What Upgrade runs, as shown.
    #[serde(default)]
    pub upgrade_command: Vec<String>,
}

impl RuntimeInfo {
    /// Not found, with nothing known yet.
    pub fn missing(runtime: Runtime) -> Self {
        RuntimeInfo {
            runtime,
            installed: false,
            version: None,
            signed_in: None,
            path: None,
            models: Vec::new(),
            update: None,
            checked_at: None,
            crew_mcp: CrewMcp::Unknown,
            install_url: String::new(),
            checks_updates: false,
            cli: String::new(),
            upgrade_command: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateState {
    UpToDate,
    Available {
        to: Option<String>,
    },
    /// Offline, or the CLI has no way to check without installing.
    CouldntCheck,
}

/// Which of Crew's control tools a connected CLI gets. Window control is
/// off unless asked for, and still needs AI control on in Crew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectScopes {
    pub read: bool,
    pub work: bool,
    pub window: bool,
}

impl Default for ConnectScopes {
    fn default() -> Self {
        ConnectScopes {
            read: true,
            work: true,
            window: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum UpgradeAnswer {
    UpgradeStarted,
    /// The agents whose runs it waits for.
    UpgradeQueued {
        waiting_on: Vec<String>,
    },
    AlreadyPending,
}

/// Whether the CLI's own config has Crew's MCP server, from `<cli> mcp list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewMcp {
    #[default]
    Unknown,
    NotConnected,
    Connected,
    /// A `crew` entry whose command is missing or isn't this app's.
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    Project,
    Global,
    Plugin(String),
}

impl SkillSource {
    /// `project`, `global` or `plugin:<name>`, as in a skill's key.
    pub fn key(&self) -> String {
        match self {
            SkillSource::Project => "project".into(),
            SkillSource::Global => "global".into(),
            SkillSource::Plugin(name) => format!("plugin:{name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub runtime: Runtime,
    pub name: String,
    /// Empty if the skill file has none or can't be read.
    pub description: String,
    pub source: SkillSource,
    pub path: String,
    pub shown: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServerInfo {
    /// As in tool names: `mcp__<name>__<tool>`.
    pub name: String,
    pub source: McpSource,
    #[serde(default)]
    pub tools_hint: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSource {
    Project,
    User,
    /// The plugin's id.
    Plugin(String),
    Connector,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillRef {
    pub runtime: Runtime,
    pub name: String,
    /// The skill's file. Codex needs it to load the skill.
    #[serde(default)]
    pub path: String,
    /// The agent to run it, which must use `runtime`. The agents the
    /// message mentions are then not called. Without it, the agents the
    /// message calls run it.
    #[serde(default)]
    pub agent: Option<AgentId>,
}

/// Key of the "Show in /" setting of a skill: `{runtime}:{source}:{name}`
/// with the source as `global` or `plugin:<name>`, or as
/// `project:<project id>` for a project's own skill, whose setting is
/// that project's alone.
pub fn skill_key(
    runtime: &Runtime,
    source: &SkillSource,
    name: &str,
    project: ProjectId,
) -> String {
    let runtime = match runtime {
        Runtime::ClaudeCode => "claude_code",
        Runtime::Codex => "codex",
        Runtime::Grok => "grok",
        Runtime::Gemini => "gemini",
    };
    match source {
        SkillSource::Project => format!("{runtime}:project:{project}:{name}"),
        _ => format!("{runtime}:{}:{name}", source.key()),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// What the agent's `model` is set to.
    pub id: String,
    pub label: String,
}

/// The model a new Codex agent starts on: the first Luna model, the
/// cheapest, else the first listed.
pub fn default_codex_model(models: &[ModelInfo]) -> Option<&ModelInfo> {
    models
        .iter()
        .find(|m| m.id.contains("luna"))
        .or(models.first())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionAnswer {
    pub allow: bool,
    /// Why it was denied, shown to the agent.
    pub message: Option<String>,
}

pub const SNAPSHOT_JOB_RUNS: u32 = 24;

/// What a snapshot carries about jobs' past runs, which the last hour of
/// runs would leave out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobHistory {
    /// Each job's last [`SNAPSHOT_JOB_RUNS`] runs, newest first.
    pub job_runs: Vec<StoredRun>,
    pub job_notes: Vec<StoredMessage>,
}

pub use crew_library::{IndexEntry, IndexFile, Kind as LibraryKind};

pub const LIBRARY_UNREACHABLE: &str = "Can't reach the library.";

pub const LIBRARY_NAME_TAKEN: &str = "An agent with that name already exists.";
pub const LIBRARY_CHANGED: &str = "The library changed. Have another look.";
pub const LIBRARY_SKILL_EXISTS: &str = "A skill with that name is already installed.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstalledSkill {
    pub runtime: Runtime,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillFolder {
    pub runtime: Runtime,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamTemplateInfo {
    pub slug: String,
    pub name: String,
    pub description: String,
    /// Library agent slugs.
    pub agents: Vec<String>,
    /// Comes with Crew.
    pub builtin: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberChoice {
    pub slug: String,
    /// The hash the user previewed; a different one fails with [`LIBRARY_CHANGED`].
    pub hash: String,
    pub runtime: Runtime,
    pub model: String,
    pub permission_mode: PermissionMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamMember {
    pub slug: String,
    /// The library's name for it.
    pub name: String,
    pub agent: Option<AgentId>,
    /// The CLI the library suggests for it.
    #[serde(default)]
    pub runtime: Option<crew_library::SuggestedRuntime>,
}

pub const LIBRARY_EDITS_WOULD_BE_REPLACED: &str = "Your edits would be replaced.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryUpdate {
    pub agent: AgentId,
    pub slug: String,
    /// The library version this update shows.
    pub hash: String,
    /// The agent's name now.
    pub name: String,
    /// The instructions differ from what was added.
    pub edited: bool,
    pub added_at_ms: i64,
    /// What was added.
    pub old_text: String,
    /// What the library has now.
    pub new_text: String,
    /// The agent's instructions now.
    pub mine_text: String,
    pub old_tokens: u32,
    pub new_tokens: u32,
}

pub fn library_download_failed(name: &str) -> String {
    format!("Couldn't download {name}, try again.")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryFileText {
    /// Relative to `library/`.
    pub path: String,
    pub text: String,
    /// Worked out from the file itself, never taken from the index.
    pub runs_code: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryContents {
    pub entry: IndexEntry,
    pub files: Vec<LibraryFileText>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryIndexInfo {
    pub commit: String,
    pub fetched_at_ms: i64,
    /// Fetching failed and this is the saved copy.
    pub from_cache: bool,
    /// Without the items that need a newer Crew.
    pub items: Vec<IndexEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Response {
        id: u64,
        result: Result<serde_json::Value, String>,
    },
    /// The files of agents with a newer library version are downloaded: `LibraryUpdates` may
    /// list more now.
    LibraryUpdatesReady,
    /// Only to the connection installing the skill: file `index` of `total` was written.
    LibrarySkillFile {
        slug: String,
        path: String,
        index: u32,
        total: u32,
    },
    /// Something a run did, with its sequence number in that run.
    Event {
        thread: ThreadId,
        run: RunId,
        seq: u64,
        event: Event,
    },
    RunStatus {
        thread: ThreadId,
        run: RunId,
        status: RunStatus,
        details: Box<StoredRun>,
    },
    Message {
        thread: ThreadId,
        message: StoredMessage,
    },
    /// A message you took back.
    MessageRemoved {
        thread: ThreadId,
        message: MessageId,
    },
    /// A queued run that went with a message you took back.
    RunRemoved {
        thread: ThreadId,
        run: RunId,
    },
    Approval {
        thread: ThreadId,
        approval: StoredApproval,
    },
    /// Sent to both its threads: what an agent asked another project, as it is now.
    Ask {
        ask: Box<StoredAsk>,
    },
    /// Follows a change to one of the project's asking settings.
    ProjectAsksChanged {
        project: ProjectId,
        asks: ProjectAsks,
    },
    /// Everything a `SubscribeAll` client starts from. Agents include
    /// deleted ones, so past messages can name them. Runs are those queued
    /// or working, those that ended in the last hour, and those a pending
    /// approval points to. Approvals are the pending ones.
    Snapshot {
        projects: Vec<StoredProject>,
        channels: Vec<StoredChannel>,
        threads: Vec<StoredThread>,
        agents: Vec<StoredAgent>,
        runs: Vec<StoredRun>,
        approvals: Vec<StoredApproval>,
        /// Terminal sessions in the projects written to in the last 14
        /// days, most recent first.
        #[serde(default)]
        terminal_sessions: Vec<TerminalSession>,
        #[serde(default)]
        limits: Limits,
        #[serde(default)]
        titles: TitleSettings,
        #[serde(default)]
        agent_priority: AgentPriority,
        #[serde(default)]
        jobs: Vec<StoredJob>,
        /// Pull requests, as the `prs`, `pr_settings` and `gh` fields.
        /// Boxed to keep messages small.
        #[serde(flatten)]
        pulls: Box<PrSnapshot>,
        /// Jobs' recent runs and crewd's notes about them, as the
        /// `job_runs` and `job_notes` fields. Boxed to keep messages small.
        #[serde(flatten)]
        job_history: Box<JobHistory>,
    },
    JobChanged {
        job: Box<StoredJob>,
    },
    JobRemoved {
        job: JobId,
    },
    LimitsChanged {
        limits: Limits,
    },
    PlanLimitsChanged {
        limits: RuntimeLimits,
    },
    UsageLimitsChanged {
        limits: UsageLimitsView,
    },
    /// New usage was read. `scan` is empty once a first scan ends.
    UsageChanged {
        scan: Vec<ScanProgress>,
    },
    TestBuildChanged {
        build: Box<TestBuild>,
    },
    TestBuildGone {
        project: ProjectId,
    },
    /// A line of a suggestion's install, as it prints it.
    InstallProgress {
        project: ProjectId,
        id: String,
        line: String,
    },
    InstallDone {
        project: ProjectId,
        id: String,
        installed: Box<Installed>,
    },
    TitleSettingsChanged {
        titles: TitleSettings,
    },
    AgentPriorityChanged {
        priority: AgentPriority,
    },
    /// A thread's pull request was found or changed, or what it left on
    /// disk was cleaned up.
    ThreadPrChanged {
        pr: Box<ThreadPr>,
    },
    PrSettingsChanged {
        settings: PrSettings,
    },
    /// Whether AI tools may control Crew through its MCP server changed.
    ControlChanged {
        on: bool,
    },
    /// What a review thread reviews was saved or changed.
    ThreadReviewChanged {
        review: Box<ThreadReview>,
    },
    /// A review thread's drafts, verdict and summary as they are now.
    DraftsChanged {
        thread: ThreadId,
        drafts: Vec<ReviewDraft>,
        verdict: Option<ReviewVerdictDraft>,
    },
    /// Whether AI may approve review drafts changed.
    AiApprovalChanged {
        on: bool,
    },
    GhStatusChanged {
        status: GhStatus,
    },
    TerminalSessionChanged {
        session: TerminalSession,
    },
    /// A terminal session's file was deleted, or it was not used for 14
    /// days.
    TerminalSessionRemoved {
        id: String,
    },
    /// A subscribed terminal session's file was cut short or replaced.
    /// Drop its items and send `SubscribeTerminal` again for the new ones.
    TerminalSessionReset {
        session: String,
    },
    /// One item of a subscribed terminal session, with its sequence number
    /// in that session.
    TerminalEvent {
        session: String,
        seq: u64,
        item: TranscriptItem,
    },
    ProjectChanged {
        project: StoredProject,
    },
    /// A project was removed from Crew: drop it with its channels and
    /// threads.
    ProjectRemoved {
        project: ProjectId,
    },
    ChannelChanged {
        channel: StoredChannel,
    },
    /// Gone from the sidebar, the project page's channels and the palette.
    ChannelArchived {
        channel: StoredChannel,
    },
    ChannelRestored {
        channel: StoredChannel,
    },
    ThreadCreated {
        channel: ChannelId,
        thread: StoredThread,
    },
    /// A thread was renamed, got a generated title or its settings
    /// changed.
    ThreadChanged {
        thread: StoredThread,
    },
    /// Change counts in the channel's overview were worked out or may
    /// have changed: ask for it again if it is shown.
    ChannelOverviewStale {
        channel: ChannelId,
    },
    /// An agent was created, changed or deleted. Deleted agents have
    /// `deleted_at` set.
    AgentChanged {
        agent: StoredAgent,
    },
    /// What crewd found about the agent CLIs, once a slow `Runtimes`
    /// check finished after its early answer.
    RuntimesChanged {
        runtimes: Vec<RuntimeInfo>,
    },
    /// A line the CLI's updater printed, on stdout or stderr.
    UpgradeOutput {
        runtime: Runtime,
        line: String,
    },
    /// The upgrade ended. `version` is what `--version` says after it.
    UpgradeDone {
        runtime: Runtime,
        ok: bool,
        version: Option<String>,
    },
    /// This connection fell behind and missed notifications. crewd closes
    /// it next; connect and subscribe again to catch up.
    Resync,
}

pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, v: &T) -> io::Result<()> {
    let body = serde_json::to_vec(v)?;
    let len = u32::try_from(body.len())
        .ok()
        .filter(|len| *len <= MAX_FRAME)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame is too large"))?;
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(&body).await?;
    w.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
) -> io::Result<Option<T>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < len.len() {
        let n = r.read(&mut len[got..]).await?;
        if n == 0 {
            if got == 0 {
                return Ok(None);
            }
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        got += n;
    }
    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes is over the {MAX_FRAME} byte limit"),
        ));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_keeps_the_windows_it_does_not_carry() {
        let w = |minutes, used| PlanWindow {
            minutes,
            used_percent: used,
            resets_at_ms: None,
        };
        let mut limits = RuntimeLimits {
            runtime: Runtime::Codex,
            windows: vec![w(300, 3), w(10080, 46)],
            at_ms: 1,
        };
        limits.merge(vec![w(300, 9)], 2);
        assert_eq!(limits.windows, [w(300, 9), w(10080, 46)]);
        assert_eq!(limits.at_ms, 2);
        limits.merge(vec![w(60, 1)], 3);
        assert_eq!(limits.windows, [w(60, 1), w(300, 9), w(10080, 46)]);
    }

    #[tokio::test]
    async fn frame_round_trip() {
        let msgs = vec![
            ClientMsg::Request {
                id: 1,
                req: Request::Hello {
                    version: PROTO_VERSION,
                },
            },
            ClientMsg::Request {
                id: 2,
                req: Request::StopAll,
            },
            ClientMsg::Request {
                id: 3,
                req: Request::ListRuns {
                    status: Some(RunStatus::Working),
                },
            },
            ClientMsg::Request {
                id: 4,
                req: Request::Handoff {
                    run: RunId::new(),
                    agent: "Sentinel".into(),
                    brief: "check the edit".into(),
                },
            },
            ClientMsg::Request {
                id: 5,
                req: Request::PermissionAsk {
                    run: RunId::new(),
                    tool: "Bash".into(),
                    input: serde_json::json!({ "command": "touch x.txt" }),
                    tool_use_id: Some("toolu_1".into()),
                },
            },
        ];
        let mut buf: Vec<u8> = Vec::new();
        for m in &msgs {
            write_frame(&mut buf, m).await.unwrap();
        }
        let first_len = u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize;
        let first: serde_json::Value = serde_json::from_slice(&buf[4..4 + first_len]).unwrap();
        assert_eq!(first["type"], "request");

        let mut r = buf.as_slice();
        for m in &msgs {
            let got: ClientMsg = read_frame(&mut r).await.unwrap().unwrap();
            assert_eq!(&got, m);
        }
        assert!(read_frame::<_, ClientMsg>(&mut r).await.unwrap().is_none());

        let reply = ServerMsg::Response {
            id: 9,
            result: Err("nope".into()),
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &reply).await.unwrap();
        let got: ServerMsg = read_frame(&mut buf.as_slice()).await.unwrap().unwrap();
        assert_eq!(got, reply);
    }

    #[test]
    fn channel_messages_round_trip() {
        let msgs = vec![
            ClientMsg::Request {
                id: 1,
                req: Request::ArchiveThread {
                    thread: ThreadId::new(),
                    archived: true,
                },
            },
            ClientMsg::Request {
                id: 2,
                req: Request::UpdateChannel {
                    channel: ChannelId::new(),
                    name: "bugs".into(),
                    description: "Things that broke".into(),
                },
            },
            ClientMsg::Request {
                id: 3,
                req: Request::ChannelOverview {
                    channel: ChannelId::new(),
                },
            },
            ClientMsg::Request {
                id: 4,
                req: Request::Discard {
                    thread: ThreadId::new(),
                    repos: Some(vec!["api".into()]),
                    delete_branch: true,
                },
            },
            ClientMsg::Request {
                id: 5,
                req: Request::ArchiveChannel {
                    channel: ChannelId::new(),
                    stop_runs: true,
                },
            },
            ClientMsg::Request {
                id: 6,
                req: Request::RestoreChannel {
                    channel: ChannelId::new(),
                },
            },
        ];
        for msg in msgs {
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), msg);
        }
        // Leaving `stop_runs` out never stops a run.
        let channel = ChannelId::new();
        let json = format!(r#"{{"type":"archive_channel","channel":"{channel}"}}"#);
        assert_eq!(
            serde_json::from_str::<Request>(&json).unwrap(),
            Request::ArchiveChannel {
                channel,
                stop_runs: false
            }
        );
        // An older client's discard keeps the branch rule it knew.
        let thread = ThreadId::new();
        let json = format!(r#"{{"type":"discard","thread":"{thread}"}}"#);
        assert_eq!(
            serde_json::from_str::<Request>(&json).unwrap(),
            Request::Discard {
                thread,
                repos: None,
                delete_branch: false
            }
        );
        let overview = ChannelOverview {
            stats: ChannelStats {
                threads: 2,
                ..ChannelStats::default()
            },
            threads: vec![ThreadSummary {
                thread,
                messages: 3,
                runs: vec![RunBar {
                    status: RunStatus::Done,
                    ms: 1200,
                }],
                handoffs: 1,
                participants: vec![AgentId::new()],
                excerpt: "Done.".into(),
                last_activity_at: 5,
                worktree: WorktreeState::Uncommitted { files: 2 },
                files: 2,
                added: 3,
                removed: 1,
                agent_ms: 1200,
                counting: true,
            }],
        };
        let json = serde_json::to_value(&overview).unwrap();
        assert_eq!(
            json["threads"][0]["worktree"],
            serde_json::json!({ "state": "uncommitted", "files": 2 })
        );
        assert_eq!(
            serde_json::from_value::<ChannelOverview>(json).unwrap(),
            overview
        );
    }

    #[test]
    fn navigation_messages_round_trip() {
        let project = ProjectId::new();
        let reqs = vec![
            Request::Search {
                query: "parse".into(),
                project: Some(project),
                limit: 5,
            },
            Request::ProjectOverview {
                project,
                light: true,
            },
            Request::AgentProfile {
                agent: AgentId::new(),
            },
            Request::RenameProject {
                project,
                name: "Demo".into(),
            },
            Request::RemoveProject { project },
        ];
        for req in reqs {
            let json = serde_json::to_string(&req).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), req);
        }
        let msg = ServerMsg::ProjectRemoved { project };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), msg);

        let agent = AgentId::new();
        let results = SearchResults {
            threads: vec![ThreadHit {
                thread: ThreadId::new(),
                title: "Fix the parser".into(),
                channel: ChannelId::new(),
                state: ThreadState::Working { agent },
            }],
            files: vec![FileHit {
                project,
                thread: None,
                path: "src/parser.rs".into(),
                changed: true,
            }],
            totals: SearchTotals {
                threads: 7,
                ..SearchTotals::default()
            },
            ..SearchResults::default()
        };
        let json = serde_json::to_value(&results).unwrap();
        assert_eq!(
            json["threads"][0]["state"],
            serde_json::json!({ "state": "working", "agent": agent })
        );
        assert_eq!(
            serde_json::from_value::<SearchResults>(json).unwrap(),
            results
        );
        let req: Request =
            serde_json::from_str(r#"{"type":"search","query":"x","limit":3}"#).unwrap();
        assert!(matches!(req, Request::Search { project: None, .. }));
        let req: Request = serde_json::from_str(r#"{"type":"search","query":"x"}"#).unwrap();
        assert!(matches!(req, Request::Search { limit: 50, .. }));

        let overview = ProjectOverview {
            setup_files: vec![SetupFile {
                path: ".env".into(),
                size: SetupFileSize::File { bytes: 3 },
                ignored: true,
                looks_secret: false,
            }],
            ..ProjectOverview::default()
        };
        let json = serde_json::to_value(&overview).unwrap();
        assert_eq!(
            json["setup_files"][0]["size"],
            serde_json::json!({ "kind": "file", "bytes": 3 })
        );
        assert_eq!(
            serde_json::from_value::<ProjectOverview>(json).unwrap(),
            overview
        );
        let profile: AgentProfile = serde_json::from_str("{}").unwrap();
        assert_eq!(profile, AgentProfile::default());
    }

    #[test]
    fn folder_project_messages_round_trip() {
        let reqs = vec![
            Request::CreateProject {
                name: "platform".into(),
                root: "/work/platform".into(),
                main_branch: String::new(),
                work_mode: Some(WorkMode::InPlace),
                copy_files: vec!["api/.env".into()],
                setup_command: Some("make".into()),
            },
            Request::InspectFolder {
                path: "/work/platform".into(),
            },
            Request::Commit {
                thread: ThreadId::new(),
                repo: Some("api".into()),
                message: "fix".into(),
            },
            Request::SuggestCommitMessage {
                thread: ThreadId::new(),
            },
            Request::SuggestPr {
                thread: ThreadId::new(),
            },
        ];
        for req in reqs {
            let json = serde_json::to_string(&req).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), req);
        }
        // An older client's project and commit still read.
        let req: Request = serde_json::from_str(
            r#"{"type":"create_project","name":"demo","root":"/work/demo","main_branch":"main"}"#,
        )
        .unwrap();
        assert!(matches!(
            req,
            Request::CreateProject {
                work_mode: None,
                setup_command: None,
                ..
            }
        ));
        let thread = ThreadId::new();
        let json = format!(r#"{{"type":"commit","thread":"{thread}","message":"m"}}"#);
        assert!(matches!(
            serde_json::from_str::<Request>(&json).unwrap(),
            Request::Commit { repo: None, .. }
        ));

        let info = FolderInfo {
            exists: true,
            kind: ProjectKind::MultiRepo {
                repos: vec!["api".into(), "web".into()],
            },
            name_suggestion: "platform".into(),
            ..FolderInfo::default()
        };
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["kind"]["kind"], "multi_repo");
        assert_eq!(serde_json::from_value::<FolderInfo>(json).unwrap(), info);

        // A client that reads a plain diff still reads the changes.
        let changes = ThreadChanges {
            files: vec![FileChange {
                path: "api/a.rs".into(),
                status: 'M',
                added: 1,
                removed: 0,
            }],
            patch: "diff --git a/api/a.rs b/api/a.rs\n".into(),
            repos: vec![RepoChanges {
                repo: "api".into(),
                branch: Some("main".into()),
                diff: Diff::default(),
                outside_thread: vec!["b.rs".into()],
            }],
            outside_git: vec![OutsideFile {
                path: "notes.md".into(),
                exists: true,
            }],
            committed: Vec::new(),
            review: Some(1766),
        };
        let json = serde_json::to_value(&changes).unwrap();
        let plain: Diff = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(plain.files, changes.files);
        assert_eq!(
            serde_json::from_value::<ThreadChanges>(json).unwrap(),
            changes
        );
    }

    #[test]
    fn permission_answer_json_shape() {
        let a: PermissionAnswer =
            serde_json::from_str(r#"{"allow":false,"message":"no"}"#).unwrap();
        assert_eq!(
            a,
            PermissionAnswer {
                allow: false,
                message: Some("no".into())
            }
        );
        let a: PermissionAnswer = serde_json::from_str(r#"{"allow":true,"message":null}"#).unwrap();
        assert!(a.allow);
    }

    #[test]
    fn terminal_messages_round_trip() {
        let msgs = vec![
            ServerMsg::TerminalSessionChanged {
                session: TerminalSession {
                    id: "s1".into(),
                    project: ProjectId::new(),
                    cwd: "/work/demo".into(),
                    title: "Fix the test".into(),
                    started_at: 1,
                    last_active_at: 2,
                    live: true,
                },
            },
            ServerMsg::TerminalSessionRemoved { id: "s1".into() },
            ServerMsg::TerminalSessionReset {
                session: "s1".into(),
            },
            ServerMsg::TerminalEvent {
                session: "s1".into(),
                seq: 3,
                item: TranscriptItem::UserPrompt("hi".into()),
            },
            ServerMsg::TerminalEvent {
                session: "s1".into(),
                seq: 4,
                item: TranscriptItem::Event(Event::Message { text: "ok".into() }),
            },
        ];
        for msg in msgs {
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), msg);
        }
    }

    #[test]
    fn an_older_snapshot_has_no_terminal_sessions() {
        let json = r#"{"type":"snapshot","projects":[],"channels":[],"threads":[],
            "agents":[],"runs":[],"approvals":[]}"#;
        let ServerMsg::Snapshot {
            terminal_sessions,
            limits,
            ..
        } = serde_json::from_str(json).unwrap()
        else {
            panic!("not a snapshot");
        };
        assert!(terminal_sessions.is_empty());
        assert_eq!(limits, Limits::default());
    }

    #[test]
    fn skill_messages_round_trip() {
        let thread = ThreadId::new();
        let msgs = [
            Request::PostMessage {
                thread,
                body: "@Ada go".into(),
                skill: Some(SkillRef {
                    runtime: Runtime::Codex,
                    name: "lint".into(),
                    path: "/work/demo/SKILL.md".into(),
                    agent: Some(AgentId::new()),
                }),
                model_override: Some("opus".into()),
                attachments: vec![],
            },
            Request::Skills {
                project: ProjectId::new(),
                force_reload: true,
            },
            Request::SetSkillShown {
                runtime: Runtime::ClaudeCode,
                source: SkillSource::Plugin("tools".into()),
                name: "tools:go".into(),
                shown: false,
                project: Some(ProjectId::new()),
            },
        ];
        for req in msgs {
            let json = serde_json::to_string(&req).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), req);
        }
        // A client from before skills posts a plain message.
        let old = serde_json::json!({"type": "post_message", "thread": thread, "body": "hi"});
        match serde_json::from_value::<Request>(old).unwrap() {
            Request::PostMessage {
                skill,
                model_override,
                attachments,
                ..
            } => assert!(skill.is_none() && model_override.is_none() && attachments.is_empty()),
            other => panic!("{other:?}"),
        }
        let project = ProjectId::new();
        assert_eq!(
            skill_key(
                &Runtime::Codex,
                &SkillSource::Plugin("tools".into()),
                "go",
                project
            ),
            "codex:plugin:tools:go"
        );
        assert_eq!(
            skill_key(&Runtime::ClaudeCode, &SkillSource::Project, "lint", project),
            format!("claude_code:project:{project}:lint")
        );
    }

    #[test]
    fn library_requests_round_trip_as_json() {
        let reqs = [
            Request::LibraryIndex { refresh: true },
            Request::LibraryIndex { refresh: false },
            Request::LibraryItem {
                kind: LibraryKind::Skill,
                slug: "release-notes".into(),
            },
            Request::AddLibraryAgent {
                slug: "forge".into(),
                name: Some("Forge 2".into()),
                runtime: Runtime::Codex,
                model: "gpt-5.5".into(),
                permission_mode: PermissionMode::ReadOnly,
                bundled: true,
                hash: "h".into(),
            },
            Request::LibraryUpdates,
            Request::ApplyLibraryUpdate {
                agent: AgentId::new(),
                replace_edits: true,
                hash: "h".into(),
            },
            Request::KeepLibraryVersion {
                agent: AgentId::new(),
                hash: "h".into(),
            },
            Request::InstallLibrarySkill {
                slug: "release-notes".into(),
                runtimes: vec![Runtime::ClaudeCode, Runtime::Codex],
                name: Some("release-notes-2".into()),
                replace: false,
                hash: "h".into(),
            },
            Request::LibrarySkillFolders,
            Request::TeamTemplates,
            Request::AddLibraryTeam {
                slug: "security-pass".into(),
                members: vec![MemberChoice {
                    slug: "security-engineer".into(),
                    hash: "h".into(),
                    runtime: Runtime::ClaudeCode,
                    model: "opus".into(),
                    permission_mode: PermissionMode::ReadOnly,
                }],
            },
            Request::ResolveTeam {
                agents: vec!["forge".into()],
            },
            Request::CreateChannel {
                project: ProjectId::new(),
                name: "ship".into(),
                agents: vec![AgentId::new()],
                own_agents: true,
            },
            Request::ChannelAgents {
                channel: ChannelId::new(),
            },
            Request::AddChannelAgents {
                channel: ChannelId::new(),
                agents: vec![AgentId::new()],
            },
        ];
        for req in reqs {
            let json = serde_json::to_string(&req).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), req);
        }
        let info = LibraryIndexInfo {
            commit: "a".repeat(40),
            fetched_at_ms: 1,
            from_cache: true,
            items: Vec::new(),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(
            serde_json::from_str::<LibraryIndexInfo>(&json).unwrap(),
            info
        );
        let progress = ServerMsg::LibrarySkillFile {
            slug: "release-notes".into(),
            path: "SKILL.md".into(),
            index: 1,
            total: 4,
        };
        let json = serde_json::to_string(&progress).unwrap();
        assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), progress);
        let project = ProjectId::new();
        let old = serde_json::json!({"type": "create_channel", "project": project, "name": "x"});
        assert_eq!(
            serde_json::from_value::<Request>(old).unwrap(),
            Request::CreateChannel {
                project,
                name: "x".into(),
                agents: Vec::new(),
                own_agents: false,
            }
        );
        let bare = serde_json::json!({"type": "library_index"});
        assert_eq!(
            serde_json::from_value::<Request>(bare).unwrap(),
            Request::LibraryIndex { refresh: false }
        );
    }

    #[test]
    fn context_messages_round_trip() {
        let (thread, agent) = (ThreadId::new(), AgentId::new());
        for (req, name) in [
            (Request::CompactContext { thread, agent }, "compact_context"),
            (Request::StartFresh { thread, agent }, "start_fresh"),
            (
                Request::UndoStartFresh { thread, agent },
                "undo_start_fresh",
            ),
            (Request::StartingContext { agent }, "starting_context"),
        ] {
            let msg = ClientMsg::Request { id: 1, req };
            let json = serde_json::to_string(&msg).unwrap();
            assert!(json.contains(&format!("\"type\":\"{name}\"")), "{json}");
            assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), msg);
        }
    }

    #[test]
    fn limits_messages_round_trip() {
        let limits = Limits {
            max_runs: 2,
            paused: true,
            handoff_policy: HandoffPolicy::Budget,
            handoff_budget: 5,
        };
        let msg = ClientMsg::Request {
            id: 1,
            req: Request::SetLimits { limits },
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), msg);
        let msg = ServerMsg::LimitsChanged { limits };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), msg);
    }

    #[test]
    fn pr_messages_round_trip() {
        let thread = ThreadId::new();
        let pr = ThreadPr {
            thread,
            repo: String::new(),
            branch: "crew/fix-it".into(),
            number: 42,
            url: "https://github.com/a/b/pull/42".into(),
            state: PrState::Merged,
            base: "development".into(),
            title: "Fix it".into(),
            head_sha: "abc".into(),
            seen_open: true,
            cleanup: Some(Cleanup::Skipped {
                reason: "1 uncommitted file".into(),
            }),
            checked_at: 9,
            watch: Default::default(),
        };
        for req in [
            Request::CheckPrs,
            Request::OpenPr {
                thread,
                title: "Fix it".into(),
                base: "main".into(),
                repos: Some(vec!["api".into()]),
                body: None,
            },
            Request::CleanUp {
                thread,
                force: true,
            },
            Request::PrDetails {
                thread,
                repo: "api".into(),
            },
            Request::PrAct {
                thread,
                repo: String::new(),
                action: PrAction::Merge {
                    method: MergeMethod::Squash,
                    auto: true,
                    head: "abc".into(),
                },
            },
            Request::PrAct {
                thread,
                repo: String::new(),
                action: PrAction::Review {
                    verdict: ReviewVerdict::RequestChanges,
                    body: "No.".into(),
                },
            },
            Request::SetPrSettings {
                settings: PrSettings {
                    auto_cleanup: false,
                },
            },
            Request::LookUpPr {
                channel: ChannelId::new(),
                pr: "#1766".into(),
            },
            Request::StartReview {
                channel: ChannelId::new(),
                pr: "https://github.com/a/b/pull/1766".into(),
                message: "@Sentinel review this PR".into(),
            },
            Request::UpdateReview { thread },
            Request::StartFromReply {
                message: MessageId::new(),
                title: "Try a cache".into(),
                body: "Try a cache".into(),
                skill: None,
                model_override: None,
                attachments: vec!["/tmp/a.png".into()],
            },
            Request::AskProject {
                run: RunId::new(),
                project: "supakit".into(),
                text: "When does the week start?".into(),
                changes_files: false,
                agent: Some("Scout".into()),
            },
            Request::AnswerAsk {
                approval: ApprovalId::new(),
                allow: true,
                always: true,
                text: Some("Which day?".into()),
                agent: Some(AgentId::new()),
            },
            Request::RetryAsk { ask: AskId::new() },
            Request::ProjectAsks {
                project: ProjectId::new(),
            },
            Request::SetAsksOn {
                project: ProjectId::new(),
                on: false,
            },
            Request::ForgetAllowed {
                project: ProjectId::new(),
                to: ProjectId::new(),
            },
            Request::SetAnswerer {
                project: ProjectId::new(),
                agent: AgentId::new(),
            },
            Request::ReplyFiles {
                message: MessageId::new(),
            },
            Request::EarlierMessages {
                message: MessageId::new(),
                thread: Some(thread),
            },
        ] {
            let msg = ClientMsg::Request { id: 1, req };
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), msg);
        }
        for msg in [
            ServerMsg::ThreadPrChanged { pr: Box::new(pr) },
            ServerMsg::PrSettingsChanged {
                settings: PrSettings {
                    auto_cleanup: false,
                },
            },
            ServerMsg::GhStatusChanged {
                status: GhStatus::SignedOut,
            },
            ServerMsg::DraftsChanged {
                thread,
                drafts: vec![ReviewDraft {
                    id: DraftId::new(),
                    thread,
                    repo: String::new(),
                    path: "a.rs".into(),
                    line: 3,
                    side: Side::Left,
                    reply_to: None,
                    body: "Why?".into(),
                    agent: Some("Sentinel".into()),
                    approved: false,
                    changed_by_agent: false,
                    head_sha: "abc".into(),
                    outdated: false,
                    created_at: 1,
                    updated_at: 1,
                }],
                verdict: Some(ReviewVerdictDraft {
                    thread,
                    verdict: ReviewVerdict::RequestChanges,
                    summary: "Two things".into(),
                    approved: true,
                    auto_send: false,
                    updated_at: 2,
                }),
            },
            ServerMsg::AiApprovalChanged { on: true },
            ServerMsg::ProjectAsksChanged {
                project: ProjectId::new(),
                asks: ProjectAsks {
                    on: true,
                    allowed: vec![ProjectId::new()],
                    answerer: Some(AgentId::new()),
                    agents: vec![AgentId::new()],
                },
            },
            ServerMsg::Ask {
                ask: Box::new(StoredAsk {
                    id: AskId::new(),
                    from_project: ProjectId::new(),
                    from_name: "supapulse".into(),
                    from_thread: thread,
                    from_title: "Wrong day".into(),
                    from_run: RunId::new(),
                    from_agent: AgentId::new(),
                    to_project: ProjectId::new(),
                    to_name: "supakit".into(),
                    to_agent: AgentId::new(),
                    work: false,
                    body: "When does the week start?".into(),
                    state: crew_core::ask::AskState::Waiting,
                    approval: None,
                    to_thread: Some(thread),
                    to_run: Some(RunId::new()),
                    reason: None,
                    reply_run: None,
                    outcome: None,
                    retried: false,
                    created_at: 1,
                    sent_at: Some(2),
                    ended_at: None,
                    took_ms: None,
                    cost_micros: None,
                }),
            },
            ServerMsg::ThreadReviewChanged {
                review: Box::new(crew_core::store::ThreadReview {
                    thread,
                    repo: String::new(),
                    number: 1766,
                    url: "https://github.com/a/b/pull/1766".into(),
                    title: "Fix flaky sync".into(),
                    author: "nick".into(),
                    base: "main".into(),
                    head_ref: "nick/fix-sync".into(),
                    head_sha: "4f2c9a1".into(),
                    latest_sha: Some("9b1e0c2".into()),
                    new_commits: 0,
                    state: crew_core::store::PrState::Open,
                    path: "/w/review-1766".into(),
                    checked_out: true,
                    checked_at: 3,
                }),
            },
        ] {
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), msg);
        }
        let lookup = PrLookup {
            repo: String::new(),
            number: 1766,
            url: "u".into(),
            title: "Fix flaky sync".into(),
            author: "nick".into(),
            state: "open".into(),
            draft: false,
            base: "main".into(),
            head_ref: "nick/fix-sync".into(),
            changed_files: 6,
            additions: 142,
            deletions: 38,
            checks: "3 passed".into(),
        };
        let json = serde_json::to_string(&lookup).unwrap();
        assert_eq!(serde_json::from_str::<PrLookup>(&json).unwrap(), lookup);
        let answer = CleanUpAnswer {
            blocked: Some("1 uncommitted file".into()),
        };
        let json = serde_json::to_string(&answer).unwrap();
        assert_eq!(
            serde_json::from_str::<CleanUpAnswer>(&json).unwrap(),
            answer
        );
    }

    #[test]
    fn an_old_snapshot_reads_without_pr_fields() {
        let old = r#"{"type":"snapshot","projects":[],"channels":[],"threads":[],
            "agents":[],"runs":[],"approvals":[]}"#;
        let ServerMsg::Snapshot { pulls, .. } = serde_json::from_str(old).unwrap() else {
            panic!("not a snapshot");
        };
        let PrSnapshot {
            prs,
            pr_settings,
            gh,
            control,
            reviews,
            drafts,
            verdicts,
            ai_approval,
        } = *pulls;
        assert!(!control, "off unless it says on");
        assert!(!ai_approval, "off unless it says on");
        assert!(drafts.is_empty() && verdicts.is_empty());
        assert!(reviews.is_empty());
        assert!(prs.is_empty());
        assert!(pr_settings.auto_cleanup);
        assert_eq!(gh, GhStatus::Unknown);
    }

    fn sample_new_job() -> crew_core::store::NewJob {
        crew_core::store::NewJob {
            name: "Check".into(),
            body: "look".into(),
            skill: None,
            model_override: None,
            agent: AgentId::new(),
            channel: ChannelId::new(),
            repeat: crew_core::schedule::Repeat::Daily {
                at: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            },
            tell: crew_core::store::Tell::Changes,
            on_ask: crew_core::store::OnAsk::Deny,
            missed: crew_core::store::Missed::Skip,
            enabled: true,
        }
    }

    fn sample_job() -> crew_core::store::StoredJob {
        let new = sample_new_job();
        crew_core::store::StoredJob {
            id: JobId::new(),
            name: new.name,
            body: new.body,
            skill: None,
            model_override: None,
            agent: new.agent,
            channel: new.channel,
            thread: ThreadId::new(),
            repeat: new.repeat,
            tell: new.tell,
            on_ask: new.on_ask,
            missed: new.missed,
            enabled: true,
            paused_reason: None,
            paused_at: None,
            next_due: Some(5),
            skipped: 0,
            created_at: 1,
        }
    }

    #[test]
    fn job_requests_round_trip() {
        let job = JobId::new();
        let reqs = [
            Request::CreateJob {
                job: sample_new_job(),
            },
            Request::UpdateJob {
                job,
                patch: crew_core::store::JobPatch {
                    name: Some("New".into()),
                    skill: Some(None),
                    ..Default::default()
                },
            },
            Request::DeleteJob { job },
            Request::SetJobEnabled {
                job,
                enabled: false,
            },
            Request::RunJobNow { job },
            Request::TestJob {
                job: sample_new_job(),
            },
            Request::Report {
                run: RunId::new(),
                found: true,
                summary: Some("two new".into()),
            },
            Request::RunCheck {
                run: RunId::new(),
                tool: "run_tests".into(),
                name: None,
                filter: Some("auth; rm -rf ~".into()),
                package: Some("apps/web".into()),
            },
        ];
        for req in reqs {
            let msg = ClientMsg::Request { id: 1, req };
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), msg);
        }
        let job = sample_job();
        for msg in [
            ServerMsg::JobChanged {
                job: Box::new(job.clone()),
            },
            ServerMsg::JobRemoved { job: job.id },
        ] {
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), msg);
        }
    }

    #[test]
    fn snapshot_carries_jobs() {
        let job = sample_job();
        let msg = ServerMsg::Snapshot {
            projects: vec![],
            channels: vec![],
            threads: vec![],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: Limits::default(),
            titles: TitleSettings::default(),
            agent_priority: AgentPriority::default(),
            jobs: vec![job.clone()],
            pulls: Box::default(),
            job_history: Box::new(JobHistory {
                job_runs: vec![],
                job_notes: vec![],
            }),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ServerMsg>(&json).unwrap(), msg);
        let old = r#"{"type":"snapshot","projects":[],"channels":[],"threads":[],
            "agents":[],"runs":[],"approvals":[]}"#;
        let ServerMsg::Snapshot {
            jobs, job_history, ..
        } = serde_json::from_str(old).unwrap()
        else {
            panic!("not a snapshot");
        };
        assert!(jobs.is_empty());
        assert_eq!(*job_history, JobHistory::default());
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected() {
        let mut buf = (MAX_FRAME + 1).to_be_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        let err = read_frame::<_, serde_json::Value>(&mut buf.as_slice())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn eof_returns_none() {
        let empty: &[u8] = &[];
        let got = read_frame::<_, serde_json::Value>(&mut &*empty)
            .await
            .unwrap();
        assert!(got.is_none());

        let partial: &[u8] = &[0, 0];
        let err = read_frame::<_, serde_json::Value>(&mut &*partial)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }
}
