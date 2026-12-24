use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use crew_core::ids::{ApprovalId, RunId, ThreadId};
use crew_core::store::Store;
use crew_proto::{ClientMsg, PROTO_VERSION, Request, ServerMsg, read_frame, write_frame};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{broadcast, mpsc};

use crate::approvals::stopped_answer;
use crate::peer::{self, Peer};
use crate::service::{Backlog, CliBins, Notice, Reply, Service};

pub const SOCKET_NAME: &str = "crewd.sock";
pub const LOCK_NAME: &str = "crewd.lock";
pub const DB_NAME: &str = "crew.db";
pub const WORKTREES_DIR: &str = "worktrees";

#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub max_runs: usize,
    pub claude_bin: Option<PathBuf>,
    pub codex_bin: Option<PathBuf>,
    pub grok_bin: Option<PathBuf>,
    pub agy_bin: Option<PathBuf>,
    /// Check the CLIs for updates at launch and every six hours. Off for
    /// tests, so they never run a real CLI's check.
    pub update_checks: bool,
    /// Where checks read each CLI's newest version. Off for tests.
    pub latest: crate::cli_updates::Latest,
    /// Runs go without it if it is `None` or missing.
    pub crew_mcp_bin: Option<PathBuf>,
    /// How long one minute of an agent's `max_run_minutes` lasts. Tests
    /// make it short.
    pub minute: Duration,
    /// How many notifications a subscriber may fall behind before crewd
    /// sends it `Resync` and hangs up.
    pub notice_buffer: usize,
    /// How long `Runtimes` waits for slow CLIs before answering with what
    /// it found on `PATH`. `None` is one second.
    pub runtimes_wait: Option<Duration>,
    /// Claude Code's home, whose sessions are shown read-only as terminal
    /// sessions. `None` turns them off. The `crewd` binary uses
    /// [`claude_home_from`].
    pub claude_home: Option<PathBuf>,
    /// Codex's home, read for the user's MCP servers so a lean run can turn them off. `None`
    /// reads nothing.
    pub codex_home: Option<PathBuf>,
    /// Grok's home, read for the user's MCP servers so a question's run can be denied them.
    pub grok_home: Option<PathBuf>,
    /// For tests only: extra time each change count of a channel overview
    /// takes, to make counts slow. Leave it at zero.
    pub count_delay: Duration,
    /// For tests only: never generate thread titles, whatever the setting
    /// says, so the fake CLIs see only the runs a test starts.
    pub no_title_runs: bool,
    pub gh_bin: Option<PathBuf>,
    /// How long one `gh` call may take. `None` is 20 seconds.
    pub gh_timeout: Option<Duration>,
    pub usage: crate::UsageOptions,
    pub library: crate::LibraryOptions,
    /// For tests only: how long a check tool waits before answering "still
    /// running". `None` follows the run's CLI.
    pub check_reply_deadline: Option<Duration>,
    /// For tests only: the PATH checks and installs run with.
    pub check_path: Option<std::ffi::OsString>,
}

/// Claude Code's home: `CREW_CLAUDE_HOME`, else `CLAUDE_CONFIG_DIR` (where
/// Claude Code itself keeps it when set), else `~/.claude`. Empty values
/// count as unset.
pub fn claude_home_from(
    crew_claude_home: Option<std::ffi::OsString>,
    claude_config_dir: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let set = |v: Option<std::ffi::OsString>| v.filter(|v| !v.is_empty());
    set(crew_claude_home)
        .or_else(|| set(claude_config_dir))
        .map(PathBuf::from)
        .or_else(|| set(home).map(|h| PathBuf::from(h).join(".claude")))
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            max_runs: 2,
            claude_bin: None,
            codex_bin: None,
            grok_bin: None,
            agy_bin: None,
            update_checks: false,
            latest: Default::default(),
            crew_mcp_bin: default_crew_mcp_bin(),
            minute: Duration::from_secs(60),
            notice_buffer: 4096,
            runtimes_wait: None,
            count_delay: Duration::ZERO,
            claude_home: None,
            codex_home: None,
            grok_home: None,
            no_title_runs: false,
            gh_bin: None,
            gh_timeout: None,
            usage: crate::UsageOptions::off(),
            library: crate::LibraryOptions::default(),
            check_reply_deadline: None,
            check_path: None,
        }
    }
}

pub fn default_crew_mcp_bin() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("crew-mcp"))
}

fn usable_crew_mcp(bin: Option<PathBuf>) -> Option<PathBuf> {
    let bin = bin?;
    match std::fs::canonicalize(&bin) {
        Ok(path) if path.is_file() => Some(path),
        _ => {
            log(format!(
                "{} not found, agents run without handoffs and permission prompts",
                bin.display()
            ));
            None
        }
    }
}

fn log(msg: impl std::fmt::Display) {
    eprintln!("crewd: {msg}");
}

pub async fn serve(home: &Path, opts: ServeOptions) -> anyhow::Result<()> {
    let mut sigint = signal(SignalKind::interrupt()).context("handling SIGINT")?;
    let mut sigterm = signal(SignalKind::terminate()).context("handling SIGTERM")?;
    let mut sighup = signal(SignalKind::hangup()).context("handling SIGHUP")?;
    let signals = async move {
        tokio::select! {
            _ = sigint.recv() => log("got SIGINT"),
            _ = sigterm.recv() => log("got SIGTERM"),
            _ = sighup.recv() => log("got SIGHUP"),
        }
    };
    serve_until(home, opts, signals).await
}

pub async fn serve_until(
    home: &Path,
    opts: ServeOptions,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)
        .with_context(|| format!("creating {}", home.display()))?;
    // Also tightens a home that already existed. The socket is bound in
    // here, so it is never reachable by others even before its chmod.
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("setting the mode of {}", home.display()))?;

    // Held for as long as this daemon runs. Taken before anything touches
    // the database, so a second crewd can't disturb the live one.
    let sock = home.join(SOCKET_NAME);
    if UnixStream::connect(&sock).await.is_ok() {
        return Err(AlreadyRunning(sock).into());
    }
    let _lock = lock_home(home, &sock)?;

    let store = Store::open(&home.join(DB_NAME)).context("opening the database")?;
    let interrupted = store.mark_unfinished_runs_interrupted()?;
    if interrupted > 0 {
        log(format!(
            "marked {interrupted} unfinished runs as interrupted"
        ));
    }

    // We hold the lock, so any socket left here is stale.
    if sock.symlink_metadata().is_ok() {
        std::fs::remove_file(&sock).context("removing the stale socket")?;
    }
    let listener =
        UnixListener::bind(&sock).with_context(|| format!("binding {}", sock.display()))?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    log(format!("listening on {}", sock.display()));

    // crew-mcp runs in the agent's folder and git runs in the project, so
    // both get absolute paths.
    let abs_home =
        std::fs::canonicalize(home).with_context(|| format!("resolving {}", home.display()))?;
    let service = Service::new(
        store,
        opts.max_runs,
        CliBins {
            claude: opts.claude_bin,
            codex: opts.codex_bin,
            grok: opts.grok_bin,
            agy: opts.agy_bin,
            runtimes_wait: opts.runtimes_wait,
            no_title_runs: opts.no_title_runs,
            latest: opts.latest,
        },
        abs_home.join(WORKTREES_DIR),
        usable_crew_mcp(opts.crew_mcp_bin).map(|bin| (bin, abs_home.clone())),
        opts.minute,
        opts.notice_buffer,
    );
    service.set_count_delay(opts.count_delay);
    service.set_gh(opts.gh_bin, opts.gh_timeout);
    service.set_check_reply_deadline(opts.check_reply_deadline);
    service.checks().set_path(opts.check_path);
    service.end_leftovers();
    service.finish_removals();
    // Folders may have gained or lost repos while crewd was off. Walking
    // them can take a while, so it runs beside serving; clients hear of
    // each change.
    let refresher = service.clone();
    tokio::task::spawn_blocking(move || refresher.refresh_kinds());
    service.clean_snapshots();
    service.migrate_lean();
    service.sweep_server_files();
    service.sweep_scratch();
    service.sweep_removing();
    service.sweep_starts();
    let sweeper = service.sweep_blocked();
    let updates = opts.update_checks.then(|| service.watch_updates());
    let jobs = service.run_jobs();
    let pruner = service.prune_quiet();
    let packer = service.pack_events();
    let prs = service.watch_prs();
    let (stop_terminal, terminal_stopped) = tokio::sync::oneshot::channel();
    if let Some(home) = &opts.claude_home {
        service.set_claude_home(home.clone());
    }
    if let Some(home) = &opts.codex_home {
        service.set_codex_home(home.clone());
    }
    if let Some(home) = opts.grok_home {
        service.set_grok_home(home);
    }
    service.set_library(crate::library::Library::new(
        opts.library,
        &abs_home,
        opts.claude_home.as_deref(),
        opts.codex_home.as_deref(),
    ));
    let terminal = opts
        .claude_home
        .map(|claude_home| service.watch_terminal(claude_home, terminal_stopped));
    service.clean_test_builds();
    let usage = service.start_usage(opts.usage);
    service.recover_asks();
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let accepted = tokio::select! {
            _ = &mut shutdown => break,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, _)) => {
                let service = service.clone();
                tokio::spawn(async move {
                    if let Err(e) = connection(service, stream).await {
                        log(format!("connection ended with an error: {e}"));
                    }
                });
            }
            Err(e) => {
                log(format!("accept failed: {e}"));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }

    log("shutting down, stopping all runs");
    sweeper.abort();
    if let Some(updates) = updates {
        updates.abort();
    }
    jobs.abort();
    pruner.abort();
    packer.abort();
    prs.abort();
    usage.stop().await;
    drop(listener);
    if let Err(e) = std::fs::remove_file(&sock) {
        log(format!("couldn't remove {}: {e}", sock.display()));
    }
    let _ = stop_terminal.send(());
    if let Some(terminal) = terminal {
        let _ = terminal.await;
    }
    service.shutdown().await;
    log("stopped");
    Ok(())
}

/// Another crewd already serves this home. Not a crash: the `crewd`
/// binary exits 0 on it.
#[derive(Debug)]
pub struct AlreadyRunning(pub PathBuf);

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "crewd is already running on {}", self.0.display())
    }
}

impl std::error::Error for AlreadyRunning {}

fn lock_home(home: &Path, sock: &Path) -> anyhow::Result<Flock<File>> {
    let path = home.join(LOCK_NAME);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(lock) => Ok(lock),
        Err((_, Errno::EWOULDBLOCK)) => Err(AlreadyRunning(sock.to_path_buf()).into()),
        Err((_, e)) => Err(e).with_context(|| format!("locking {}", path.display())),
    }
}

async fn respond(
    w: &mut OwnedWriteHalf,
    id: u64,
    result: Result<serde_json::Value, String>,
) -> io::Result<()> {
    write_frame(w, &ServerMsg::Response { id, result }).await
}

pub const NOT_FROM_AGENTS: &str = "Not allowed from inside an agent run.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Client,
    Agent(Option<RunId>),
}

/// What a connection from inside an agent run may ask: hand off, ask
/// another project, ask you for a permission and, in a job run, report what it found, all only
/// for its own run. crew-mcp needs nothing else. A connection whose run
/// couldn't be told may only say hello.
fn agent_may(req: &Request, own: Option<RunId>) -> bool {
    match req {
        Request::Hello { .. } => true,
        Request::Handoff { run, .. }
        | Request::AskProject { run, .. }
        | Request::AttachImage { run, .. }
        | Request::RunCheck { run, .. }
        | Request::ViewImage { run, .. }
        | Request::PermissionAsk { run, .. }
        | Request::Report { run, .. }
        | Request::ReviewTool { run, .. } => own == Some(*run),
        _ => false,
    }
}

async fn peer_of(service: &Service, pid: Option<i32>) -> Who {
    let runs = service.live_run_pids();
    if runs.is_empty() {
        return Who::Client;
    }
    let pids: Vec<i32> = runs.iter().map(|(pid, _)| *pid).collect();
    let peer = tokio::task::spawn_blocking(move || peer::classify(pid, &pids, peer::proc_info))
        .await
        .unwrap_or(Peer::Agent(None));
    match peer {
        Peer::Client => Who::Client,
        Peer::Agent(found) => Who::Agent(
            found.and_then(|f| runs.iter().find(|(pid, _)| *pid == f).map(|(_, run)| *run)),
        ),
    }
}

async fn connection(service: Service, stream: UnixStream) -> io::Result<()> {
    let (uid, pid) = match stream.peer_cred() {
        Ok(cred) => (cred.uid(), cred.pid()),
        // The client already left, as an "is crewd running?" probe does.
        Err(e) if e.kind() == io::ErrorKind::NotConnected => return Ok(()),
        Err(e) => return Err(e),
    };
    if uid != nix::unistd::getuid().as_raw() {
        log(format!("refused a client running as uid {uid}"));
        return Ok(());
    }
    let (mut rd, mut wr) = stream.into_split();

    let Some(ClientMsg::Request { id, req }) = read_frame(&mut rd).await? else {
        return Ok(());
    };
    match req {
        Request::Hello { version } if version == PROTO_VERSION => {
            respond(&mut wr, id, Ok(serde_json::Value::Null)).await?;
        }
        Request::Hello { version } => {
            let msg = format!(
                "crewd speaks protocol {PROTO_VERSION}, client speaks {version}. Restart crewd."
            );
            return respond(&mut wr, id, Err(msg)).await;
        }
        _ => return respond(&mut wr, id, Err("Send Hello first.".into())).await,
    }
    let peer = peer_of(&service, pid).await;

    // Frames are read in their own task: `read_frame` is not safe to cancel
    // inside `select!`, a channel receive is.
    let (req_tx, req_rx) = mpsc::channel(32);
    let reader = tokio::spawn(async move {
        loop {
            match read_frame::<_, ClientMsg>(&mut rd).await {
                Ok(Some(msg)) => {
                    if req_tx.send(msg).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    log(format!("bad frame from a client: {e}"));
                    break;
                }
            }
        }
    });
    let result = requests_and_notices(&service, &mut wr, req_rx, peer).await;
    reader.abort();
    result
}

/// Permission asks made on one connection that still wait for an answer,
/// by request id. Whatever is left when the connection ends is cancelled:
/// nobody would hear the answer.
struct Asks {
    service: Service,
    waiting: HashMap<u64, ApprovalId>,
}

type TerminalAnswer = (u64, String, Result<Backlog, String>);

#[derive(Default)]
struct Joining {
    /// Items that came meanwhile, sent after the backlog.
    held: Vec<Notice>,
    cancelled: bool,
}

/// Terminal sessions one connection subscribes to, each with the serial
/// its backlog covered. Each counts as a subscriber until the connection
/// ends.
struct TerminalSubs {
    service: Service,
    seen: HashMap<String, u64>,
    joining: HashMap<String, Joining>,
    answers: mpsc::Receiver<TerminalAnswer>,
}

impl Drop for TerminalSubs {
    fn drop(&mut self) {
        self.answers.close();
        while let Ok((_, session, result)) = self.answers.try_recv() {
            if result.is_ok() {
                self.service.unsubscribe_terminal(&session);
            }
        }
        for (session, _) in self.seen.drain() {
            self.service.unsubscribe_terminal(&session);
        }
    }
}

impl Drop for Asks {
    fn drop(&mut self) {
        for (_, approval) in self.waiting.drain() {
            self.service.abandon_permission(approval);
        }
    }
}

async fn next_notice(
    notices: &mut Option<broadcast::Receiver<Notice>>,
) -> Result<Notice, broadcast::error::RecvError> {
    match notices {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Whether a connection gets a notice, and so gets each notice at most
/// once. `all` is the serial a `SubscribeAll` snapshot covered, if any;
/// `subscribed` maps each subscribed thread to the serial its backlog
/// covered, and `terminals` each subscribed terminal session to the
/// serial its backlog covered.
fn wanted(
    n: &Notice,
    all: Option<u64>,
    subscribed: &HashMap<ThreadId, u64>,
    terminals: &HashMap<String, u64>,
) -> bool {
    let by_thread = n
        .thread
        .and_then(|t| subscribed.get(&t))
        .is_some_and(|seen| n.serial > *seen);
    let by_all = all.is_some_and(|seen| n.serial > seen);
    match n.msg {
        // Too many for everyone: only for the thread's subscribers.
        ServerMsg::Event { .. } => by_thread,
        ServerMsg::TerminalEvent { ref session, .. } => {
            terminals.get(session).is_some_and(|seen| n.serial > *seen)
        }
        // A session's own subscribers need these even without SubscribeAll.
        ServerMsg::TerminalSessionReset { ref session }
        | ServerMsg::TerminalSessionRemoved { id: ref session } => {
            by_all || terminals.get(session).is_some_and(|seen| n.serial > *seen)
        }
        _ => by_thread || by_all,
    }
}

/// Runs keep going after the client leaves. Requests that wait on a person or on git run in
/// their own tasks, so later requests are not held up.
async fn requests_and_notices(
    service: &Service,
    wr: &mut OwnedWriteHalf,
    mut req_rx: mpsc::Receiver<ClientMsg>,
    peer: Who,
) -> io::Result<()> {
    let mut subscribed: HashMap<ThreadId, u64> = HashMap::new();
    let mut all: Option<u64> = None;
    // Taken on the first Subscribe, so a connection that only asks never
    // falls behind.
    let mut notices: Option<broadcast::Receiver<Notice>> = None;
    // Said ControlHello: an AI tool through Crew's MCP server.
    let mut controlled = false;
    // Answers to requests handled in their own tasks.
    let (answer_tx, mut answer_rx) = mpsc::channel::<(u64, Reply)>(8);
    // Messages for this connection only, and the answer after them, in order.
    let (frame_tx, mut frame_rx) = mpsc::channel::<ServerMsg>(32);
    let mut asks = Asks {
        service: service.clone(),
        waiting: HashMap::new(),
    };
    let (terminal_tx, terminal_rx) = mpsc::channel::<TerminalAnswer>(8);
    let mut terminals = TerminalSubs {
        service: service.clone(),
        seen: HashMap::new(),
        joining: HashMap::new(),
        answers: terminal_rx,
    };
    loop {
        tokio::select! {
            Some((id, session, result)) = terminals.answers.recv() => {
                let joining = terminals.joining.remove(&session).unwrap_or_default();
                match result {
                    Ok(_) if joining.cancelled => {
                        service.unsubscribe_terminal(&session);
                        respond(wr, id, Ok(serde_json::Value::Null)).await?;
                    }
                    Ok(backlog) => {
                        if terminals.seen.insert(session.clone(), backlog.serial).is_some() {
                            service.unsubscribe_terminal(&session);
                        }
                        respond(wr, id, Ok(serde_json::Value::Null)).await?;
                        for msg in &backlog.msgs {
                            write_frame(wr, msg).await?;
                        }
                        for n in joining.held {
                            if n.serial > backlog.serial {
                                write_frame(wr, &n.msg).await?;
                            }
                        }
                    }
                    Err(e) => respond(wr, id, Err(e)).await?,
                }
            }
            Some((id, result)) = answer_rx.recv() => {
                asks.waiting.remove(&id);
                respond(wr, id, result).await?;
            }
            Some(msg) = frame_rx.recv() => write_frame(wr, &msg).await?,
            msg = req_rx.recv() => {
                let Some(ClientMsg::Request { id, req }) = msg else {
                    return Ok(());
                };
                if let Who::Agent(own) = peer
                    && !agent_may(&req, own)
                {
                    respond(wr, id, Err(NOT_FROM_AGENTS.into())).await?;
                    continue;
                }
                // An AI tool through Crew's MCP server, or an agent, may
                // not approve a review unless you let AI do that.
                if matches!(req, Request::ControlHello) {
                    controlled = true;
                }
                if (controlled || matches!(peer, Who::Agent(_)))
                    && let Some(why) =
                        crate::review_drafts::ai_refusal(&req, service.ai_approval())
                {
                    respond(wr, id, Err(why.into())).await?;
                    continue;
                }
                match req {
                    Request::Subscribe { thread } => {
                        // Taken before the backlog is read, so nothing falls
                        // between the two.
                        notices.get_or_insert_with(|| service.notices());
                        match service.subscribe(thread) {
                            Ok(backlog) => {
                                respond(wr, id, Ok(serde_json::Value::Null)).await?;
                                for msg in &backlog.msgs {
                                    write_frame(wr, msg).await?;
                                }
                                subscribed.insert(thread, backlog.serial);
                            }
                            Err(e) => respond(wr, id, Err(e.to_string())).await?,
                        }
                    }
                    Request::SubscribeAll => {
                        notices.get_or_insert_with(|| service.notices());
                        match service.snapshot() {
                            Ok((snapshot, serial)) => {
                                respond(wr, id, Ok(serde_json::Value::Null)).await?;
                                write_frame(wr, &snapshot).await?;
                                all = Some(serial);
                            }
                            Err(e) => respond(wr, id, Err(e.to_string())).await?,
                        }
                    }
                    Request::SubscribeTerminal { session } => {
                        if terminals.joining.contains_key(&session) {
                            let msg = "Already subscribing to that terminal session.";
                            respond(wr, id, Err(msg.into())).await?;
                            continue;
                        }
                        // Taken before the backlog is read, so nothing falls
                        // between the two.
                        notices.get_or_insert_with(|| service.notices());
                        terminals.joining.insert(session.clone(), Joining::default());
                        // Reading the backlog can take a while: answered
                        // when it is ready.
                        let (svc, tx) = (service.clone(), terminal_tx.clone());
                        tokio::spawn(async move {
                            let result = match svc.subscribe_terminal(&session).await {
                                Ok(()) => Ok(svc.terminal_backlog(&session)),
                                Err(e) => Err(e),
                            };
                            if let Err(mpsc::error::SendError((_, session, Ok(_)))) =
                                tx.send((id, session, result)).await
                            {
                                svc.unsubscribe_terminal(&session);
                            }
                        });
                    }
                    Request::UnsubscribeTerminal { session } => {
                        if let Some(joining) = terminals.joining.get_mut(&session) {
                            joining.cancelled = true;
                        }
                        if terminals.seen.remove(&session).is_some() {
                            service.unsubscribe_terminal(&session);
                        }
                        respond(wr, id, Ok(serde_json::Value::Null)).await?;
                    }
                    Request::Hello { .. } => {
                        respond(wr, id, Err("Hello was already sent.".into())).await?;
                    }
                    Request::PermissionAsk { run, tool, input, tool_use_id } => {
                        match service.ask_permission(run, &tool, input, tool_use_id) {
                            Ok(wait) => {
                                if let Some(approval) = wait.approval {
                                    asks.waiting.insert(id, approval);
                                }
                                let tx = answer_tx.clone();
                                tokio::spawn(async move {
                                    // A dropped sender means the run is gone.
                                    let answer =
                                        wait.answer.await.unwrap_or_else(|_| stopped_answer());
                                    let result =
                                        serde_json::to_value(answer).map_err(|e| e.to_string());
                                    let _ = tx.send((id, result)).await;
                                });
                            }
                            Err(e) => respond(wr, id, Err(e)).await?,
                        }
                    }
                    Request::InstallLibrarySkill { slug, runtimes, name, replace, hash } => {
                        let (svc, tx) = (service.clone(), frame_tx.clone());
                        tokio::spawn(async move {
                            let result = svc
                                .install_library_skill(slug, runtimes, name, replace, hash, tx.clone())
                                .await;
                            let _ = tx.send(ServerMsg::Response { id, result }).await;
                        });
                    }
                    req @ (Request::ThreadDiff { .. }
                    | Request::Commit { .. }
                    | Request::Discard { .. }
                    // Waits for stopped runs, then git in every thread.
                    | Request::ArchiveChannel { .. }
                    | Request::RestorePreview { .. }
                    | Request::RestoreRun { .. }
                    | Request::UndoRestore { .. }
                    | Request::ChannelOverview { .. }
                    | Request::ThreadSummaries { .. }
                    | Request::Skills { .. }
                    | Request::Runtimes
                    | Request::RuntimeConnections
                    | Request::CheckUpdates
                    | Request::ConnectCli { .. }
                    | Request::DisconnectCli { .. }
                    // These wait for `gh` and for git over the network.
                    | Request::CheckPrs
                    | Request::OpenPr { .. }
                    // These wait for a model.
                    | Request::SuggestCommitMessage { .. }
                    | Request::SuggestPr { .. }
                    | Request::CleanUp { .. }
                    | Request::DiskUsage
                    | Request::BuildFolders { .. }
                    | Request::FreeDisk { .. }
                    | Request::PrsToTry { .. }
                    | Request::StartTestBuild { .. }
                    | Request::StopTestBuild { .. }
                    | Request::PrDetails { .. }
                    | Request::PrThreads { .. }
                    | Request::PrAct { .. }
                    | Request::LookUpPr { .. }
                    | Request::StartReview { .. }
                    | Request::UpdateReview { .. }
                    | Request::ReviewTool { .. }
                    | Request::SendReview { .. }
                    | Request::CheckFile { .. }
                    // These copy files, and run git in each repo.
                    | Request::StartFromReply { .. }
                    | Request::ReplyFiles { .. }
                    | Request::EditQueued { .. }
                    | Request::TakeBack { .. }
                    | Request::SteerNow { .. }
                    // These wait for GitHub.
                    | Request::LibraryIndex { .. }
                    | Request::LibraryItem { .. }
                    | Request::AddLibraryAgent { .. }
                    | Request::ApplyLibraryUpdate { .. }
                    | Request::AddLibraryTeam { .. }
                    // These run a project's commands for minutes.
                    | Request::TryCheck { .. }
                    | Request::InstallSuggestion { .. }) => {
                        let (svc, tx) = (service.clone(), answer_tx.clone());
                        tokio::spawn(async move {
                            let result = svc.handle(req).await;
                            let _ = tx.send((id, result)).await;
                        });
                    }
                    other => {
                        let result = service.handle(other).await;
                        respond(wr, id, result).await?;
                    }
                }
            }
            notice = next_notice(&mut notices) => match notice {
                Ok(n) => {
                    if let ServerMsg::TerminalEvent { session, .. } = &n.msg
                        && let Some(joining) = terminals.joining.get_mut(session)
                        && !joining.cancelled
                    {
                        joining.held.push(n);
                    } else if wanted(&n, all, &subscribed, &terminals.seen) {
                        write_frame(wr, &n.msg).await?;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    log(format!(
                        "a client fell behind and missed {missed} notifications, asking it to resync"
                    ));
                    return write_frame(wr, &ServerMsg::Resync).await;
                }
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(serial: u64, msg: ServerMsg) -> Notice {
        Notice {
            serial,
            thread: None,
            msg,
        }
    }

    #[test]
    fn agent_runs_may_not_ask_for_usage() {
        let own = Some(RunId::new());
        for req in [
            Request::UsageSummary {
                day_starts_ms: vec![0],
                until_ms: 1,
            },
            Request::UsageFirst,
            Request::UsageLimits,
            Request::SetLiveLimits { on: false },
        ] {
            assert!(!agent_may(&req, None));
            assert!(!agent_may(&req, own));
        }
    }

    #[test]
    fn agents_ask_only_as_their_own_run() {
        let (a, b) = (RunId::new(), RunId::new());
        let handoff = |run| Request::Handoff {
            run,
            agent: "Forge".into(),
            brief: "x".into(),
        };
        let ask = |run| Request::PermissionAsk {
            run,
            tool: "Bash".into(),
            input: serde_json::Value::Null,
            tool_use_id: None,
        };
        assert!(agent_may(&handoff(a), Some(a)));
        assert!(agent_may(&ask(a), Some(a)));
        assert!(!agent_may(&handoff(b), Some(a)));
        assert!(!agent_may(&ask(b), Some(a)));
        assert!(!agent_may(&handoff(a), None));
        assert!(!agent_may(&ask(a), None));
        let hello = Request::Hello {
            version: PROTO_VERSION,
        };
        assert!(agent_may(&hello, None));
        assert!(!agent_may(&Request::StopAll, Some(a)));
    }

    #[test]
    fn agents_ask_a_project_as_their_own_run_and_never_answer_the_card() {
        let (a, b) = (RunId::new(), RunId::new());
        let ask = |run| Request::AskProject {
            run,
            project: "supakit".into(),
            text: "When does the week start?".into(),
            changes_files: false,
            agent: None,
        };
        assert!(agent_may(&ask(a), Some(a)));
        assert!(!agent_may(&ask(b), Some(a)));
        assert!(!agent_may(&ask(a), None));
        let project = crew_core::ids::ProjectId::new();
        for req in [
            Request::AnswerAsk {
                approval: crew_core::ids::ApprovalId::new(),
                allow: true,
                always: true,
                text: None,
                agent: None,
            },
            Request::RetryAsk {
                ask: crew_core::ids::AskId::new(),
            },
            Request::SetAsksOn { project, on: true },
        ] {
            assert!(!agent_may(&req, Some(a)));
        }
    }

    #[test]
    fn a_job_run_reports_only_as_its_own_run() {
        let (a, b) = (RunId::new(), RunId::new());
        let report = |run| Request::Report {
            run,
            found: true,
            summary: Some("3 new PRs".into()),
        };
        assert!(agent_may(&report(a), Some(a)));
        assert!(!agent_may(&report(b), Some(a)));
        assert!(!agent_may(&report(a), None));
    }

    #[test]
    fn claude_home_prefers_crew_then_claude_settings() {
        let v = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(
            claude_home_from(v("/work/a"), v("/work/b"), v("/work/h")),
            Some(PathBuf::from("/work/a"))
        );
        assert_eq!(
            claude_home_from(v(""), v("/work/b"), v("/work/h")),
            Some(PathBuf::from("/work/b"))
        );
        assert_eq!(
            claude_home_from(None, None, v("/work/h")),
            Some(PathBuf::from("/work/h/.claude"))
        );
        assert_eq!(claude_home_from(None, v(""), None), None);
    }

    #[test]
    fn terminal_subscribers_hear_resets_and_removals() {
        let none: HashMap<ThreadId, u64> = HashMap::new();
        let no_terminals: HashMap<String, u64> = HashMap::new();
        let mut terminals = HashMap::new();
        terminals.insert("s1".to_string(), 5u64);
        for msg in [
            ServerMsg::TerminalSessionReset {
                session: "s1".into(),
            },
            ServerMsg::TerminalSessionRemoved { id: "s1".into() },
        ] {
            assert!(wanted(&notice(6, msg.clone()), None, &none, &terminals));
            assert!(!wanted(&notice(5, msg.clone()), None, &none, &terminals));
            assert!(!wanted(&notice(6, msg.clone()), None, &none, &no_terminals));
            assert!(wanted(&notice(6, msg), Some(0), &none, &no_terminals));
        }
    }
}
