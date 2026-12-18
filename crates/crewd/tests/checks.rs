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
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let claude = script(
            &tmp.path().join("claude-fake.sh"),
            claude.trim_start_matches("#!/bin/sh\n"),
        );
        let path = home.clone();
        tokio::spawn(async move {
            let opts = ServeOptions {
                no_title_runs: true,
                max_runs: 4,
                claude_bin: Some(claude),
                crew_mcp_bin: None,
                check_reply_deadline: deadline,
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
    assert!(reply.starts_with("Tests failed"), "{reply}");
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
