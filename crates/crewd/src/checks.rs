//! Running a project's checks for an agent: in the thread's worktree, at the
//! agents' priority, one at a time per thread, with a capped log and a cache.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crew_core::agent::Runtime;
use crew_core::checks::{
    self, Check, CheckKind, CheckRun, CheckRunKind, CheckState, Outcome, Reading, Runner, Summary,
};
use crew_core::event::Event;
use crew_core::ids::{AgentId, ProjectId, RunId, ThreadId};
use crew_core::store::AgentPriority;
use nix::sys::signal::Signal;
use nix::unistd::Pid;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use crate::runner::{Group, join_until, output_pipe, set_build_caps, set_priority, signal_group};
use crate::service::{Service, log, now_ms};

/// Each log keeps its first 1 MB and its last 49 MB.
const LOG_HEAD: u64 = 1024 * 1024;
const LOG_RING: u64 = 49 * 1024 * 1024;
/// Untracked files past this count by size and mtime, not content.
const HASH_WHOLE_UP_TO: u64 = 5 * 1024 * 1024;
/// How long a CLI without a raised MCP timeout waits for an answer.
pub(crate) const PLAIN_REPLY: Duration = Duration::from_secs(50);
/// Asked for on top of a check's limit when Crew raises a CLI's MCP timeout.
pub(crate) const MCP_TIMEOUT_MARGIN: u64 = 30;
const TERM_GRACE: Duration = Duration::from_secs(2);
pub(crate) const READER_GRACE: Duration = Duration::from_secs(2);
const UNDELIVERED_FOR: Duration = Duration::from_secs(3600);

type Key = (ThreadId, String, Option<String>);

#[derive(Default)]
pub(crate) struct Checks {
    threads: Mutex<HashMap<ThreadId, Arc<tokio::sync::Mutex<()>>>>,
    inflight: Mutex<HashMap<Key, Inflight>>,
    cache: Mutex<HashMap<Key, Cached>>,
    /// Results whose callers had already been told "still running".
    /// Results a caller was told to come back for, with the run that asked and
    /// the tree they were made on.
    undelivered: Mutex<HashMap<Key, Held>>,
    /// For tests: how long a call waits before saying "still running".
    reply_deadline: Mutex<Option<Duration>>,
    /// Shell commands that run a check, by run and tool call, until their result.
    shell: Mutex<HashMap<(RunId, String), ShellCall>>,
    /// The line an agent's next prompt in a thread starts with.
    reminders: Mutex<HashMap<(ThreadId, AgentId), String>>,
    pub(crate) installs: crate::install::Installs,
    /// For tests: the PATH checks and installs run with.
    path: Mutex<Option<std::ffi::OsString>>,
    /// The last detection per project folder, with the files it read.
    detected: Mutex<HashMap<PathBuf, (Stamp, checks::Detected)>>,
}

/// Each file detection depends on, with its modified time or `None` if absent.
type Stamp = Vec<(PathBuf, Option<std::time::SystemTime>)>;

/// Files whose arrival changes what detection finds, besides those it read.
const ROOT_FILES: [&str; 14] = [
    "package.json",
    "pnpm-workspace.yaml",
    "pnpm-lock.yaml",
    "package-lock.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "Cargo.toml",
    "pyproject.toml",
    "uv.lock",
    "poetry.lock",
    "go.mod",
    "Makefile",
    "makefile",
];

fn stamp(root: &Path, found: &checks::Detected) -> Stamp {
    let mut paths: Vec<PathBuf> = found.manifests.iter().map(|(p, _)| p.clone()).collect();
    paths.extend(ROOT_FILES.iter().map(|f| root.join(f)));
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .map(|p| {
            let at = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
            (p, at)
        })
        .collect()
}

struct ShellCall {
    record: CheckRun,
    agent: AgentId,
    started: Instant,
    shell: String,
}

struct Inflight {
    rx: watch::Receiver<Option<Arc<String>>>,
    stop: watch::Sender<bool>,
    run: RunId,
    started: Instant,
    /// Runs told "still running", which the result is kept for.
    told: std::collections::HashSet<RunId>,
}

struct Cached {
    hash: String,
    text: String,
    at: Instant,
    passed: bool,
}

struct Held {
    at: Instant,
    text: Arc<String>,
    /// The runs still to be handed it.
    waiting: std::collections::HashSet<RunId>,
    tree: Option<String>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Checks {
    pub(crate) fn set_reply_deadline(&self, d: Option<Duration>) {
        *lock(&self.reply_deadline) = d;
    }

    pub(crate) fn set_path(&self, path: Option<std::ffi::OsString>) {
        *lock(&self.path) = path;
    }

    pub(crate) fn path(&self) -> Option<std::ffi::OsString> {
        lock(&self.path).clone()
    }

    /// Detection, looking for optional tools on the checks' PATH. Reuses the
    /// last one while none of the files it depends on changed.
    pub(crate) fn detect(&self, root: &Path) -> checks::Detected {
        let last = lock(&self.detected).get(root).cloned();
        if let Some((was, found)) = last
            && stamp(root, &found) == was
        {
            return found;
        }
        let found = self.detect_fresh(root);
        let now = stamp(root, &found);
        lock(&self.detected).insert(root.to_path_buf(), (now, found.clone()));
        found
    }

    /// The last detection for `root`, even if stale, without detecting.
    pub(crate) fn detected(&self, root: &Path) -> Option<checks::Detected> {
        lock(&self.detected).get(root).map(|(_, f)| f.clone())
    }

    /// Detection now, for the person's view and installs.
    pub(crate) fn detect_fresh(&self, root: &Path) -> checks::Detected {
        let found = match self.path() {
            Some(path) => checks::detect_in(root, &path),
            None => checks::detect(root),
        };
        let now = stamp(root, &found);
        lock(&self.detected).insert(root.to_path_buf(), (now, found.clone()));
        found
    }

    /// `run` has `text`, so a held copy of it needn't wait for that run.
    fn handed(&self, key: &Key, run: RunId, text: &Arc<String>) {
        let mut undelivered = lock(&self.undelivered);
        if let Some(held) = undelivered.get_mut(key)
            && Arc::ptr_eq(&held.text, text)
        {
            held.waiting.remove(&run);
            if held.waiting.is_empty() {
                undelivered.remove(key);
            }
        }
    }

    /// Stops the checks `run` started; their groups are killed.
    pub(crate) fn stop_run(&self, run: RunId) {
        for inf in lock(&self.inflight).values() {
            if inf.run == run {
                let _ = inf.stop.send(true);
            }
        }
        lock(&self.shell).retain(|(r, _), _| *r != run);
    }

    /// Stops `check` while it runs in `thread`; its group is killed.
    pub(crate) fn stop_check(&self, thread: ThreadId, check: &str) {
        for ((t, id, _), inf) in lock(&self.inflight).iter() {
            if *t == thread && id == check {
                let _ = inf.stop.send(true);
            }
        }
    }

    /// The reminder for `agent`'s next prompt in `thread`, once.
    pub(crate) fn take_reminder(&self, thread: ThreadId, agent: AgentId) -> Option<String> {
        lock(&self.reminders).remove(&(thread, agent))
    }

    fn thread_lock(&self, thread: ThreadId) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.threads).entry(thread).or_default().clone()
    }
}

/// What a run's check needs, read once from the store.
struct Context {
    run: RunId,
    thread: ThreadId,
    project: ProjectId,
    cwd: PathBuf,
    runtime: Runtime,
    checks: Vec<Check>,
}

pub(crate) fn log_prefix(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Tests => "test",
        CheckKind::Build => "build",
        CheckKind::Lint => "lint",
        CheckKind::Typecheck => "typecheck",
        CheckKind::Other => "check",
    }
}

/// How the agent calls `check`, as the refusal lists it.
fn call_of(check: &Check, checks: &[&Check]) -> String {
    let first_of_kind =
        checks.iter().find(|c| c.kind == check.kind).map(|c| &c.id) == Some(&check.id);
    match check.kind {
        CheckKind::Tests if first_of_kind => "run_tests".into(),
        CheckKind::Build if first_of_kind => "run_build".into(),
        _ => format!("run_check(\"{}\")", check.call_name()),
    }
}

fn what_exists(checks: &[Check]) -> String {
    let on: Vec<&Check> = checks.iter().filter(|c| c.on).collect();
    let root: Vec<&Check> = on.iter().copied().filter(|c| c.package.is_none()).collect();
    if on.is_empty() {
        return "This project has no checks. Tell the user; they can add them in Projects › Checks.".into();
    }
    let mut out = if root.is_empty() {
        String::from("This project has checks only per package.")
    } else {
        let calls: Vec<String> = root.iter().map(|c| call_of(c, &root)).collect();
        format!("This project has: {}.", calls.join(", "))
    };
    let mut packages: Vec<&str> = on.iter().filter_map(|c| c.package_name()).collect();
    packages.dedup();
    if !packages.is_empty() {
        let list: Vec<String> = packages.iter().map(|p| format!("\"{p}\"")).collect();
        out.push_str(&format!(
            " Packages, passed as package: {}.",
            list.join(", ")
        ));
    }
    out
}

/// The check a tool call means, or the text that refuses it.
pub(crate) fn pick(
    checks: &[Check],
    tool: &str,
    name: Option<&str>,
    package: Option<&str>,
) -> Result<Check, String> {
    let package = package
        .map(|p| p.trim().trim_matches('/'))
        .filter(|p| !p.is_empty() && *p != ".");
    let in_scope = |c: &&Check| {
        c.on && (c.package.as_deref() == package
            || package.is_some() && c.package_name() == package)
    };
    let named = |c: &&Check, n: &str| {
        c.call_name().eq_ignore_ascii_case(n) || c.name.eq_ignore_ascii_case(n)
    };
    let found = match tool {
        "run_tests" | "run_build" => {
            let kind = if tool == "run_tests" {
                CheckKind::Tests
            } else {
                CheckKind::Build
            };
            let of_kind: Vec<&Check> = checks
                .iter()
                .filter(in_scope)
                .filter(|c| c.kind == kind)
                .collect();
            match name {
                Some(n) => of_kind.into_iter().find(|c| named(c, n)),
                None => of_kind.first().copied(),
            }
        }
        "run_check" => match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(n) => checks.iter().filter(in_scope).find(|c| named(c, n)),
            None => {
                return Err(format!(
                    "run_check needs the check's name. {}",
                    what_exists(checks)
                ));
            }
        },
        other => return Err(format!("Crew has no tool called {other}.")),
    };
    found.cloned().ok_or_else(|| {
        let wanted = match (name, tool) {
            (Some(n), _) => n.to_string(),
            (None, "run_tests") => "tests".into(),
            _ => "build".into(),
        };
        let wanted = match package {
            Some(p) => format!("{wanted}\" in \"{p}"),
            None => wanted,
        };
        format!("No check called \"{wanted}\". {}", what_exists(checks))
    })
}

pub(crate) fn check_filter(check: &Check, filter: Option<&str>) -> Result<(), String> {
    let Some(filter) = filter else { return Ok(()) };
    if !check.allow_filter {
        return Err(format!(
            "The {} check doesn't take extra arguments.",
            check.name
        ));
    }
    if filter.trim().is_empty() || filter.starts_with('-') || filter.contains(['\n', '\r', '\0']) {
        return Err("A filter can't be empty, start with \"-\" or hold a new line. Agents can't change the command.".into());
    }
    Ok(())
}

fn ago(since: Instant) -> String {
    let secs = since.elapsed().as_secs();
    match secs {
        0..60 => format!("{secs}s ago"),
        60..3600 => format!("{} min ago", secs / 60),
        _ => format!("{}h ago", secs / 3600),
    }
}

/// "Lint passed in 8s: 0 problems." becomes "Lint: same result as 3 min ago
/// (nothing changed since). Passed, 0 problems."
pub(crate) fn cached_text(name: &str, text: &str, ago: &str) -> String {
    let (head, rest) = text.split_once('\n').unwrap_or((text, ""));
    let short = head
        .strip_prefix(name)
        .map(str::trim_start)
        .and_then(|h| {
            let (verb, after) = h.split_once(' ')?;
            let after = after.strip_prefix("in ")?;
            let end = [after.find(':'), after.find('.'), after.find(" (")]
                .into_iter()
                .flatten()
                .min();
            let tail = end.map_or("", |i| &after[i..]);
            let tail = tail
                .strip_prefix(':')
                .map(|t| format!(",{t}"))
                .unwrap_or_else(|| tail.to_string());
            let mut verb = verb.to_string();
            if let Some(c) = verb.get_mut(0..1) {
                c.make_ascii_uppercase();
            }
            Some(format!("{verb}{tail}"))
        })
        .unwrap_or_else(|| head.to_string());
    let mut out = format!("{name}: same result as {ago} (nothing changed since). {short}");
    if !rest.is_empty() {
        out.push('\n');
        out.push_str(rest);
    }
    out
}

/// sha256 of the check as configured (its command and flags), its filter,
/// `HEAD`, `git status` and every changed file. `None` outside git, where
/// nothing is cached.
pub(crate) fn tree_hash(cwd: &Path, check: &str, filter: Option<&str>) -> Option<String> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    };
    let head = git(&["rev-parse", "HEAD"])?;
    let status = git(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    if !status.status.success() {
        return None;
    }
    // Status paths are from the repo's top, which may be above `cwd`.
    let top = git(&["rev-parse", "--show-toplevel"])?;
    let top = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
    let mut h = Sha256::new();
    for part in [
        check.as_bytes(),
        filter.unwrap_or("").as_bytes(),
        &head.stdout,
        &status.stdout,
    ] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    let mut entries = status.stdout.split(|b| *b == 0).filter(|e| !e.is_empty());
    let mut buf = vec![0u8; 64 * 1024];
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let (xy, path) = (&entry[..2], &entry[3..]);
        if xy[0] == b'R' || xy[0] == b'C' {
            entries.next();
        }
        let path = top.join(String::from_utf8_lossy(path).as_ref());
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        h.update(path.as_os_str().as_encoded_bytes());
        if xy == b"??" && meta.len() > HASH_WHOLE_UP_TO {
            h.update(meta.len().to_le_bytes());
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            h.update(mtime.map_or(0, |d| d.as_nanos()).to_le_bytes());
            continue;
        }
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        while let Ok(n) = file.read(&mut buf) {
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
    }
    Some(format!("{:x}", h.finalize()))
}

/// Writes a log, keeping its first [`LOG_HEAD`] bytes and a ring of the
/// last [`LOG_RING`] bytes, so a runaway check can't fill the disk.
struct CappedLog {
    file: File,
    path: PathBuf,
    written: u64,
    head: u64,
    ring: u64,
}

impl CappedLog {
    fn create(path: &Path, head: u64, ring: u64) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        Ok(CappedLog {
            file,
            path: path.to_path_buf(),
            written: 0,
            head,
            ring,
        })
    }

    fn write(&mut self, mut buf: &[u8]) -> std::io::Result<()> {
        if self.written < self.head {
            let take = buf.len().min((self.head - self.written) as usize);
            self.file.write_all(&buf[..take])?;
            self.written += take as u64;
            buf = &buf[take..];
        }
        while !buf.is_empty() {
            let off = (self.written - self.head) % self.ring;
            let take = buf.len().min((self.ring - off) as usize);
            if self.written >= self.head + self.ring {
                self.file.seek(SeekFrom::Start(self.head + off))?;
            }
            self.file.write_all(&buf[..take])?;
            self.written += take as u64;
            buf = &buf[take..];
        }
        Ok(())
    }

    /// Puts the ring back in order. Says whether the middle was cut.
    fn finish(mut self) -> std::io::Result<bool> {
        if self.written <= self.head + self.ring {
            self.file.flush()?;
            return Ok(false);
        }
        let end = (self.written - self.head) % self.ring;
        let tmp = self.path.with_extension("log.tmp");
        let mut out = std::io::BufWriter::new(File::create(&tmp)?);
        let mut copy =
            |from: u64, len: u64, out: &mut std::io::BufWriter<File>| -> std::io::Result<()> {
                self.file.seek(SeekFrom::Start(from))?;
                std::io::copy(&mut (&mut self.file).take(len), out)?;
                Ok(())
            };
        copy(0, self.head, &mut out)?;
        let cut = self.written - self.head - self.ring;
        writeln!(
            out,
            "\n[Crew cut {} MB from the middle of this log]",
            cut.div_ceil(1024 * 1024)
        )?;
        copy(self.head + end, self.ring - end, &mut out)?;
        copy(self.head, end, &mut out)?;
        out.flush()?;
        drop(out);
        std::fs::rename(&tmp, &self.path)?;
        Ok(true)
    }
}

fn count_lines(path: &Path) -> u64 {
    let Ok(mut file) = File::open(path) else {
        return 0;
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut n = 0;
    while let Ok(got) = file.read(&mut buf) {
        if got == 0 {
            break;
        }
        n += buf[..got].iter().filter(|b| **b == b'\n').count() as u64;
    }
    n
}

/// The process group's leader's start time, so a recorded group is only
/// killed while it is still the same one.
#[cfg(target_os = "macos")]
fn start_time(pid: i32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is a `proc_bsdinfo` of `size` bytes, which PROC_PIDTBSDINFO fills.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    // SAFETY: filled in full, checked above.
    let info = unsafe { info.assume_init() };
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

#[cfg(not(target_os = "macos"))]
fn start_time(_pid: i32) -> Option<u64> {
    None
}

pub(crate) struct Spawned<'a> {
    pub check: &'a Check,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub scratch: Option<PathBuf>,
    pub log: PathBuf,
    pub report: Option<PathBuf>,
    pub priority: AgentPriority,
    pub stop: watch::Receiver<bool>,
    /// Kept while the check runs, so the next crewd can end what's left.
    pub record: Option<PathBuf>,
    pub path: Option<std::ffi::OsString>,
}

pub(crate) struct Ran {
    pub outcome: Outcome,
    pub stopped: bool,
    pub spawn_error: Option<String>,
}

/// Runs the check's argv without a shell, in its own process group.
pub(crate) async fn execute(s: Spawned<'_>) -> Ran {
    let started = Instant::now();
    let mut outcome = Outcome {
        exit: None,
        signal: None,
        timed_out: false,
        secs: 0,
        log: s.log.clone(),
        log_lines: 0,
        report: s.report.clone(),
        root: s.cwd.clone(),
        truncated: false,
    };
    let fail = |outcome: Outcome, e: String| Ran {
        outcome,
        stopped: false,
        spawn_error: Some(e),
    };
    let mut log_file = match CappedLog::create(&s.log, LOG_HEAD, LOG_RING) {
        Ok(f) => f,
        Err(e) => return fail(outcome, format!("couldn't write its log: {e}")),
    };
    let (mut read, (out, err)) = match output_pipe() {
        Ok(p) => p,
        Err(e) => return fail(outcome, e.to_string()),
    };
    if let Some(report) = &s.report {
        let _ = std::fs::remove_file(report);
    }
    let mut cmd = tokio::process::Command::new(&s.argv[0]);
    if let Some(path) = &s.path {
        cmd.env("PATH", path);
    }
    cmd.args(&s.argv[1..])
        .current_dir(&s.cwd)
        .env_remove("CREW_RUN_ID")
        .env("CI", "1")
        .env("FORCE_COLOR", "0")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .kill_on_drop(true);
    if let Some(dir) = &s.scratch {
        cmd.env("TMPDIR", format!("{}/", dir.display()));
    }
    match (s.check.runner(), &s.report) {
        (Runner::Jest, Some(report)) => {
            cmd.env("JEST_JUNIT_OUTPUT_FILE", report)
                .env("JEST_JUNIT_CLASSNAME", "{filepath}")
                .env("JEST_JUNIT_TITLE", "{title}")
                .env("JEST_JUNIT_ADD_FILE_ATTRIBUTE", "true");
        }
        (Runner::CargoNextest, _) => {
            cmd.env("NEXTEST_EXPERIMENTAL_LIBTEST_JSON", "1");
        }
        _ => {}
    }
    set_priority(&mut cmd, s.priority);
    set_build_caps(&mut cmd, s.priority, &s.cwd, &[]);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            drop(cmd);
            let _ = log_file.finish();
            let e = if e.kind() == std::io::ErrorKind::NotFound {
                format!("{} isn't installed or isn't on PATH", s.argv[0])
            } else {
                e.to_string()
            };
            return fail(outcome, e);
        }
    };
    // The pipe's write ends live in the child now.
    drop(cmd);
    let pgid = child.id().map(|p| Pid::from_raw(p as i32));
    let mut group = Group(pgid);
    if let (Some(record), Some(pgid)) = (&s.record, pgid)
        && let Some(start) = start_time(pgid.as_raw())
    {
        let _ = std::fs::write(record, format!("{} {start}", pgid.as_raw()));
    }

    let reader = tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if log_file.write(&buf[..n]).is_err() {
                        // A full disk: keep draining so the check doesn't block.
                        continue;
                    }
                }
            }
        }
        log_file
    });

    let limit = Duration::from_secs(s.check.timeout_secs.max(1));
    let mut stop = s.stop;
    let mut stopped = false;
    let status = tokio::select! {
        status = child.wait() => status.ok(),
        _ = tokio::time::sleep(limit) => {
            outcome.timed_out = true;
            None
        }
        _ = stop.wait_for(|s| *s) => {
            stopped = true;
            None
        }
    };
    let status = match status {
        Some(st) => Some(st),
        None => {
            signal_group(pgid, Signal::SIGTERM);
            match tokio::time::timeout(TERM_GRACE, child.wait()).await {
                Ok(st) => st.ok(),
                Err(_) => {
                    group.kill();
                    child.wait().await.ok()
                }
            }
        }
    };
    // Whatever it left behind in its group goes too.
    group.kill();
    if let Some(record) = &s.record {
        let _ = std::fs::remove_file(record);
    }
    if let Some(st) = status {
        use std::os::unix::process::ExitStatusExt as _;
        outcome.exit = st.code();
        outcome.signal = st.signal();
    }
    if outcome.timed_out || stopped {
        outcome.exit = None;
        outcome.signal.get_or_insert(Signal::SIGTERM as i32);
    }
    outcome.secs = started.elapsed().as_secs();
    let log_file = finish_reader(reader).await;
    if let Some(log_file) = log_file {
        outcome.truncated = tokio::task::spawn_blocking(move || {
            log_file.finish().unwrap_or_else(|e| {
                log(format!("couldn't put a check's log in order: {e}"));
                false
            })
        })
        .await
        .unwrap_or(false);
    }
    let path = outcome.log.clone();
    outcome.log_lines = tokio::task::spawn_blocking(move || count_lines(&path))
        .await
        .unwrap_or(0);
    Ran {
        outcome,
        stopped,
        spawn_error: None,
    }
}

async fn finish_reader(mut reader: tokio::task::JoinHandle<CappedLog>) -> Option<CappedLog> {
    match tokio::time::timeout(READER_GRACE, &mut reader).await {
        Ok(Ok(log)) => Some(log),
        _ => {
            // A process outside the group still holds the pipe.
            reader.abort();
            let handle = tokio::spawn(async move {
                let _ = reader.await;
            });
            join_until(handle, tokio::time::Instant::now() + READER_GRACE).await;
            None
        }
    }
}

fn next_number(dir: &Path, prefix: &str) -> u64 {
    let Ok(read) = std::fs::read_dir(dir) else {
        return 1;
    };
    read.flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let rest = name.strip_prefix(prefix)?.strip_prefix('-')?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        })
        .max()
        .unwrap_or(0)
        + 1
}

/// "Missing script: typecheck" from a package manager means the check
/// can't start, which no retry will fix.
/// The log's "Missing script" line whole, and from those words on.
fn missing_script(outcome: &Outcome) -> Option<(String, String)> {
    if outcome.exit == Some(0) || outcome.log_lines > 40 {
        return None;
    }
    let text = log_ends(&outcome.log, 64 * 1024).ok()?;
    let line = text.lines().find(|l| l.contains("Missing script"))?;
    let at = line.find("Missing script")?;
    Some((
        line.trim().to_string(),
        line[at..].trim_end_matches('.').trim().to_string(),
    ))
}

/// A log's first and last `each` bytes, so a huge one isn't read whole.
fn log_ends(path: &Path, each: u64) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut bytes = Vec::new();
    (&mut file).take(each).read_to_end(&mut bytes)?;
    if len > 2 * each {
        bytes.push(b'\n');
        file.seek(SeekFrom::Start(len - each))?;
    }
    file.take(each).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Deletes its files when dropped.
struct Remove(Vec<PathBuf>);

impl Drop for Remove {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn cant_start(name: &str, why: &str) -> String {
    format!("{name} couldn't start: {why}. Tell the user; don't try other commands for it.")
}

/// The MCP tool timeout and the shell commands to deny, for an agent with
/// `settings` on a project with `checks`. None when it gets no check tools.
pub(crate) fn wiring(
    settings: &checks::AgentChecks,
    checks: &[Check],
    runtime: &Runtime,
) -> Option<(u64, Vec<String>)> {
    if !settings.on {
        return None;
    }
    let on: Vec<&Check> = checks.iter().filter(|c| c.on).collect();
    let longest = on.iter().map(|c| c.timeout_secs).max()?;
    let block = if settings.shell.on(runtime) == checks::ShellChecks::Block {
        on.iter().flat_map(|c| c.block_forms()).collect()
    } else {
        Vec::new()
    };
    Some((longest + MCP_TIMEOUT_MARGIN, block))
}

impl Service {
    fn check_context(&self, run: RunId) -> Result<Context, String> {
        let db = self.db();
        let stored = db.store.run(run).map_err(|e| e.to_string())?;
        let project = db
            .store
            .project_of_thread(stored.thread)
            .map_err(|e| e.to_string())?;
        let cwd = db
            .store
            .thread_cwd(stored.thread)
            .map_err(|e| e.to_string())?;
        let stored_checks = db.store.checks(project.id).map_err(|e| e.to_string())?;
        drop(db);
        let checks = match stored_checks {
            Some(checks) => checks,
            None => self.checks().detect(&project.root).checks,
        };
        Ok(Context {
            run,
            thread: stored.thread,
            project: project.id,
            cwd,
            runtime: stored.runtime,
            checks,
        })
    }

    fn reply_deadline(&self, runtime: Runtime, check: &Check) -> Duration {
        if let Some(d) = *lock(&self.checks().reply_deadline) {
            return d;
        }
        match runtime {
            // Crew raises their MCP timeout to the check's limit plus a margin.
            Runtime::ClaudeCode | Runtime::Codex | Runtime::Grok => {
                Duration::from_secs(check.timeout_secs + 15)
            }
            // agy's `timeoutSeconds` is set too, but no doc says it covers tool calls.
            Runtime::Gemini => PLAIN_REPLY,
        }
    }

    /// `run_tests`, `run_build` and `run_check`. Refusals are answers too.
    pub(crate) async fn run_check(
        &self,
        run: RunId,
        tool: &str,
        name: Option<String>,
        filter: Option<String>,
        package: Option<String>,
    ) -> Result<String, String> {
        let ctx = self.check_context(run)?;
        let check = match pick(&ctx.checks, tool, name.as_deref(), package.as_deref()) {
            Ok(c) => c,
            Err(refusal) => return Ok(refusal),
        };
        if let Err(refusal) = check_filter(&check, filter.as_deref()) {
            return Ok(refusal);
        }
        let key: Key = (ctx.thread, check.id.clone(), filter.clone());
        let deadline = self.reply_deadline(ctx.runtime.clone(), &check);
        let checks = self.checks();
        let held = {
            let mut undelivered = lock(&checks.undelivered);
            undelivered.retain(|_, h| h.at.elapsed() < UNDELIVERED_FOR);
            undelivered
                .get(&key)
                .filter(|h| h.waiting.contains(&run))
                .map(|h| (h.text.clone(), h.tree.clone()))
        };
        // Only for a run that was told to come back, on the same tree.
        if let Some((text, tree)) = held {
            let now = self.held_tree(&ctx, &check, filter.as_deref()).await;
            checks.handed(&key, run, &text);
            if tree == now {
                return Ok(text.as_ref().clone());
            }
        }
        let (mut rx, started) = {
            let mut inflight = lock(&checks.inflight);
            match inflight.get(&key) {
                Some(inf) => (inf.rx.clone(), inf.started),
                None => {
                    let (tx, rx) = watch::channel(None);
                    let (stop_tx, stop_rx) = watch::channel(false);
                    let started = Instant::now();
                    inflight.insert(
                        key.clone(),
                        Inflight {
                            rx: rx.clone(),
                            stop: stop_tx,
                            run,
                            started,
                            told: Default::default(),
                        },
                    );
                    let svc = self.clone();
                    let tool = tool.to_string();
                    let key = key.clone();
                    tokio::spawn(async move {
                        let text = svc
                            .drive(&ctx, &check, &tool, filter.as_deref(), stop_rx)
                            .await;
                        let stopped = text.starts_with(&format!("{} stopped", check.name));
                        let tree = svc.held_tree(&ctx, &check, filter.as_deref()).await;
                        let text = Arc::new(text);
                        let checks = svc.checks();
                        // Under the inflight lock, so a caller timing out now
                        // either joins `told` or finds the result sent.
                        let mut inflight = lock(&checks.inflight);
                        let told = inflight.remove(&key).map(|i| i.told).unwrap_or_default();
                        if !stopped && !told.is_empty() {
                            lock(&checks.undelivered).insert(
                                key.clone(),
                                Held {
                                    at: Instant::now(),
                                    text: text.clone(),
                                    waiting: told,
                                    tree,
                                },
                            );
                        }
                        let _ = tx.send(Some(text));
                        drop(inflight);
                    });
                    (rx, started)
                }
            }
        };
        let got = tokio::time::timeout(deadline, rx.wait_for(Option::is_some))
            .await
            .map(|r| r.map(|t| t.clone().unwrap_or_default()));
        match got {
            Ok(Ok(text)) => {
                checks.handed(&key, run, &text);
                Ok(text.as_ref().clone())
            }
            Ok(Err(_)) => Err("The check ended without a result.".into()),
            Err(_) => {
                {
                    let mut inflight = lock(&checks.inflight);
                    let done = rx.borrow().clone();
                    if let Some(text) = done {
                        drop(inflight);
                        checks.handed(&key, run, &text);
                        return Ok(text.as_ref().clone());
                    }
                    if let Some(inf) = inflight.get_mut(&key) {
                        inf.told.insert(run);
                    }
                }
                let call = match tool {
                    "run_check" => format!(
                        "run_check(\"{}\")",
                        key.1.rsplit('.').next().unwrap_or(&key.1)
                    ),
                    t => t.to_string(),
                };
                Ok(format!(
                    "Still running after {}. Call {call} again to get the result; it won't start it again.",
                    checks::duration(started.elapsed().as_secs())
                ))
            }
        }
    }

    /// The tree a held result must still match to be handed over.
    async fn held_tree(
        &self,
        ctx: &Context,
        check: &Check,
        filter: Option<&str>,
    ) -> Option<String> {
        let (cwd, id, f) = (
            ctx.cwd.clone(),
            serde_json::to_string(check).unwrap_or_default(),
            filter.map(str::to_string),
        );
        tokio::task::spawn_blocking(move || tree_hash(&cwd, &id, f.as_deref()))
            .await
            .ok()
            .flatten()
    }

    pub(crate) fn checks(&self) -> &Checks {
        self.checks_state()
    }

    /// Runs one check, or answers from the cache, one at a time per thread.
    async fn drive(
        &self,
        ctx: &Context,
        check: &Check,
        tool: &str,
        filter: Option<&str>,
        stop: watch::Receiver<bool>,
    ) -> String {
        let thread_lock = self.checks().thread_lock(ctx.thread);
        let _turn = thread_lock.lock().await;
        let key: Key = (ctx.thread, check.id.clone(), filter.map(str::to_string));
        let cwd = match &check.package {
            Some(pkg) => ctx.cwd.join(pkg),
            None => ctx.cwd.clone(),
        };
        let fitted = fit_to(check, &cwd);
        let check = &fitted;
        let hash = if check.cache {
            let (cwd, id, f) = (
                ctx.cwd.clone(),
                serde_json::to_string(check).unwrap_or_default(),
                filter.map(str::to_string),
            );
            tokio::task::spawn_blocking(move || tree_hash(&cwd, &id, f.as_deref()))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        let started_at_ms = now_ms();
        let scratch = self.make_scratch(ctx.thread).ok();
        let dir = scratch.as_ref().map(|s| s.join("checks"));
        if let Some(dir) = &dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let prefix = log_prefix(check.kind);
        let n = dir.as_deref().map_or(1, |d| next_number(d, prefix));
        let run_key = format!("{prefix}-{n}");
        let mut record = CheckRun {
            key: run_key.clone(),
            run: ctx.run,
            thread: ctx.thread,
            project: ctx.project,
            check_id: check.id.clone(),
            name: check.name.clone(),
            tool: tool.to_string(),
            kind: CheckRunKind::Check,
            started_at_ms,
            secs: 0,
            state: CheckState::Running,
            cached: false,
            timed_out: false,
            reading: check.reading,
            tokens_full: 0,
            tokens_summary: 0,
            log: None,
            summary: String::new(),
            failures: 0,
            total: 0,
            cant_start: None,
            reminded: false,
            command: {
                let mut shown = check.clone();
                shown.report_flags.clear();
                shown.argv("", filter).join(" ")
            },
            filter: filter.map(str::to_string),
            log_lines: 0,
            warnings: 0,
        };

        let hit = hash.as_ref().and_then(|h| {
            let cache = lock(&self.checks().cache);
            cache
                .get(&key)
                .filter(|c| &c.hash == h)
                .map(|c| (cached_text(&check.name, &c.text, &ago(c.at)), c.passed))
        });
        if let Some((text, passed)) = hit {
            // Keeps the marker file free for the log numbering.
            if let Some(dir) = &dir {
                let _ = File::create(dir.join(format!("{run_key}.cached")));
            }
            record.state = if passed {
                CheckState::Passed
            } else {
                CheckState::Failed
            };
            record.cached = true;
            record.tokens_summary = checks::tokens(text.len() as u64);
            record.summary = text.clone();
            self.finish_check(&record);
            return text;
        }

        let Some(dir) = dir else {
            return cant_start(&check.name, "Crew couldn't make its scratch folder");
        };
        let log_path = dir.join(format!("{run_key}.log"));
        let report = check.writes_report().then(|| {
            let ext = if check.runner() == Runner::Eslint {
                "json"
            } else {
                "xml"
            };
            dir.join(format!("{run_key}.{ext}"))
        });
        let argv = check.argv(
            &report
                .as_ref()
                .map(|r| r.display().to_string())
                .unwrap_or_default(),
            filter,
        );
        record.log = Some(log_path.display().to_string());
        self.record_check(&record);

        let ran = execute(Spawned {
            check,
            argv,
            cwd,
            scratch: scratch.clone(),
            log: log_path,
            report,
            priority: self.agent_priority(),
            stop,
            record: Some(dir.join(format!("{run_key}.pgid"))),
            path: self.checks().path(),
        })
        .await;
        record.secs = ran.outcome.secs;
        if let Some(e) = ran.spawn_error {
            let text = cant_start(&check.name, &e);
            record.state = CheckState::Failed;
            record.cant_start = Some(e);
            record.summary = text.clone();
            self.finish_check(&record);
            return text;
        }
        let summary = {
            let (c, o) = (check.clone(), ran.outcome.clone());
            tokio::task::spawn_blocking(move || checks::summarize(&c, &o)).await
        };
        let Ok(summary) = summary else {
            record.state = CheckState::Failed;
            self.finish_check(&record);
            return format!("{} ended, but Crew couldn't read its log.", check.name);
        };
        let mut text = summary.text.clone();
        if !summary.passed
            && let Some((line, why)) = missing_script(&ran.outcome)
        {
            text = cant_start(&check.name, &why);
            record.cant_start = Some(line);
        }
        if ran.stopped && !ran.outcome.timed_out {
            let head = format!(
                "{} stopped after {}: the person stopped it. Don't run it again unless they ask.",
                check.name,
                checks::duration(ran.outcome.secs)
            );
            text = std::iter::once(head.as_str())
                .chain(text.lines().skip(1))
                .collect::<Vec<_>>()
                .join("\n");
        }
        record.state = match (ran.stopped || ran.outcome.timed_out, summary.passed) {
            (true, _) => CheckState::Stopped,
            (false, true) => CheckState::Passed,
            (false, false) => CheckState::Failed,
        };
        record.timed_out = ran.outcome.timed_out;
        record.reading = summary.reading;
        record.tokens_full = summary.tokens_full;
        record.tokens_summary = checks::tokens(text.len() as u64);
        record.failures = summary.failures;
        record.log_lines = ran.outcome.log_lines;
        record.warnings = summary.counts.warnings.unwrap_or(0);
        let c = &summary.counts;
        record.total = [c.passed, c.failed, c.skipped]
            .iter()
            .flatten()
            .sum::<u64>();
        record.summary = text.clone();
        self.finish_check(&record);
        if let Some(hash) = hash
            && record.state != CheckState::Stopped
        {
            remember(self.checks(), key, hash, &summary);
        }
        text
    }

    fn record_check(&self, record: &CheckRun) {
        self.record_event(
            record.thread,
            record.run,
            Event::Check {
                check: Box::new(record.clone()),
            },
        );
    }

    fn finish_check(&self, record: &CheckRun) {
        if let Err(e) = self.db().store.add_check_run(record) {
            log(format!("couldn't keep a check run: {e}"));
        }
        self.record_check(record);
    }

    /// Ends what checks of a crewd that stopped without cleaning up left running.
    pub(crate) fn sweep_check_groups(&self) {
        let Ok(read) = std::fs::read_dir(self.scratch_root()) else {
            return;
        };
        for dir in read.flatten() {
            let Ok(files) = std::fs::read_dir(dir.path().join("checks")) else {
                continue;
            };
            for f in files.flatten() {
                let path = f.path();
                if path.extension().is_none_or(|e| e != "pgid") {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(&path) {
                    let mut parts = text.split_whitespace();
                    let pgid = parts.next().and_then(|p| p.parse::<i32>().ok());
                    let start = parts.next().and_then(|s| s.parse::<u64>().ok());
                    if let (Some(pgid), Some(start)) = (pgid, start)
                        && start_time(pgid) == Some(start)
                    {
                        signal_group(Some(Pid::from_raw(pgid)), Signal::SIGKILL);
                    }
                }
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    /// The person's "Try it": once on the project folder, as an agent would see it.
    pub(crate) async fn try_check(
        &self,
        project: ProjectId,
        check: Check,
    ) -> Result<crew_proto::TriedCheck, String> {
        let root = self
            .db()
            .store
            .project(project)
            .map_err(|e| e.to_string())?
            .root;
        let dir = self.scratch_root().join("try-checks");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        static TRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("{project}-{n}");
        let log_path = dir.join(format!("{name}.log"));
        let report = check.writes_report().then(|| {
            let ext = if check.runner() == Runner::Eslint {
                "json"
            } else {
                "xml"
            };
            dir.join(format!("{name}.{ext}"))
        });
        // Nothing opens a try's log later, so it goes once it's read.
        let _gone = Remove(
            std::iter::once(log_path.clone())
                .chain(report.clone())
                .collect(),
        );
        let argv = check.argv(
            &report
                .as_ref()
                .map(|r| r.display().to_string())
                .unwrap_or_default(),
            None,
        );
        let (_stop_tx, stop) = watch::channel(false);
        let cwd = match &check.package {
            Some(p) => root.join(p),
            None => root,
        };
        let ran = execute(Spawned {
            check: &check,
            argv,
            cwd,
            scratch: Some(dir.clone()),
            log: log_path,
            report,
            priority: self.agent_priority(),
            stop,
            record: None,
            path: self.checks().path(),
        })
        .await;
        if let Some(e) = ran.spawn_error {
            return Ok(crew_proto::TriedCheck {
                text: cant_start(&check.name, &e),
                passed: false,
                secs: 0,
                log_lines: 0,
                reading: Reading::Basic,
            });
        }
        let o = ran.outcome.clone();
        let summary: Summary = tokio::task::spawn_blocking(move || checks::summarize(&check, &o))
            .await
            .map_err(|e| e.to_string())?;
        Ok(crew_proto::TriedCheck {
            text: summary.text,
            passed: summary.passed,
            secs: ran.outcome.secs,
            log_lines: ran.outcome.log_lines,
            reading: summary.reading,
        })
    }

    /// Watches an agent's shell for commands that run one of the project's
    /// checks. Called for each event before it is kept; the record comes after
    /// the call's result.
    pub(crate) fn note_shell(&self, run: RunId, event: &Event) -> Option<CheckRun> {
        match event {
            Event::ToolCall {
                id, name, input, ..
            } if name == "Bash" => {
                let shell = input.get("command")?.as_str()?;
                let (agent, settings) = {
                    let db = self.db();
                    let agent = db.store.run(run).ok()?.agent;
                    (agent, db.store.agent_checks(agent).unwrap_or_default())
                };
                if !settings.on {
                    return None;
                }
                let ctx = self.check_context(run).ok()?;
                let on: Vec<&Check> = ctx.checks.iter().filter(|c| c.on).collect();
                let check = on
                    .iter()
                    .find(|c| checks::shell_runs(&c.command.join(" "), shell))?;
                let record = CheckRun {
                    key: format!("shell-{id}"),
                    run,
                    thread: ctx.thread,
                    project: ctx.project,
                    check_id: check.id.clone(),
                    name: check.name.clone(),
                    tool: call_of(check, &on),
                    kind: CheckRunKind::Shell,
                    started_at_ms: now_ms(),
                    secs: 0,
                    state: CheckState::Passed,
                    cached: false,
                    timed_out: false,
                    reading: Reading::Basic,
                    tokens_full: 0,
                    tokens_summary: 0,
                    log: None,
                    summary: String::new(),
                    failures: 0,
                    total: 0,
                    cant_start: None,
                    reminded: settings.shell.on(&ctx.runtime) == checks::ShellChecks::Remind,
                    command: shell.to_string(),
                    filter: None,
                    log_lines: 0,
                    warnings: 0,
                };
                lock(&self.checks().shell).insert(
                    (run, id.clone()),
                    ShellCall {
                        record,
                        agent,
                        started: Instant::now(),
                        shell: shell.to_string(),
                    },
                );
                None
            }
            Event::ToolResult {
                id,
                is_error,
                output,
            } => {
                let call = lock(&self.checks().shell).remove(&(run, id.clone()))?;
                let mut record = call.record;
                record.secs = call.started.elapsed().as_secs();
                record.state = if *is_error {
                    CheckState::Failed
                } else {
                    CheckState::Passed
                };
                // All of it entered the agent's context.
                record.tokens_full = checks::tokens(output.len() as u64);
                record.tokens_summary = record.tokens_full;
                if record.reminded {
                    lock(&self.checks().reminders).insert(
                        (record.thread, call.agent),
                        checks::reminder_line(&call.shell, &record.tool),
                    );
                }
                Some(record)
            }
            _ => None,
        }
    }

    pub(crate) fn keep_shell_run(&self, record: &CheckRun) {
        self.finish_check(record);
    }

    /// The MCP tool timeout to ask for, when the agent's checks are on and
    /// the project has any, and the check commands its shell may not run.
    pub(crate) fn checks_wiring(
        &self,
        db: &crate::service::Db,
        agent: crew_core::ids::AgentId,
        runtime: &Runtime,
        project: ProjectId,
        root: &Path,
    ) -> Option<(u64, Vec<String>)> {
        let settings = db.store.agent_checks(agent).unwrap_or_default();
        if !settings.on {
            return None;
        }
        // The caller holds the database, so this only takes what `launch`
        // detected before it locked it.
        let checks = match db.store.checks(project).ok().flatten() {
            Some(checks) => checks,
            None => self.checks().detected(root)?.checks,
        };
        wiring(&settings, &checks, runtime)
    }

    pub(crate) fn savings(&self, from_ms: i64, to_ms: i64) -> Result<crew_proto::Savings, String> {
        let db = self.db();
        let totals = db
            .store
            .check_savings(None, from_ms, to_ms)
            .map_err(|e| e.to_string())?;
        let by_project = db
            .store
            .savings_by_project(from_ms, to_ms)
            .map_err(|e| e.to_string())?;
        let by_check = db
            .store
            .savings_by_check(from_ms, to_ms)
            .map_err(|e| e.to_string())?;
        let top = by_project
            .first()
            .and_then(|p| Some((p.project, db.store.project(p.project).ok()?)));
        let dismissed = top
            .as_ref()
            .and_then(|(id, _)| db.store.dismissed_suggestions(*id).ok())
            .unwrap_or_default();
        drop(db);
        // Reads the top project's manifests only: no command runs.
        let hint = top.and_then(|(id, project)| {
            let found = self.checks().detect(&project.root);
            let s = found
                .suggestions
                .iter()
                .find(|s| s.missing.is_none() && !dismissed.contains(&s.id))?;
            let check = found.checks.iter().find(|c| c.id == s.check_id)?;
            let package = s.command.last()?;
            Some(crew_proto::SavingsHint {
                project: id,
                text: format!(
                    "{}'s {} read as {}. Installing {package} would save about 40% more on that check.",
                    project.name,
                    check.name,
                    match check.reading {
                        Reading::Structured => "Structured",
                        Reading::Text => "Text",
                        Reading::Basic => "Basic",
                    }
                ),
            })
        });
        Ok(crew_proto::Savings {
            totals,
            by_project,
            by_check,
            hint,
        })
    }

    pub(crate) fn project_checks(
        &self,
        project: ProjectId,
    ) -> Result<crew_proto::ProjectChecks, String> {
        let db = self.db();
        let root = db.store.project(project).map_err(|e| e.to_string())?.root;
        let stored = db.store.checks(project).map_err(|e| e.to_string())?;
        let dismissed = db
            .store
            .dismissed_suggestions(project)
            .map_err(|e| e.to_string())?;
        let last_runs = db
            .store
            .last_check_runs(project)
            .map_err(|e| e.to_string())?;
        let now = now_ms();
        let week = db
            .store
            .check_savings(Some(project), now - 7 * 24 * 3600 * 1000, now)
            .map_err(|e| e.to_string())?;
        drop(db);
        let fresh = self.checks().detect_fresh(&root);
        let manifest = [
            "package.json",
            "Cargo.toml",
            "pyproject.toml",
            "go.mod",
            "Makefile",
        ]
        .into_iter()
        .find(|m| root.join(m).is_file())
        .map(str::to_string);
        let changes = match &stored {
            Some(stored) => checks::reconcile(stored, &fresh)
                .into_iter()
                .map(Into::into)
                .collect(),
            None => Vec::new(),
        };
        let suggestions = fresh
            .suggestions
            .iter()
            .filter(|s| !dismissed.contains(&s.id))
            .cloned()
            .collect();
        Ok(crew_proto::ProjectChecks {
            stored: stored.is_some(),
            checks: stored.unwrap_or_else(|| fresh.checks.clone()),
            detected: fresh.checks,
            servers: fresh.servers,
            manifest,
            suggestions,
            dismissed,
            changes,
            last_runs,
            week,
        })
    }
}

fn remember(checks: &Checks, key: Key, hash: String, summary: &Summary) {
    lock(&checks.cache).insert(
        key,
        Cached {
            hash,
            text: summary.text.clone(),
            at: Instant::now(),
            passed: summary.passed,
        },
    );
}

/// A worktree cut before jest-junit was installed would crash on its
/// reporter flag, so there the check reads the log as text instead.
fn fit_to(check: &Check, cwd: &Path) -> Check {
    let mut check = check.clone();
    let wants = check.report_flags.iter().any(|f| f.contains("jest-junit"));
    if wants
        && !cwd
            .ancestors()
            .any(|d| d.join("node_modules/jest-junit").is_dir())
    {
        check.report_flags.clear();
        check.reading = Reading::Text;
    }
    check
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_ends_reads_only_the_head_and_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("big.log");
        let mut body = b"head line\n".to_vec();
        body.extend(std::iter::repeat_n(b'x', 1_000_000));
        body.extend(b"\nERR Missing script: typecheck\n");
        std::fs::write(&path, &body).unwrap();
        let text = super::log_ends(&path, 64 * 1024).unwrap();
        assert!(text.len() <= 2 * 64 * 1024 + 1, "{}", text.len());
        assert!(text.starts_with("head line"));
        assert!(text.contains("Missing script: typecheck"));

        std::fs::write(&path, "short\n").unwrap();
        assert_eq!(super::log_ends(&path, 64 * 1024).unwrap(), "short\n");
    }

    #[test]
    fn detection_is_reused_until_a_manifest_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let manifest = root.join("package.json");
        let put = |script: &str, at: std::time::SystemTime| {
            std::fs::write(&manifest, format!(r#"{{"scripts":{{"{script}":"jest"}}}}"#)).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&manifest)
                .unwrap()
                .set_modified(at)
                .unwrap();
        };
        let then = std::time::SystemTime::now() - Duration::from_secs(60);
        put("test", then);
        let checks = super::Checks::default();
        let ids = |c: &super::Checks| -> Vec<String> {
            c.detect(root).checks.into_iter().map(|c| c.id).collect()
        };
        assert_eq!(ids(&checks), ["tests"]);
        put("lint", then);
        assert_eq!(ids(&checks), ["tests"], "same mtime, so no new look");
        put("lint", then + Duration::from_secs(1));
        assert_eq!(ids(&checks), ["lint"]);
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        assert!(
            ids(&checks).contains(&"clippy".to_string()),
            "a new manifest counts"
        );
    }

    #[test]
    fn cargo_members_are_picked_by_crate_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let write = |rel: &str, body: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        write("crates/core/Cargo.toml", "[package]\nname = \"app-core\"\n");
        write("crates/cli/Cargo.toml", "[package]\nname = \"app-cli\"\n");
        let checks = crew_core::checks::detect_in(root, std::ffi::OsStr::new("")).checks;

        let whole = super::pick(&checks, "run_tests", None, None).unwrap();
        assert_eq!(whole.command, ["cargo", "test"]);
        let one = super::pick(&checks, "run_tests", None, Some("app-core")).unwrap();
        assert_eq!(one.command, ["cargo", "test", "-p", "app-core"]);
        let by_folder = super::pick(&checks, "run_build", None, Some("crates/cli")).unwrap();
        assert_eq!(by_folder.command, ["cargo", "build", "-p", "app-cli"]);

        let err = super::pick(&checks, "run_tests", None, Some("nope")).unwrap_err();
        assert!(
            err.ends_with("Packages, passed as package: \"app-cli\", \"app-core\"."),
            "{err}"
        );
    }

    #[test]
    fn jest_junit_flags_drop_where_jest_junit_isnt_installed() {
        use crew_core::checks::{Check, CheckKind, Reading, Runner};
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let check = Check {
            runner: Some(Runner::Jest),
            reading: Reading::Structured,
            report_flags: vec![
                "--reporters=default".into(),
                "--reporters=jest-junit".into(),
            ],
            id: "tests".into(),
            name: "Tests".into(),
            kind: CheckKind::Tests,
            command: vec!["pnpm".into(), "run".into(), "test".into()],
            package: None,
            allow_filter: true,
            timeout_secs: 600,
            cache: true,
            on: true,
        };
        let fitted = super::fit_to(&check, &app);
        assert!(fitted.report_flags.is_empty());
        assert_eq!(fitted.reading, Reading::Text);
        assert!(!fitted.writes_report());

        std::fs::create_dir_all(tmp.path().join("node_modules/jest-junit")).unwrap();
        assert_eq!(super::fit_to(&check, &app), check);
    }

    #[test]
    fn tree_hash_reads_files_in_a_subfolder_project() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let run = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args([
                        "-c",
                        "user.name=T",
                        "-c",
                        "user.email=t@e",
                        "-c",
                        "commit.gpgsign=false"
                    ])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(repo.join("app/src")).unwrap();
        std::fs::write(repo.join("app/src/a.ts"), "one").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        let app = repo.join("app");
        std::fs::write(app.join("src/a.ts"), "two").unwrap();
        let first = super::tree_hash(&app, "tests", None).unwrap();
        std::fs::write(app.join("src/a.ts"), "three").unwrap();
        let second = super::tree_hash(&app, "tests", None).unwrap();
        assert_ne!(first, second, "an edit to an already changed file counts");
    }

    use super::*;

    #[test]
    fn capped_log_keeps_head_and_tail_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        let mut log = CappedLog::create(&path, 4, 6).unwrap();
        for chunk in [&b"abcd"[..], b"efg", b"hijkl", b"mnop"] {
            log.write(chunk).unwrap();
        }
        assert!(log.finish().unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("abcd\n[Crew cut"), "{text}");
        assert!(text.ends_with("]\nklmnop"), "{text}");
    }

    #[test]
    fn capped_log_under_the_cap_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        let mut log = CappedLog::create(&path, 4, 6).unwrap();
        log.write(b"abcdefghij").unwrap();
        assert!(!log.finish().unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abcdefghij");
    }

    #[test]
    fn cached_text_shortens_the_head() {
        assert_eq!(
            cached_text("Lint", "Lint passed in 8s: 0 problems.", "3 min ago"),
            "Lint: same result as 3 min ago (nothing changed since). Passed, 0 problems."
        );
        assert_eq!(
            cached_text("Build", "Build passed in 1m 12s.", "5s ago"),
            "Build: same result as 5s ago (nothing changed since). Passed."
        );
        assert_eq!(
            cached_text(
                "Tests",
                "Tests failed in 41s: 1 failed.\nFAIL a > b",
                "1h ago"
            ),
            "Tests: same result as 1h ago (nothing changed since). Failed, 1 failed.\nFAIL a > b"
        );
    }
}
