use std::collections::VecDeque;
use std::io::ErrorKind;
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crew_core::claude::{ClaudeInvocation, StreamParser};
use crew_core::event::Event;
use crew_core::store::AgentPriority;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe;
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

pub const MISSING_CLAUDE: &str = "Couldn't start `claude`. Is Claude Code installed?";

/// Reads a CLI's stdout lines into Crew's events.
pub trait LineParser: Send {
    fn parse(&mut self, line: &str) -> Vec<Event>;
}

impl LineParser for StreamParser {
    fn parse(&mut self, line: &str) -> Vec<Event> {
        StreamParser::parse(self, line)
    }
}

/// A CLI that prints Claude Code's stream-json: how to name it and read it.
pub struct StreamCli {
    pub name: &'static str,
    pub missing: &'static str,
    pub parser: fn() -> Box<dyn LineParser>,
}

pub const CLAUDE: StreamCli = StreamCli {
    name: "claude",
    missing: MISSING_CLAUDE,
    parser: || Box::new(StreamParser::new()),
};

/// Time between SIGINT and SIGTERM when stopping.
const TERM_AFTER: Duration = Duration::from_secs(3);
/// Time between SIGTERM and SIGKILL when stopping.
const KILL_AFTER: Duration = Duration::from_secs(5);
/// Something it started in the background can keep it alive far longer, so after this it is ended
/// like a stop.
const TURN_EXIT_WAIT: Duration = Duration::from_secs(3);
pub(crate) const STDERR_TAIL: usize = 20;
pub(crate) const EVENT_BUFFER: usize = 1024;
/// How long the output readers may run on after the process is gone. A
/// leftover child that holds the pipes would otherwise keep them open.
pub(crate) const READERS_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum RunOutcome {
    Done,
    Failed(String),
    Stopped,
}

/// Dropping the handle stops the run, as [`RunHandle::stop`] does.
pub struct RunHandle {
    pid: PidSlot,
    stop_tx: watch::Sender<bool>,
}

/// Where a run's pid goes once its process starts. The process is its own process group.
#[derive(Clone, Default)]
pub struct PidSlot(Arc<Mutex<Started>>);

#[derive(Default)]
struct Started {
    pid: Option<u32>,
    record: Option<PathBuf>,
}

impl PidSlot {
    pub(crate) fn set(&self, pid: u32) {
        self.change(|s| s.pid = Some(pid));
    }

    fn get(&self) -> Option<u32> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).pid
    }

    pub(crate) fn record_in(&self, record: PathBuf) {
        self.change(|s| s.record = Some(record));
    }

    fn change(&self, change: impl FnOnce(&mut Started)) {
        let mut started = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut started);
        if let (Some(pid), Some(record)) = (started.pid, &started.record) {
            crate::leftovers::note(record, pid as i32);
        }
    }
}

impl RunHandle {
    /// The process id, or `None` if the process didn't start (yet).
    pub fn pid(&self) -> Option<u32> {
        self.pid.get()
    }

    /// Notes the process in `record` as soon as it starts, for the next crewd.
    pub(crate) fn record_in(&self, record: PathBuf) {
        self.pid.record_in(record);
    }

    /// Like [`RunHandle::idle`], plus the slot for its pid.
    pub fn starting() -> (RunHandle, watch::Receiver<bool>, PidSlot) {
        let (handle, stop_rx) = RunHandle::idle();
        let slot = handle.pid.clone();
        (handle, stop_rx, slot)
    }

    /// Safe to call more than once or after exit.
    pub fn stop(&self) {
        self.stop_tx.send_replace(true);
    }

    pub fn is_stopped(&self) -> bool {
        *self.stop_tx.borrow()
    }

    /// A handle with no process, for work done before one starts. The
    /// receiver sees a stop, and also the handle being dropped.
    pub fn idle() -> (RunHandle, watch::Receiver<bool>) {
        let (stop_tx, stop_rx) = watch::channel(false);
        (
            RunHandle {
                pid: PidSlot::default(),
                stop_tx,
            },
            stop_rx,
        )
    }
}

pub fn spawn_setup(
    command: &str,
    cwd: &Path,
    stop_rx: watch::Receiver<bool>,
    priority: AgentPriority,
    tmpdir: Option<&Path>,
) -> (mpsc::Receiver<String>, JoinHandle<RunOutcome>) {
    let (rx, join, _) = spawn_command("setup command", command, cwd, stop_rx, priority, tmpdir);
    (rx, join)
}

/// Runs `command` with `sh -lc` in `cwd`, in its own process group, streaming stdout and stderr together
/// in order. A stop on `stop_rx` ends it as for a run; a failure holds the last lines, after a first line
/// that names it `what`. When the command exits its whole group is killed, so background children stop too.
/// Also gives the group's id, when it started.
pub fn spawn_command(
    what: &str,
    command: &str,
    cwd: &Path,
    mut stop_rx: watch::Receiver<bool>,
    priority: AgentPriority,
    tmpdir: Option<&Path>,
) -> (mpsc::Receiver<String>, JoinHandle<RunOutcome>, Option<i32>) {
    let what = what.to_string();
    let (tx, rx) = mpsc::channel(EVENT_BUFFER);
    let failed = |e: &dyn std::fmt::Display| {
        let msg = format!("Couldn't start the {what}: {e}");
        tokio::spawn(async { RunOutcome::Failed(msg) })
    };
    // One pipe for both streams keeps their lines in the order written.
    let (read, write) = match output_pipe() {
        Ok(pipe) => pipe,
        Err(e) => return (rx, failed(&e), None),
    };
    let mut cmd = Command::new("sh");
    cmd.arg("-lc")
        .arg(command)
        .current_dir(cwd)
        // A run's id means nothing to what this starts, even when crewd runs inside one.
        .env_remove("CREW_RUN_ID")
        .stdin(Stdio::null())
        .stdout(write.0)
        .stderr(write.1)
        .process_group(0);
    if let Some(dir) = tmpdir {
        cmd.env("TMPDIR", format!("{}/", dir.display()));
    }
    set_priority(&mut cmd, priority);
    set_build_caps(&mut cmd, priority, cwd, &[]);
    let spawned = cmd.spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return (rx, failed(&e), None),
    };
    let pgid = child.id().map(|p| Pid::from_raw(p as i32));
    let group = pgid.map(Pid::as_raw);
    let mut guard = Group(pgid);
    let tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL)));
    let reader = tokio::spawn(read_lines(read, tx, tail.clone()));

    let join = tokio::spawn(async move {
        let exited = tokio::select! {
            status = child.wait() => Some(status),
            // A stop, or the handle being dropped.
            _ = stop_rx.wait_for(|stop| *stop) => None,
        };
        let Some(status) = exited else {
            escalate(&mut child, pgid).await;
            guard.kill();
            join_until(reader, tokio::time::Instant::now() + READERS_GRACE).await;
            return RunOutcome::Stopped;
        };
        guard.kill();
        join_until(reader, tokio::time::Instant::now() + READERS_GRACE).await;
        let tail = std::mem::take(&mut *tail.lock().unwrap_or_else(PoisonError::into_inner));
        match status {
            Ok(s) if s.success() => RunOutcome::Done,
            Ok(s) => {
                let head = match (s.code(), s.signal()) {
                    (Some(code), _) => format!("The {what} exited with code {code}."),
                    (None, Some(sig)) => format!("The {what} was ended by signal {sig}."),
                    (None, None) => format!("The {what} exited: {s}."),
                };
                let mut lines = vec![head];
                lines.extend(tail);
                RunOutcome::Failed(lines.join("\n"))
            }
            Err(e) => RunOutcome::Failed(format!("Lost track of the setup command: {e}")),
        }
    });
    (rx, join, group)
}

pub(crate) fn output_pipe() -> std::io::Result<(pipe::Receiver, (Stdio, Stdio))> {
    let (read, write) = std::io::pipe()?;
    let write2 = write.try_clone()?;
    let read = pipe::Receiver::from_owned_fd(OwnedFd::from(read))?;
    Ok((read, (Stdio::from(write), Stdio::from(write2))))
}

/// Keeps reading to the end even if the receiver is gone.
async fn read_lines(
    stream: impl AsyncRead + Unpin,
    tx: mpsc::Sender<String>,
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    let mut reader = BufReader::new(stream);
    let mut receiver_alive = true;
    while let Some(line) = next_line(&mut reader).await {
        {
            let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
            if tail.len() == STDERR_TAIL {
                tail.pop_front();
            }
            tail.push_back(line.clone());
        }
        if receiver_alive && tx.send(line).await.is_err() {
            receiver_alive = false;
        }
    }
}

/// Must be called inside a tokio runtime.
pub fn spawn_run(
    inv: ClaudeInvocation,
) -> (RunHandle, mpsc::Receiver<Event>, JoinHandle<RunOutcome>) {
    spawn_run_at(inv, AgentPriority::Normal)
}

/// Like [`spawn_run`]; the process and everything it starts run at `priority`.
pub fn spawn_run_at(
    inv: ClaudeInvocation,
    priority: AgentPriority,
) -> (RunHandle, mpsc::Receiver<Event>, JoinHandle<RunOutcome>) {
    spawn_stream_run(inv, priority, &CLAUDE)
}

/// Like [`spawn_run_at`], for any CLI that prints Claude Code's stream-json.
pub fn spawn_stream_run(
    inv: ClaudeInvocation,
    priority: AgentPriority,
    cli: &'static StreamCli,
) -> (RunHandle, mpsc::Receiver<Event>, JoinHandle<RunOutcome>) {
    spawn_stream_run_with(inv, priority, cli, None)
}

/// Like [`spawn_stream_run`], writing `input` to the CLI's stdin and then closing it.
pub fn spawn_stream_run_with(
    inv: ClaudeInvocation,
    priority: AgentPriority,
    cli: &'static StreamCli,
    input: Option<String>,
) -> (RunHandle, mpsc::Receiver<Event>, JoinHandle<RunOutcome>) {
    let (tx, rx) = mpsc::channel(EVENT_BUFFER);
    let (stop_tx, stop_rx) = watch::channel(false);

    if !inv.cwd.is_dir() {
        let msg = format!("Working folder {} doesn't exist.", inv.cwd.display());
        let handle = RunHandle {
            pid: PidSlot::default(),
            stop_tx,
        };
        return (handle, rx, tokio::spawn(async { RunOutcome::Failed(msg) }));
    }

    let mut cmd = Command::new(&inv.bin);
    cmd.args(&inv.args)
        .envs(inv.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&inv.cwd)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    set_priority(&mut cmd, priority);
    set_build_caps(&mut cmd, priority, &inv.cwd, &inv.env);
    let spawned = cmd.spawn();

    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            let msg = if e.kind() == ErrorKind::NotFound {
                cli.missing.to_string()
            } else {
                format!("Couldn't start `{}`: {e}", cli.name)
            };
            let handle = RunHandle {
                pid: PidSlot::default(),
                stop_tx,
            };
            return (handle, rx, tokio::spawn(async { RunOutcome::Failed(msg) }));
        }
    };

    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        // A pipe holds less than a long prompt, so it's written while the CLI reads. If the CLI
        // exits first, its own exit says why.
        tokio::spawn(async move {
            let _ = stdin.write_all(text.as_bytes()).await;
        });
    }
    let pid = child.id();
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let turn_ok = Arc::new(AtomicBool::new(false));
    let turn_ended = Arc::new(Notify::new());
    let tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL)));
    let readers = Readers {
        stdout: tokio::spawn(read_events(
            stdout,
            tx,
            (cli.parser)(),
            turn_ok.clone(),
            turn_ended.clone(),
        )),
        stderr: tokio::spawn(read_tail(stderr, tail.clone())),
        turn_ok,
        turn_ended,
        tail,
    };
    let group = Group(pid.map(|p| Pid::from_raw(p as i32)));
    let join = tokio::spawn(supervise(child, pid, stop_rx, readers, group, cli.name));

    let slot = PidSlot::default();
    if let Some(pid) = pid {
        slot.set(pid);
    }
    (RunHandle { pid: slot, stop_tx }, rx, join)
}

/// The findings live outside the tasks, so they survive when a reader is aborted.
struct Readers {
    turn_ok: Arc<AtomicBool>,
    turn_ended: Arc<Notify>,
    tail: Arc<Mutex<VecDeque<String>>>,
    stdout: JoinHandle<()>,
    stderr: JoinHandle<()>,
}

/// Records each `TurnEnd` in `turn_ok` and notifies `turn_ended`; an empty one with no turns is skipped,
/// see [`counts_turns`]. Keeps reading to the end even if the receiver is gone, so the child never
/// blocks on a full pipe.
async fn read_events(
    stdout: impl AsyncRead + Unpin,
    tx: mpsc::Sender<Event>,
    mut parser: Box<dyn LineParser>,
    turn_ok: Arc<AtomicBool>,
    turn_ended: Arc<Notify>,
) {
    let mut reader = BufReader::new(stdout);
    let mut receiver_alive = true;
    let mut compacted = false;
    while let Some(line) = next_line(&mut reader).await {
        for event in parser.parse(&line) {
            compacted |= matches!(event, Event::Compacted { .. });
            if let Event::TurnEnd { ok, .. } = &event
                && !(event.is_empty_turn_end() && counts_turns(&line) && !compacted)
            {
                turn_ok.store(*ok, Ordering::SeqCst);
                turn_ended.notify_one();
            }
            if receiver_alive && tx.send(event).await.is_err() {
                receiver_alive = false;
            }
        }
    }
}

/// A resumed session first prints a result with no turns for leftovers from before; that isn't the end
/// of this run's turn. After a compaction it is: `/compact` takes no turns. Without the field there is no telling them apart, so every result counts.
fn counts_turns(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .is_ok_and(|v| v.get("num_turns").is_some_and(serde_json::Value::is_u64))
}

pub(crate) async fn read_tail(stderr: impl AsyncRead + Unpin, tail: Arc<Mutex<VecDeque<String>>>) {
    let mut reader = BufReader::new(stderr);
    while let Some(line) = next_line(&mut reader).await {
        let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
        if tail.len() == STDERR_TAIL {
            tail.pop_front();
        }
        tail.push_back(line);
    }
}

/// Replaces bad UTF-8. `None` at end of input or on a read error.
async fn next_line(reader: &mut (impl AsyncBufRead + Unpin)) -> Option<String> {
    let mut buf = Vec::new();
    match reader.read_until(b'\n', &mut buf).await {
        Ok(0) | Err(_) => None,
        Ok(_) => {
            let line = String::from_utf8_lossy(&buf);
            Some(line.trim_end_matches(['\n', '\r']).to_string())
        }
    }
}

enum Exit {
    Exited(std::io::Result<ExitStatus>),
    Stop,
    Lingered,
}

async fn supervise(
    mut child: Child,
    pid: Option<u32>,
    mut stop_rx: watch::Receiver<bool>,
    readers: Readers,
    mut group: Group,
    name: &str,
) -> RunOutcome {
    let pgid = pid.map(|p| Pid::from_raw(p as i32));

    let turn_ended = readers.turn_ended.clone();
    let mut exited = tokio::select! {
        status = child.wait() => Exit::Exited(status),
        // A stop, or the handle being dropped: stop the run so it can't
        // outlive its owner.
        _ = stop_rx.wait_for(|stop| *stop) => Exit::Stop,
        _ = turn_ended.notified() => Exit::Lingered,
    };
    if matches!(exited, Exit::Lingered) {
        // The answer is in. Give the process a moment to exit by itself.
        exited = tokio::select! {
            status = child.wait() => Exit::Exited(status),
            _ = stop_rx.wait_for(|stop| *stop) => Exit::Stop,
            _ = tokio::time::sleep(TURN_EXIT_WAIT) => Exit::Lingered,
        };
    }

    let status = match exited {
        Exit::Exited(status) => status,
        Exit::Stop => {
            escalate(&mut child, pgid).await;
            group.kill();
            // Ends the readers, which closes the event channel.
            finish_readers(readers).await;
            return RunOutcome::Stopped;
        }
        Exit::Lingered => {
            // Something it started keeps it alive. End the whole group,
            // and let the turn decide how the run went.
            escalate(&mut child, pgid).await;
            group.kill();
            let (turn_ok, tail) = finish_readers(readers).await;
            return if turn_ok {
                RunOutcome::Done
            } else if tail.is_empty() {
                RunOutcome::Failed(format!("`{name}` ended the turn without finishing it."))
            } else {
                RunOutcome::Failed(Vec::from(tail).join("\n"))
            };
        }
    };

    // Clear anything the process left behind in its group.
    group.kill();

    let (turn_ok, tail) = finish_readers(readers).await;
    match status {
        Ok(s) if s.success() && turn_ok => RunOutcome::Done,
        Ok(s) if s.success() => {
            RunOutcome::Failed(format!("`{name}` exited before finishing the turn."))
        }
        Ok(s) => RunOutcome::Failed(failure_message(s, tail, name)),
        Err(e) => RunOutcome::Failed(format!("Lost track of `{name}`: {e}")),
    }
}

/// Waits up to [`READERS_GRACE`], then aborts the readers, so the event channel closes. Returns what
/// they found, including lines read before an abort.
async fn finish_readers(readers: Readers) -> (bool, VecDeque<String>) {
    let deadline = tokio::time::Instant::now() + READERS_GRACE;
    join_until(readers.stdout, deadline).await;
    join_until(readers.stderr, deadline).await;
    let turn_ok = readers.turn_ok.load(Ordering::SeqCst);
    let tail = std::mem::take(&mut *readers.tail.lock().unwrap_or_else(PoisonError::into_inner));
    (turn_ok, tail)
}

pub(crate) async fn join_until(mut task: JoinHandle<()>, deadline: tokio::time::Instant) {
    if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
        task.abort();
        // Wait for the abort so the task is gone, and with it the sender.
        let _ = task.await;
    }
}

pub(crate) async fn escalate(child: &mut Child, pgid: Option<Pid>) {
    signal_group(pgid, Signal::SIGINT);
    if tokio::time::timeout(TERM_AFTER, child.wait()).await.is_ok() {
        return;
    }
    signal_group(pgid, Signal::SIGTERM);
    if tokio::time::timeout(KILL_AFTER, child.wait()).await.is_ok() {
        return;
    }
    signal_group(pgid, Signal::SIGKILL);
    let _ = child.wait().await;
}

/// SIGKILLs the process group once: when told to, or when dropped first. A task cancelled
/// with its runtime then still leaves nothing running.
pub(crate) struct Group(pub(crate) Option<Pid>);

impl Group {
    pub(crate) fn kill(&mut self) {
        signal_group(self.0.take(), Signal::SIGKILL);
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Set before `exec`, so the process and all it starts inherit it.
pub(crate) fn set_priority(cmd: &mut Command, priority: AgentPriority) {
    if priority == AgentPriority::Normal {
        return;
    }
    // SAFETY: only async-signal-safe syscalls run between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            match priority {
                AgentPriority::Lower => {
                    let own = libc::getpriority(libc::PRIO_PROCESS, 0);
                    let lowered = (own + LOWER_BY).min(libc::PRIO_MAX);
                    libc::setpriority(libc::PRIO_PROCESS, 0, lowered);
                }
                AgentPriority::Background => {
                    libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG);
                }
                AgentPriority::Normal => {}
            }
            Ok(())
        });
    }
}

/// Added to crewd's own nice value, as `nice -n 10` does.
const LOWER_BY: libc::c_int = 10;

/// Lower and Background cap Cargo at half the cores, unless the run, crewd or the project sets
/// its jobs. Only Cargo: make, CMake and go default to fewer jobs or take user flags the variable
/// would override.
pub(crate) fn set_build_caps(
    cmd: &mut Command,
    priority: AgentPriority,
    cwd: &Path,
    env: &[(String, String)],
) {
    const VAR: &str = "CARGO_BUILD_JOBS";
    if priority == AgentPriority::Normal
        || env.iter().any(|(k, _)| k == VAR)
        || std::env::var_os(VAR).is_some()
        || cargo_jobs_configured(cwd)
    {
        return;
    }
    let n = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1));
    cmd.env(VAR, n.to_string());
}

/// Cargo's environment would override a `jobs` set in its config files.
fn cargo_jobs_configured(cwd: &Path) -> bool {
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cargo")));
    let sets_jobs = |text: String| {
        text.lines().any(|line| {
            let line = line.trim_start();
            let key = line.strip_prefix("build.").unwrap_or(line);
            key.strip_prefix("jobs")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        })
    };
    cwd.ancestors()
        .map(|dir| dir.join(".cargo"))
        .chain(cargo_home)
        .flat_map(|dir| [dir.join("config.toml"), dir.join("config")])
        .any(|file| std::fs::read_to_string(file).is_ok_and(sets_jobs))
}

pub(crate) fn signal_group(pgid: Option<Pid>, signal: Signal) {
    if let Some(pgid) = pgid {
        // The group may already be gone; that is fine.
        let _ = killpg(pgid, signal);
    }
}

fn failure_message(status: ExitStatus, tail: VecDeque<String>, name: &str) -> String {
    if !tail.is_empty() {
        return Vec::from(tail).join("\n");
    }
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("`{name}` exited with code {code}."),
        (None, Some(sig)) => format!("`{name}` was ended by signal {sig}."),
        (None, None) => format!("`{name}` exited: {status}."),
    }
}
