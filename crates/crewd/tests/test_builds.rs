use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crew_core::ids::ProjectId;
use crew_proto::{
    CheckState, Clash, ClientMsg, DiskEntry, DiskKind, DiskState, FreeWhat, PROTO_VERSION,
    PrsToTry, Request, ReviewDecision, ServerMsg, StepState, TestBuild, TestBuildState, read_frame,
    write_frame,
};
use nix::errno::Errno;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(15);

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn identify(dir: &Path) {
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

struct World {
    tmp: TempDir,
    home: PathBuf,
    root: PathBuf,
    other: PathBuf,
    project: ProjectId,
    c: Client,
    stop: Option<oneshot::Sender<()>>,
    server: Option<JoinHandle<anyhow::Result<()>>>,
}

fn serve(home: &Path, gh: PathBuf) -> (oneshot::Sender<()>, JoinHandle<anyhow::Result<()>>) {
    let opts = crewd::ServeOptions {
        no_title_runs: true,
        crew_mcp_bin: None,
        gh_bin: Some(gh),
        gh_timeout: Some(Duration::from_secs(5)),
        ..Default::default()
    };
    let (stop, stop_rx) = oneshot::channel::<()>();
    let serve_home = home.to_path_buf();
    let server = tokio::spawn(async move {
        crewd::serve_until(&serve_home, opts, async {
            let _ = stop_rx.await;
        })
        .await
    });
    (stop, server)
}

impl World {
    /// Drops crewd without its shutdown, as a crash would, and starts another on the same home.
    async fn crash_and_restart(&mut self) {
        let server = self.server.take().unwrap();
        server.abort();
        let _ = server.await;
        self.stop = None;
        // A child spawned while it bound may still hold its socket; a crashed process holds nothing.
        let sock = self.home.join("crewd.sock");
        let deadline = Instant::now() + WAIT;
        while std::os::unix::net::UnixStream::connect(&sock).is_ok() {
            assert!(
                Instant::now() < deadline,
                "the first crewd's socket stayed open"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (stop, server) = serve(&self.home, self.tmp.path().join("gh/gh.sh"));
        self.stop = Some(stop);
        self.server = Some(server);
        self.c = Client::connect(&self.home.join("crewd.sock")).await;
    }

    fn try_refs(&self) -> String {
        git(&self.root, &["for-each-ref", "refs/crew/try"])
    }

    /// A command whose child leaves the process group with `setsid` and sleeps, its pid in `name`.
    fn escaping_sleeper(&self, name: &str, then: &str) -> String {
        // The pid is written only once it has left, so the command can wait for that.
        let pid = self.pid_file(name).display().to_string();
        format!(
            "perl -e 'use POSIX; POSIX::setsid(); open(F, \">\", \"{pid}\"); print F $$; close(F); exec \"sleep\", \"600\"' & \
             while [ ! -s '{pid}' ]; do sleep 0.05; done; echo built; {then}"
        )
    }

    async fn start() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let state = tmp.path().join("gh/state");
        std::fs::create_dir_all(&state).unwrap();
        let gh = tmp.path().join("gh/gh.sh");
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake/gh.sh"),
            &gh,
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let root = tmp.path().join("demo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        identify(&root);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        git(
            tmp.path(),
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        let origin = tmp.path().join("origin.git");
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root, &["push", "-q", "-u", "origin", "main"]);
        git(
            tmp.path(),
            &["clone", "-q", origin.to_str().unwrap(), "other"],
        );
        let other = tmp.path().join("other");
        identify(&other);

        let (stop, server) = serve(&home, gh);
        let mut c = Client::connect(&home.join("crewd.sock")).await;
        let project: ProjectId = c
            .ok(Request::CreateProject {
                name: "demo".into(),
                root: root.to_string_lossy().into_owned(),
                main_branch: String::new(),
                work_mode: None,
                copy_files: vec![],
                setup_command: None,
            })
            .await;
        c.call(Request::SubscribeAll).await.unwrap();
        World {
            tmp,
            home,
            root,
            other,
            project,
            c,
            stop: Some(stop),
            server: Some(server),
        }
    }

    fn state(&self) -> PathBuf {
        self.tmp.path().join("gh/state")
    }

    fn folder(&self) -> PathBuf {
        self.home.join("test-builds/demo")
    }

    /// Opens pull request `number` off main, writing `file`.
    fn open(&self, number: u64, file: &str, content: &str) {
        let o = &self.other;
        git(o, &["fetch", "-q", "origin"]);
        git(o, &["checkout", "-q", "--detach", "origin/main"]);
        std::fs::write(o.join(file), content).unwrap();
        git(o, &["add", "-A"]);
        git(o, &["commit", "-q", "-m", &format!("pr {number}")]);
        git(
            o,
            &[
                "push",
                "-q",
                "origin",
                &format!("HEAD:refs/pull/{number}/head"),
            ],
        );
    }

    fn pid_file(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// A command that prints `built`, then sleeps with its pid in `name`.
    fn sleeper(&self, name: &str) -> String {
        format!(
            "echo built; sleep 600 & echo $! > '{}'; wait",
            self.pid_file(name).display()
        )
    }

    async fn start_build(
        &mut self,
        prs: &[u64],
        command: &str,
    ) -> Result<serde_json::Value, String> {
        self.c
            .call(Request::StartTestBuild {
                project: self.project,
                prs: prs.to_vec(),
                command: command.into(),
            })
            .await
    }

    async fn until_build(&mut self, done: impl Fn(&TestBuild) -> bool) -> Vec<TestBuild> {
        let seen = self
            .c
            .until(|m| matches!(m, ServerMsg::TestBuildChanged { build } if done(build)))
            .await;
        seen.into_iter()
            .filter_map(|m| match m {
                ServerMsg::TestBuildChanged { build } => Some(*build),
                _ => None,
            })
            .collect()
    }

    fn worktree_count(&self) -> usize {
        git(&self.root, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count()
    }

    async fn shut_down(&mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        let server = self.server.take().unwrap();
        timeout(WAIT, server)
            .await
            .expect("crewd should stop")
            .unwrap()
            .unwrap();
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

async fn pid_in(file: &Path) -> Pid {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            return Pid::from_raw(pid);
        }
        assert!(Instant::now() < deadline, "the command never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn assert_gone(pid: Pid) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while kill(pid, None) != Err(Errno::ESRCH) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let gone = kill(pid, None) == Err(Errno::ESRCH);
    if !gone {
        let _ = kill(pid, Signal::SIGKILL);
    }
    assert!(gone, "the command's sleep outlived its test build");
}

#[tokio::test(flavor = "multi_thread")]
async fn steps_arrive_in_order_and_stop_ends_everything() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    w.open(47, "y.txt", "y\n");
    std::fs::write(
        w.state().join("demo__.json"),
        r#"[{"number":46,"title":"Add x"},{"number":47,"title":"Add y"}]"#,
    )
    .unwrap();
    let main = git(&w.root, &["rev-parse", "main"]);
    let command = w.sleeper("sleep.pid");

    w.start_build(&[46, 47], &command).await.unwrap();
    let seen = w
        .until_build(|b| b.output.iter().any(|l| l == "built"))
        .await;
    let pid = pid_in(&w.pid_file("sleep.pid")).await;

    let last = seen.last().unwrap();
    assert_eq!(last.state, TestBuildState::Running);
    assert_eq!(seen[0].state, TestBuildState::Building);
    let texts: Vec<&str> = last.steps.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            format!("Checked out main at {}", &main[..7]).as_str(),
            "Merged #46 (Add x)",
            "Merged #47 (Add y)",
            format!("Running `{command}`").as_str(),
        ]
    );
    let states: Vec<StepState> = last.steps.iter().map(|s| s.state).collect();
    assert_eq!(
        states,
        [
            StepState::Done,
            StepState::Done,
            StepState::Done,
            StepState::Working
        ]
    );
    assert!(last.steps[..3].iter().all(|s| s.ended_at.is_some()));
    // Each update only ever adds steps or finishes the last one.
    for pair in seen.windows(2) {
        assert!(pair[1].steps.len() >= pair[0].steps.len());
    }
    assert!(w.folder().join("x.txt").exists() && w.folder().join("y.txt").exists());
    assert_eq!(git(&w.root, &["branch", "--show-current"]), "main");

    w.c.call(Request::StopTestBuild { project: w.project })
        .await
        .unwrap();
    assert_gone(pid).await;
    assert!(!w.folder().exists());
    assert_eq!(w.worktree_count(), 1);
    let builds: Vec<TestBuild> = w.c.ok(Request::TestBuilds).await;
    assert_eq!(builds.len(), 1);
    assert_eq!(builds[0].state, TestBuildState::Stopped);

    // Stopping one that ended forgets it.
    w.c.call(Request::StopTestBuild { project: w.project })
        .await
        .unwrap();
    let builds: Vec<TestBuild> = w.c.ok(Request::TestBuilds).await;
    assert!(builds.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clash_is_reported_and_leaves_no_folder() {
    let mut w = World::start().await;
    w.open(46, "a.txt", "ours\n");
    w.open(47, "a.txt", "theirs\n");

    w.start_build(&[46, 47], "echo never").await.unwrap();
    let seen = w.until_build(|b| !b.state.is_live()).await;

    let last = seen.last().unwrap();
    assert_eq!(last.state, TestBuildState::Clashed);
    assert_eq!(
        last.clash,
        Some(Clash {
            pr: 47,
            with: vec![46],
            files: vec!["a.txt".into()],
        })
    );
    assert_eq!(last.steps.last().unwrap().state, StepState::Failed);
    assert!(last.output.is_empty());
    assert!(!w.folder().exists());
    assert_eq!(w.worktree_count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_start_replaces_the_first() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    w.open(47, "y.txt", "y\n");
    let first = w.sleeper("first.pid");
    w.start_build(&[46], &first).await.unwrap();
    let pid = pid_in(&w.pid_file("first.pid")).await;

    let second = w.sleeper("second.pid");
    w.start_build(&[47], &second).await.unwrap();
    assert_gone(pid).await;
    let _ = pid_in(&w.pid_file("second.pid")).await;

    let builds: Vec<TestBuild> = w.c.ok(Request::TestBuilds).await;
    assert_eq!(builds.len(), 1);
    assert_eq!(
        builds[0].prs.iter().map(|p| p.number).collect::<Vec<_>>(),
        [47]
    );
    assert!(w.folder().join("y.txt").exists());
    assert!(!w.folder().join("x.txt").exists());
    assert_eq!(w.worktree_count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_command_says_how_it_ended_and_the_command_is_saved() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    std::fs::write(
        w.state().join("demo__.json"),
        r#"[{"number":46,"title":"Add x","isDraft":true,"reviewDecision":"APPROVED",
             "statusCheckRollup":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"FAILURE"},
                                  {"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"}]},
            {"number":48,"title":"Other","isDraft":false,"reviewDecision":"","statusCheckRollup":[],"isCrossRepository":true}]"#,
    )
    .unwrap();

    let none: PrsToTry = w.c.ok(Request::PrsToTry { project: w.project }).await;
    assert_eq!(none.command, "");
    let command = "echo \"run=${CREW_RUN_ID:-none}\"; echo nope; exit 3";
    w.start_build(&[46], command).await.unwrap();
    let seen = w.until_build(|b| !b.state.is_live()).await;

    let last = seen.last().unwrap();
    assert_eq!(last.state, TestBuildState::Failed);
    assert_eq!(
        last.error.as_deref(),
        Some("The command exited with code 3.")
    );
    assert_eq!(last.output, ["run=none", "nope"]);
    assert_eq!(last.steps.last().unwrap().state, StepState::Failed);
    assert!(w.folder().exists(), "kept to look at until it's removed");

    let listed: PrsToTry = w.c.ok(Request::PrsToTry { project: w.project }).await;
    assert_eq!(listed.command, command);
    assert_eq!(listed.prs.len(), 2);
    let pr = &listed.prs[0];
    assert_eq!(
        (pr.number, pr.title.as_str(), pr.draft),
        (46, "Add x", true)
    );
    assert_eq!(pr.ci, Some(CheckState::Failed));
    assert_eq!(pr.review, Some(ReviewDecision::Approved));
    assert_eq!((listed.prs[1].ci, listed.prs[1].review), (None, None));
    assert_eq!((pr.from_fork, listed.prs[1].from_fork), (false, true));

    w.c.call(Request::StopTestBuild { project: w.project })
        .await
        .unwrap();
    assert!(!w.folder().exists());
    assert_eq!(w.worktree_count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_the_project_or_shutting_down_ends_the_build() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    let command = w.sleeper("a.pid");
    w.start_build(&[46], &command).await.unwrap();
    let pid = pid_in(&w.pid_file("a.pid")).await;
    w.c.call(Request::RemoveProject { project: w.project })
        .await
        .unwrap();
    assert_gone(pid).await;
    let deadline = Instant::now() + WAIT;
    while w.folder().exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!w.folder().exists());
    assert_eq!(w.worktree_count(), 1);

    let project: ProjectId =
        w.c.ok(Request::CreateProject {
            name: "demo".into(),
            root: w.root.to_string_lossy().into_owned(),
            main_branch: String::new(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    w.project = project;
    let command = w.sleeper("b.pid");
    w.start_build(&[46], &command).await.unwrap();
    let pid = pid_in(&w.pid_file("b.pid")).await;
    let folder = w.home.join("test-builds");
    w.shut_down().await;
    assert_gone(pid).await;
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    assert_eq!(w.worktree_count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_needs_prs_and_a_command() {
    let mut w = World::start().await;
    assert!(w.start_build(&[], "echo hi").await.is_err());
    assert!(w.start_build(&[1], "  ").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_passed_build_once_removed_leaves_no_refs_and_no_escaped_child() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    w.open(47, "y.txt", "y\n");
    let command = w.escaping_sleeper("escaped.pid", "true");
    w.start_build(&[46, 47], &command).await.unwrap();
    let seen = w.until_build(|b| !b.state.is_live()).await;
    assert_eq!(seen.last().unwrap().state, TestBuildState::Passed);
    let escaped = pid_in(&w.pid_file("escaped.pid")).await;
    assert!(kill(escaped, None).is_ok(), "it outlives the command");
    assert_ne!(w.try_refs(), "");

    w.c.call(Request::StopTestBuild { project: w.project })
        .await
        .unwrap();

    assert_gone(escaped).await;
    assert!(!w.folder().exists());
    assert_eq!(w.worktree_count(), 1);
    assert_eq!(w.try_refs(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_also_ends_a_child_that_left_the_process_group() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    let command = w.escaping_sleeper("escaped.pid", "sleep 600");
    w.start_build(&[46], &command).await.unwrap();
    let escaped = pid_in(&w.pid_file("escaped.pid")).await;
    w.until_build(|b| b.output.iter().any(|l| l == "built"))
        .await;

    w.c.call(Request::StopTestBuild { project: w.project })
        .await
        .unwrap();

    assert_gone(escaped).await;
    assert!(!w.folder().exists());
    assert_eq!(w.try_refs(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash_the_next_crewd_ends_and_removes_the_build_by_its_project() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    let command = w.escaping_sleeper("escaped.pid", "sleep 600 & echo $! > ../grouped.pid; wait");
    let command = command.replace(
        "../grouped.pid",
        &w.pid_file("grouped.pid").display().to_string(),
    );
    w.start_build(&[46], &command).await.unwrap();
    let escaped = pid_in(&w.pid_file("escaped.pid")).await;
    let grouped = pid_in(&w.pid_file("grouped.pid")).await;
    let folder = w.folder();
    // Its folder keeps the old name.
    w.c.call(Request::RenameProject {
        project: w.project,
        name: "renamed".into(),
    })
    .await
    .unwrap();

    w.crash_and_restart().await;

    assert_gone(grouped).await;
    assert_gone(escaped).await;
    // The folder goes before the refs; the record goes last.
    let record = w.home.join(format!("test-builds/{}.json", w.project));
    let deadline = Instant::now() + WAIT;
    while record.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !record.exists(),
        "the next crewd never finished cleaning up"
    );
    assert!(!folder.exists());
    assert_eq!(w.worktree_count(), 1);
    assert_eq!(w.try_refs(), "");
    assert_eq!(
        std::fs::read_dir(w.home.join("test-builds"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_forgets_its_process_group_once_the_command_ends() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    w.start_build(&[46], "echo ok").await.unwrap();
    w.until_build(|b| b.state == TestBuildState::Passed).await;

    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(w.home.join(format!("test-builds/{}.json", w.project))).unwrap(),
    )
    .unwrap();
    assert_eq!(record["pgid"], serde_json::Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash_a_reused_process_group_outside_the_folder_is_left_alone() {
    let mut w = World::start().await;
    let elsewhere = w.tmp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut unrelated = Reaped(
        std::process::Command::new("sleep")
            .arg("600")
            .current_dir(&elsewhere)
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let pid = Pid::from_raw(unrelated.0.id() as i32);
    let folder = w.folder();
    std::fs::create_dir_all(&folder).unwrap();
    let record = w.home.join(format!("test-builds/{}.json", w.project));
    std::fs::write(
        &record,
        serde_json::json!({
            "project": w.project,
            "root": w.root,
            "folder": folder,
            "prs": [],
            "pgid": pid.as_raw(),
        })
        .to_string(),
    )
    .unwrap();

    w.crash_and_restart().await;
    let deadline = Instant::now() + WAIT;
    while record.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(!record.exists());
    assert!(!folder.exists());
    assert!(
        unrelated.0.try_wait().unwrap().is_none(),
        "a group with nothing in the folder isn't the build's"
    );
}

/// Killed when the test ends, even by a panic.
struct Reaped(std::process::Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_build_asks_programs_open_in_its_folder_to_close_first() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    w.start_build(&[46], "echo ok").await.unwrap();
    w.until_build(|b| b.state == TestBuildState::Passed).await;
    let (polite, stubborn, termed) = (
        w.pid_file("polite.pid"),
        w.pid_file("stubborn.pid"),
        w.pid_file("termed"),
    );
    // Started from a shell that exits, so neither is this test's child to reap.
    let programs = format!(
        "perl -e '$SIG{{TERM}} = sub {{ open(F, \">\", \"{termed}\"); close(F); exit }}; \
           open(F, \">\", \"{polite}\"); print F $$; close(F); sleep 1 while 1' & \
         perl -e '$SIG{{TERM}} = \"IGNORE\"; \
           open(F, \">\", \"{stubborn}\"); print F $$; close(F); sleep 1 while 1' &",
        termed = termed.display(),
        polite = polite.display(),
        stubborn = stubborn.display(),
    );
    let status = std::process::Command::new("sh")
        .args(["-c", &programs])
        .current_dir(w.folder())
        .status()
        .unwrap();
    assert!(status.success());
    let polite = pid_in(&polite).await;
    let stubborn = pid_in(&stubborn).await;

    let said =
        w.c.call(Request::StopTestBuild { project: w.project })
            .await
            .unwrap();

    assert_eq!(
        said,
        serde_json::json!("Closed 2 programs that were still open in the folder.")
    );
    assert!(
        termed.exists(),
        "it was asked to close before it was killed"
    );
    assert_gone(polite).await;
    assert_gone(stubborn).await;
    assert!(!w.folder().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_disk_page_lists_a_test_build_and_frees_it_once_it_ended() {
    let mut w = World::start().await;
    w.open(46, "x.txt", "x\n");
    let command = w.sleeper("a.pid");
    w.start_build(&[46], &command).await.unwrap();
    let _ = pid_in(&w.pid_file("a.pid")).await;
    let folder = std::fs::canonicalize(w.folder()).unwrap();

    let entries: Vec<DiskEntry> = w.c.ok(Request::DiskUsage).await;
    let entry = entries
        .iter()
        .find(|e| e.kind == DiskKind::TestBuild)
        .expect("the test build is listed");
    assert_eq!(std::fs::canonicalize(&entry.path).unwrap(), folder);
    assert_eq!(
        (entry.project.as_str(), entry.title.as_str()),
        ("demo", "Test build · #46")
    );
    assert_eq!(entry.state, DiskState::Working);
    let free = Request::FreeDisk {
        path: entry.path.clone(),
        what: FreeWhat::Folder,
    };
    assert!(w.c.call(free.clone()).await.is_err(), "not while it runs");

    w.c.call(Request::StopTestBuild { project: w.project })
        .await
        .unwrap();
    w.start_build(&[46], "echo ok").await.unwrap();
    w.until_build(|b| b.state == TestBuildState::Passed).await;
    let entries: Vec<DiskEntry> = w.c.ok(Request::DiskUsage).await;
    let entry = entries
        .iter()
        .find(|e| e.kind == DiskKind::TestBuild)
        .unwrap();
    assert_eq!(entry.state, DiskState::Active);
    w.c.call(Request::FreeDisk {
        path: entry.path.clone(),
        what: FreeWhat::Folder,
    })
    .await
    .unwrap();

    assert!(!w.folder().exists());
    assert_eq!(w.worktree_count(), 1);
    assert_eq!(w.try_refs(), "");
    let builds: Vec<TestBuild> = w.c.ok(Request::TestBuilds).await;
    assert!(builds.is_empty());
}

struct Client {
    stream: UnixStream,
    next_id: u64,
    pending: Vec<ServerMsg>,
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
        let mut c = Client {
            stream,
            next_id: 1,
            pending: Vec::new(),
        };
        c.call(Request::Hello {
            version: PROTO_VERSION,
        })
        .await
        .unwrap();
        c
    }

    async fn call(&mut self, req: Request) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &ClientMsg::Request { id, req })
            .await
            .unwrap();
        loop {
            let msg = self.read().await;
            match msg {
                ServerMsg::Response { id: got, result } if got == id => return result,
                other => self.pending.push(other),
            }
        }
    }

    async fn ok<T: serde::de::DeserializeOwned>(&mut self, req: Request) -> T {
        serde_json::from_value(self.call(req).await.unwrap()).unwrap()
    }

    async fn read(&mut self) -> ServerMsg {
        timeout(WAIT, read_frame(&mut self.stream))
            .await
            .expect("timed out waiting for crewd")
            .unwrap()
            .expect("connection closed")
    }

    async fn until(&mut self, mut done: impl FnMut(&ServerMsg) -> bool) -> Vec<ServerMsg> {
        let mut seen = Vec::new();
        loop {
            let msg = if self.pending.is_empty() {
                self.read().await
            } else {
                self.pending.remove(0)
            };
            let stop = done(&msg);
            seen.push(msg);
            if stop {
                return seen;
            }
        }
    }
}
