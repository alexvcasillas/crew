//! Nothing is written to Codex's own config; its sign-in is only checked with `codex login status`.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crew_core::agent::PermissionMode;
use crew_core::claude::McpWiring;
use crew_core::claude::command::ToolNames;
use crew_core::codex::proto::{
    ApprovalPolicy, FileChange, InitializeParams, ItemNotification, SandboxMode,
    ServerNotification, ThreadItem, ThreadResumeParams, ThreadStartParams, ThreadStartResponse,
    TurnInterruptParams, TurnStartParams, TurnStartResponse, UserInput, method,
};
use crew_core::codex::{CodexConn, CodexError, CodexTranslator, Incoming, RequestId};
use crew_core::event::Event;
use crew_core::store::AgentPriority;
use crew_proto::PermissionAnswer;
use nix::unistd::Pid;
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::codex_asks::{Answer, AskFor, CREW_SERVER, Mapped, ReplyKind, Scope, map_request};
use crate::runner::{
    EVENT_BUFFER, Group, PidSlot, READERS_GRACE, RunHandle, RunOutcome, STDERR_TAIL, escalate,
    join_until, read_tail, set_build_caps, set_priority,
};
use crate::runtimes::codex_signed_in;

pub const MISSING_CODEX: &str = "Couldn't start `codex`. Is Codex installed?";
pub const CODEX_SIGNED_OUT: &str = "Codex isn't signed in. Run `codex login`.";

const INTERRUPT_WAIT: Duration = Duration::from_secs(3);
const EXIT_WAIT: Duration = Duration::from_secs(2);
const NOT_HANDLED: i64 = -32601;
const STOPPED: &str = "Stopped.";
const UNFINISHED: &str = "Didn't finish.";

/// An error means it couldn't be asked.
pub type Ask = Box<
    dyn Fn(&str, Value, Option<String>) -> Result<oneshot::Receiver<PermissionAnswer>, String>
        + Send
        + Sync,
>;

pub type Note = Box<dyn Fn(&str) + Send + Sync>;

pub struct Hooks {
    pub ask: Ask,
    pub note: Note,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Resume {
    pub thread: String,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodexInvocation {
    pub bin: PathBuf,
    pub agent: String,
    /// The thread's folder. The app-server runs here, and an `EditFiles`
    /// agent may write only here.
    pub cwd: PathBuf,
    pub model: String,
    /// The reasoning effort of each turn; `None` keeps Codex's own.
    pub effort: Option<String>,
    /// In tokens; `None` keeps Codex's own limit.
    pub compact_at: Option<u64>,
    pub permission_mode: PermissionMode,
    /// It answers another project's question, so whatever it asks for is declined.
    pub question: bool,
    pub developer_instructions: String,
    pub prompt: String,
    pub skill: Option<(String, String)>,
    /// Sent with the turn, as Codex has no `view_image` of Crew's.
    pub images: Vec<PathBuf>,
    /// The thread to continue, if any. If Codex no longer has it, a new
    /// thread starts with `prompt`.
    pub resume: Option<Resume>,
    /// Only compacts the thread in `resume`.
    pub compact: bool,
    pub mcp: Option<McpWiring>,
    pub env: Vec<(String, String)>,
    /// The project's folder, which Codex trusts for this run, as it trusts a worktree's repo. For a
    /// question, every folder it must not trust. Passed as a setting, so Codex doesn't write a trust
    /// entry into `~/.codex/config.toml`.
    pub trust: Vec<PathBuf>,
}

impl CodexInvocation {
    pub fn args(&self) -> Vec<String> {
        let mut args = vec!["app-server".to_string()];
        if !self.trust.is_empty() {
            // A question loads none of the project's own Codex settings, hooks or rules.
            let level = if self.question {
                "untrusted"
            } else {
                "trusted"
            };
            // A dotted key would split a path at its dots; an inline table keeps it whole.
            let entry = |dir: &PathBuf| {
                let key =
                    serde_json::to_string(&dir.to_string_lossy()).expect("a string serializes");
                format!("{key}={{trust_level=\"{level}\"}}")
            };
            let entries: Vec<String> = self.trust.iter().map(entry).collect();
            args.extend(["-c".into(), format!("projects={{{}}}", entries.join(","))]);
        }
        if let Some(tokens) = self.compact_at {
            args.extend([
                "-c".into(),
                format!("model_auto_compact_token_limit={tokens}"),
            ]);
        }
        if let Some(mcp) = &self.mcp {
            // JSON strings and arrays of strings are valid TOML values.
            let text = |v: &str| serde_json::to_string(v).expect("a string serializes");
            let run_args = [
                String::from("--run"),
                mcp.run.to_string(),
                "--tools".into(),
                mcp.tools(ToolNames::Codex).join(","),
            ];
            for setting in [
                format!(
                    "mcp_servers.{CREW_SERVER}.command={}",
                    text(&mcp.crew_mcp_bin.to_string_lossy())
                ),
                format!(
                    "mcp_servers.{CREW_SERVER}.args={}",
                    serde_json::to_string(&run_args).expect("strings serialize")
                ),
                format!(
                    "mcp_servers.{CREW_SERVER}.env.CREW_HOME={}",
                    text(&mcp.crew_home.to_string_lossy())
                ),
            ]
            .into_iter()
            // Codex waits 60 s for a tool unless told otherwise.
            .chain(
                mcp.checks
                    .map(|secs| format!("mcp_servers.{CREW_SERVER}.tool_timeout_sec={secs}")),
            ) {
                args.push("-c".into());
                args.push(setting);
            }
        }
        args
    }

    /// With `lean` before its own settings: a table in it would replace Crew's server.
    pub fn args_with(&self, lean: &[String]) -> Vec<String> {
        let mut args = self.args();
        args.splice(1..1, lean.iter().cloned());
        args
    }

    fn cwd_text(&self) -> String {
        self.cwd.to_string_lossy().into_owned()
    }

    pub fn sandbox(&self) -> SandboxMode {
        match self.permission_mode {
            PermissionMode::ReadOnly => SandboxMode::ReadOnly,
            PermissionMode::EditFiles | PermissionMode::Auto => SandboxMode::WorkspaceWrite,
        }
    }

    /// When Codex asks. `EditFiles` asks before every command that isn't a
    /// known safe read; `Auto` and `ReadOnly` only when the sandbox is in
    /// the way.
    fn approval_policy(&self) -> ApprovalPolicy {
        match self.permission_mode {
            PermissionMode::EditFiles => ApprovalPolicy::Untrusted,
            PermissionMode::ReadOnly | PermissionMode::Auto => ApprovalPolicy::OnRequest,
        }
    }

    /// The sandbox in `turn/start`'s documented object form. An
    /// `EditFiles` agent may write in its folder and nowhere else.
    pub fn sandbox_policy(&self) -> Value {
        match self.permission_mode {
            PermissionMode::ReadOnly => json!({"type": "readOnly", "networkAccess": false}),
            PermissionMode::EditFiles | PermissionMode::Auto => json!({
                "type": "workspaceWrite",
                "writableRoots": [self.cwd_text()],
                "networkAccess": false,
                // Temp folders stay writable, as by Codex's default:
                // compilers and test tools need them.
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false,
            }),
        }
    }

    fn config(&self) -> Option<Value> {
        self.permission_mode
            .edits()
            .then(|| json!({"sandbox_workspace_write": {"writable_roots": [self.cwd_text()]}}))
    }

    fn model(&self) -> Option<String> {
        Some(self.model.clone()).filter(|m| !m.trim().is_empty())
    }

    fn instructions(&self) -> Option<String> {
        Some(self.developer_instructions.clone()).filter(|i| !i.is_empty())
    }

    pub fn start_params(&self) -> ThreadStartParams {
        ThreadStartParams {
            cwd: Some(self.cwd_text()),
            model: self.model(),
            approval_policy: Some(self.approval_policy()),
            sandbox: Some(self.sandbox()),
            developer_instructions: self.instructions(),
            config: self.config(),
        }
    }

    /// Everything is passed again, as the agent's settings and team may
    /// have changed since the thread started.
    pub fn resume_params(&self, thread: &str) -> ThreadResumeParams {
        ThreadResumeParams {
            thread_id: thread.to_string(),
            cwd: Some(self.cwd_text()),
            model: self.model(),
            approval_policy: Some(self.approval_policy()),
            sandbox: Some(self.sandbox()),
            developer_instructions: self.instructions(),
            config: self.config(),
            exclude_turns: Some(true),
        }
    }

    fn turn_input(&self, prompt: &str) -> Vec<UserInput> {
        let mut input = vec![UserInput::text(prompt)];
        if let Some((name, path)) = &self.skill {
            input.push(UserInput::Skill {
                name: name.clone(),
                path: path.clone(),
            });
        }
        input.extend(self.images.iter().map(|path| UserInput::LocalImage {
            path: path.to_string_lossy().into_owned(),
        }));
        input
    }

    pub fn turn_params(&self, thread: &str, prompt: &str) -> TurnStartParams {
        TurnStartParams {
            thread_id: thread.to_string(),
            input: self.turn_input(prompt),
            effort: self.effort.clone(),
            sandbox_policy: Some(self.sandbox_policy()),
        }
    }
}

/// Must be called inside a tokio runtime. Dropping the returned [`RunHandle`] stops the run;
/// its pid is set after the sign-in check.
pub fn spawn_codex_run(
    inv: CodexInvocation,
    hooks: Hooks,
    priority: AgentPriority,
) -> (RunHandle, mpsc::Receiver<Event>, JoinHandle<RunOutcome>) {
    spawn_codex_run_with(inv, Vec::new(), hooks, priority)
}

/// Like [`spawn_codex_run`], with `extra` before the invocation's own settings.
pub fn spawn_codex_run_with(
    inv: CodexInvocation,
    extra: Vec<String>,
    hooks: Hooks,
    priority: AgentPriority,
) -> (RunHandle, mpsc::Receiver<Event>, JoinHandle<RunOutcome>) {
    let (tx, rx) = mpsc::channel(EVENT_BUFFER);
    let (handle, stop_rx, pid) = RunHandle::starting();
    let join = tokio::spawn(run(inv, extra, hooks, tx, stop_rx, pid, priority));
    (handle, rx, join)
}

async fn run(
    inv: CodexInvocation,
    extra: Vec<String>,
    hooks: Hooks,
    tx: mpsc::Sender<Event>,
    mut stop_rx: watch::Receiver<bool>,
    pid: PidSlot,
    priority: AgentPriority,
) -> RunOutcome {
    if !inv.cwd.is_dir() {
        return RunOutcome::Failed(format!(
            "Working folder {} doesn't exist.",
            inv.cwd.display()
        ));
    }
    let signed_in = tokio::select! {
        signed_in = codex_signed_in(&inv.bin) => signed_in,
        _ = stop_rx.wait_for(|stop| *stop) => return RunOutcome::Stopped,
    };
    match signed_in {
        Err(e) => return RunOutcome::Failed(start_error(&e)),
        Ok(Some(false)) => return RunOutcome::Failed(CODEX_SIGNED_OUT.into()),
        // Unknown: let the app-server say what is wrong.
        Ok(_) => {}
    }

    let mut cmd = Command::new(&inv.bin);
    cmd.args(inv.args_with(&extra))
        .envs(inv.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&inv.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    set_priority(&mut cmd, priority);
    set_build_caps(&mut cmd, priority, &inv.cwd, &inv.env);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return RunOutcome::Failed(start_error(&e)),
    };
    if let Some(id) = child.id() {
        pid.set(id);
    }
    let pgid = child.id().map(|p| Pid::from_raw(p as i32));
    let mut group = Group(pgid);
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL)));
    let stderr_task = tokio::spawn(read_tail(stderr, tail.clone()));
    let (conn, incoming) = CodexConn::from_io(stdout, stdin);

    // The connection is gone once this returns, which closes stdin.
    let driven = Driver::new(&inv, &hooks, conn, &tx)
        .drive(incoming, &mut child, &mut stop_rx)
        .await;
    drop(tx);

    let mut status = driven.exited;
    if status.is_none() {
        // A turn that ended gets to exit on its own. A stopped one had
        // its chance with the interrupt.
        if !matches!(driven.end, End::Stopped) {
            status = tokio::time::timeout(EXIT_WAIT, child.wait())
                .await
                .ok()
                .and_then(Result::ok);
        }
        if status.is_none() {
            escalate(&mut child, pgid).await;
        }
    }
    group.kill();
    join_until(stderr_task, Instant::now() + READERS_GRACE).await;
    let tail: Vec<String> =
        std::mem::take(&mut *tail.lock().unwrap_or_else(PoisonError::into_inner))
            .into_iter()
            .map(|line| plain(&line))
            .filter(|line| !line.trim().is_empty())
            .collect();
    let tail = (!tail.is_empty()).then(|| tail.join("\n"));

    if driven.stopping {
        return RunOutcome::Stopped;
    }
    match driven.end {
        End::Turn { ok: true, .. } => RunOutcome::Done,
        End::Turn { ok: false, error } => RunOutcome::Failed(
            error
                .or(tail)
                .unwrap_or_else(|| "Codex ended the turn without finishing it.".into()),
        ),
        End::Refused(msg) => RunOutcome::Failed(match tail {
            Some(tail) => format!("{msg}\n{tail}"),
            None => msg,
        }),
        End::Gone => RunOutcome::Failed(tail.unwrap_or_else(|| exit_message(status))),
        End::Stopped => RunOutcome::Stopped,
    }
}

enum End {
    Turn { ok: bool, error: Option<String> },
    Stopped,
    Gone,
    Refused(String),
}

struct Driven {
    end: End,
    stopping: bool,
    exited: Option<ExitStatus>,
}

struct Started {
    thread: String,
    /// Empty until Codex names it, as it does a compaction's only in `turn/started`.
    turn: String,
    model: String,
    cwd: String,
}

fn thread_missing(e: &CodexError) -> bool {
    matches!(e, CodexError::Rpc { message, .. } if message.to_lowercase().contains("not found"))
}

/// A thread Codex no longer has is started again, once.
async fn start_turn(conn: &CodexConn, inv: &CodexInvocation) -> Result<Started, CodexError> {
    conn.initialize(&InitializeParams::crew(env!("CARGO_PKG_VERSION")))
        .await?;
    let resumed = match &inv.resume {
        Some(resume) => {
            let params = inv.resume_params(&resume.thread);
            match conn
                .call::<_, ThreadStartResponse>(method::THREAD_RESUME, &params)
                .await
            {
                Ok(opened) => Some((opened, resume.prompt.as_str())),
                Err(e) if thread_missing(&e) && !inv.compact => {
                    crate::service::log(format!(
                        "Codex no longer has thread {}, starting a new one",
                        resume.thread
                    ));
                    None
                }
                Err(e) => return Err(e),
            }
        }
        None => None,
    };
    let (opened, prompt) = match resumed {
        Some(resumed) => resumed,
        None => {
            let opened: ThreadStartResponse =
                conn.call(method::THREAD_START, &inv.start_params()).await?;
            (opened, inv.prompt.as_str())
        }
    };
    let thread = opened.thread.id;
    let turn = if inv.compact {
        let params = json!({"threadId": thread});
        conn.call::<_, Value>(method::THREAD_COMPACT_START, &params)
            .await?;
        String::new()
    } else {
        conn.call::<_, TurnStartResponse>(method::TURN_START, &inv.turn_params(&thread, prompt))
            .await?
            .turn
            .id
    };
    Ok(Started {
        thread,
        turn,
        model: Some(opened.model)
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| inv.model.clone()),
        cwd: opened.thread.cwd.unwrap_or_else(|| inv.cwd_text()),
    })
}

struct Driver<'a> {
    inv: &'a CodexInvocation,
    hooks: &'a Hooks,
    conn: CodexConn,
    tx: &'a mpsc::Sender<Event>,
    listening: bool,
    translator: CodexTranslator,
    asked: Vec<(RequestId, ReplyKind)>,
    /// The changes of each file change item still running, by item id.
    files: HashMap<String, Vec<FileChange>>,
}

impl<'a> Driver<'a> {
    fn new(
        inv: &'a CodexInvocation,
        hooks: &'a Hooks,
        conn: CodexConn,
        tx: &'a mpsc::Sender<Event>,
    ) -> Self {
        Driver {
            inv,
            hooks,
            conn,
            tx,
            listening: true,
            translator: CodexTranslator::new(),
            asked: Vec::new(),
            files: HashMap::new(),
        }
    }

    async fn send_all(&mut self, events: Vec<Event>) {
        for event in events {
            if self.listening && self.tx.send(event).await.is_err() {
                self.listening = false;
            }
        }
    }

    /// Consumes the driver, so the connection closes on return.
    async fn drive(
        mut self,
        mut incoming: mpsc::UnboundedReceiver<Incoming>,
        child: &mut Child,
        stop_rx: &mut watch::Receiver<bool>,
    ) -> Driven {
        let driven = |end, stopping, exited| Driven {
            end,
            stopping,
            exited,
        };
        let started = tokio::select! {
            started = start_turn(&self.conn, self.inv) => started,
            _ = stop_rx.wait_for(|stop| *stop) => return driven(End::Stopped, true, None),
            status = child.wait() => return driven(End::Gone, false, status.ok()),
        };
        let mut started = match started {
            Ok(started) => started,
            Err(CodexError::Rpc { message, .. }) => {
                let msg = format!("Codex refused to start the turn: {message}");
                return driven(End::Refused(msg), false, None);
            }
            Err(CodexError::Json(e)) => {
                let msg = format!("Codex sent a reply Crew couldn't read: {e}");
                return driven(End::Refused(msg), false, None);
            }
            Err(_) => return driven(End::Gone, false, None),
        };
        // Any name tells the counts Codex repeats from earlier turns apart.
        self.translator.turn_started(match started.turn.as_str() {
            "" => "unnamed",
            turn => turn,
        });
        let session =
            self.translator
                .session_started(&started.thread, &started.model, &started.cwd);
        self.send_all(session).await;

        // Answers you give later come back here.
        let (replies_tx, mut replies_rx) = mpsc::unbounded_channel::<(RequestId, Answer)>();
        // For those answers, which check whether the run is stopping.
        let stop_seen = stop_rx.clone();
        let mut stopping = false;
        let mut interrupt: Option<Pin<Box<dyn Future<Output = ()> + Send>>> = None;
        let mut stop_deadline: Option<Instant> = None;
        let mut exited: Option<ExitStatus> = None;
        let mut gone_deadline: Option<Instant> = None;
        let mut turn_error: Option<String> = None;

        let end = loop {
            tokio::select! {
                msg = incoming.recv() => {
                    let Some(msg) = msg else { break End::Gone };
                    let n = match msg {
                        Incoming::ServerRequest { id, method, params } => {
                            self.on_request(id, &method, &params, &replies_tx, &stop_seen).await;
                            continue;
                        }
                        Incoming::Notification(n) => n,
                    };
                    match &n {
                        ServerNotification::ItemStarted(ItemNotification {
                            item: ThreadItem::FileChange(f),
                            ..
                        }) => {
                            self.files.insert(f.id.clone(), f.changes.clone());
                        }
                        ServerNotification::ItemCompleted(ItemNotification {
                            item: ThreadItem::FileChange(f),
                            ..
                        }) => {
                            self.files.remove(&f.id);
                        }
                        ServerNotification::Raw(v)
                            if started.turn.is_empty() && v["method"] == "turn/started" =>
                        {
                            started.turn = v["params"]["turn"]["id"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string();
                            self.translator.turn_started(&started.turn);
                        }
                        _ => {}
                    }
                    let turn_over = matches!(n, ServerNotification::TurnCompleted(_));
                    if turn_over {
                        // An interrupt leaves running items open.
                        let reason = if stopping { STOPPED } else { UNFINISHED };
                        let closed = self.translator.close_open(reason);
                        self.send_all(closed).await;
                    }
                    let events = self.translator.on(&Incoming::Notification(n));
                    let mut ok = false;
                    for event in &events {
                        match event {
                            Event::TurnEnd { ok: o, .. } => ok = *o,
                            Event::Error { message } => turn_error = Some(message.clone()),
                            _ => {}
                        }
                    }
                    self.send_all(events).await;
                    if turn_over {
                        break End::Turn { ok, error: turn_error.take() };
                    }
                }
                Some((id, answer)) = replies_rx.recv() => {
                    self.answer(id, answer).await;
                }
                stop = async { stop_rx.changed().await.is_err() || *stop_rx.borrow_and_update() }, if !stopping => {
                    if !stop {
                        continue;
                    }
                    stopping = true;
                    // Waiting asks first, so the interrupt finds nothing open.
                    for (id, _) in self.asked.clone() {
                        self.answer(id, Answer::Cancel).await;
                    }
                    stop_deadline = Some(Instant::now() + INTERRUPT_WAIT);
                    let (c, params) = (self.conn.clone(), TurnInterruptParams {
                        thread_id: started.thread.clone(),
                        turn_id: started.turn.clone(),
                    });
                    interrupt = Some(Box::pin(async move {
                        // Only the turn ending matters, not this reply.
                        let _ = c.call::<_, Value>(method::TURN_INTERRUPT, &params).await;
                    }));
                }
                _ = async { interrupt.as_mut().expect("guarded").await }, if interrupt.is_some() => {
                    interrupt = None;
                }
                _ = sleep_until(stop_deadline) => break End::Stopped,
                status = child.wait(), if exited.is_none() => {
                    exited = status.ok();
                    // Its last lines may still be on the way.
                    gone_deadline = Some(Instant::now() + READERS_GRACE);
                }
                _ = sleep_until(gone_deadline) => break End::Gone,
            }
        };
        if !matches!(end, End::Turn { .. }) {
            let reason = if stopping { STOPPED } else { UNFINISHED };
            let closed = self.translator.close_open(reason);
            self.send_all(closed).await;
        }
        driven(end, stopping, exited)
    }

    async fn on_request(
        &mut self,
        id: RequestId,
        method: &str,
        params: &Value,
        replies: &mpsc::UnboundedSender<(RequestId, Answer)>,
        stop: &watch::Receiver<bool>,
    ) {
        // The app-server may be gone; its end shows elsewhere.
        let scope = Scope {
            files: &self.files,
            crew_wired: self.inv.mcp.is_some(),
            cwd: &self.inv.cwd,
            read_only: self.inv.permission_mode == PermissionMode::ReadOnly,
            question: self.inv.question,
            agent: &self.inv.agent,
        };
        let AskFor {
            kind,
            tool,
            input,
            item,
        } = match map_request(method, params, &scope) {
            Mapped::Reply(result) => {
                let _ = self.conn.reply(id, result).await;
                return;
            }
            Mapped::Declined { reply, note } => {
                let _ = self.conn.reply(id, reply).await;
                (self.hooks.note)(&note);
                return;
            }
            Mapped::Refuse(msg) => {
                let _ = self.conn.reply_error(id, NOT_HANDLED, &msg).await;
                return;
            }
            Mapped::Ask(ask) => ask,
        };
        match (self.hooks.ask)(&tool, input, item) {
            Ok(answer) => {
                self.asked.push((id.clone(), kind));
                let (replies, stop) = (replies.clone(), stop.clone());
                tokio::spawn(async move {
                    let answer = answer.await;
                    // Crew's answer to a stopping run is a cancel.
                    let stopping = *stop.borrow() || stop.has_changed().is_err();
                    let answer = match answer {
                        Ok(a) if !stopping && a.allow => Answer::Yes,
                        Ok(_) if !stopping => Answer::No,
                        _ => Answer::Cancel,
                    };
                    let _ = replies.send((id, answer));
                });
            }
            Err(e) => {
                crate::service::log(format!("couldn't ask about {tool}: {e}"));
                let _ = self.conn.reply(id, kind.reply(Answer::No)).await;
            }
        }
    }

    /// Replies to a request put to you, once. Later answers to it, as
    /// after a stop already cancelled it, are dropped.
    async fn answer(&mut self, id: RequestId, answer: Answer) {
        let Some(pos) = self.asked.iter().position(|(asked, _)| *asked == id) else {
            return;
        };
        let (id, kind) = self.asked.remove(pos);
        let _ = self.conn.reply(id, kind.reply(answer)).await;
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn start_error(e: &std::io::Error) -> String {
    if e.kind() == ErrorKind::NotFound {
        MISSING_CODEX.to_string()
    } else {
        format!("Couldn't start `codex`: {e}")
    }
}

fn exit_message(status: Option<ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status.map(|s| (s.code(), s.signal())) {
        Some((Some(code), _)) => format!("`codex app-server` exited with code {code}."),
        Some((None, Some(sig))) => format!("`codex app-server` was ended by signal {sig}."),
        _ => "`codex app-server` stopped before the turn ended.".to_string(),
    }
}

fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crew_core::ids::RunId;

    fn inv(mode: PermissionMode) -> CodexInvocation {
        CodexInvocation {
            bin: "codex".into(),
            agent: "Ada".into(),
            cwd: "/work/demo".into(),
            model: "gpt-test".into(),
            permission_mode: mode,
            question: false,
            effort: None,
            compact_at: None,
            developer_instructions: "Be brief.".into(),
            prompt: "go".into(),
            skill: None,
            resume: None,
            compact: false,
            images: Vec::new(),
            mcp: None,
            env: Vec::new(),
            trust: Vec::new(),
        }
    }

    /// Trusted for this app-server only, so Codex never writes the folder into its config.
    #[test]
    fn the_project_is_trusted_for_the_run_only() {
        let mut i = inv(PermissionMode::EditFiles);
        i.trust = vec!["/work/my.repo \"x\"".into()];
        assert_eq!(
            i.args(),
            [
                "app-server",
                "-c",
                r#"projects={"/work/my.repo \"x\""={trust_level="trusted"}}"#
            ]
        );
    }

    #[test]
    fn the_compact_limit_is_a_setting_of_the_run() {
        let mut i = inv(PermissionMode::EditFiles);
        assert_eq!(i.args(), ["app-server"]);
        i.compact_at = Some(150_000);
        assert_eq!(
            i.args(),
            ["app-server", "-c", "model_auto_compact_token_limit=150000"]
        );
    }

    #[test]
    fn permission_modes_map_to_sandbox_and_approvals() {
        let read = serde_json::to_value(inv(PermissionMode::ReadOnly).start_params()).unwrap();
        assert_eq!(
            read,
            json!({"cwd": "/work/demo", "model": "gpt-test", "approvalPolicy": "on-request",
                   "sandbox": "read-only", "developerInstructions": "Be brief."})
        );
        let turn =
            serde_json::to_value(inv(PermissionMode::ReadOnly).turn_params("thr", "go")).unwrap();
        assert_eq!(
            turn["sandboxPolicy"],
            json!({"type": "readOnly", "networkAccess": false})
        );
        let edit = serde_json::to_value(inv(PermissionMode::EditFiles).start_params()).unwrap();
        assert_eq!(edit["sandbox"], "workspace-write");
        assert_eq!(edit["approvalPolicy"], "untrusted");
        assert_eq!(
            edit["config"],
            json!({"sandbox_workspace_write": {"writable_roots": ["/work/demo"]}})
        );
        let turn =
            serde_json::to_value(inv(PermissionMode::EditFiles).turn_params("thr", "go")).unwrap();
        assert_eq!(
            turn["sandboxPolicy"]["writableRoots"],
            json!(["/work/demo"])
        );
        let resume =
            serde_json::to_value(inv(PermissionMode::EditFiles).resume_params("thr")).unwrap();
        assert_eq!(resume["threadId"], "thr");
        assert_eq!(resume["sandbox"], "workspace-write");
        assert_eq!(resume["approvalPolicy"], "untrusted");
        assert_eq!(resume["excludeTurns"], true);
        assert_eq!(resume["developerInstructions"], "Be brief.");
    }

    #[test]
    fn auto_writes_in_the_folder_and_asks_only_on_request() {
        let auto = inv(PermissionMode::Auto);
        let start = serde_json::to_value(auto.start_params()).unwrap();
        assert_eq!(start["sandbox"], "workspace-write");
        assert_eq!(start["approvalPolicy"], "on-request");
        assert_eq!(
            start["config"],
            json!({"sandbox_workspace_write": {"writable_roots": ["/work/demo"]}})
        );
        let resume = serde_json::to_value(auto.resume_params("thr")).unwrap();
        assert_eq!(resume["sandbox"], "workspace-write");
        assert_eq!(resume["approvalPolicy"], "on-request");
        let turn = serde_json::to_value(auto.turn_params("thr", "go")).unwrap();
        assert_eq!(turn["sandboxPolicy"]["type"], "workspaceWrite");
        let read =
            serde_json::to_value(inv(PermissionMode::ReadOnly).resume_params("thr")).unwrap();
        assert_eq!(read["approvalPolicy"], "on-request");
    }

    #[test]
    fn crew_mcp_is_passed_as_toml_settings_with_handoff_only() {
        let run = RunId::new();
        let mut i = inv(PermissionMode::ReadOnly);
        assert_eq!(i.args(), ["app-server"]);
        i.mcp = Some(McpWiring {
            crew_mcp_bin: "/work/bin/crew \"mcp\"".into(),
            run,
            crew_home: "/work/home".into(),
            report: false,
            review: false,
            approve_drafts: false,
            checks: None,
            block: Vec::new(),
            view_image: true,
            ask: false,
            question: false,
        });
        assert_eq!(
            i.args(),
            [
                "app-server".to_string(),
                "-c".into(),
                r#"mcp_servers.crew_run.command="/work/bin/crew \"mcp\"""#.into(),
                "-c".into(),
                format!(r#"mcp_servers.crew_run.args=["--run","{run}","--tools","handoff"]"#),
                "-c".into(),
                r#"mcp_servers.crew_run.env.CREW_HOME="/work/home""#.into(),
            ]
        );
    }

    #[test]
    fn the_tools_follow_what_the_run_may_do() {
        let run = RunId::new();
        let tools = |ask: bool, question: bool| {
            let mut i = inv(PermissionMode::ReadOnly);
            i.question = question;
            i.mcp = Some(McpWiring {
                crew_mcp_bin: "/work/bin/crew-mcp".into(),
                run,
                crew_home: "/work/home".into(),
                report: false,
                review: false,
                approve_drafts: false,
                checks: None,
                block: Vec::new(),
                view_image: false,
                ask,
                question,
            });
            let args = i.args();
            let start = format!(r#"mcp_servers.crew_run.args=["--run","{run}","--tools",""#);
            let found = args.iter().find_map(|a| a.strip_prefix(&start));
            found
                .unwrap_or_default()
                .trim_end_matches("\"]")
                .to_string()
        };
        assert_eq!(tools(false, false), "handoff,no_view_image");
        assert_eq!(tools(true, false), "handoff,ask_project,no_view_image");
        assert_eq!(tools(false, true), "question,no_view_image");
    }

    /// Codex would run what the project's own rules and hooks say.
    #[test]
    fn a_question_run_doesnt_trust_the_project() {
        let mut i = inv(PermissionMode::ReadOnly);
        i.question = true;
        i.trust = vec!["/work/demo".into(), "/work".into()];
        assert_eq!(
            i.args(),
            [
                "app-server",
                "-c",
                r#"projects={"/work/demo"={trust_level="untrusted"},"/work"={trust_level="untrusted"}}"#
            ]
        );
    }

    #[test]
    fn a_job_run_also_gets_report() {
        let run = RunId::new();
        let mut i = inv(PermissionMode::ReadOnly);
        i.mcp = Some(McpWiring {
            crew_mcp_bin: "/work/bin/crew-mcp".into(),
            run,
            crew_home: "/work/home".into(),
            report: true,
            review: false,
            approve_drafts: false,
            checks: None,
            block: Vec::new(),
            view_image: true,
            ask: false,
            question: false,
        });
        let tools =
            format!(r#"mcp_servers.crew_run.args=["--run","{run}","--tools","handoff,report"]"#);
        assert!(i.args().contains(&tools), "{:?}", i.args());
    }

    #[test]
    fn only_a_missing_thread_starts_a_new_one() {
        let rpc = |message: &str| CodexError::Rpc {
            code: -32600,
            message: message.into(),
            data: None,
        };
        assert!(thread_missing(&rpc("thread not found: abc")));
        assert!(thread_missing(&rpc("Thread Not Found")));
        assert!(!thread_missing(&rpc("model is not available")));
        assert!(!thread_missing(&CodexError::Closed));
    }

    #[test]
    fn colour_codes_are_dropped() {
        assert_eq!(
            plain("\u{1b}[2m2026\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m boom"),
            "2026 ERROR boom"
        );
    }

    #[test]
    fn mcp_config_sets_tool_timeout() {
        let run = RunId::new();
        let mut i = inv(PermissionMode::EditFiles);
        i.mcp = Some(McpWiring {
            crew_mcp_bin: "/work/bin/crew-mcp".into(),
            run,
            crew_home: "/work/home".into(),
            report: false,
            review: false,
            approve_drafts: false,
            checks: Some(630),
            block: Vec::new(),
            view_image: false,
            ask: false,
            question: false,
        });
        let args = i.args();
        assert!(
            args.contains(&"mcp_servers.crew_run.tool_timeout_sec=630".to_string()),
            "{args:?}"
        );
        let tools = format!(
            r#"mcp_servers.crew_run.args=["--run","{run}","--tools","handoff,no_view_image,checks"]"#
        );
        assert!(args.contains(&tools), "{args:?}");
    }
}
