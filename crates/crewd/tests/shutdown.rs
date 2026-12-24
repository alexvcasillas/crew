use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ChannelId, ProjectId, ThreadId};
use crew_core::store::{RunFilter, Store, StoredRun};
use crew_proto::{ClientMsg, PROTO_VERSION, Request, ServerMsg, read_frame, write_frame};
use nix::errno::Errno;
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::{Pid, getpgid};
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(8);

/// Ends crewd with SIGTERM when dropped, so it stops its runs first, and with SIGKILL if it hangs.
struct Crewd(tokio::process::Child);

impl Drop for Crewd {
    fn drop(&mut self) {
        let Some(pid) = self.0.id() else { return };
        let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.start_kill();
    }
}

/// Kills the process group whose leader wrote its pid to the file, if it is still there.
struct AgentGroup(PathBuf);

impl Drop for AgentGroup {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}

/// Writes a fake claude whose runs save their pid to `pid_file`, then sleep. Crew also asks it for its version.
/// With a file `command` next to it, a run first starts a command in a process group of its own, whose pid it
/// writes there.
fn sleeping_script(dir: &Path, pid_file: &Path) -> PathBuf {
    let path = dir.join("claude-sleeps.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase \"$*\" in *stream-json*)\n\
             if [ -e '{0}' ]; then set -m; sleep 60 & echo $! > '{0}'; set +m; fi\n\
             echo $$ > '{1}'; sleep 60 ;; esac\n",
            dir.join("command").display(),
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Client {
    stream: UnixStream,
    next_id: u64,
}

impl Client {
    async fn connect(sock: &Path) -> Client {
        let stream = timeout(WAIT, async {
            loop {
                if let Ok(s) = UnixStream::connect(sock).await {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("crewd did not start");
        let mut c = Client { stream, next_id: 1 };
        c.call(Request::Hello {
            version: PROTO_VERSION,
        })
        .await;
        c
    }

    async fn call(&mut self, req: Request) -> serde_json::Value {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &ClientMsg::Request { id, req })
            .await
            .unwrap();
        loop {
            let msg = timeout(WAIT, read_frame(&mut self.stream))
                .await
                .expect("timed out waiting for a response")
                .unwrap()
                .expect("connection closed");
            if let ServerMsg::Response { id: got, result } = msg
                && got == id
            {
                return result.unwrap();
            }
        }
    }

    async fn ok<T: serde::de::DeserializeOwned>(&mut self, req: Request) -> T {
        serde_json::from_value(self.call(req).await).unwrap()
    }
}

/// Makes `dir` a git repo on `main` with one empty commit, so writing
/// agents can get a worktree there.
fn git_repo(dir: &Path) {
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

async fn start_long_run(c: &mut Client, dir: &Path) -> ThreadId {
    let root = dir.join("root");
    git_repo(&root);
    let project: ProjectId = c
        .ok(Request::CreateProject {
            name: "demo".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let channel: ChannelId = c
        .ok(Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        })
        .await;
    let _: AgentId = c
        .ok(Request::CreateAgent {
            spec: AgentSpec {
                name: "Forge".into(),
                role: "Builds things".into(),
                runtime: Runtime::ClaudeCode,
                model: "claude-haiku-4-5".into(),
                instructions: String::new(),
                permission_mode: PermissionMode::EditFiles,
                allowed_tools: vec![],
                handoff_policy: None,
                handoff_budget: None,
                max_run_minutes: 20,
                effort: None,
                compact_at: None,
            },
        })
        .await;
    let thread: ThreadId = c
        .ok(Request::CreateThread {
            channel,
            title: "t".into(),
            first_line: false,
        })
        .await;
    let _: crew_core::ids::MessageId = c
        .ok(Request::PostMessage {
            thread,
            body: "@Forge wait".into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        })
        .await;
    thread
}

async fn agent_pid(pid_file: &Path) -> Pid {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(pid) = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            return Pid::from_raw(pid);
        }
        assert!(Instant::now() < deadline, "the agent never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn assert_group_gone(pgid: Pid) {
    // Killed children are reaped by init, which can take a moment.
    let deadline = Instant::now() + Duration::from_secs(2);
    while killpg(pgid, None) != Err(Errno::ESRCH) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let gone = killpg(pgid, None) == Err(Errno::ESRCH);
    if !gone {
        let _ = killpg(pgid, Signal::SIGKILL);
    }
    assert!(gone, "the agent outlived crewd");
}

fn runs_of(home: &Path, thread: ThreadId) -> Vec<StoredRun> {
    let store = Store::open(&home.join("crew.db")).unwrap();
    store
        .runs(RunFilter {
            status: None,
            thread: Some(thread),
        })
        .unwrap()
}

fn start_crewd(dir: &Path, pid_file: &Path) -> Crewd {
    Crewd(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_crewd"))
            // Never the real logs, Keychain or network.
            .env("CREW_USAGE_SCAN", "off")
            .env("CREW_LIVE_LIMITS", "off")
            .env("CREW_HOME", dir.join("crew"))
            .env("CREW_CLAUDE_BIN", sleeping_script(dir, pid_file))
            // Never the real claude or codex home.
            .env("CREW_CLAUDE_HOME", dir.join("claude"))
            // So a leftover shows up in scripts/test.sh's check.
            .current_dir(dir)
            .kill_on_drop(true)
            .spawn()
            .unwrap(),
    )
}

async fn kill_hard(crewd: &mut Crewd) {
    let pid = Pid::from_raw(crewd.0.id().unwrap() as i32);
    kill(pid, Signal::SIGKILL).unwrap();
    crewd.0.wait().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_ends_what_a_killed_crewd_left_running() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let pid_file = tmp.path().join("agent.pid");
    let _agent = AgentGroup(pid_file.clone());
    let mut crewd = start_crewd(tmp.path(), &pid_file);
    let mut c = Client::connect(&home.join("crewd.sock")).await;
    let thread = start_long_run(&mut c, tmp.path()).await;
    let pgid = agent_pid(&pid_file).await;
    let run = runs_of(&home, thread)[0].id;
    kill_hard(&mut crewd).await;
    assert_eq!(killpg(pgid, None), Ok(()), "nothing was left to end");

    let _crewd = start_crewd(tmp.path(), &pid_file);
    Client::connect(&home.join("crewd.sock")).await;
    assert_group_gone(pgid).await;
    assert!(!home.join(format!("runs/{run}.pgid")).exists());
}

/// Claude Code starts each shell command in a process group of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_ends_the_commands_of_what_was_left_running() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let pid_file = tmp.path().join("agent.pid");
    let command_file = tmp.path().join("command");
    std::fs::write(&command_file, "").unwrap();
    let _agent = AgentGroup(pid_file.clone());
    let _command = AgentGroup(command_file.clone());
    let mut crewd = start_crewd(tmp.path(), &pid_file);
    let mut c = Client::connect(&home.join("crewd.sock")).await;
    start_long_run(&mut c, tmp.path()).await;
    let pgid = agent_pid(&pid_file).await;
    let command = agent_pid(&command_file).await;
    assert_eq!(getpgid(Some(command)), Ok(command), "not its own group");
    kill_hard(&mut crewd).await;
    assert_eq!(killpg(command, None), Ok(()), "nothing was left to end");

    let _crewd = start_crewd(tmp.path(), &pid_file);
    Client::connect(&home.join("crewd.sock")).await;
    assert_group_gone(pgid).await;
    assert_group_gone(command).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crewd_on_a_copied_home_leaves_the_runs_of_the_first_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let pid_file = tmp.path().join("agent.pid");
    let _agent = AgentGroup(pid_file.clone());
    let _crewd = start_crewd(tmp.path(), &pid_file);
    let mut c = Client::connect(&home.join("crewd.sock")).await;
    let thread = start_long_run(&mut c, tmp.path()).await;
    let pgid = agent_pid(&pid_file).await;
    let record = format!("runs/{}.pgid", runs_of(&home, thread)[0].id);

    let other = tempfile::tempdir().unwrap();
    let copy = other.path().join("crew");
    std::fs::create_dir_all(copy.join("runs")).unwrap();
    std::fs::copy(home.join(&record), copy.join(&record)).unwrap();
    let _second = start_crewd(other.path(), &other.path().join("agent.pid"));
    Client::connect(&copy.join("crewd.sock")).await;
    assert_eq!(killpg(pgid, None), Ok(()), "another home's run was ended");
    assert_eq!(runs_of(&home, thread)[0].status, RunStatus::Working);
    assert!(!copy.join(&record).exists());
}

/// The id of a run's process now belongs to a process of someone else's.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_never_ends_a_process_that_only_has_the_same_id() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let pid_file = tmp.path().join("agent.pid");
    let _agent = AgentGroup(pid_file.clone());
    let mut crewd = start_crewd(tmp.path(), &pid_file);
    let mut c = Client::connect(&home.join("crewd.sock")).await;
    let thread = start_long_run(&mut c, tmp.path()).await;
    let pgid = agent_pid(&pid_file).await;
    let run = runs_of(&home, thread)[0].id;
    let record = home.join(format!("runs/{run}.pgid"));
    let kept = std::fs::read_to_string(&record).unwrap();
    kill_hard(&mut crewd).await;
    let started: u64 = kept.split(' ').nth(1).unwrap().parse().unwrap();
    let here = home.join("runs").canonicalize().unwrap();
    let here = here.display();

    for (name, text) in [
        ("later", format!("{pgid} {} {here}", started + 1)),
        ("no-time", format!("{pgid} {here}")),
        ("no-home", format!("{pgid} {started}")),
        ("only-id", pgid.to_string()),
        ("own-group", format!("0 {started} {here}")),
        ("everyone", format!("-1 {started} {here}")),
    ] {
        std::fs::remove_file(&record).ok();
        std::fs::write(home.join(format!("runs/{name}.pgid")), text).unwrap();
    }
    let _crewd = start_crewd(tmp.path(), &pid_file);
    Client::connect(&home.join("crewd.sock")).await;
    assert_eq!(killpg(pgid, None), Ok(()), "a stranger was killed");
    let left = std::fs::read_dir(home.join("runs")).unwrap().count();
    assert_eq!(left, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_stops_agents_and_marks_runs_interrupted() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let pid_file = tmp.path().join("agent.pid");
    let _agent = AgentGroup(pid_file.clone());
    let mut crewd = start_crewd(tmp.path(), &pid_file);

    let mut c = Client::connect(&home.join("crewd.sock")).await;
    let thread = start_long_run(&mut c, tmp.path()).await;
    let pgid = agent_pid(&pid_file).await;

    let crewd_pid = Pid::from_raw(crewd.0.id().unwrap() as i32);
    kill(crewd_pid, Signal::SIGTERM).unwrap();
    let status = timeout(Duration::from_secs(12), crewd.0.wait())
        .await
        .expect("crewd should exit after SIGTERM")
        .unwrap();

    assert_group_gone(pgid).await;
    assert!(status.success(), "crewd exited with {status}");
    let runs = runs_of(&home, thread);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, RunStatus::Interrupted);
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_hook_stops_agents_and_marks_runs_interrupted() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let pid_file = tmp.path().join("agent.pid");
    let opts = crewd::ServeOptions {
        no_title_runs: true,
        max_runs: 1,
        claude_bin: Some(sleeping_script(tmp.path(), &pid_file)),
        crew_mcp_bin: None,
        ..Default::default()
    };
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let serve_home = home.clone();
    let server = tokio::spawn(async move {
        crewd::serve_until(&serve_home, opts, async {
            let _ = stop_rx.await;
        })
        .await
    });

    let mut c = Client::connect(&home.join("crewd.sock")).await;
    let thread = start_long_run(&mut c, tmp.path()).await;
    let pgid = agent_pid(&pid_file).await;
    // Cap 1: this one waits in the queue.
    let _: crew_core::ids::MessageId = c
        .ok(Request::PostMessage {
            thread,
            body: "@Forge next".into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        })
        .await;

    stop_tx.send(()).unwrap();
    let result = timeout(Duration::from_secs(12), server)
        .await
        .expect("serve_until should return after shutdown")
        .unwrap();

    assert_group_gone(pgid).await;
    result.unwrap();
    let runs = runs_of(&home, thread);
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter().all(|r| r.status == RunStatus::Interrupted),
        "runs: {runs:?}"
    );
    assert!(runs.iter().all(|r| r.ended_at.is_some()));
    assert!(
        !home.join("crewd.sock").exists(),
        "the socket should be removed"
    );
}

/// A second crewd on a live home exits 0, so launchd's KeepAlive (on
/// crashes only) doesn't start it again and again.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_crewd_exits_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let _first = Crewd(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_crewd"))
            // Never the real logs, Keychain or network.
            .env("CREW_USAGE_SCAN", "off")
            .env("CREW_LIVE_LIMITS", "off")
            .env("CREW_HOME", &home)
            .env("CREW_CLAUDE_HOME", tmp.path().join("claude"))
            .current_dir(tmp.path())
            .kill_on_drop(true)
            .spawn()
            .unwrap(),
    );
    let _c = Client::connect(&home.join("crewd.sock")).await;

    let second = timeout(
        WAIT,
        tokio::process::Command::new(env!("CARGO_BIN_EXE_crewd"))
            // Never the real logs, Keychain or network.
            .env("CREW_USAGE_SCAN", "off")
            .env("CREW_LIVE_LIMITS", "off")
            .env("CREW_HOME", &home)
            .env("CREW_CLAUDE_HOME", tmp.path().join("claude"))
            .output(),
    )
    .await
    .expect("the second crewd should exit")
    .unwrap();
    let said = String::from_utf8_lossy(&second.stderr);
    assert!(
        second.status.success(),
        "exited with {}: {said}",
        second.status
    );
    assert!(said.contains("already running"), "{said}");
}
