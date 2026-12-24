use std::path::PathBuf;
use std::time::{Duration, Instant};

use crew_core::claude::{ClaudeInvocation, parse_line};
use crew_core::event::Event;
use crew_core::store::AgentPriority;
use crewd::runner::{RunOutcome, spawn_command, spawn_run, spawn_run_at};
use nix::errno::Errno;
use nix::sys::signal::{kill, killpg};
use nix::unistd::Pid;

/// For what should come at once; well under the 60 s the fakes sleep.
const WAIT: Duration = Duration::from_secs(20);

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fake(name: &str) -> PathBuf {
    manifest_dir().join("tests/fake").join(name)
}

fn fixture(name: &str) -> PathBuf {
    manifest_dir()
        .join("../crew-core/tests/fixtures/claude")
        .join(name)
}

fn invocation(bin: PathBuf, args: Vec<String>) -> ClaudeInvocation {
    ClaudeInvocation {
        bin,
        args,
        cwd: manifest_dir(),
        env: Vec::new(),
    }
}

#[tokio::test]
async fn streams_events_from_fixture_then_done() {
    let path = fixture("read_file.jsonl");
    let expected: Vec<Event> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .flat_map(parse_line)
        .collect();
    assert!(!expected.is_empty());

    let inv = invocation(
        fake("claude_ok.sh"),
        vec![path.to_string_lossy().into_owned()],
    );
    let (_handle, mut rx, join) = spawn_run(inv);

    let mut got = Vec::new();
    while let Some(ev) = rx.recv().await {
        got.push(ev);
    }
    assert_eq!(got, expected);
    assert_eq!(join.await.unwrap(), RunOutcome::Done);
}

#[tokio::test]
async fn missing_binary_fails_fast() {
    let inv = invocation(PathBuf::from("/nonexistent/crew-test/claude"), vec![]);
    let (_handle, _rx, join) = spawn_run(inv);

    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Failed("Couldn't start `claude`. Is Claude Code installed?".into())
    );
}

#[tokio::test]
async fn crash_reports_stderr_tail() {
    let inv = invocation(fake("claude_crashes.sh"), vec![]);
    let (_handle, _rx, join) = spawn_run(inv);

    match join.await.unwrap() {
        RunOutcome::Failed(msg) => {
            for line in ["first error line", "second error line", "third error line"] {
                assert!(msg.contains(line), "missing {line:?} in {msg:?}");
            }
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[tokio::test]
async fn stop_escalates_to_kill() {
    let tmp = tempfile::tempdir().unwrap();
    let ready = tmp.path().join("ready.pid");
    let inv = invocation(
        fake("claude_ignores_sigint.sh"),
        vec![ready.to_string_lossy().into_owned()],
    );
    let (handle, _rx, join) = spawn_run(inv);
    let pid = handle.pid().expect("spawned");

    // Written once the script has its trap.
    wait_for_pid_file(&ready).await;
    let started = Instant::now();
    handle.stop();
    handle.stop();

    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(outcome, RunOutcome::Stopped);
    assert!(
        started.elapsed() >= Duration::from_secs(8),
        "SIGKILL should come after 3 s + 5 s"
    );

    let pid = Pid::from_raw(pid as i32);
    assert_eq!(kill(pid, None), Err(Errno::ESRCH), "leader still exists");
    // Killed grandchildren are reaped by init, which can take a moment.
    let deadline = Instant::now() + WAIT;
    while killpg(pid, None) != Err(Errno::ESRCH) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(killpg(pid, None), Err(Errno::ESRCH), "group still exists");

    handle.stop();
}

#[tokio::test]
async fn dropped_receiver_does_not_block_run() {
    let path = fixture("read_file.jsonl");
    let inv = invocation(
        fake("claude_ok.sh"),
        vec![path.to_string_lossy().into_owned()],
    );
    let (_handle, rx, join) = spawn_run(inv);
    drop(rx);

    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(outcome, RunOutcome::Done);
}

#[tokio::test]
async fn dropping_handle_stops_run() {
    let tmp = tempfile::tempdir().unwrap();
    let notes = tmp.path().join("notes");
    let inv = invocation(
        fake("claude_notes_signal.pl"),
        vec![notes.to_string_lossy().into_owned()],
    );
    let (handle, _rx, join) = spawn_run(inv);
    let pid = Pid::from_raw(handle.pid().expect("spawned") as i32);
    wait_for_pid_file(&notes).await;
    drop(handle);

    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(kill(pid, None), Err(Errno::ESRCH), "leader still exists");
    let notes = std::fs::read_to_string(&notes).unwrap();
    assert_eq!(notes.lines().nth(1), Some("INT"), "the first signal");
}

#[tokio::test]
async fn invalid_utf8_stderr_keeps_tail() {
    let inv = invocation(fake("claude_bad_utf8.sh"), vec![]);
    let (_handle, _rx, join) = spawn_run(inv);

    match join.await.unwrap() {
        RunOutcome::Failed(msg) => {
            assert!(msg.contains("bad "), "missing bad line in {msg:?}");
            assert!(
                msg.contains("after bad line"),
                "missing next line in {msg:?}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[tokio::test]
async fn missing_cwd_fails_with_folder_message() {
    let mut inv = invocation(fake("claude_ok.sh"), vec![]);
    inv.cwd = PathBuf::from("/nonexistent/crew-test/work");
    let (handle, _rx, join) = spawn_run(inv);
    assert_eq!(handle.pid(), None);
    assert_eq!(
        join.await.unwrap(),
        RunOutcome::Failed("Working folder /nonexistent/crew-test/work doesn't exist.".into())
    );
}

#[tokio::test]
async fn exit_zero_without_turn_end_fails() {
    let inv = invocation(fake("claude_ok.sh"), vec!["/dev/null".into()]);
    let (_handle, _rx, join) = spawn_run(inv);
    assert_eq!(
        join.await.unwrap(),
        RunOutcome::Failed("`claude` exited before finishing the turn.".into())
    );
}

#[tokio::test]
async fn nonzero_exit_without_stderr_reports_code() {
    let inv = invocation(fake("claude_exits_3.sh"), vec![]);
    let (_handle, _rx, join) = spawn_run(inv);
    assert_eq!(
        join.await.unwrap(),
        RunOutcome::Failed("`claude` exited with code 3.".into())
    );
}

struct Leaked(PathBuf);

impl Drop for Leaked {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            let _ = kill(Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
        }
    }
}

async fn wait_for_pid_file(path: &std::path::Path) {
    let deadline = Instant::now() + WAIT;
    while std::fs::read_to_string(path).map_or(true, |s| s.trim().is_empty()) {
        assert!(Instant::now() < deadline, "fake never wrote its pid");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn held_stdout_does_not_hang_the_outcome() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("leaked.pid");
    let _leaked = Leaked(pid_file.clone());
    let inv = invocation(
        fake("claude_leaks_stdout.sh"),
        vec![pid_file.to_string_lossy().into_owned()],
    );
    let (handle, mut rx, join) = spawn_run(inv);

    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Failed("`claude` exited before finishing the turn.".into())
    );
    // The event channel is closed too, so a watcher can finish.
    let closed = tokio::time::timeout(WAIT, async { while rx.recv().await.is_some() {} }).await;
    assert!(closed.is_ok(), "event channel still open");
    wait_for_pid_file(&pid_file).await;
    handle.stop();
}

#[tokio::test]
async fn stop_with_held_stdout_closes_events() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("leaked.pid");
    let _leaked = Leaked(pid_file.clone());
    let inv = invocation(
        fake("claude_leaks_stdout.sh"),
        vec![pid_file.to_string_lossy().into_owned(), "wait".into()],
    );
    let (handle, mut rx, join) = spawn_run(inv);
    wait_for_pid_file(&pid_file).await;

    handle.stop();
    // At most the 3 s + 5 s escalation plus the 2 s reader grace, while the
    // leaked child holds the pipes for 60 s.
    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(outcome, RunOutcome::Stopped);
    let closed = tokio::time::timeout(WAIT, async { while rx.recv().await.is_some() {} }).await;
    assert!(closed.is_ok(), "event channel still open after stop");
    handle.stop();
}

#[tokio::test]
async fn good_turn_with_held_stdout_is_done() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("leaked.pid");
    let _leaked = Leaked(pid_file.clone());
    let inv = invocation(
        fake("claude_turn_then_leaks.sh"),
        vec![
            pid_file.to_string_lossy().into_owned(),
            fixture("read_file.jsonl").to_string_lossy().into_owned(),
        ],
    );
    let (_handle, _rx, join) = spawn_run(inv);
    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(outcome, RunOutcome::Done);
    wait_for_pid_file(&pid_file).await;
}

#[tokio::test]
async fn crash_with_held_stderr_keeps_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("leaked.pid");
    let _leaked = Leaked(pid_file.clone());
    let inv = invocation(
        fake("claude_crash_then_leaks.sh"),
        vec![pid_file.to_string_lossy().into_owned()],
    );
    let (_handle, _rx, join) = spawn_run(inv);
    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    match outcome {
        RunOutcome::Failed(msg) => {
            for line in ["first error line", "second error line", "third error line"] {
                assert!(msg.contains(line), "missing {line:?} in {msg:?}");
            }
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    wait_for_pid_file(&pid_file).await;
}

#[tokio::test]
async fn turn_end_with_lingering_process_is_done() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("background.pid");
    let _leaked = Leaked(pid_file.clone());
    let inv = invocation(
        fake("claude_turn_then_lingers.sh"),
        vec![
            fixture("read_file.jsonl").to_string_lossy().into_owned(),
            pid_file.to_string_lossy().into_owned(),
        ],
    );
    let started = Instant::now();
    let (_handle, mut rx, join) = spawn_run(inv);
    let mut summary = None;
    while let Some(ev) = rx.recv().await {
        if let Event::TurnEnd {
            ok: true,
            summary: s,
            ..
        } = ev
        {
            summary = Some(s);
        }
    }
    let outcome = tokio::time::timeout(WAIT, join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(outcome, RunOutcome::Done);
    assert_eq!(summary.as_deref(), Some("hello"));
    assert!(started.elapsed() < Duration::from_secs(10));

    // The background child went with its group. Init reaps it soon after.
    wait_for_pid_file(&pid_file).await;
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let pid = Pid::from_raw(pid);
    let deadline = Instant::now() + WAIT;
    while kill(pid, None) != Err(Errno::ESRCH) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(kill(pid, None), Err(Errno::ESRCH), "background child lives");
}

#[tokio::test]
async fn turn_end_then_exit_is_done_without_waiting() {
    // The fastest of a few, so other work on the machine doesn't count.
    let mut took = Duration::MAX;
    for _ in 0..3 {
        let inv = invocation(
            fake("claude_ok.sh"),
            vec![fixture("read_file.jsonl").to_string_lossy().into_owned()],
        );
        let started = Instant::now();
        let (_handle, _rx, join) = spawn_run(inv);
        assert_eq!(join.await.unwrap(), RunOutcome::Done);
        took = took.min(started.elapsed());
    }
    assert!(
        took < Duration::from_secs(2),
        "a process that exits by itself is not waited on"
    );
}

#[tokio::test]
async fn env_reaches_the_process() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("env.txt");
    let script = tmp.path().join("claude-env.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s' \"$CREW_RUN_ID\" > '{}'\nexec '{}' '{}'\n",
            out.display(),
            fake("claude_ok.sh").display(),
            fixture("read_file.jsonl").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut inv = invocation(script, vec![]);
    inv.env.push(("CREW_RUN_ID".into(), "run-42".into()));
    let (_handle, _rx, join) = spawn_run(inv);
    assert_eq!(join.await.unwrap(), RunOutcome::Done);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "run-42");
}

#[tokio::test]
async fn empty_result_on_resume_does_not_end_the_turn() {
    let inv = invocation(fake("claude_resume_leftover.sh"), vec![]);
    let (_handle, mut rx, join) = spawn_run(inv);
    let mut summaries = Vec::new();
    while let Some(ev) = rx.recv().await {
        if let Event::TurnEnd { ok, summary, .. } = ev {
            summaries.push((ok, summary));
        }
    }
    let outcome = tokio::time::timeout(Duration::from_secs(15), join)
        .await
        .expect("no outcome")
        .unwrap();
    assert_eq!(outcome, RunOutcome::Done);
    assert_eq!(
        summaries,
        vec![(true, String::new()), (true, "It is merged.".to_string())]
    );
}

fn ps(pid: i32, field: &str) -> i32 {
    let out = std::process::Command::new("ps")
        .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim()
        .parse()
        .unwrap_or_else(|_| panic!("no {field} for {pid}: {text:?}"))
}

fn read_pid(path: &std::path::Path) -> i32 {
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// What Lower gives a run started by a process at nice `own`.
fn lowered(own: i32) -> i32 {
    assert!(own < 20, "the suite already runs at the lowest priority");
    (own + 10).min(20)
}

/// The background tier runs at this base priority or below.
const DARWIN_BG_PRI: i32 = 4;

#[tokio::test]
async fn each_priority_reaches_the_run_and_what_it_starts() {
    let own = ps(std::process::id() as i32, "nice");
    for priority in [
        AgentPriority::Lower,
        AgentPriority::Normal,
        AgentPriority::Background,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("child.pid");
        let _leaked = Leaked(pid_file.clone());
        let inv = invocation(
            fake("claude_starts_a_child.sh"),
            vec![pid_file.to_string_lossy().into_owned()],
        );
        let (handle, _rx, join) = spawn_run_at(inv, priority);
        wait_for_pid_file(&pid_file).await;
        let pids = [handle.pid().unwrap() as i32, read_pid(&pid_file)];
        for pid in pids {
            match priority {
                AgentPriority::Lower => assert_eq!(ps(pid, "nice"), lowered(own), "{pid}"),
                AgentPriority::Normal => {
                    assert_eq!(ps(pid, "nice"), own, "{pid}");
                    assert!(ps(pid, "pri") > DARWIN_BG_PRI, "{pid}");
                }
                AgentPriority::Background => assert!(ps(pid, "pri") <= DARWIN_BG_PRI, "{pid}"),
            }
        }
        handle.stop();
        assert_eq!(join.await.unwrap(), RunOutcome::Stopped);
    }
}

#[tokio::test]
async fn a_command_runs_at_the_priority_given() {
    let own = ps(std::process::id() as i32, "nice");
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("child.pid");
    let _leaked = Leaked(pid_file.clone());
    let (_stop, stop_rx) = tokio::sync::watch::channel(false);
    let command = format!(
        "sleep 60 & echo $! > {0}.tmp && mv {0}.tmp {0}; wait",
        pid_file.display()
    );
    let (_lines, _join, _pgid) = spawn_command(
        "command",
        &command,
        tmp.path(),
        stop_rx,
        AgentPriority::Lower,
        None,
    );
    wait_for_pid_file(&pid_file).await;
    assert_eq!(ps(read_pid(&pid_file), "nice"), lowered(own));
}

fn assert_gone(pid: i32) {
    let deadline = Instant::now() + WAIT;
    while kill(Pid::from_raw(pid), None).is_ok() {
        assert!(Instant::now() < deadline, "{pid} is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_dropped_runtime_ends_the_runs_whole_group() {
    let tmp = tempfile::tempdir().unwrap();
    let (run_child, command_child) = (tmp.path().join("run.pid"), tmp.path().join("cmd.pid"));
    let _leaked = (Leaked(run_child.clone()), Leaked(command_child.clone()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let inv = invocation(
            fake("claude_starts_a_child.sh"),
            vec![run_child.to_string_lossy().into_owned()],
        );
        let (handle, _rx, _join) = spawn_run_at(inv, AgentPriority::Normal);
        std::mem::forget(handle);
        let (stop, stop_rx) = tokio::sync::watch::channel(false);
        std::mem::forget(stop);
        let command = format!(
            "sleep 60 & echo $! > {0}.tmp && mv {0}.tmp {0}; wait",
            command_child.display()
        );
        spawn_command(
            "command",
            &command,
            tmp.path(),
            stop_rx,
            AgentPriority::Normal,
            None,
        );
        wait_for_pid_file(&run_child).await;
        wait_for_pid_file(&command_child).await;
    });
    drop(rt);
    assert_gone(read_pid(&run_child));
    assert_gone(read_pid(&command_child));
}

async fn build_caps(priority: AgentPriority, env: Vec<(String, String)>, cwd: PathBuf) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("env");
    let mut inv = invocation(
        fake("claude_env.sh"),
        vec![out.to_string_lossy().into_owned()],
    );
    inv.env = env;
    inv.cwd = cwd;
    let (_handle, _rx, join) = spawn_run_at(inv, priority);
    join.await.unwrap();
    std::fs::read_to_string(out).unwrap()
}

/// Crew keeps a `CARGO_BUILD_JOBS` it was started with, so a test of what it sets by itself runs
/// again in a process without one. True when it did.
fn reran_without_cargo_jobs(test: &str) -> bool {
    if std::env::var_os("CARGO_BUILD_JOBS").is_none() {
        return false;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact"])
        .env_remove("CARGO_BUILD_JOBS")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("1 passed"),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}

fn half_the_cores() -> usize {
    (std::thread::available_parallelism().unwrap().get() / 2).max(1)
}

#[tokio::test]
async fn lower_caps_only_cargo_jobs_at_half_the_cores_and_keeps_set_values() {
    if reran_without_cargo_jobs("lower_caps_only_cargo_jobs_at_half_the_cores_and_keeps_set_values")
    {
        return;
    }
    let n = half_the_cores();
    let seen = build_caps(
        AgentPriority::Lower,
        vec![("MAKEFLAGS".into(), "-j1".into())],
        manifest_dir(),
    )
    .await;
    assert_eq!(seen, format!("CARGO_BUILD_JOBS={n}\nMAKEFLAGS=-j1\n"));
    assert_eq!(
        build_caps(AgentPriority::Background, vec![], manifest_dir()).await,
        format!("CARGO_BUILD_JOBS={n}\n")
    );
    let own = vec![("CARGO_BUILD_JOBS".into(), "7".into())];
    assert_eq!(
        build_caps(AgentPriority::Lower, own, manifest_dir()).await,
        "CARGO_BUILD_JOBS=7\n"
    );
    assert_eq!(
        build_caps(AgentPriority::Normal, vec![], manifest_dir()).await,
        ""
    );
}

#[tokio::test]
async fn a_projects_own_cargo_jobs_setting_is_kept() {
    if reran_without_cargo_jobs("a_projects_own_cargo_jobs_setting_is_kept") {
        return;
    }
    for config in ["[build]\njobs = 3\n", "build.jobs = 4\n"] {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join(".cargo")).unwrap();
        std::fs::write(project.path().join(".cargo/config.toml"), config).unwrap();
        let inner = project.path().join("crates/app");
        std::fs::create_dir_all(&inner).unwrap();
        let seen = build_caps(AgentPriority::Lower, vec![], inner).await;
        assert_eq!(seen, "", "{config}");
    }
}
