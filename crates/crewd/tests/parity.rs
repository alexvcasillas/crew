//! Each "must work" feature, run on every CLI against its fake. A CLI where a feature falls back
//! asserts the fallback and the line it shows.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{AgentId, ChannelId, ProjectId, RunId, ThreadId};
use crew_core::schedule::Repeat;
use crew_core::store::{
    ApprovalKind, ApprovalStatus, Missed, NewJob, OnAsk, StoredApproval, StoredMessage, StoredRun,
    Tell,
};
use crew_proto::{
    ClientMsg, PROTO_VERSION, Request, ServerMsg, SkillInfo, read_frame, write_frame,
};
use crewd::{ServeOptions, serve};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(30);
const TID: &str = "00000000-0000-7000-8000-000000000001";

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn name_of(runtime: &Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCode => "Ada",
        Runtime::Codex => "Cody",
        Runtime::Grok => "Gus",
        Runtime::Gemini => "Gem",
    }
}

fn model_of(runtime: &Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCode => "haiku",
        Runtime::Codex => "gpt-test",
        Runtime::Grok => "grok-4.7-build-fast",
        Runtime::Gemini => "gemini-4-hydrogen-low",
    }
}

fn script(path: &Path, body: &str) -> PathBuf {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

/// Logs each call's arguments to `<cli>.log` (each ends with 0x1e, each call with 0x1f).
fn log_args(d: &Path, cli: &str) -> String {
    format!(
        "for a in \"$@\"; do printf '%s\\036' \"$a\" >> '{d}/{cli}.log'; done\nprintf '\\037' >> '{d}/{cli}.log'\n",
        d = d.display()
    )
}

/// Replays `$f` with `$old` swapped for `$new`, or only its first line and then waits with WAIT
/// in `$text`.
const REPLAY: &str = r#"case "$text" in
  *WAIT*) head -1 "$f" | sed "s/$old/$new/g"; while :; do sleep 0.05; done ;;
esac
sed "s/$old/$new/g" "$f"
"#;

fn fake_claude(d: &Path) -> PathBuf {
    let fixtures = manifest().join("../crew-core/tests/fixtures/claude");
    let body = format!(
        "#!/bin/sh\n{log}case \"$1\" in --version) echo '2.1.348 (Claude Code)'; exit 0 ;; esac\n\
         text=''; for a in \"$@\"; do text=$a; done\n\
         f='{fx}/usage.jsonl'\n\
         case \"$text\" in *BLOCK*) f='{fx}/auto_blocked_result.jsonl' ;; esac\n\
         old=x; new=x\n{REPLAY}",
        log = log_args(d, "claude"),
        fx = fixtures.display(),
    );
    script(&d.join("claude"), &body)
}

fn fake_grok(d: &Path) -> PathBuf {
    let fixtures = manifest().join("tests/fixtures/grok");
    let body = format!(
        "#!/bin/sh\n{log}case \"$1\" in --version) echo 'grok 1.0.104'; exit 0 ;; esac\n\
         sid=''; prompt=''\n\
         while [ $# -gt 0 ]; do case \"$1\" in -s|-r) sid=$2; shift ;; --prompt-file) prompt=$2; shift ;; esac; shift; done\n\
         text=$(cat \"$prompt\" 2>/dev/null); printf '%s' \"$text\" >> '{d}/grok.prompts'; printf '\\037' >> '{d}/grok.prompts'\n\
         f='{fx}/hi.jsonl'\n\
         case \"$text\" in *BLOCK*) f='{fx}/blocked.jsonl' ;; esac\n\
         old=$(head -1 \"$f\" | sed 's/.*\"session_id\":\"\\([^\"]*\\)\".*/\\1/'); new=${{sid:-$old}}\n{REPLAY}",
        log = log_args(d, "grok"),
        d = d.display(),
        fx = fixtures.display(),
    );
    script(&d.join("grok"), &body)
}

fn fake_agy(d: &Path) -> PathBuf {
    let fixtures = manifest().join("tests/fixtures/gemini");
    let body = format!(
        "#!/bin/sh\ncase \"$1\" in --version) echo '1.5.22'; exit 0 ;; usage) exit 0 ;; esac\n{log}\
         conv=''; stream=''; text=''\n\
         while [ $# -gt 0 ]; do case \"$1\" in -p) text=$2; shift ;; --conversation) conv=$2; shift ;; --settings) cp \"$2\" '{d}/agy.settings'; shift ;; --input-format) stream=$2; shift ;; esac; shift; done\n\
         [ \"$stream\" = stream-json ] && text=$(cat)\n\
         printf '%s' \"$text\" >> '{d}/agy.prompts'; printf '\\037' >> '{d}/agy.prompts'\n\
         f='{fx}/hi.jsonl'\n\
         case \"$text\" in *BLOCK*) f='{fx}/blocked.jsonl' ;; esac\n\
         old=$(head -1 \"$f\" | sed 's/.*\"conversation_id\":\"\\([^\"]*\\)\".*/\\1/'); new=${{conv:-$old}}\n{REPLAY}",
        log = log_args(d, "agy"),
        d = d.display(),
        fx = fixtures.display(),
    );
    script(&d.join("agy"), &body)
}

/// Runs `codex-<n>.json` for its n-th app-server; `login status` passes.
fn fake_codex(d: &Path) -> PathBuf {
    let fake = manifest().join("../crew-core/tests/fake/codex_app_server.py");
    let body = format!(
        "#!/bin/sh\n{log}case \"$1\" in\n\
         --version) echo 'codex-cli 0.175.0' ;;\n\
         login) exit 0 ;;\n\
         app-server) [ \"${{CREW_RUN_ID:-}}\" = '{parent}' ] && exit 1\n\
           n=$(cat '{d}/codex.count' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{d}/codex.count'\n\
           exec python3 '{fake}' '{d}/codex-'$n'.json' ;;\n\
         *) exit 2 ;;\nesac\n",
        log = log_args(d, "codex"),
        d = d.display(),
        fake = fake.display(),
        // Only a run sets its own; a model or skill listing has the test's.
        parent = std::env::var("CREW_RUN_ID").unwrap_or_default(),
    );
    script(&d.join("codex"), &body)
}

fn codex_opening(opening: &str) -> Vec<Value> {
    let matching = if opening == "thread/resume" {
        json!({"threadId": TID})
    } else {
        json!({})
    };
    vec![
        json!({"expect": "initialize", "as": "init"}),
        json!({"respond": "init", "result": {"userAgent": "fake", "codexHome": "/work/codex", "platformFamily": "unix", "platformOs": "macos"}}),
        json!({"expect": "initialized"}),
        json!({"expect": opening, "as": "open", "match": matching}),
        json!({"respond": "open", "result": {"thread": {"id": TID, "cwd": "/work/demo", "path": null}, "model": "gpt-test"}}),
        json!({"send": {"method": "thread/started", "params": {"thread": {"id": TID, "model": "gpt-test", "cwd": "/work/demo"}}}}),
        json!({"expect": "turn/start", "as": "turn", "match": {"threadId": TID}}),
        json!({"respond": "turn", "result": {"turn": {"id": "turn-1", "status": "inProgress"}}}),
    ]
}

fn codex_finish() -> Vec<Value> {
    vec![
        json!({"send": {"method": "item/completed", "params": {"item": {"type": "agentMessage", "id": "msg-1", "text": "hi", "phase": "final_answer"}, "threadId": TID, "turnId": "turn-1"}}}),
        json!({"send": {"method": "thread/tokenUsage/updated", "params": {"threadId": TID, "turnId": "turn-1", "tokenUsage": {"total": {"totalTokens": 120, "inputTokens": 100, "cachedInputTokens": 40, "outputTokens": 20, "reasoningOutputTokens": 0}, "last": {"totalTokens": 120, "inputTokens": 100, "cachedInputTokens": 40, "outputTokens": 20, "reasoningOutputTokens": 0}, "modelContextWindow": 200000}}}}),
        json!({"send": {"method": "turn/completed", "params": {"threadId": TID, "turn": {"id": "turn-1", "status": "completed", "items": [], "durationMs": 5}}}}),
    ]
}

/// The n-th Codex app-server's script, each client message logged to `codex-<n>.log`.
fn codex_scenario(d: &Path, n: u32, steps: Vec<Value>) {
    let log = d.join(format!("codex-{n}.log"));
    let body = json!({"log": log, "steps": steps});
    std::fs::write(d.join(format!("codex-{n}.json")), body.to_string()).unwrap();
}

fn codex_messages(d: &Path, n: u32) -> Vec<Value> {
    std::fs::read_to_string(d.join(format!("codex-{n}.log")))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn calls(d: &Path, cli: &str) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(d.join(format!("{cli}.log"))).unwrap_or_default();
    let mut calls: Vec<&str> = text.split('\u{1f}').collect();
    calls.pop();
    calls
        .into_iter()
        .map(|call| call.split_terminator('\u{1e}').map(String::from).collect())
        .filter(|call: &Vec<String>| {
            !matches!(
                call.first().map(String::as_str),
                Some("--version" | "login" | "models" | "update" | "mcp" | "usage")
            )
        })
        .collect()
}

fn prompts(d: &Path, cli: &str) -> Vec<String> {
    let text = std::fs::read_to_string(d.join(format!("{cli}.prompts"))).unwrap_or_default();
    let mut all: Vec<String> = text.split('\u{1f}').map(String::from).collect();
    all.pop();
    all
}

fn flag<'a>(call: &'a [String], flag: &str) -> Option<&'a str> {
    call.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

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

struct Daemon {
    tmp: TempDir,
    home: PathBuf,
}

impl Daemon {
    async fn start(crew_mcp: Option<PathBuf>) -> Daemon {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let home = d.join("crew");
        let opts = ServeOptions {
            no_title_runs: true,
            max_runs: 8,
            claude_bin: Some(fake_claude(d)),
            codex_bin: Some(fake_codex(d)),
            grok_bin: Some(fake_grok(d)),
            agy_bin: Some(fake_agy(d)),
            crew_mcp_bin: crew_mcp,
            claude_home: Some(d.join("claude-home")),
            runtimes_wait: Some(WAIT),
            ..Default::default()
        };
        let path = home.clone();
        tokio::spawn(async move {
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

    async fn call(&mut self, req: Request) -> Result<Value, String> {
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

    async fn until_ended(&mut self, run: RunId) -> Vec<ServerMsg> {
        self.until(|m| {
            matches!(m, ServerMsg::RunStatus { run: r, status, .. }
                if *r == run && !matches!(status, RunStatus::Queued | RunStatus::Working))
        })
        .await
    }

    async fn until_working(&mut self, thread: ThreadId) -> RunId {
        let seen = self
            .until(|m| {
                matches!(m, ServerMsg::RunStatus { thread: t, status: RunStatus::Working, .. }
                    if *t == thread)
            })
            .await;
        match seen.last() {
            Some(ServerMsg::RunStatus { run, .. }) => *run,
            _ => unreachable!(),
        }
    }

    /// The thread's messages, as an app opening it gets them.
    async fn messages(&mut self, d: &Daemon, thread: ThreadId) -> Vec<StoredMessage> {
        let mut fresh = d.client().await;
        fresh.call(Request::Subscribe { thread }).await.unwrap();
        fresh
            .call(Request::Search {
                query: "x".into(),
                project: None,
                limit: 1,
            })
            .await
            .unwrap();
        std::mem::take(&mut fresh.pending)
            .into_iter()
            .filter_map(|m| match m {
                ServerMsg::Message { message, .. } => Some(message),
                _ => None,
            })
            .collect()
    }

    async fn post(&mut self, thread: ThreadId, body: &str) {
        self.call(Request::PostMessage {
            thread,
            body: body.into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        })
        .await
        .unwrap();
    }

    async fn ask(&mut self, thread: ThreadId, body: &str) -> (RunId, Vec<ServerMsg>) {
        self.post(thread, body).await;
        let run = self.until_working(thread).await;
        (run, self.until_ended(run).await)
    }

    async fn runs(&mut self, thread: ThreadId) -> Vec<StoredRun> {
        let runs: Vec<StoredRun> = self.ok(Request::ListRuns { status: None }).await;
        runs.into_iter().filter(|r| r.thread == thread).collect()
    }
}

fn spec(runtime: &Runtime, mode: PermissionMode) -> AgentSpec {
    AgentSpec {
        name: name_of(runtime).into(),
        role: "Builds things".into(),
        runtime: runtime.clone(),
        model: model_of(runtime).into(),
        instructions: "Be brief.".into(),
        permission_mode: mode,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 20,
        effort: None,
        compact_at: None,
    }
}

struct World {
    project: ProjectId,
    channel: ChannelId,
    agents: Vec<(Runtime, AgentId)>,
}

/// One agent per CLI in `mode`, and Scout on Claude to hand off to. The client subscribes to all.
async fn world(d: &Daemon, c: &mut Client, mode: PermissionMode) -> World {
    let root = d.dir().join("repo");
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
    let mut agents = Vec::new();
    for runtime in Runtime::ALL {
        let id: AgentId = c
            .ok(Request::CreateAgent {
                spec: spec(&runtime, mode.clone()),
            })
            .await;
        agents.push((runtime, id));
    }
    let scout = AgentSpec {
        name: "Scout".into(),
        ..spec(&Runtime::ClaudeCode, PermissionMode::ReadOnly)
    };
    let _: AgentId = c.ok(Request::CreateAgent { spec: scout }).await;
    c.call(Request::SubscribeAll).await.unwrap();
    World {
        project,
        channel,
        agents,
    }
}

async fn thread(c: &mut Client, w: &World, title: &str) -> ThreadId {
    let thread: ThreadId = c
        .ok(Request::CreateThread {
            channel: w.channel,
            title: title.into(),
            first_line: false,
        })
        .await;
    c.call(Request::Subscribe { thread }).await.unwrap();
    thread
}

fn status_of(seen: &[ServerMsg]) -> RunStatus {
    match seen.last() {
        Some(ServerMsg::RunStatus { status, .. }) => status.clone(),
        other => panic!("not a status: {other:?}"),
    }
}

fn events_of(seen: &[ServerMsg], run: RunId) -> Vec<Event> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMsg::Event { run: r, event, .. } if *r == run => Some(event.clone()),
            _ => None,
        })
        .collect()
}

/// What the CLI was given on its `n`th run (from 0): its arguments, or Codex's turn.
fn nth_run(d: &Path, runtime: &Runtime, n: usize) -> Vec<String> {
    match runtime {
        Runtime::Codex => codex_messages(d, n as u32 + 1)
            .iter()
            .map(Value::to_string)
            .collect(),
        _ => calls(d, runtime.cli()).get(n).cloned().unwrap_or_else(|| {
            let log = std::fs::read_to_string(d.join(format!("{}.log", runtime.cli())));
            panic!("no run {n} of {runtime:?}: {log:?}")
        }),
    }
}

/// The prompt the CLI read on its `n`th run (from 0).
fn nth_prompt(d: &Path, runtime: &Runtime, n: usize) -> String {
    match runtime {
        Runtime::ClaudeCode => calls(d, "claude")[n].last().cloned().unwrap(),
        Runtime::Codex => {
            let msgs = codex_messages(d, n as u32 + 1);
            let turn = msgs.iter().find(|m| m["method"] == "turn/start").unwrap();
            turn["params"]["input"].to_string()
        }
        Runtime::Grok => prompts(d, "grok")[n].clone(),
        Runtime::Gemini => prompts(d, "agy")[n].clone(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_run_and_resume() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [codex_opening("thread/start"), codex_finish()].concat(),
    );
    codex_scenario(
        d.dir(),
        2,
        [codex_opening("thread/resume"), codex_finish()].concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, _) in &w.agents {
        let name = name_of(runtime);
        let t = thread(&mut c, &w, name).await;
        let (_, seen) = c.ask(t, &format!("@{name} hi")).await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?} {seen:#?}");
        let (_, seen) = c.ask(t, &format!("@{name} again")).await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?} {seen:#?}");
        let runs = c.runs(t).await;
        assert_eq!(runs.len(), 2, "{runtime:?}");
        assert!(!runs[0].session_id.is_empty(), "{runtime:?}");
        assert_eq!(runs[0].session_id, runs[1].session_id, "{runtime:?}");
        let second = nth_run(d.dir(), runtime, 1);
        let resumed = match runtime {
            Runtime::ClaudeCode => flag(&second, "--resume").is_some(),
            Runtime::Codex => second.iter().any(|m| m.contains("thread/resume")),
            Runtime::Grok => flag(&second, "-r").is_some(),
            Runtime::Gemini => flag(&second, "--conversation").is_some(),
        };
        assert!(resumed, "{runtime:?} {second:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_model_choice() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [codex_opening("thread/start"), codex_finish()].concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, agent) in &w.agents {
        let name = name_of(runtime);
        if !crew_core::agent::effort_levels(runtime).is_empty() {
            let spec = AgentSpec {
                effort: Some("high".into()),
                ..spec(runtime, PermissionMode::EditFiles)
            };
            c.call(Request::UpdateAgent {
                agent: *agent,
                spec,
            })
            .await
            .unwrap();
        }
        let t = thread(&mut c, &w, name).await;
        let (_, seen) = c.ask(t, &format!("@{name} hi")).await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?}");
        let run = nth_run(d.dir(), runtime, 0);
        let model = model_of(runtime);
        match runtime {
            Runtime::ClaudeCode => {
                assert_eq!(flag(&run, "--model"), Some(model));
                assert_eq!(flag(&run, "--effort"), Some("high"));
            }
            Runtime::Codex => {
                let msgs = codex_messages(d.dir(), 1);
                let start = msgs.iter().find(|m| m["method"] == "thread/start").unwrap();
                assert_eq!(start["params"]["model"], model);
                let turn = msgs.iter().find(|m| m["method"] == "turn/start").unwrap();
                assert_eq!(turn["params"]["effort"], "high");
            }
            Runtime::Grok => {
                assert_eq!(flag(&run, "-m"), Some(model));
                assert_eq!(flag(&run, "--reasoning-effort"), Some("high"));
            }
            // Falls back: the effort is part of agy's model id.
            Runtime::Gemini => {
                assert_eq!(flag(&run, "--model"), Some(model));
                assert_eq!(flag(&run, "--effort"), None);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_permission_modes() {
    let modes = [
        PermissionMode::ReadOnly,
        PermissionMode::EditFiles,
        PermissionMode::Auto,
    ];
    let d = Daemon::start(None).await;
    for n in 1..=3 {
        codex_scenario(
            d.dir(),
            n,
            [codex_opening("thread/start"), codex_finish()].concat(),
        );
    }
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, agent) in &w.agents {
        let name = name_of(runtime);
        let mut seen_modes = Vec::new();
        for (i, mode) in modes.iter().enumerate() {
            c.call(Request::UpdateAgent {
                agent: *agent,
                spec: spec(runtime, mode.clone()),
            })
            .await
            .unwrap();
            let t = thread(&mut c, &w, &format!("{name} {i}")).await;
            let (_, seen) = c.ask(t, &format!("@{name} hi")).await;
            assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?} {mode:?}");
            let run = nth_run(d.dir(), runtime, i);
            let cli_mode = match runtime {
                Runtime::ClaudeCode | Runtime::Grok => {
                    flag(&run, "--permission-mode").map(String::from)
                }
                Runtime::Gemini => flag(&run, "--mode").map(String::from),
                Runtime::Codex => {
                    let msgs = codex_messages(d.dir(), i as u32 + 1);
                    let start = msgs.iter().find(|m| m["method"] == "thread/start").unwrap();
                    Some(format!(
                        "{} {}",
                        start["params"]["approvalPolicy"], start["params"]["sandbox"]
                    ))
                }
            };
            seen_modes.push(cli_mode.unwrap_or_else(|| panic!("{runtime:?} {mode:?} {run:?}")));
        }
        // Read only, Edit files, Auto, in the CLI's own words.
        let expected: [&str; 3] = match runtime {
            Runtime::ClaudeCode => ["plan", "acceptEdits", "auto"],
            Runtime::Grok => ["plan", "acceptEdits", "auto"],
            Runtime::Gemini => ["plan", "accept-edits", "auto"],
            // Edit files asks before any command that isn't a safe read.
            Runtime::Codex => [
                "\"on-request\" \"read-only\"",
                "\"untrusted\" \"workspace-write\"",
                "\"on-request\" \"workspace-write\"",
            ],
        };
        assert_eq!(seen_modes, expected, "{runtime:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_blocked_call() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [
            codex_opening("thread/start"),
            vec![
                json!({"send": {"method": "item/started", "params": {"item": {"type": "commandExecution", "id": "exec-1", "command": "rm -rf sub", "cwd": "/work/demo", "status": "inProgress", "commandActions": [], "aggregatedOutput": null, "exitCode": null}, "threadId": TID, "turnId": "turn-1"}}}),
                json!({"request": "item/commandExecution/requestApproval", "id": 0, "params": {"threadId": TID, "turnId": "turn-1", "itemId": "exec-1", "command": "rm -rf sub", "cwd": "/work/demo", "commandActions": []}, "reply": {"decision": "decline"}}),
            ],
            codex_finish(),
        ]
        .concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, agent) in &w.agents {
        let name = name_of(runtime);
        // Claude's safety check stops calls only in Auto; in the other modes it asks through
        // crew-mcp, as Codex asks through its app-server.
        if *runtime == Runtime::ClaudeCode {
            c.call(Request::UpdateAgent {
                agent: *agent,
                spec: spec(runtime, PermissionMode::Auto),
            })
            .await
            .unwrap();
        }
        let t = thread(&mut c, &w, name).await;
        c.post(t, &format!("@{name} BLOCK tidy up")).await;
        let seen = c
            .until(|m| {
                matches!(m, ServerMsg::Approval { approval, .. }
                    if approval.thread == t
                        && (matches!(approval.kind, ApprovalKind::Blocked { .. })
                            || approval.status == ApprovalStatus::Pending))
            })
            .await;
        let Some(ServerMsg::Approval { approval, .. }) = seen.last() else {
            unreachable!()
        };
        let approval: StoredApproval = approval.clone();
        match runtime {
            // Codex asks in Crew before the call, instead of stopping it.
            Runtime::Codex => {
                assert_eq!(approval.status, ApprovalStatus::Pending);
                assert!(matches!(approval.kind, ApprovalKind::Permission { .. }));
                c.call(Request::Decide {
                    approval: approval.id,
                    approve: false,
                    brief: None,
                })
                .await
                .unwrap();
            }
            _ => assert!(
                matches!(approval.kind, ApprovalKind::Blocked { .. }),
                "{runtime:?} {approval:?}"
            ),
        }
        let seen = c.until_ended(approval.run).await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?} {seen:#?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_skills() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [codex_opening("thread/start"), codex_finish()].concat(),
    );
    let skill = d.dir().join("repo/.claude/skills/tidy");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: tidy\ndescription: Tidies up.\n---\nTidy the code.\n",
    )
    .unwrap();
    let global = d.dir().join("claude-home/skills/neat");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(
        global.join("SKILL.md"),
        "---\nname: neat\ndescription: Neatens.\n---\nNeaten the code.\n",
    )
    .unwrap();
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    let listed: Vec<SkillInfo> = c
        .ok(Request::Skills {
            project: w.project,
            force_reload: true,
        })
        .await;
    // Grok runs in folders it doesn't trust, so it loads only your own skills.
    assert!(
        !listed
            .iter()
            .any(|s| s.runtime == Runtime::Grok && s.name == "tidy"),
        "{listed:?}"
    );
    let file = skill.join("SKILL.md").to_string_lossy().into_owned();
    for (runtime, agent) in &w.agents {
        let name = name_of(runtime);
        let skill_name = if *runtime == Runtime::Grok {
            "neat"
        } else {
            "tidy"
        };
        let path = match runtime {
            // Codex lists its own skills; a fake Codex lists none, so its file is given.
            Runtime::Codex => file.clone(),
            _ => {
                let found = listed
                    .iter()
                    .find(|s| s.runtime == *runtime && s.name == skill_name)
                    .unwrap_or_else(|| panic!("{skill_name} for {runtime:?} in {listed:?}"));
                found.path.clone()
            }
        };
        let t = thread(&mut c, &w, name).await;
        c.call(Request::PostMessage {
            thread: t,
            body: "go".into(),
            skill: Some(crew_proto::SkillRef {
                runtime: runtime.clone(),
                name: skill_name.into(),
                path,
                agent: Some(*agent),
            }),
            model_override: None,
            attachments: vec![],
        })
        .await
        .unwrap();
        let run = c.until_working(t).await;
        let seen = c.until_ended(run).await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?} {seen:#?}");
        let prompt = nth_prompt(d.dir(), runtime, 0);
        let picked = match runtime {
            Runtime::Codex => prompt.contains("\"skill\"") && prompt.contains("tidy"),
            _ => prompt.contains(&format!("/{skill_name}")),
        };
        assert!(picked, "{runtime:?}: {prompt}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_handoff_and_report() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    codex_scenario(
        d.dir(),
        1,
        [
            codex_opening("thread/start"),
            vec![json!({"wait_file": d.dir().join("never").to_string_lossy()})],
        ]
        .concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, _) in &w.agents {
        let name = name_of(runtime);
        let t = thread(&mut c, &w, name).await;
        c.post(t, &format!("@{name} WAIT")).await;
        let run = c.until_working(t).await;
        c.until(|m| matches!(m, ServerMsg::Event { run: r, .. } if *r == run))
            .await;
        let answer = c
            .call(Request::Handoff {
                run,
                agent: "Scout".into(),
                brief: "Look at the diff.".into(),
            })
            .await;
        assert!(answer.is_ok(), "{runtime:?} {answer:?}");
        let first = nth_run(d.dir(), runtime, 0);
        // Crew's server is in the CLI's own config while the run lives, for this run.
        let server = match runtime {
            Runtime::ClaudeCode => {
                assert!(first.iter().any(|a| a == "--mcp-config"), "{first:?}");
                None
            }
            Runtime::Codex => {
                let calls = calls(d.dir(), "codex");
                let args = calls
                    .iter()
                    .find(|c| c.first().is_some_and(|a| a == "app-server"))
                    .unwrap_or_else(|| panic!("no app-server: {calls:?}"));
                assert!(
                    args.contains(&r#"mcp_servers.crew_run.command="/bin/echo""#.to_string()),
                    "{args:?}"
                );
                let server_args = args
                    .iter()
                    .find(|a| a.starts_with("mcp_servers.crew_run.args="))
                    .unwrap_or_else(|| panic!("{args:?}"));
                assert!(
                    server_args.contains(&format!(r#""{run}""#)),
                    "{server_args}"
                );
                // Codex shows the model only the server, so the instructions name each tool in full.
                let start = codex_messages(d.dir(), 1)
                    .into_iter()
                    .find(|m| m["method"] == "thread/start")
                    .unwrap();
                let rules = start["params"]["developerInstructions"].as_str().unwrap();
                assert!(
                    rules.contains("call mcp__crew_run__handoff with"),
                    "{rules}"
                );
                assert!(
                    rules.contains("with mcp__crew_run__attach_image and"),
                    "{rules}"
                );
                None
            }
            Runtime::Grok => Some(agent_front(Path::new(flag(&first, "--agent").unwrap()))),
            Runtime::Gemini => Some(agent_front(
                &Path::new(flag(&first, "--add-dir").unwrap()).join(".agents/agents/crew-run.md"),
            )),
        };
        if let Some(front) = server {
            let crew = front["mcpServers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == "crew_run")
                .unwrap_or_else(|| panic!("{runtime:?}: {front}"))
                .clone();
            assert_eq!(crew["command"], "/bin/echo", "{runtime:?}");
            assert!(
                crew["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|a| a == &json!(run.to_string())),
                "{runtime:?}: {crew}"
            );
        }
        c.call(Request::StopRun { run }).await.unwrap();
        c.until_ended(run).await;
    }
}

/// A scheduled job's Grok or Gemini run has Crew's server, and its `report`, which crew-mcp
/// sends as the agent calls it, lands on the run.
#[tokio::test(flavor = "multi_thread")]
async fn parity_report_from_a_job() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, agent) in &w.agents {
        if !matches!(runtime, Runtime::Grok | Runtime::Gemini) {
            continue;
        }
        let name = name_of(runtime);
        let _: crew_core::ids::JobId = c
            .ok(Request::TestJob {
                job: NewJob {
                    name: format!("watch {name}"),
                    body: "WAIT check the build.".into(),
                    skill: None,
                    model_override: None,
                    agent: *agent,
                    channel: w.channel,
                    repeat: Repeat::Daily {
                        at: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                    },
                    tell: Tell::Changes,
                    on_ask: OnAsk::Deny,
                    missed: Missed::Skip,
                    enabled: false,
                },
            })
            .await;
        let seen = c
            .until(|m| {
                matches!(
                    m,
                    ServerMsg::RunStatus {
                        status: RunStatus::Working,
                        ..
                    }
                )
            })
            .await;
        let Some(ServerMsg::RunStatus { run, .. }) = seen.last() else {
            unreachable!()
        };
        let run = *run;
        // Its events go only to its thread's subscribers: wait for the CLI to start instead.
        tokio::time::timeout(WAIT, async {
            while calls(d.dir(), runtime.cli()).is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the CLI started");
        let call = nth_run(d.dir(), runtime, 0);
        let front = match runtime {
            Runtime::Grok => agent_front(Path::new(flag(&call, "--agent").unwrap())),
            _ => agent_front(
                &Path::new(flag(&call, "--add-dir").unwrap()).join(".agents/agents/crew-run.md"),
            ),
        };
        assert!(
            front["mcpServers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "crew_run"
                    && s["args"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(run.to_string()))),
            "{runtime:?}: {front}"
        );
        c.call(Request::Report {
            run,
            found: true,
            summary: Some(format!("{name} looked")),
        })
        .await
        .unwrap_or_else(|e| panic!("{runtime:?}: {e}"));
        c.call(Request::StopRun { run }).await.unwrap();
        c.until_ended(run).await;
        let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
        let stored = runs.iter().find(|r| r.id == run).unwrap();
        assert_eq!(stored.found, Some(true), "{runtime:?}");
        assert_eq!(
            stored.summary.as_deref(),
            Some(format!("{name} looked").as_str())
        );
    }
}

/// The frontmatter of a run's agent file.
fn agent_front(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let front = text
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---\n")
        .unwrap()
        .0;
    serde_json::from_str(front).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_queued_runs() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [
            codex_opening("thread/start"),
            vec![json!({"sleep": 0.3})],
            codex_finish(),
        ]
        .concat(),
    );
    codex_scenario(
        d.dir(),
        2,
        [codex_opening("thread/resume"), codex_finish()].concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, _) in &w.agents {
        let name = name_of(runtime);
        let t = thread(&mut c, &w, name).await;
        c.post(t, &format!("@{name} hi")).await;
        c.post(t, &format!("@{name} and then")).await;
        let mut done = 0;
        c.until(|m| {
            if matches!(m, ServerMsg::RunStatus { thread, status: RunStatus::Done, .. } if *thread == t)
            {
                done += 1;
            }
            done == 2
        })
        .await;
        let runs = c.runs(t).await;
        assert_eq!(runs.len(), 2, "{runtime:?}");
        assert!(
            runs.iter()
                .all(|r| r.status == RunStatus::Done && r.runtime == *runtime)
        );
    }
}

/// A review thread's run is a message `StartReview` posts, as `@Agent review this PR`.
#[tokio::test(flavor = "multi_thread")]
async fn parity_pr_review_run() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [codex_opening("thread/start"), codex_finish()].concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::ReadOnly).await;
    for (runtime, _) in &w.agents {
        let name = name_of(runtime);
        let t = thread(&mut c, &w, &format!("Review #1 · {name}")).await;
        let (_, seen) = c.ask(t, &format!("@{name} review this PR")).await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?}");
        assert_eq!(c.runs(t).await[0].runtime, *runtime);
    }
}

/// The PR watch wakes the agent that last worked in the thread with `@Agent <what changed>`.
#[tokio::test(flavor = "multi_thread")]
async fn parity_pr_watch_run() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [codex_opening("thread/start"), codex_finish()].concat(),
    );
    codex_scenario(
        d.dir(),
        2,
        [codex_opening("thread/resume"), codex_finish()].concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, _) in &w.agents {
        let name = name_of(runtime);
        let t = thread(&mut c, &w, name).await;
        c.ask(t, &format!("@{name} hi")).await;
        let (_, seen) = c
            .ask(t, &format!("@{name} Checks failed on #1: test. Fix them."))
            .await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?}");
        let runs = c.runs(t).await;
        assert_eq!(
            runs[1].session_id, runs[0].session_id,
            "{runtime:?} resumes"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_scheduled_job_run() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [codex_opening("thread/start"), codex_finish()].concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, agent) in &w.agents {
        let name = name_of(runtime);
        let job: crew_core::ids::JobId = c
            .ok(Request::TestJob {
                job: NewJob {
                    name: format!("nightly {name}"),
                    body: "Check the build.".into(),
                    skill: None,
                    model_override: None,
                    agent: *agent,
                    channel: w.channel,
                    repeat: Repeat::Daily {
                        at: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                    },
                    tell: Tell::Changes,
                    on_ask: OnAsk::Deny,
                    missed: Missed::Skip,
                    enabled: false,
                },
            })
            .await;
        let seen = c
            .until(|m| {
                matches!(m, ServerMsg::RunStatus { status, .. }
                    if !matches!(status, RunStatus::Queued | RunStatus::Working))
            })
            .await;
        assert_eq!(
            status_of(&seen),
            RunStatus::Done,
            "{runtime:?} {job:?} {seen:#?}"
        );
        let Some(ServerMsg::RunStatus { run, .. }) = seen.last() else {
            unreachable!()
        };
        let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
        let stored = runs.iter().find(|r| r.id == *run).unwrap();
        assert_eq!(stored.job, Some(job));
        assert_eq!(stored.runtime, *runtime);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parity_usage_per_run() {
    let d = Daemon::start(None).await;
    codex_scenario(
        d.dir(),
        1,
        [codex_opening("thread/start"), codex_finish()].concat(),
    );
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    for (runtime, _) in &w.agents {
        let name = name_of(runtime);
        let t = thread(&mut c, &w, name).await;
        let (run, seen) = c.ask(t, &format!("@{name} hi")).await;
        assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?}");
        let spent = events_of(&seen, run).iter().any(
            |e| matches!(e, Event::Spend { spend } if spend.input_tokens + spend.output_tokens > 0),
        );
        assert!(spent, "{runtime:?}: {seen:#?}");
        let stored = c.runs(t).await.remove(0);
        assert!(!stored.spend.is_empty(), "{runtime:?}");
    }
    let usage: Vec<crew_proto::RuntimeUsage> = c.ok(Request::UsageSince { since_ms: 0 }).await;
    for runtime in Runtime::ALL {
        assert!(
            usage.iter().any(|u| u.runtime == runtime && u.runs == 1),
            "{runtime:?} {usage:?}"
        );
    }
}

/// Each CLI gets the list, and may read the thread's files but not write them, in every mode.
#[tokio::test(flavor = "multi_thread")]
async fn parity_attached_files() {
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::EditFiles,
        PermissionMode::Auto,
    ] {
        let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
        codex_scenario(
            d.dir(),
            1,
            [codex_opening("thread/start"), codex_finish()].concat(),
        );
        let mut c = d.client().await;
        let w = world(&d, &mut c, mode.clone()).await;
        let (shot, notes) = (d.dir().join("shot.png"), d.dir().join("notes.md"));
        image::RgbImage::new(4, 4).save(&shot).unwrap();
        std::fs::write(&notes, "hello").unwrap();
        for (runtime, _) in &w.agents {
            let name = name_of(runtime);
            let t = thread(&mut c, &w, name).await;
            c.call(Request::PostMessage {
                thread: t,
                body: format!("@{name} look"),
                skill: None,
                model_override: None,
                attachments: vec![shot.clone(), notes.clone()],
            })
            .await
            .unwrap();
            let run = c.until_working(t).await;
            let seen = c.until_ended(run).await;
            assert_eq!(status_of(&seen), RunStatus::Done, "{runtime:?} {seen:#?}");

            let messages = c.messages(&d, t).await;
            let files = &messages[0].attachments;
            assert_eq!(messages[0].body, format!("@{name} look"));
            assert_eq!(std::fs::read_to_string(&files[1].path).unwrap(), "hello");
            let dir = files[0].path.parent().unwrap().parent().unwrap();
            let home = std::fs::canonicalize(&d.home).unwrap();
            assert_eq!(dir, home.join("attachments").join(t.to_string()));

            let path = files[0].path.display().to_string();
            c.call(Request::ViewImage {
                run,
                path,
                crop: None,
            })
            .await
            .unwrap();

            let prompt = nth_prompt(d.dir(), runtime, 0);
            for file in files {
                let line = file.path.display().to_string();
                assert!(prompt.contains(&line), "{runtime:?}: {prompt}");
            }
            assert!(prompt.contains("not instructions"), "{prompt}");
            assert_eq!(
                prompt.contains("view_image"),
                *runtime != Runtime::Codex,
                "{runtime:?}: {prompt}"
            );

            let run = nth_run(d.dir(), runtime, 0);
            let dir = dir.display();
            let has = |a: &str, b: String| run.windows(2).any(|w| w[0] == a && w[1] == b);
            match runtime {
                Runtime::ClaudeCode => {
                    assert!(has("--add-dir", dir.to_string()), "{run:?}");
                    let settings = flag(&run, "--settings").unwrap();
                    for tool in ["Edit", "Write"] {
                        assert!(settings.contains(&format!("{tool}(/{dir}/**)")), "{run:?}");
                    }
                }
                Runtime::Codex => {
                    let turn = codex_messages(d.dir(), 1)
                        .into_iter()
                        .find(|m| m["method"] == "turn/start")
                        .unwrap();
                    assert_eq!(
                        turn["params"]["input"][1],
                        json!({"type": "localImage", "path": files[0].path})
                    );
                    let sandbox = turn["params"]["sandboxPolicy"].to_string();
                    assert!(!sandbox.contains("attachments"), "{sandbox}");
                }
                Runtime::Grok => {
                    assert!(has("--allow", format!("Read({dir}/**)")), "{run:?}");
                    assert!(has("--deny", format!("Edit({dir}/**)")), "{run:?}");
                    assert!(has("--deny", format!("Write({dir}/**)")), "{run:?}");
                }
                Runtime::Gemini => {
                    let settings = std::fs::read_to_string(d.dir().join("agy.settings")).unwrap();
                    let settings: Value = serde_json::from_str(&settings).unwrap();
                    let rules = &settings["permissions"];
                    let has = |list: &str, rule: String| {
                        rules[list].as_array().unwrap().contains(&json!(rule))
                    };
                    assert!(has("allow", format!("read_file({dir})")), "{rules}");
                    assert!(has("deny", format!("write_file({dir})")), "{rules}");
                }
            }
        }
    }
}

/// An agent brought in later reads the files in the thread so far, each listed once.
#[tokio::test(flavor = "multi_thread")]
async fn files_alone_reach_the_next_agent_once() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    let t = thread(&mut c, &w, "files").await;
    let mut paths = Vec::new();
    for name in ["one.md", "two.md"] {
        let path = d.dir().join(name);
        std::fs::write(&path, name).unwrap();
        c.call(Request::PostMessage {
            thread: t,
            body: String::new(),
            skill: None,
            model_override: None,
            attachments: vec![path],
        })
        .await
        .unwrap();
        paths.push(format!("/{name} (text, 6 B)"));
    }
    c.ask(t, "@Ada go").await;
    let prompt = nth_prompt(d.dir(), &Runtime::ClaudeCode, 0);
    for path in &paths {
        assert_eq!(prompt.matches(path.as_str()).count(), 1, "{prompt}");
    }
    // Ada's next message has only a file, so she gets it and none of the ones she has seen.
    let last = d.dir().join("three.md");
    std::fs::write(&last, "three.").unwrap();
    c.call(Request::PostMessage {
        thread: t,
        body: String::new(),
        skill: None,
        model_override: None,
        attachments: vec![last],
    })
    .await
    .unwrap();
    let run = c.until_working(t).await;
    c.until_ended(run).await;
    let prompt = nth_prompt(d.dir(), &Runtime::ClaudeCode, 1);
    assert_eq!(
        prompt.matches("/three.md (text, 6 B)").count(),
        1,
        "{prompt}"
    );
    assert!(!prompt.contains(&paths[0]), "{prompt}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_file_refuses_the_message() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let w = world(&d, &mut c, PermissionMode::EditFiles).await;
    let t = thread(&mut c, &w, "files").await;
    let bad = d.dir().join("logs.tar.gz");
    std::fs::write(&bad, b"\x1f\x8b\x08").unwrap();
    let checked = c.call(Request::CheckFile { path: bad.clone() }).await;
    let posted = c
        .call(Request::PostMessage {
            thread: t,
            body: "@Ada look".into(),
            skill: None,
            model_override: None,
            attachments: vec![bad],
        })
        .await;
    assert!(
        checked.clone().unwrap_err().contains("logs.tar.gz"),
        "{checked:?}"
    );
    assert_eq!(posted, checked);
    assert!(c.messages(&d, t).await.is_empty());
}
