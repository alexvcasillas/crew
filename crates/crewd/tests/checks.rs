use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::checks::{Check, CheckKind, CheckState, Reading, Runner};
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{ChannelId, ProjectId, RunId, ThreadId};
use crew_core::store::{AgentPriority, StoredRun};
use crew_proto::{ClientMsg, PROTO_VERSION, Request, ServerMsg, read_frame, write_frame};
use crewd::{ServeOptions, serve};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(20);

const CLAUDE_OK: &str = r#"#!/bin/sh
printf '{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}\n'
printf '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"total_cost_usd":0.01,"session_id":"s"}\n'
"#;

const CLAUDE_SLEEPS: &str = "#!/bin/sh\nsleep 60\n";

fn script(path: &Path, body: &str) -> PathBuf {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

struct Daemon {
    tmp: TempDir,
    home: PathBuf,
}

impl Daemon {
    async fn start_with(claude: &str, deadline: Option<Duration>) -> Daemon {
        Daemon::start_full(claude, deadline, false).await
    }

    /// `wired` gives runs Crew's MCP server, so the check tools and their
    /// deny rules; `bin` under the temp folder comes first on the checks' PATH.
    async fn start_full(claude: &str, deadline: Option<Duration>, wired: bool) -> Daemon {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let claude = script(
            &tmp.path().join("claude-fake.sh"),
            claude.trim_start_matches("#!/bin/sh\n"),
        );
        let path = home.clone();
        let tmp_path = tmp.path().to_path_buf();
        std::fs::create_dir_all(tmp_path.join("bin")).unwrap();
        script(&tmp_path.join("crew-mcp-fake"), "exit 0");
        let mut check_path = tmp_path.join("bin").into_os_string();
        check_path.push(":");
        check_path.push(std::env::var_os("PATH").unwrap_or_default());
        tokio::spawn(async move {
            let opts = ServeOptions {
                no_title_runs: true,
                max_runs: 4,
                claude_bin: Some(claude),
                crew_mcp_bin: wired.then(|| tmp_path.join("crew-mcp-fake")),
                check_reply_deadline: deadline,
                check_path: Some(check_path),
                ..Default::default()
            };
            if let Err(e) = serve(&path, opts).await {
                panic!("serve failed: {e:#}");
            }
        });
        let sock = home.join("crewd.sock");
        timeout(WAIT, async {
            while UnixStream::connect(&sock).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("crewd did not start");
        Daemon { tmp, home }
    }

    async fn start() -> Daemon {
        Daemon::start_with(CLAUDE_OK, None).await
    }

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    async fn client(&self) -> Client {
        let mut c = Client {
            stream: UnixStream::connect(self.home.join("crewd.sock"))
                .await
                .unwrap(),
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
}

struct Client {
    stream: UnixStream,
    next_id: u64,
    pending: Vec<ServerMsg>,
}

impl Client {
    async fn read(&mut self) -> ServerMsg {
        timeout(WAIT, read_frame(&mut self.stream))
            .await
            .expect("timed out waiting for crewd")
            .unwrap()
            .expect("connection closed")
    }

    async fn call(&mut self, req: Request) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &ClientMsg::Request { id, req })
            .await
            .unwrap();
        loop {
            match self.read().await {
                ServerMsg::Response { id: got, result } if got == id => return result,
                other => self.pending.push(other),
            }
        }
    }

    /// Sends `req` without waiting for its answer.
    async fn send(&mut self, req: Request) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &ClientMsg::Request { id, req })
            .await
            .unwrap();
        id
    }

    async fn answer(&mut self, id: u64) -> Result<serde_json::Value, String> {
        if let Some(ix) = self
            .pending
            .iter()
            .position(|m| matches!(m, ServerMsg::Response { id: got, .. } if *got == id))
            && let ServerMsg::Response { result, .. } = self.pending.remove(ix)
        {
            return result;
        }
        loop {
            match self.read().await {
                ServerMsg::Response { id: got, result } if got == id => return result,
                other => self.pending.push(other),
            }
        }
    }

    async fn ok<T: serde::de::DeserializeOwned>(&mut self, req: Request) -> T {
        serde_json::from_value(self.call(req).await.unwrap()).unwrap()
    }

    async fn runs(&mut self, thread: ThreadId) -> Vec<StoredRun> {
        let runs: Vec<StoredRun> = self.ok(Request::ListRuns { status: None }).await;
        runs.into_iter().filter(|r| r.thread == thread).collect()
    }

    /// Reads what crewd sends for a moment: events can trail the reply.
    async fn settle(&mut self) {
        while let Ok(Ok(Some(msg))) = timeout(
            Duration::from_millis(300),
            read_frame::<_, ServerMsg>(&mut self.stream),
        )
        .await
        {
            self.pending.push(msg);
        }
    }

    async fn checks_seen(&mut self) -> Vec<crew_core::checks::CheckRun> {
        self.settle().await;
        self.pending
            .iter()
            .filter_map(|m| match m {
                ServerMsg::Event {
                    event: Event::Check { check },
                    ..
                } => Some((**check).clone()),
                _ => None,
            })
            .collect()
    }
}

fn agent(name: &str) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: String::new(),
        runtime: Runtime::ClaudeCode,
        model: "claude-sonnet-4-6".into(),
        instructions: String::new(),
        permission_mode: PermissionMode::EditFiles,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 0,
        effort: None,
        compact_at: None,
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Setup {
    project: ProjectId,
    run: RunId,
}

async fn setup(d: &Daemon, c: &mut Client, wait_done: bool) -> Setup {
    let root = d.dir().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "init"]);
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
    let _: crew_core::ids::AgentId = c
        .ok(Request::CreateAgent {
            spec: agent("Forge"),
        })
        .await;
    let thread = c
        .ok(Request::CreateThread {
            channel,
            title: "work".into(),
            first_line: false,
        })
        .await;
    c.call(Request::Subscribe { thread }).await.unwrap();
    c.call(Request::PostMessage {
        thread,
        body: "@Forge hello".into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    })
    .await
    .unwrap();
    let run = timeout(WAIT, async {
        loop {
            let runs = c.runs(thread).await;
            if let Some(r) = runs.first() {
                let ready = if wait_done {
                    r.status == RunStatus::Done
                } else {
                    r.status == RunStatus::Working
                };
                if ready {
                    return r.id;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run did not get going");
    Setup { project, run }
}

fn check(
    id: &str,
    name: &str,
    kind: CheckKind,
    runner: Runner,
    reading: Reading,
    command: &Path,
) -> Check {
    Check {
        id: id.into(),
        name: name.into(),
        kind,
        command: vec![command.to_string_lossy().into_owned()],
        package: None,
        runner: Some(runner),
        report_flags: Vec::new(),
        reading,
        allow_filter: kind == CheckKind::Tests,
        timeout_secs: 600,
        cache: true,
        on: true,
    }
}

async fn set_checks(c: &mut Client, project: ProjectId, checks: Vec<Check>) {
    c.call(Request::SetProjectChecks {
        project,
        checks: Some(checks),
    })
    .await
    .unwrap();
}

async fn run_check(
    c: &mut Client,
    run: RunId,
    tool: &str,
    name: Option<&str>,
    filter: Option<&str>,
) -> String {
    c.ok(Request::RunCheck {
        run,
        tool: tool.into(),
        name: name.map(str::to_string),
        filter: filter.map(str::to_string),
        package: None,
    })
    .await
}

fn count(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

const JEST_FAIL: &str = r#"cat <<'OUT'
FAIL src/auth/session.test.ts
  ● refreshes an expired token

    expect(received).toBe(expected)

    Expected: 200
    Received: 401

      at Object.<anonymous> (src/auth/session.test.ts:88:5)

FAIL src/auth/login.test.ts
  ● rejects a wrong password

    TypeError: Cannot read properties of undefined (reading 'id')

      at login (src/auth/login.ts:42:3)

Tests:       2 failed, 312 passed, 314 total
OUT
exit 1"#;

#[tokio::test]
async fn failed_tests_come_back_as_summary() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let jest = script(&d.dir().join("jest.sh"), JEST_FAIL);
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            &jest,
        )],
    )
    .await;
    let reply = run_check(&mut c, s.run, "run_tests", None, None).await;
    let (body, footer) = reply.rsplit_once("\nFull log: ").expect(&reply);
    assert_eq!(
        body,
        "Tests failed in 0s: 312 passed, 2 failed.\n\
         FAIL src/auth/session.test.ts > refreshes an expired token\n\
         Expected: 200\n\
         Received: 401\n\
         at src/auth/session.test.ts:88\n\
         FAIL src/auth/login.test.ts > rejects a wrong password\n\
         TypeError: Cannot read properties of undefined (reading 'id')\n\
         at src/auth/login.ts:42"
    );
    let path = footer.rsplit_once(" (").unwrap().0;
    assert!(path.ends_with("/checks/test-1.log"), "{path}");
    assert!(path.contains("/tmp/"), "{path}");
    assert!(Path::new(path).is_file());
    let seen = c.checks_seen().await;
    assert_eq!(seen.first().map(|c| c.state), Some(CheckState::Running));
    let last = seen.last().unwrap();
    assert_eq!(last.state, CheckState::Failed);
    assert_eq!(last.key, "test-1");
    assert!(last.tokens_summary < last.tokens_full * 2);
}

#[tokio::test]
async fn unknown_check_name_lists_what_exists() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let t = script(&d.dir().join("t.sh"), "true");
    set_checks(
        &mut c,
        s.project,
        vec![
            check(
                "tests",
                "Tests",
                CheckKind::Tests,
                Runner::Jest,
                Reading::Text,
                &t,
            ),
            check(
                "build",
                "Build",
                CheckKind::Build,
                Runner::Tsc,
                Reading::Structured,
                &t,
            ),
            check(
                "lint",
                "Lint",
                CheckKind::Lint,
                Runner::Eslint,
                Reading::Structured,
                &t,
            ),
            check(
                "typecheck",
                "Typecheck",
                CheckKind::Typecheck,
                Runner::Tsc,
                Reading::Structured,
                &t,
            ),
        ],
    )
    .await;
    assert_eq!(
        run_check(&mut c, s.run, "run_check", Some("deploy"), None).await,
        "No check called \"deploy\". This project has: run_tests, run_build, run_check(\"lint\"), run_check(\"typecheck\")."
    );
}

#[tokio::test]
async fn filter_is_one_argument_and_never_a_flag() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let args = d.dir().join("args.txt");
    let t = script(
        &d.dir().join("t.sh"),
        &format!(
            "for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done",
            args.display()
        ),
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            &t,
        )],
    )
    .await;
    run_check(&mut c, s.run, "run_tests", None, Some("auth; rm -rf x")).await;
    assert_eq!(std::fs::read_to_string(&args).unwrap(), "auth; rm -rf x\n");
    let refused = "A filter can't be empty, start with \"-\" or hold a new line. Agents can't change the command.";
    for bad in ["--watch", "", "  ", "a\nb"] {
        assert_eq!(
            run_check(&mut c, s.run, "run_tests", None, Some(bad)).await,
            refused,
            "{bad:?}"
        );
    }
    assert_eq!(count(&args), 1);
}

#[tokio::test]
async fn build_check_refuses_extra_arguments() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let t = script(&d.dir().join("t.sh"), "true");
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "build",
            "Build",
            CheckKind::Build,
            Runner::Tsc,
            Reading::Structured,
            &t,
        )],
    )
    .await;
    assert_eq!(
        run_check(&mut c, s.run, "run_build", None, Some("src")).await,
        "The Build check doesn't take extra arguments."
    );
}

#[tokio::test]
async fn unchanged_tree_answers_from_cache() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let runs = d.dir().join("runs.txt");
    let cwd_file = d.dir().join("cwd.txt");
    let t = script(
        &d.dir().join("t.sh"),
        &format!(
            "echo run >> '{}'\npwd > '{}'\necho 'Tests:       3 passed, 3 total'",
            runs.display(),
            cwd_file.display()
        ),
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            &t,
        )],
    )
    .await;
    assert_eq!(
        run_check(&mut c, s.run, "run_tests", None, None).await,
        "Tests passed in 0s: 3 passed."
    );
    let again = run_check(&mut c, s.run, "run_tests", None, None).await;
    assert!(again.starts_with("Tests: same result as "), "{again}");
    assert!(
        again.ends_with("(nothing changed since). Passed, 3 passed."),
        "{again}"
    );
    assert_eq!(count(&runs), 1);
    assert!(
        c.checks_seen()
            .await
            .iter()
            .any(|c| c.cached && c.state == CheckState::Passed)
    );

    let cwd = PathBuf::from(std::fs::read_to_string(&cwd_file).unwrap().trim());
    std::fs::write(cwd.join("app.txt"), "two\n").unwrap();
    run_check(&mut c, s.run, "run_tests", None, None).await;
    assert_eq!(count(&runs), 2, "a tracked change runs it again");
    run_check(&mut c, s.run, "run_tests", None, None).await;
    assert_eq!(count(&runs), 2);

    std::fs::write(cwd.join("new.txt"), "x").unwrap();
    run_check(&mut c, s.run, "run_tests", None, None).await;
    assert_eq!(count(&runs), 3, "an untracked file runs it again");

    git(&cwd, &["add", "."]);
    git(&cwd, &["commit", "-q", "-m", "more"]);
    run_check(&mut c, s.run, "run_tests", None, None).await;
    assert_eq!(count(&runs), 4, "a commit runs it again");

    run_check(&mut c, s.run, "run_tests", None, Some("auth")).await;
    assert_eq!(count(&runs), 5, "another filter is another key");

    // The person fixes the check's command: it runs again on the same tree.
    let mut edited = check(
        "tests",
        "Tests",
        CheckKind::Tests,
        Runner::Jest,
        Reading::Text,
        &t,
    );
    edited.command.push("--ci".into());
    set_checks(&mut c, s.project, vec![edited]).await;
    run_check(&mut c, s.run, "run_tests", None, None).await;
    assert_eq!(count(&runs), 6, "a changed command runs it again");
}

#[tokio::test]
async fn same_thread_checks_run_one_at_a_time() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let order = d.dir().join("order.txt");
    let mk = |name: &str| {
        script(
            &d.dir().join(format!("{name}.sh")),
            &format!(
                "echo 'start {name}' >> '{o}'\nsleep 1\necho 'end {name}' >> '{o}'\necho 'Tests:       1 passed, 1 total'",
                o = order.display()
            ),
        )
    };
    let (a, b) = (mk("a"), mk("b"));
    set_checks(
        &mut c,
        s.project,
        vec![
            check(
                "tests",
                "Tests",
                CheckKind::Tests,
                Runner::Jest,
                Reading::Text,
                &a,
            ),
            check(
                "e2e",
                "E2E tests",
                CheckKind::Tests,
                Runner::Jest,
                Reading::Text,
                &b,
            ),
        ],
    )
    .await;
    let mut c1 = d.client().await;
    let mut c2 = d.client().await;
    let mut c3 = d.client().await;
    let run = s.run;
    let (r1, r2, r3) = tokio::join!(
        run_check(&mut c1, run, "run_tests", None, None),
        run_check(&mut c2, run, "run_tests", None, None),
        run_check(&mut c3, run, "run_check", Some("e2e"), None),
    );
    assert_eq!(r1, "Tests passed in 1s: 1 passed.");
    assert_eq!(r1, r2);
    assert_eq!(r3, "E2E tests passed in 1s: 1 passed.");
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(
        lines[0].starts_with("start") && lines[1].starts_with("end"),
        "{lines:?}"
    );
    assert_eq!(lines[0][6..], lines[1][4..], "{lines:?}");
}

fn group_alive(pgid: i32) -> bool {
    std::process::Command::new("pgrep")
        .args(["-g", &pgid.to_string()])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

async fn gone(pgid: i32) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if !group_alive(pgid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn timeout_stops_the_group() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let pid = d.dir().join("pid.txt");
    let t = script(
        &d.dir().join("t.sh"),
        &format!(
            "echo $$ > '{}'\nsleep 1000 &\necho 'RUNS src/search/index.test.ts'\nsleep 1000",
            pid.display()
        ),
    );
    let mut forever = check(
        "tests",
        "Tests",
        CheckKind::Tests,
        Runner::Jest,
        Reading::Text,
        &t,
    );
    forever.timeout_secs = 2;
    set_checks(&mut c, s.project, vec![forever]).await;
    let reply = run_check(&mut c, s.run, "run_tests", None, None).await;
    assert!(
        reply.starts_with("Tests stopped after 2s (the project's limit). Last lines:\nRUNS src/search/index.test.ts\nFull log: "),
        "{reply}"
    );
    let pgid: i32 = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(gone(pgid).await, "the check's group is still running");
    assert!(
        c.checks_seen()
            .await
            .last()
            .is_some_and(|c| c.state == CheckState::Stopped && c.timed_out)
    );
}

#[tokio::test]
async fn stopping_the_run_kills_the_check_group() {
    let d = Daemon::start_with(CLAUDE_SLEEPS, None).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, false).await;
    let pid = d.dir().join("pid.txt");
    let t = script(
        &d.dir().join("t.sh"),
        &format!("echo $$ > '{}'\nsleep 1000 &\nsleep 1000", pid.display()),
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            &t,
        )],
    )
    .await;
    let mut c2 = d.client().await;
    let run = s.run;
    let call = tokio::spawn(async move { run_check(&mut c2, run, "run_tests", None, None).await });
    timeout(WAIT, async {
        while !pid.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the check did not start");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let pgid: i32 = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(group_alive(pgid));
    c.call(Request::StopRun { run: s.run }).await.unwrap();
    assert!(gone(pgid).await, "the check's group outlived its run");
    let reply = timeout(WAIT, call)
        .await
        .expect("the call never answered")
        .unwrap();
    assert!(reply.starts_with("Tests stopped after"), "{reply}");
}

#[tokio::test]
async fn tool_waits_on_a_running_check_instead_of_starting_another() {
    let d = Daemon::start_with(CLAUDE_OK, Some(Duration::from_secs(1))).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let runs = d.dir().join("runs.txt");
    let t = script(
        &d.dir().join("t.sh"),
        &format!(
            "echo run >> '{}'\nsleep 3\necho 'Tests:       2 passed, 2 total'",
            runs.display()
        ),
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            &t,
        )],
    )
    .await;
    let first = run_check(&mut c, s.run, "run_tests", None, None).await;
    assert_eq!(
        first,
        "Still running after 1s. Call run_tests again to get the result; it won't start it again."
    );
    let mut second = run_check(&mut c, s.run, "run_tests", None, None).await;
    while second.starts_with("Still running") {
        second = run_check(&mut c, s.run, "run_tests", None, None).await;
    }
    assert_eq!(second, "Tests passed in 3s: 2 passed.");
    assert_eq!(count(&runs), 1);
}

#[tokio::test]
async fn a_held_result_is_dropped_once_the_tree_changes() {
    let d = Daemon::start_with(CLAUDE_OK, Some(Duration::from_secs(1))).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let runs = d.dir().join("runs.txt");
    let cwd_file = d.dir().join("cwd.txt");
    let t = script(
        &d.dir().join("t.sh"),
        &format!(
            "echo run >> '{}'\npwd > '{}'\nsleep 2\necho 'Tests:       2 passed, 2 total'",
            runs.display(),
            cwd_file.display()
        ),
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            &t,
        )],
    )
    .await;
    let first = run_check(&mut c, s.run, "run_tests", None, None).await;
    assert!(first.starts_with("Still running"), "{first}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    // The agent kept editing while it ran: the old result is not handed over.
    let cwd = PathBuf::from(std::fs::read_to_string(&cwd_file).unwrap().trim());
    std::fs::write(cwd.join("app.txt"), "edited\n").unwrap();
    let mut second = run_check(&mut c, s.run, "run_tests", None, None).await;
    while second.starts_with("Still running") {
        second = run_check(&mut c, s.run, "run_tests", None, None).await;
    }
    assert_eq!(count(&runs), 2, "{second}");
}

#[tokio::test]
async fn two_runs_told_still_running_both_get_the_result() {
    let d = Daemon::start_with(CLAUDE_OK, Some(Duration::from_secs(1))).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let thread = thread_of(&mut c, s.run).await;
    post_and_wait(&mut c, thread, "@Forge again", 2).await;
    let other = c
        .runs(thread)
        .await
        .into_iter()
        .map(|r| r.id)
        .find(|r| *r != s.run)
        .unwrap();
    let runs = d.dir().join("runs.txt");
    let t = script(
        &d.dir().join("t.sh"),
        &format!(
            "echo run >> '{}'\nsleep 2\necho 'Tests:       2 passed, 2 total'",
            runs.display()
        ),
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            &t,
        )],
    )
    .await;
    let a = run_check(&mut c, s.run, "run_tests", None, None).await;
    assert!(a.starts_with("Still running"), "{a}");
    let b = run_check(&mut c, other, "run_tests", None, None).await;
    assert!(b.starts_with("Still running"), "{b}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let b = run_check(&mut c, other, "run_tests", None, None).await;
    assert!(b.starts_with("Tests passed"), "{b}");
    let a = run_check(&mut c, s.run, "run_tests", None, None).await;
    assert_eq!(a, b);
    assert_eq!(count(&runs), 1);
}

#[tokio::test]
async fn two_try_its_at_once_keep_their_own_logs() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let slow = script(
        &d.dir().join("slow.sh"),
        "sleep 1\necho 'Tests:       3 passed, 3 total'",
    );
    let fast = script(
        &d.dir().join("fast.sh"),
        "echo 'FAIL src/b.test.js'\necho '  ● b › breaks'\necho '    Expected: 1'\necho '    Received: 2'\necho 'Tests:       1 failed, 1 total'\nexit 1",
    );
    let tried = |cmd: &Path| Request::TryCheck {
        project: s.project,
        check: check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Jest,
            Reading::Text,
            cmd,
        ),
    };
    let a = c.send(tried(&slow)).await;
    let b = c.send(tried(&fast)).await;
    let b: crew_proto::TriedCheck = serde_json::from_value(c.answer(b).await.unwrap()).unwrap();
    let a: crew_proto::TriedCheck = serde_json::from_value(c.answer(a).await.unwrap()).unwrap();
    assert!(a.passed && a.text.contains("3 passed"), "{}", a.text);
    assert!(!b.passed && b.text.contains("1 failed"), "{}", b.text);
    assert!(
        !a.text.contains("failed") && !a.text.contains("b.test"),
        "{}",
        a.text
    );
}

#[tokio::test]
async fn checks_run_at_agent_priority() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    c.call(Request::SetAgentPriority {
        priority: AgentPriority::Lower,
    })
    .await
    .unwrap();
    let t = script(
        &d.dir().join("t.sh"),
        "echo \"nice=$(ps -o nice= -p $$ | tr -d ' ')\"\necho \"jobs=$CARGO_BUILD_JOBS\"",
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Unknown,
            Reading::Basic,
            &t,
        )],
    )
    .await;
    let reply = run_check(&mut c, s.run, "run_tests", None, None).await;
    // SAFETY: getpriority has no preconditions.
    let own = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    let expect = (own + 10).min(20);
    assert!(
        reply.starts_with("Tests passed in 0s (exit code 0):\n"),
        "{reply}"
    );
    assert!(reply.contains(&format!("nice={expect}\n")), "{reply}");
    if std::env::var_os("CARGO_BUILD_JOBS").is_none() {
        let jobs = reply
            .lines()
            .find_map(|l| l.strip_prefix("jobs="))
            .unwrap_or("");
        assert!(jobs.parse::<u32>().is_ok_and(|n| n >= 1), "{reply}");
    }
}

#[tokio::test]
async fn log_is_capped() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let t = script(
        &d.dir().join("t.sh"),
        "yes 'a line of output from a chatty runner' | head -c 62000000\necho done",
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "tests",
            "Tests",
            CheckKind::Tests,
            Runner::Unknown,
            Reading::Basic,
            &t,
        )],
    )
    .await;
    let reply = run_check(&mut c, s.run, "run_tests", None, None).await;
    assert!(
        reply.contains("The log passed 50 MB, so Crew kept its first 1 MB and last 49 MB."),
        "{reply}"
    );
    assert!(reply.len() < 8_000);
    let path = reply
        .rsplit_once("Full log: ")
        .unwrap()
        .1
        .rsplit_once(" (")
        .unwrap()
        .0;
    let size = std::fs::metadata(path).unwrap().len();
    assert!(size <= 50 * 1024 * 1024 + 100, "{size}");
    assert!(std::fs::read_to_string(path).unwrap().ends_with("done\n"));
}

#[tokio::test]
async fn missing_script_says_it_cant_start() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let t = script(
        &d.dir().join("t.sh"),
        "echo ' ERR_PNPM_NO_SCRIPT  Missing script: typecheck' >&2\nexit 1",
    );
    set_checks(
        &mut c,
        s.project,
        vec![check(
            "typecheck",
            "Typecheck",
            CheckKind::Typecheck,
            Runner::Tsc,
            Reading::Structured,
            &t,
        )],
    )
    .await;
    assert_eq!(
        run_check(&mut c, s.run, "run_check", Some("typecheck"), None).await,
        "Typecheck couldn't start: Missing script: typecheck. Tell the user; don't try other commands for it."
    );
}

/// Claude that logs its argv to `<dir>/argv.log` and, when the prompt says
/// "test now", runs `pnpm test` in its shell with 4,000 characters of output.
fn claude_shell(dir: &Path) -> String {
    format!(
        r#"#!/bin/sh
printf '\036' >> '{dir}/argv.log'
printf '%s\0' "$@" >> '{dir}/argv.log'
for last; do :; done
case "$last" in
  *"test now")
    out=$(head -c 4000 /dev/zero | tr '\0' x)
    printf '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"toolu_t1","name":"Bash","input":{{"command":"cd web && pnpm test"}}}}]}}}}\n'
    printf '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_t1","is_error":false,"content":"%s"}}]}}}}\n' "$out"
    ;;
esac
printf '{{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"session_id":"s"}}\n'
"#,
        dir = dir.display()
    )
}

fn pnpm_test() -> Check {
    Check {
        id: "tests".into(),
        name: "Tests".into(),
        kind: CheckKind::Tests,
        command: vec!["pnpm".into(), "run".into(), "test".into()],
        package: None,
        runner: Some(Runner::Jest),
        report_flags: Vec::new(),
        reading: Reading::Text,
        allow_filter: true,
        timeout_secs: 600,
        cache: true,
        on: true,
    }
}

async fn post_and_wait(c: &mut Client, thread: ThreadId, body: &str, n: usize) {
    c.call(Request::PostMessage {
        thread,
        body: body.into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    })
    .await
    .unwrap();
    timeout(WAIT, async {
        loop {
            let runs = c.runs(thread).await;
            if runs.len() == n && runs.iter().all(|r| r.status == RunStatus::Done) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run did not end");
}

async fn thread_of(c: &mut Client, run: RunId) -> ThreadId {
    let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
    runs.into_iter().find(|r| r.id == run).unwrap().thread
}

async fn forge(c: &mut Client) -> crew_core::ids::AgentId {
    let agents: Vec<crew_core::store::StoredAgent> = c
        .ok(Request::ListAgents {
            include_deleted: false,
        })
        .await;
    agents
        .into_iter()
        .find(|a| a.spec.name == "Forge")
        .unwrap()
        .id
}

/// The argv of each run, in order.
fn argvs(dir: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(dir.join("argv.log")).unwrap_or_default();
    text.split('\u{1e}')
        .filter(|r| !r.is_empty())
        .map(|r| r.split_terminator('\0').map(str::to_string).collect())
        .collect()
}

#[tokio::test]
async fn shell_test_run_is_recorded() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start_with(&claude_shell(tmp.path()), None).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let thread = thread_of(&mut c, s.run).await;
    set_checks(&mut c, s.project, vec![pnpm_test()]).await;
    post_and_wait(&mut c, thread, "@Forge test now", 2).await;

    let shell: Vec<_> = c
        .checks_seen()
        .await
        .into_iter()
        .filter(|r| r.kind == crew_core::checks::CheckRunKind::Shell)
        .collect();
    assert_eq!(shell.len(), 1, "{shell:?}");
    assert_eq!(shell[0].name, "Tests");
    assert_eq!(shell[0].tokens_full, 1000);
    assert_eq!(shell[0].tool, "run_tests");
}

#[tokio::test]
async fn remind_adds_activity_note_only() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start_full(&claude_shell(tmp.path()), None, true).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let thread = thread_of(&mut c, s.run).await;
    set_checks(&mut c, s.project, vec![pnpm_test()]).await;
    post_and_wait(&mut c, thread, "@Forge test now", 2).await;
    post_and_wait(&mut c, thread, "@Forge next", 3).await;
    post_and_wait(&mut c, thread, "@Forge and again", 4).await;

    let shell = c
        .checks_seen()
        .await
        .into_iter()
        .find(|r| r.kind == crew_core::checks::CheckRunKind::Shell)
        .expect("no shell record");
    assert!(shell.reminded);
    assert_eq!(
        crew_core::checks::reminded_note(&shell.tool),
        "Crew reminded the agent to use run_tests next time."
    );
    let runs = argvs(tmp.path());
    assert_eq!(runs.len(), 4);
    let line = crew_core::checks::reminder_line("cd web && pnpm test", "run_tests");
    for (i, argv) in runs.iter().enumerate() {
        assert!(!argv.iter().any(|a| a == "--disallowedTools"), "run {i}");
        let prompt = argv.last().unwrap();
        assert_eq!(prompt.contains(&line), i == 2, "run {i}: {prompt}");
    }
    assert_eq!(runs[2].last().unwrap().matches(&line).count(), 1);
}

#[tokio::test]
async fn block_denies_matching_commands_for_claude() {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::start_full(&claude_shell(tmp.path()), None, true).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let thread = thread_of(&mut c, s.run).await;
    set_checks(&mut c, s.project, vec![pnpm_test()]).await;
    let agent = forge(&mut c).await;
    c.call(Request::SetAgentChecks {
        agent,
        checks: crew_core::checks::AgentChecks {
            shell: crew_core::checks::ShellChecks::Block,
            ..Default::default()
        },
    })
    .await
    .unwrap();
    post_and_wait(&mut c, thread, "@Forge go", 2).await;

    let argv = argvs(tmp.path()).pop().unwrap();
    let at = argv
        .iter()
        .position(|a| a == "--disallowedTools")
        .expect("no deny");
    assert_eq!(argv[at + 1], "Bash(pnpm run test*),Bash(pnpm test*)");
    let rules = argv
        .iter()
        .position(|a| a == "--append-system-prompt")
        .map(|i| argv[i + 1].clone())
        .unwrap();
    assert_eq!(
        rules
            .matches(crew_core::claude::command::CHECKS_LINE)
            .count(),
        1
    );
}

fn add_jest_junit() -> Vec<String> {
    ["pnpm", "add", "-D", "jest-junit"]
        .map(String::from)
        .to_vec()
}

/// A package.json whose tests run jest without jest-junit, so Crew suggests it.
fn jest_project(root: &Path) {
    std::fs::write(
        root.join("package.json"),
        r#"{"scripts":{"test":"jest"},"devDependencies":{"jest":"30.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(root.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
    std::fs::write(root.join("other.txt"), "mine\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "jest"]);
}

/// A fake pnpm in the checks' PATH. `add` logs its argv and folder, then
/// adds jest-junit, and exits with `add_exit`; `run test` passes.
fn fake_pnpm(d: &Daemon, add_exit: i32) -> PathBuf {
    let log = d.dir().join("pnpm.log");
    script(
        &d.dir().join("bin/pnpm"),
        &format!(
            r#"case "$1" in
  add)
    echo "$* @ $(pwd -P)" >> '{log}'
    echo "Packages: +3"
    printf '{{"scripts":{{"test":"jest"}},"devDependencies":{{"jest":"30.0.0","jest-junit":"16.0.0"}}}}' > package.json
    echo "jest-junit: 16.0.0" >> pnpm-lock.yaml
    echo "Done in 0.1s"
    exit {add_exit} ;;
  run)
    echo "Tests:       3 passed, 3 total" ;;
esac"#,
            log = log.display()
        ),
    );
    log
}

async fn repo(d: &Daemon) -> PathBuf {
    std::fs::canonicalize(d.dir().join("repo")).unwrap()
}

#[tokio::test]
async fn install_runs_shown_command_in_project_folder() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    let log = fake_pnpm(&d, 0);
    c.call(Request::SubscribeAll).await.unwrap();
    let checks: crew_proto::ProjectChecks =
        c.ok(Request::ProjectChecks { project: s.project }).await;
    let suggestion = checks.suggestions.first().expect("no suggestion").clone();
    assert_eq!(suggestion.id, "tests:jest-junit");

    let installed: crew_proto::Installed = c
        .ok(Request::InstallSuggestion {
            project: s.project,
            id: suggestion.id.clone(),
            command: suggestion.command.clone(),
        })
        .await;
    assert!(installed.ok, "{installed:?}");
    assert_eq!(installed.changed, ["package.json", "pnpm-lock.yaml"]);
    assert_eq!(installed.reading_after, Some(Reading::Structured));
    assert!(installed.tried.is_some());
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        logged.trim(),
        format!("add -D jest-junit @ {}", root.display())
    );
    c.settle().await;
    let lines: Vec<String> = c
        .pending
        .iter()
        .filter_map(|m| match m {
            ServerMsg::InstallProgress { line, .. } => Some(line.clone()),
            _ => None,
        })
        .collect();
    assert!(lines.contains(&"Packages: +3".to_string()), "{lines:?}");
    assert!(lines.contains(&"Trying the Tests check once with the new report…".to_string()));
}

#[tokio::test]
async fn install_shows_output_that_arrives_after_the_command_exits() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    jest_project(&repo(&d).await);
    script(
        &d.dir().join("bin/pnpm"),
        r#"if [ "$1" = add ]; then (sleep 0.3; echo "+ jest-junit 16.0.0") & fi"#,
    );
    c.call(Request::SubscribeAll).await.unwrap();
    let installed: crew_proto::Installed = c
        .ok(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await;
    assert!(installed.ok, "{installed:?}");
    c.settle().await;
    assert!(c.pending.iter().any(|m| matches!(
        m,
        ServerMsg::InstallProgress { line, .. } if line == "+ jest-junit 16.0.0"
    )));
}

#[tokio::test]
async fn install_refuses_when_target_files_are_dirty() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    let log = fake_pnpm(&d, 0);
    std::fs::write(
        root.join("package.json"),
        r#"{"scripts":{"test":"jest --ci"},"devDependencies":{"jest":"30.0.0"}}"#,
    )
    .unwrap();
    let err = c
        .call(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "Commit or stash package.json first, so Undo can't lose your changes."
    );
    assert!(!log.exists(), "pnpm ran");
}

#[tokio::test]
async fn undo_restores_only_files_it_changed() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    fake_pnpm(&d, 0);
    let package = std::fs::read_to_string(root.join("package.json")).unwrap();
    let lock = std::fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap();
    std::fs::write(root.join("other.txt"), "edited\n").unwrap();
    let installed: crew_proto::Installed = c
        .ok(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await;
    assert!(installed.ok);
    c.call(Request::UndoInstall {
        project: s.project,
        id: "tests:jest-junit".into(),
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("package.json")).unwrap(),
        package
    );
    assert_eq!(
        std::fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap(),
        lock
    );
    assert_eq!(
        std::fs::read_to_string(root.join("other.txt")).unwrap(),
        "edited\n"
    );
}

#[tokio::test]
async fn undo_refuses_once_a_changed_file_was_edited_again() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    fake_pnpm(&d, 0);
    let installed: crew_proto::Installed = c
        .ok(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await;
    assert!(installed.ok);
    let mine = r#"{"scripts":{"test":"jest"},"name":"mine"}"#;
    std::fs::write(root.join("package.json"), mine).unwrap();
    let undo = Request::UndoInstall {
        project: s.project,
        id: "tests:jest-junit".into(),
    };
    let err = c.call(undo.clone()).await.unwrap_err();
    assert_eq!(
        err,
        "package.json changed after the install, so Crew won't undo it. Use git."
    );
    assert_eq!(
        std::fs::read_to_string(root.join("package.json")).unwrap(),
        mine
    );
    // Still refused, not forgotten, while the edit stays.
    assert_eq!(c.call(undo).await.unwrap_err(), err);
}

#[tokio::test]
async fn failed_install_changes_nothing() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    fake_pnpm(&d, 1);
    let package = std::fs::read_to_string(root.join("package.json")).unwrap();
    let lock = std::fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap();
    let installed: crew_proto::Installed = c
        .ok(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await;
    assert!(!installed.ok);
    assert_eq!(installed.error.as_deref(), Some("pnpm exited with code 1"));
    assert!(installed.changed.is_empty());
    assert_eq!(
        std::fs::read_to_string(root.join("package.json")).unwrap(),
        package
    );
    assert_eq!(
        std::fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap(),
        lock
    );
}

#[tokio::test]
async fn dismissed_suggestion_stays_hidden_until_cleared() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    jest_project(&repo(&d).await);
    let ids = |p: &crew_proto::ProjectChecks| -> Vec<String> {
        p.suggestions.iter().map(|s| s.id.clone()).collect()
    };
    let before: crew_proto::ProjectChecks =
        c.ok(Request::ProjectChecks { project: s.project }).await;
    assert_eq!(ids(&before), ["tests:jest-junit"]);
    c.call(Request::DismissSuggestion {
        project: s.project,
        id: "tests:jest-junit".into(),
    })
    .await
    .unwrap();
    let hidden: crew_proto::ProjectChecks =
        c.ok(Request::ProjectChecks { project: s.project }).await;
    assert!(ids(&hidden).is_empty());
    assert_eq!(hidden.dismissed, ["tests:jest-junit"]);
    c.call(Request::ClearDismissed { project: s.project })
        .await
        .unwrap();
    let back: crew_proto::ProjectChecks = c.ok(Request::ProjectChecks { project: s.project }).await;
    assert_eq!(ids(&back), ["tests:jest-junit"]);
}

/// A fake pnpm whose `add` changes package.json, then runs `then`.
fn slow_pnpm(d: &Daemon, then: &str) {
    script(
        &d.dir().join("bin/pnpm"),
        &format!(
            r#"case "$1" in
  add)
    printf '{{"scripts":{{"test":"jest"}},"devDependencies":{{"jest":"30.0.0","jest-junit":"16.0.0"}}}}' > package.json
    {then} ;;
  run)
    echo "Tests:       3 passed, 3 total" ;;
esac"#
        ),
    );
}

#[tokio::test]
async fn an_install_refuses_a_command_that_changed_since_it_was_shown() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    let log = fake_pnpm(&d, 0);
    let err = c
        .call(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: ["npm", "install", "-D", "jest-junit"]
                .map(String::from)
                .to_vec(),
        })
        .await
        .unwrap_err();
    assert_eq!(err, "The suggestion changed, open it again.");
    assert!(!log.exists(), "nothing ran");
}

#[tokio::test]
async fn an_install_can_be_stopped_while_it_runs() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    let package = std::fs::read_to_string(root.join("package.json")).unwrap();
    slow_pnpm(&d, "sleep 60");
    let install = c
        .send(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The same connection still answers while the install runs.
    c.call(Request::StopInstall { project: s.project })
        .await
        .unwrap();
    let installed: crew_proto::Installed =
        serde_json::from_value(c.answer(install).await.unwrap()).unwrap();
    assert!(!installed.ok);
    assert_eq!(
        std::fs::read_to_string(root.join("package.json")).unwrap(),
        package
    );
}

#[tokio::test]
async fn a_failed_install_keeps_what_the_person_changed_meanwhile() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let root = repo(&d).await;
    jest_project(&root);
    // The person saves a file and starts notes while pnpm runs.
    slow_pnpm(&d, "echo theirs > other.txt; echo note > notes.md; exit 1");
    let installed: crew_proto::Installed = c
        .ok(Request::InstallSuggestion {
            project: s.project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await;
    assert!(!installed.ok);
    assert_eq!(
        std::fs::read_to_string(root.join("other.txt")).unwrap(),
        "theirs\n"
    );
    assert!(root.join("notes.md").exists());
}

#[tokio::test]
async fn a_subfolder_project_refuses_dirty_files_and_undoes() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c, true).await;
    let top = repo(&d).await;
    let app = top.join("app");
    std::fs::create_dir_all(&app).unwrap();
    jest_project(&app);
    let project: ProjectId = c
        .ok(Request::CreateProject {
            name: "app".into(),
            root: app.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let _ = s;
    fake_pnpm(&d, 0);
    let package = std::fs::read_to_string(app.join("package.json")).unwrap();
    std::fs::write(
        app.join("package.json"),
        r#"{"scripts":{"test":"jest --ci"},"devDependencies":{"jest":"30.0.0"}}"#,
    )
    .unwrap();
    let err = c
        .call(Request::InstallSuggestion {
            project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await
        .unwrap_err();
    assert!(err.starts_with("Commit or stash package.json"), "{err}");

    std::fs::write(app.join("package.json"), &package).unwrap();
    let installed: crew_proto::Installed = c
        .ok(Request::InstallSuggestion {
            project,
            id: "tests:jest-junit".into(),
            command: add_jest_junit(),
        })
        .await;
    assert!(installed.ok, "{installed:?}");
    c.call(Request::UndoInstall {
        project,
        id: "tests:jest-junit".into(),
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(app.join("package.json")).unwrap(),
        package
    );
}
