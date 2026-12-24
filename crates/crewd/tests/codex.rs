use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{ApprovalId, RunId, ThreadId};
use crew_core::store::{ApprovalKind, ApprovalStatus, Author, StoredApproval, StoredRun};
use crew_proto::{
    ClientMsg, PROTO_VERSION, Request, RuntimeInfo, ServerMsg, read_frame, write_frame,
};
use crewd::{ServeOptions, serve};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

/// Generous, for a loaded CI runner.
const WAIT: Duration = Duration::from_secs(30);
const TID: &str = "00000000-0000-7000-8000-000000000001";
const SIGNED_OUT: &str = "Forge failed: Codex isn't signed in. Run `codex login`.";
const NOT_INSTALLED: &str = "Forge failed: Couldn't start `codex`. Is Codex installed?";

fn fake_app_server() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../crew-core/tests/fake/codex_app_server.py")
}

/// A `codex` that logs its arguments to `args.log`, answers `login status`
/// with `login_exit` and runs `scenario-<n>.json` for its n-th app-server.
fn codex_script(dir: &Path, login_exit: i32) -> PathBuf {
    let path = dir.join("codex");
    let d = dir.display();
    let body = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> '{d}/args.log'\n\
         case \"$1\" in\n\
         --version) echo 'codex-cli 0.165.0' ;;\n\
         login) exit {login_exit} ;;\n\
         app-server)\n\
           n=$(cat '{d}/count' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{d}/count'\n\
           exec python3 '{fake}' '{d}/scenario-'$n'.json' ;;\n\
         *) exit 2 ;;\n\
         esac\n",
        fake = fake_app_server().display(),
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Writes the n-th app-server's scenario. Every client message it reads
/// goes to `messages-<n>.log`.
fn scenario(dir: &Path, n: u32, steps: Vec<Value>) {
    let log = dir.join(format!("messages-{n}.log"));
    let body = json!({"log": log, "steps": steps});
    std::fs::write(dir.join(format!("scenario-{n}.json")), body.to_string()).unwrap();
}

fn scenario_with(dir: &Path, n: u32, steps: Vec<Value>, extra: Value) {
    let log = dir.join(format!("messages-{n}.log"));
    let mut body = json!({"log": log, "steps": steps});
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    std::fs::write(dir.join(format!("scenario-{n}.json")), body.to_string()).unwrap();
}

fn messages(dir: &Path, n: u32) -> Vec<Value> {
    std::fs::read_to_string(dir.join(format!("messages-{n}.log")))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn find<'a>(msgs: &'a [Value], method: &str) -> &'a Value {
    msgs.iter()
        .find(|m| m["method"] == method)
        .unwrap_or_else(|| panic!("no {method} in {msgs:?}"))
}

fn args_log(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("args.log")).unwrap_or_default()
}

/// Handshake and turn start. `opening` is `thread/start` or `thread/resume`.
fn opening(opening: &str, matching: Value) -> Vec<Value> {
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

fn start() -> Vec<Value> {
    opening("thread/start", json!({}))
}

fn notify(method: &str, params: Value) -> Value {
    json!({"send": {"method": method, "params": params}})
}

fn item(method: &str, item: Value) -> Value {
    notify(
        method,
        json!({"item": item, "threadId": TID, "turnId": "turn-1"}),
    )
}

fn command(id: &str, cmd: &str, status: &str) -> Value {
    json!({"type": "commandExecution", "id": id, "command": cmd, "cwd": "/work/demo", "status": status, "commandActions": [], "aggregatedOutput": if status == "completed" { json!("ok\n") } else { Value::Null }, "exitCode": if status == "completed" { json!(0) } else { Value::Null }})
}

fn finish(text: &str) -> Vec<Value> {
    vec![
        item(
            "item/completed",
            json!({"type": "agentMessage", "id": "msg-1", "text": text, "phase": "final_answer"}),
        ),
        notify(
            "turn/completed",
            json!({"threadId": TID, "turn": {"id": "turn-1", "status": "completed", "items": [], "durationMs": 5}}),
        ),
    ]
}

fn approval_params(item_id: &str, cmd: &str) -> Value {
    json!({"threadId": TID, "turnId": "turn-1", "itemId": item_id, "command": cmd, "cwd": "/work/demo", "commandActions": []})
}

struct Daemon {
    tmp: TempDir,
    home: PathBuf,
}

impl Daemon {
    async fn start(codex_bin: PathBuf, crew_mcp: Option<PathBuf>) -> Daemon {
        Self::start_with(PathBuf::from("/nonexistent/claude"), codex_bin, crew_mcp).await
    }

    async fn start_with(
        claude_bin: PathBuf,
        codex_bin: PathBuf,
        crew_mcp: Option<PathBuf>,
    ) -> Daemon {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let path = home.clone();
        tokio::spawn(async move {
            let opts = ServeOptions {
                no_title_runs: true,
                claude_bin: Some(claude_bin),
                codex_bin: Some(codex_bin),
                grok_bin: Some(PathBuf::from("/nonexistent/grok")),
                agy_bin: Some(PathBuf::from("/nonexistent/agy")),
                crew_mcp_bin: crew_mcp,
                runtimes_wait: Some(WAIT),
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

    async fn until_asked(&mut self) -> StoredApproval {
        let seen = self
            .until(|m| {
                matches!(m, ServerMsg::Approval { approval, .. }
                    if approval.status == ApprovalStatus::Pending)
            })
            .await;
        match seen.last() {
            Some(ServerMsg::Approval { approval, .. }) => approval.clone(),
            _ => unreachable!(),
        }
    }

    async fn decide(&mut self, approval: ApprovalId, approve: bool) {
        self.call(Request::Decide {
            approval,
            approve,
            brief: None,
        })
        .await
        .unwrap();
    }
}

fn forge(mode: PermissionMode) -> AgentSpec {
    AgentSpec {
        name: "Forge".into(),
        role: "Builds things".into(),
        runtime: Runtime::Codex,
        model: "gpt-test".into(),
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

async fn setup(c: &mut Client, root: &Path, mode: PermissionMode) -> ThreadId {
    git_repo(root);
    let project = c
        .ok(Request::CreateProject {
            name: "demo".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let channel = c
        .ok(Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        })
        .await;
    let _: crew_core::ids::AgentId = c.ok(Request::CreateAgent { spec: forge(mode) }).await;
    let thread = c
        .ok(Request::CreateThread {
            channel,
            title: "work".into(),
            first_line: false,
        })
        .await;
    c.call(Request::Subscribe { thread }).await.unwrap();
    thread
}

async fn ask_forge(c: &mut Client, thread: ThreadId, body: &str) -> RunId {
    c.call(Request::PostMessage {
        thread,
        body: body.into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    })
    .await
    .unwrap();
    let seen = c
        .until(|m| {
            matches!(
                m,
                ServerMsg::RunStatus {
                    status: RunStatus::Queued,
                    ..
                }
            )
        })
        .await;
    match seen.last() {
        Some(ServerMsg::RunStatus { run, .. }) => *run,
        _ => unreachable!(),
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

fn status_of(seen: &[ServerMsg]) -> RunStatus {
    match seen.last() {
        Some(ServerMsg::RunStatus { status, .. }) => status.clone(),
        other => panic!("not a status: {other:?}"),
    }
}

fn system_texts(seen: &[ServerMsg]) -> Vec<String> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMsg::Message { message, .. } if message.author == Author::System => {
                Some(message.body.clone())
            }
            _ => None,
        })
        .collect()
}

fn agent_texts(seen: &[ServerMsg]) -> Vec<String> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMsg::Message { message, .. } if matches!(message.author, Author::Agent(_)) => {
                Some(message.body.clone())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_run_streams_events_and_ends_done() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut steps = start();
    steps.extend([
        item("item/started", command("exec-1", "ls", "inProgress")),
        item("item/completed", command("exec-1", "ls", "completed")),
        // Crew doesn't answer questions for the user.
        json!({"request": "item/tool/requestUserInput", "id": 7, "params": {}, "replyError": {"code": -32601}}),
    ]);
    steps.extend(finish("All done."));
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let root = d.tmp.path().join("repo");
    let thread = setup(&mut c, &root, PermissionMode::ReadOnly).await;

    let run = ask_forge(&mut c, thread, "@Forge look around").await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let events = events_of(&seen, run);
    let sessions: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, Event::SessionStarted { .. }))
        .collect();
    assert_eq!(
        sessions,
        [&Event::SessionStarted {
            session_id: TID.into(),
            model: "gpt-test".into(),
            cwd: "/work/demo".into(),
        }],
        "once, though the fake also sends thread/started"
    );
    assert!(events.iter().any(|e| matches!(e,
        Event::ToolCall { id, name, .. } if id == "exec-1" && name == "Bash")));
    assert!(events.iter().any(|e| matches!(e,
        Event::ToolResult { id, is_error: false, output } if id == "exec-1" && output == "ok\n")));
    assert!(
        matches!(events.last(), Some(Event::TurnEnd { ok: true, summary, .. }) if summary == "All done.")
    );
    assert_eq!(agent_texts(&seen), ["All done."]);

    // The thread id is the run's session, for the next run to resume.
    let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
    assert_eq!(runs[0].session_id, TID);

    // Read-only: no worktree, a read-only sandbox, approval on request.
    let msgs = messages(dir, 1);
    let start = &find(&msgs, "thread/start")["params"];
    let root = std::fs::canonicalize(&root).unwrap();
    assert_eq!(
        std::fs::canonicalize(start["cwd"].as_str().unwrap()).unwrap(),
        root
    );
    assert_eq!(start["model"], "gpt-test");
    assert_eq!(start["approvalPolicy"], "on-request");
    assert_eq!(start["sandbox"], "read-only");
    let instructions = start["developerInstructions"].as_str().unwrap();
    assert!(
        instructions.starts_with(
            "You are Forge, Builds things, working in Crew on project demo.\n\
             You are read-only: review and report, don't change files.\n\
             Build in this folder's own build folder, never a new CARGO_TARGET_DIR or output folder. Other throwaway files (screenshots, logs) go under $TMPDIR, never /tmp. Before your turn ends, stop app windows and servers you started.\n\
             List each review finding on its own line as `path:line: comment`."
        ),
        "{instructions}"
    );
    assert!(instructions.ends_with("\n\nBe brief."), "{instructions}");
    assert!(
        !instructions.contains("handoff"),
        "not wired: {instructions}"
    );
    let turn = &find(&msgs, "turn/start")["params"];
    assert_eq!(
        turn["input"],
        json!([{"type": "text", "text": "@Forge look around", "text_elements": []}])
    );
    assert_eq!(
        turn["sandboxPolicy"],
        json!({"type": "readOnly", "networkAccess": false})
    );
    // No crew-mcp, so no MCP server for it.
    let args = args_log(dir);
    assert!(args.starts_with("login status\n"), "{args}");
    // Only the project's trust, for this run, so Codex writes none into its config.
    let app = args.lines().nth(1).unwrap_or_default();
    assert!(
        app.starts_with("app-server -c projects={\"")
            && app.ends_with("/repo\"={trust_level=\"trusted\"}}"),
        "{args}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn command_approvals_are_decided_in_crew() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut steps = start();
    steps.extend([
        item("item/started", command("exec-1", "mkdir sub", "inProgress")),
        json!({"request": "item/commandExecution/requestApproval", "id": 0, "params": approval_params("exec-1", "mkdir sub"), "reply": {"decision": "accept"}}),
        item("item/completed", command("exec-1", "mkdir sub", "completed")),
        item("item/started", command("exec-2", "rm -rf sub", "inProgress")),
        json!({"request": "item/commandExecution/requestApproval", "id": 1, "params": approval_params("exec-2", "rm -rf sub"), "reply": {"decision": "decline"}}),
    ]);
    steps.extend(finish("Made sub."));
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge make a folder").await;

    let asked = c.until_asked().await;
    assert_eq!(asked.run, run);
    assert_eq!(
        asked.kind,
        ApprovalKind::Permission {
            tool: "Bash".into(),
            // A read-only agent's command runs without the sandbox.
            input: json!({"command": "mkdir sub", "cwd": "/work/demo",
                          "label": "mkdir sub (runs outside the sandbox, in your folder)"}),
            tool_use_id: Some("exec-1".into()),
        }
    );
    c.decide(asked.id, true).await;
    let second = c.until_asked().await;
    assert_ne!(second.id, asked.id);
    c.decide(second.id, false).await;

    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(
        system_texts(&seen).iter().all(|t| !t.contains("failed")),
        "{seen:#?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_agents_are_refused_writes_without_asking() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let change = json!({"type": "fileChange", "id": "exec-9", "status": "inProgress", "changes": [{"path": "/work/demo/notes.md", "kind": {"type": "add"}, "diff": "crew\n"}]});
    let mut steps = start();
    steps.extend([
        item("item/started", change),
        json!({"request": "item/fileChange/requestApproval", "id": 0, "params": {"threadId": TID, "turnId": "turn-1", "itemId": "exec-9"}, "reply": {"decision": "decline"}}),
        json!({"request": "item/permissions/requestApproval", "id": 1, "params": {"threadId": TID, "turnId": "turn-1", "itemId": "p-1", "cwd": "/work/demo", "reason": null,
            "permissions": {"fileSystem": {"write": ["/work/demo/gen"]}}}, "reply": {"permissions": {}, "scope": "turn"}}),
    ]);
    steps.extend(finish("Couldn't write."));
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge write notes").await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(
        !seen.iter().any(|m| matches!(m, ServerMsg::Approval { .. })),
        "{seen:#?}"
    );
    let notes = system_texts(&seen);
    assert_eq!(
        notes.iter().filter(|t| *t == "Forge is read-only.").count(),
        2,
        "{notes:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_from_another_project_is_answered_reading_only() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let asks = |id: u32, cmd: &str, decision: &str| {
        [
            item(
                "item/started",
                command(&format!("exec-{id}"), cmd, "inProgress"),
            ),
            json!({"request": "item/commandExecution/requestApproval", "id": id, "params": approval_params(&format!("exec-{id}"), cmd), "reply": {"decision": decision}}),
        ]
    };
    let mut steps = start();
    steps.extend(asks(0, "mkdir sub", "accept"));
    steps.extend(finish("Asked."));
    scenario(dir, 1, steps);
    let mut steps = start();
    steps.extend(asks(1, "rm -rf sub", "decline"));
    steps.extend(finish("It is local."));
    scenario(dir, 2, steps);
    scenario(
        dir,
        3,
        [opening("thread/resume", json!({})), finish("Thanks.")].concat(),
    );
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(
        &mut c,
        &d.tmp.path().join("repo"),
        PermissionMode::EditFiles,
    )
    .await;
    let root = d.tmp.path().join("kit");
    git_repo(&root);
    let project: crew_core::ids::ProjectId = c
        .ok(Request::CreateProject {
            name: "supakit".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let _: crew_core::ids::ChannelId = c
        .ok(Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        })
        .await;
    let run = ask_forge(&mut c, thread, "@Forge ask supakit").await;
    let held = c.until_asked().await;
    c.call(Request::AskProject {
        run,
        project: "supakit".into(),
        text: "Which day?".into(),
        changes_files: false,
        agent: None,
    })
    .await
    .unwrap();
    let card = c.until_asked().await;
    c.decide(held.id, true).await;
    c.until_ended(run).await;
    c.decide(card.id, true).await;
    let seen = c
        .until(|m| matches!(m, ServerMsg::Ask { ask } if ask.outcome.is_some()))
        .await;
    let Some(ServerMsg::Ask { ask }) = seen.last() else {
        unreachable!()
    };
    assert_eq!(ask.state, crew_core::ask::AskState::Answered, "{ask:?}");
    c.call(Request::Subscribe {
        thread: ask.to_thread.unwrap(),
    })
    .await
    .unwrap();
    let seen = c
        .until(
            |m| matches!(m, ServerMsg::Message { message, .. } if matches!(message.author, Author::Agent(_)) && message.body == "It is local."),
        )
        .await;
    assert!(system_texts(&seen).contains(&"Forge can only read here.".to_string()));
    let sent = messages(dir, 2);
    let began = sent.iter().find(|m| m["method"] == "thread/start").unwrap();
    assert_eq!(began["params"]["sandbox"], "read-only");
    c.until_ended(ask.reply_run.unwrap()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_agents_write_in_the_worktree_and_file_changes_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let change = json!({"type": "fileChange", "id": "exec-9", "status": "inProgress", "changes": [{"path": "/work/demo/notes.md", "kind": {"type": "add"}, "diff": "crew\n"}]});
    let mut steps = start();
    steps.extend([
        item("item/started", change.clone()),
        json!({"request": "item/fileChange/requestApproval", "id": 0, "params": {"threadId": TID, "turnId": "turn-1", "itemId": "exec-9"}, "reply": {"decision": "accept"}}),
    ]);
    steps.extend(finish("Wrote notes."));
    scenario(dir, 1, steps);
    // Any file will do: the fake never starts it.
    let crew_mcp = fake_app_server();
    let d = Daemon::start(codex_script(dir, 0), Some(crew_mcp.clone())).await;
    let mut c = d.client().await;
    let thread = setup(
        &mut c,
        &d.tmp.path().join("repo"),
        PermissionMode::EditFiles,
    )
    .await;
    let run = ask_forge(&mut c, thread, "@Forge write notes").await;

    let asked = c.until_asked().await;
    let ApprovalKind::Permission { tool, input, .. } = &asked.kind else {
        panic!("{asked:?}")
    };
    assert_eq!(tool, "Edit");
    assert_eq!(input["path"], "/work/demo/notes.md");
    assert_eq!(
        input["changes"],
        json!([{"path": "/work/demo/notes.md", "diff": "crew\n"}])
    );
    c.decide(asked.id, true).await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");

    let msgs = messages(dir, 1);
    let start = &find(&msgs, "thread/start")["params"];
    let cwd = start["cwd"].as_str().unwrap();
    let home = std::fs::canonicalize(&d.home).unwrap();
    assert!(Path::new(cwd).starts_with(home.join("worktrees")), "{cwd}");
    assert_eq!(start["sandbox"], "workspace-write");
    assert_eq!(start["approvalPolicy"], "untrusted");
    assert_eq!(
        start["config"]["sandbox_workspace_write"]["writable_roots"],
        json!([cwd])
    );
    let turn = &find(&msgs, "turn/start")["params"];
    assert_eq!(
        turn["sandboxPolicy"],
        json!({"type": "workspaceWrite", "writableRoots": [cwd], "networkAccess": false,
               "excludeTmpdirEnvVar": false, "excludeSlashTmp": false})
    );
    let instructions = start["developerInstructions"].as_str().unwrap();
    assert!(
        instructions.contains("You can edit files in this thread's worktree."),
        "{instructions}"
    );
    assert!(
        instructions.contains("call mcp__crew_run__handoff with its name"),
        "{instructions}"
    );

    // crew-mcp is passed for this process only, on the command line.
    let args = args_log(dir);
    let line = args.lines().find(|l| l.starts_with("app-server")).unwrap();
    let mcp = std::fs::canonicalize(&crew_mcp).unwrap();
    assert!(
        line.contains(&format!(
            "-c mcp_servers.crew_run.command=\"{}\"",
            mcp.display()
        )),
        "{line}"
    );
    assert!(
        line.contains(&format!(
            "-c mcp_servers.crew_run.args=[\"--run\",\"{run}\",\"--tools\",\"handoff,no_view_image\"]"
        )),
        "{line}"
    );
    assert!(
        line.contains(&format!(
            "-c mcp_servers.crew_run.env.CREW_HOME=\"{}\"",
            home.display()
        )),
        "{line}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn crew_elicitations_pass_and_other_servers_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let elicit = |server: &str, tool: &str| {
        json!({"threadId": TID, "turnId": "turn-1", "serverName": server, "mode": "form",
               "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_params": {"title": "x"}},
               "message": format!("Allow the {server} MCP server to run tool \"{tool}\"?"),
               "requestedSchema": {"type": "object", "properties": {}}})
    };
    let mut steps = start();
    steps.extend([
        json!({"request": "mcpServer/elicitation/request", "id": 0, "params": elicit("crew_run", "handoff"), "reply": {"action": "accept", "content": {}, "_meta": null}}),
        json!({"request": "mcpServer/elicitation/request", "id": 1, "params": elicit("github", "create_issue"), "reply": {"action": "decline", "content": null, "_meta": null}}),
    ]);
    steps.extend(finish("Skipped the issue."));
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), Some(fake_app_server())).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge file it").await;

    let asked = c.until_asked().await;
    assert_eq!(
        asked.kind,
        ApprovalKind::Permission {
            tool: "mcp__github__create_issue".into(),
            input: json!({"title": "x"}),
            tool_use_id: None,
        }
    );
    c.decide(asked.id, false).await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");

    assert!(
        system_texts(&seen)
            .contains(&r#"Forge wants to use github · create issue: {"title":"x"}"#.to_string()),
        "{seen:#?}"
    );

    // The crew server's ask never reached you: one approval in all.
    let mut other = d.client().await;
    other.call(Request::Subscribe { thread }).await.unwrap();
    let backlog = other
        .until(|m| matches!(m, ServerMsg::Message { message, .. } if message.body == "Skipped the issue."))
        .await;
    let asks: Vec<ApprovalId> = backlog
        .iter()
        .filter_map(|m| match m {
            ServerMsg::Approval { approval, .. } => Some(approval.id),
            _ => None,
        })
        .collect();
    assert_eq!(asks, [asked.id]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_run_resumes_the_codex_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut first = start();
    first.extend(finish("First."));
    scenario(dir, 1, first);
    let mut second = opening("thread/resume", json!({"threadId": TID}));
    second.extend(finish("Second."));
    scenario(dir, 2, second);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;

    let run1 = ask_forge(&mut c, thread, "@Forge one").await;
    let seen = c.until_ended(run1).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    // No mention: it goes to Forge, who ran last.
    let run2 = ask_forge(&mut c, thread, "and two").await;
    let seen = c.until_ended(run2).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let sessions = events_of(&seen, run2)
        .into_iter()
        .filter(|e| matches!(e, Event::SessionStarted { .. }))
        .count();
    assert_eq!(sessions, 1);

    let msgs = messages(dir, 2);
    assert!(msgs.iter().all(|m| m["method"] != "thread/start"));
    let resume = &find(&msgs, "thread/resume")["params"];
    assert_eq!(resume["threadId"], TID);
    // The Crew block is sent again, fresh, like Claude's system prompt.
    let instructions = resume["developerInstructions"].as_str().unwrap();
    assert!(
        instructions.starts_with("You are Forge, Builds things, working in Crew"),
        "{instructions}"
    );
    assert!(instructions.ends_with("\n\nBe brief."), "{instructions}");
    let turn = &find(&msgs, "turn/start")["params"];
    assert_eq!(turn["threadId"], TID);
    assert_eq!(turn["input"][0]["text"], "and two");
    let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
    assert!(runs.iter().all(|r| r.session_id == TID), "{runs:?}");
}

/// What Codex 0.179.0 sends for `thread/compact/start` on a resumed thread, up to its turn's start.
fn compacting() -> Vec<Value> {
    let usage = |turn: &str, input: u64| {
        notify(
            "thread/tokenUsage/updated",
            json!({"threadId": TID, "turnId": turn, "tokenUsage": {
                "total": {"inputTokens": 30000, "outputTokens": 50, "totalTokens": 30050},
                "last": {"inputTokens": input, "outputTokens": 0, "totalTokens": 15809},
                "modelContextWindow": 258400}}),
        )
    };
    let mut steps = opening("thread/resume", json!({"threadId": TID}));
    steps.truncate(6);
    steps.extend([
        usage("turn-1", 30000),
        json!({"expect": "thread/compact/start", "as": "compact", "match": {"threadId": TID}}),
        json!({"respond": "compact", "result": {}}),
        notify(
            "turn/started",
            json!({"threadId": TID, "turn": {"id": "turn-2"}}),
        ),
        usage("turn-2", 0),
    ]);
    steps
}

async fn compact_forge(c: &mut Client, thread: ThreadId) -> RunId {
    let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
    let agent = runs[0].agent;
    c.call(Request::CompactContext { thread, agent })
        .await
        .unwrap();
    let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
    runs.iter().find(|r| r.compact).unwrap().id
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_compacts_its_thread_when_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut first = start();
    first.extend(finish("First."));
    scenario(dir, 1, first);
    let mut second = compacting();
    second.extend([
        item(
            "item/completed",
            json!({"type": "contextCompaction", "id": "c-1"}),
        ),
        notify(
            "turn/completed",
            json!({"threadId": TID, "turn": {"id": "turn-2", "status": "completed", "items": []}}),
        ),
    ]);
    scenario(dir, 2, second);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge one").await;
    c.until_ended(run).await;

    let run = compact_forge(&mut c, thread).await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(messages(dir, 2).iter().all(|m| m["method"] != "turn/start"));
    let events = events_of(&seen, run);
    assert!(
        events.iter().any(|e| matches!(e, Event::Compacted { .. })),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, Event::Spend { .. })),
        "the earlier turn's: {events:?}"
    );
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Usage {
            context_tokens: 15809,
            ..
        }
    )));
    assert!(agent_texts(&seen).is_empty() && system_texts(&seen).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_compaction_is_stopped_by_its_own_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut first = start();
    first.extend(finish("First."));
    scenario(dir, 1, first);
    let mut second = compacting();
    second.extend([
        json!({"expect": "turn/interrupt", "match": {"threadId": TID, "turnId": "turn-2"}}),
        notify(
            "turn/completed",
            json!({"threadId": TID, "turn": {"id": "turn-2", "status": "interrupted", "items": []}}),
        ),
    ]);
    scenario(dir, 2, second);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge one").await;
    c.until_ended(run).await;

    let run = compact_forge(&mut c, thread).await;
    c.until(|m| {
        matches!(m, ServerMsg::Event { run: r, event: Event::Usage { context_tokens: 15809, .. }, .. } if *r == run)
    })
    .await;
    c.call(Request::StopRun { run }).await.unwrap();
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Stopped, "{seen:#?}");
    let stop = messages(dir, 2);
    assert_eq!(find(&stop, "turn/interrupt")["params"]["turnId"], "turn-2");
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_interrupts_then_kills_a_codex_that_ignores_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut steps = start();
    steps.extend([
        item("item/started", command("exec-1", "sleep 100", "inProgress")),
        json!({"expect": "turn/interrupt", "match": {"threadId": TID, "turnId": "turn-1"}}),
        json!({"sleep": 120}),
    ]);
    let signals = dir.join("signals.log");
    scenario_with(
        dir,
        1,
        steps,
        json!({"ignore_sigint": true, "signal_log": signals}),
    );
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge wait").await;
    c.until(|m| {
        matches!(
            m,
            ServerMsg::Event {
                event: Event::ToolCall { .. },
                ..
            }
        )
    })
    .await;

    let stopped_at = Instant::now();
    c.call(Request::StopRun { run }).await.unwrap();
    let seen = c.until_ended(run).await;
    let took = stopped_at.elapsed();
    assert_eq!(status_of(&seen), RunStatus::Stopped, "{seen:#?}");
    // 3 s for the interrupt, 3 s more for SIGINT, then SIGTERM ends it.
    assert!(took >= Duration::from_secs(5), "stopped after {took:?}");
    assert!(took < WAIT, "stopped after {took:?}");
    assert!(events_of(&seen, run).iter().any(|e| matches!(e,
        Event::ToolResult { id, is_error: true, output } if id == "exec-1" && output == "Stopped.")));
    assert!(system_texts(&seen).contains(&"Forge stopped.".to_string()));
    assert!(
        messages(dir, 1)
            .iter()
            .any(|m| m["method"] == "turn/interrupt")
    );
    assert_eq!(
        std::fs::read_to_string(&signals).unwrap_or_default(),
        "SIGINT\nSIGTERM\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_mid_turn_fails_the_run_and_cancels_its_asks() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let go = dir.join("go");
    let mut steps = start();
    steps.extend([
        item("item/started", command("exec-1", "make", "inProgress")),
        json!({"send": {"method": "item/commandExecution/requestApproval", "id": 0, "params": approval_params("exec-1", "make")}}),
        json!({"wait_file": go}),
        json!({"stderr": "ERROR codex_core: model connection lost"}),
        json!({"exit": 2}),
    ]);
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge build").await;
    let asked = c.until_asked().await;
    std::fs::write(&go, "").unwrap();

    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Failed, "{seen:#?}");
    let texts = system_texts(&seen);
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("Forge failed:") && t.contains("model connection lost")),
        "{texts:?}"
    );
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMsg::Approval { approval, .. }
        if approval.id == asked.id && approval.status == ApprovalStatus::Cancelled))
    );
    assert!(events_of(&seen, run).iter().any(|e| matches!(e,
        Event::ToolResult { id, is_error: true, .. } if id == "exec-1")));
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_out_codex_fails_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let d = Daemon::start(codex_script(dir, 1), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge hi").await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Failed);
    assert!(
        system_texts(&seen).contains(&SIGNED_OUT.to_string()),
        "{seen:#?}"
    );
    assert!(!args_log(dir).contains("app-server"));
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_codex_fails_fast() {
    let d = Daemon::start(PathBuf::from("/nonexistent/codex"), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge hi").await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Failed);
    assert!(
        system_texts(&seen).contains(&NOT_INSTALLED.to_string()),
        "{seen:#?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn runtimes_list_codex_models_and_sign_in() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    scenario(
        dir,
        1,
        vec![
            json!({"expect": "initialize", "as": "init"}),
            json!({"respond": "init", "result": {}}),
            json!({"expect": "initialized"}),
            json!({"expect": "model/list", "as": "list"}),
            json!({"respond": "list", "result": {"data": [
                {"id": "gpt-a", "model": "gpt-a", "displayName": "GPT A", "hidden": false, "isDefault": true},
                {"id": "gpt-old", "model": "gpt-old", "displayName": "GPT Old", "hidden": true},
                {"id": "gpt-b", "model": "gpt-b", "displayName": "", "hidden": false}
            ], "nextCursor": null}}),
        ],
    );
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let list: Vec<RuntimeInfo> = c.ok(Request::Runtimes).await;
    let codex = list.iter().find(|r| r.runtime == Runtime::Codex).unwrap();
    assert!(codex.installed);
    assert_eq!(codex.version.as_deref(), Some("0.165.0"));
    assert_eq!(codex.signed_in, Some(true));
    let models: Vec<(&str, &str)> = codex
        .models
        .iter()
        .map(|m| (m.id.as_str(), m.label.as_str()))
        .collect();
    assert_eq!(models, [("gpt-a", "GPT A"), ("gpt-b", "gpt-b")]);
    let claude = list
        .iter()
        .find(|r| r.runtime == Runtime::ClaudeCode)
        .unwrap();
    let ids: Vec<&str> = claude.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["opus", "sonnet", "haiku"]);

    let out = tempfile::tempdir().unwrap();
    let d = Daemon::start(codex_script(out.path(), 1), None).await;
    let mut c = d.client().await;
    let list: Vec<RuntimeInfo> = c.ok(Request::Runtimes).await;
    let codex = list.iter().find(|r| r.runtime == Runtime::Codex).unwrap();
    assert_eq!(codex.signed_in, Some(false));
    assert!(codex.models.is_empty());
    assert!(
        !args_log(out.path()).contains("app-server"),
        "no model list when signed out"
    );
}

fn claude_replay(dir: &Path) -> PathBuf {
    let path = dir.join("claude");
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let body = format!(
        "#!/bin/sh\nexec '{}' '{}'\n",
        base.join("tests/fake/claude_ok.sh").display(),
        base.join("../crew-core/tests/fixtures/claude/read_file.jsonl")
            .display(),
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A Claude session can't be resumed by Codex: the first Codex run of an
/// agent that was on Claude Code starts a thread with the whole chat.
#[tokio::test(flavor = "multi_thread")]
async fn switching_to_codex_starts_a_fresh_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut steps = start();
    steps.extend(finish("On Codex now."));
    scenario(dir, 1, steps);
    let d = Daemon::start_with(claude_replay(dir), codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let root = d.tmp.path().join("repo");
    git_repo(&root);
    let project = c
        .ok(Request::CreateProject {
            name: "demo".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let channel = c
        .ok(Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        })
        .await;
    let claude_spec = AgentSpec {
        runtime: Runtime::ClaudeCode,
        model: "haiku".into(),
        ..forge(PermissionMode::ReadOnly)
    };
    let agent: crew_core::ids::AgentId = c.ok(Request::CreateAgent { spec: claude_spec }).await;
    let thread = c
        .ok(Request::CreateThread {
            channel,
            title: "work".into(),
            first_line: false,
        })
        .await;
    c.call(Request::Subscribe { thread }).await.unwrap();

    let run1 = ask_forge(&mut c, thread, "@Forge one").await;
    let seen = c.until_ended(run1).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let reply = agent_texts(&seen).pop().unwrap();

    c.call(Request::UpdateAgent {
        agent,
        spec: forge(PermissionMode::ReadOnly),
    })
    .await
    .unwrap();
    let run2 = ask_forge(&mut c, thread, "@Forge two").await;
    let seen = c.until_ended(run2).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");

    let msgs = messages(dir, 1);
    assert!(msgs.iter().all(|m| m["method"] != "thread/resume"));
    find(&msgs, "thread/start");
    let turn = &find(&msgs, "turn/start")["params"];
    assert_eq!(
        turn["input"][0]["text"],
        format!("You: @Forge one\nForge: {reply}\n\n@Forge two")
    );
    let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
    let runtimes: Vec<(&Runtime, &str)> = runs
        .iter()
        .map(|r| (&r.runtime, r.session_id.as_str()))
        .collect();
    assert_eq!(runtimes[1], (&Runtime::Codex, TID));
    assert_eq!(runtimes[0].0, &Runtime::ClaudeCode);
}

/// A stored thread Codex no longer has is started again, once, with the
/// whole chat.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_codex_thread_is_started_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut first = start();
    first.extend(finish("First."));
    scenario(dir, 1, first);
    let fresh = "00000000-0000-7000-8000-000000000002";
    let mut second = vec![
        json!({"expect": "initialize", "as": "init"}),
        json!({"respond": "init", "result": {}}),
        json!({"expect": "initialized"}),
        json!({"expect": "thread/resume", "as": "resume", "match": {"threadId": TID}}),
        json!({"respond": "resume", "error": {"code": -32600, "message": format!("thread not found: {TID}")}}),
        json!({"expect": "thread/start", "as": "start"}),
        json!({"respond": "start", "result": {"thread": {"id": fresh, "cwd": "/work/demo"}, "model": "gpt-test"}}),
        json!({"expect": "turn/start", "as": "turn", "match": {"threadId": fresh}}),
        json!({"respond": "turn", "result": {"turn": {"id": "turn-1", "status": "inProgress"}}}),
    ];
    second.extend(finish("Second."));
    scenario(dir, 2, second);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run1 = ask_forge(&mut c, thread, "@Forge one").await;
    assert_eq!(status_of(&c.until_ended(run1).await), RunStatus::Done);
    let run2 = ask_forge(&mut c, thread, "@Forge two").await;
    let seen = c.until_ended(run2).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");

    let msgs = messages(dir, 2);
    let start = &find(&msgs, "thread/start")["params"];
    assert!(start["developerInstructions"].as_str().is_some());
    let turn = &find(&msgs, "turn/start")["params"];
    assert_eq!(
        turn["input"][0]["text"],
        "You: @Forge one\nForge: First.\n\n@Forge two"
    );
    let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
    assert_eq!(runs[1].session_id, fresh);
}

/// Stopping while Codex waits for an approval cancels it, then interrupts
/// the turn, which Codex ends as interrupted.
#[tokio::test(flavor = "multi_thread")]
async fn stop_cancels_a_pending_approval_then_interrupts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut steps = start();
    steps.extend([
        item("item/started", command("exec-1", "make", "inProgress")),
        json!({"request": "item/commandExecution/requestApproval", "id": 0, "params": approval_params("exec-1", "make"), "reply": {"decision": "cancel"}}),
        json!({"expect": "turn/interrupt", "as": "interrupt", "match": {"threadId": TID, "turnId": "turn-1"}}),
        json!({"respond": "interrupt", "result": {}}),
        notify(
            "turn/completed",
            json!({"threadId": TID, "turn": {"id": "turn-1", "status": "interrupted", "items": []}}),
        ),
    ]);
    let signals = dir.join("signals.log");
    scenario_with(dir, 1, steps, json!({"signal_log": signals}));
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &d.tmp.path().join("repo"), PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge build").await;
    let asked = c.until_asked().await;

    c.call(Request::StopRun { run }).await.unwrap();
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Stopped, "{seen:#?}");
    // Codex honoured the interrupt, so no signals were needed. Give a late
    // one time to land before looking.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        std::fs::read_to_string(&signals).unwrap_or_default(),
        "",
        "the app-server was signalled"
    );
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMsg::Approval { approval, .. }
        if approval.id == asked.id && approval.status == ApprovalStatus::Cancelled))
    );
    assert!(events_of(&seen, run).iter().any(|e| matches!(e,
        Event::ToolResult { id, is_error: true, output } if id == "exec-1" && output == "Stopped.")));
    let msgs = messages(dir, 1);
    let order: Vec<&str> = msgs
        .iter()
        .filter_map(|m| m["method"].as_str().or(m["result"]["decision"].as_str()))
        .collect();
    let cancel = order.iter().position(|m| *m == "cancel").unwrap();
    let interrupt = order.iter().position(|m| *m == "turn/interrupt").unwrap();
    assert!(cancel < interrupt, "{order:?}");
}

/// Codex asks for more than its sandbox: you see what, and only what is
/// inside the thread's folder can be granted. A read-only agent asks to
/// read; its asks to write never reach you.
#[tokio::test(flavor = "multi_thread")]
async fn access_requests_show_what_is_asked_and_stay_in_the_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let d_tmp = tempfile::tempdir().unwrap();
    // As crewd stores it, so paths compare as they would for real.
    let root = std::fs::canonicalize(d_tmp.path()).unwrap().join("repo");
    let inside = format!("{}/gen", root.display());
    let ask = |id: i64, permissions: Value, reply: Value| {
        json!({"request": "item/permissions/requestApproval", "id": id,
               "params": {"threadId": TID, "turnId": "turn-1", "itemId": format!("p{id}"),
                          "cwd": root, "reason": "build output", "permissions": permissions},
               "reply": reply})
    };
    let mut steps = start();
    steps.extend([
        ask(
            0,
            json!({"network": {"enabled": true}, "fileSystem": {"read": [inside, "/"], "write": null}}),
            json!({"permissions": {"network": {"enabled": true}, "fileSystem": {"read": [inside]}}, "scope": "turn"}),
        ),
        ask(
            1,
            json!({"network": null, "fileSystem": {"read": ["/etc"], "write": null}}),
            json!({"permissions": {}, "scope": "turn"}),
        ),
    ]);
    steps.extend(finish("Built."));
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &root, PermissionMode::ReadOnly).await;
    let run = ask_forge(&mut c, thread, "@Forge build").await;

    let asked = c.until_asked().await;
    let ApprovalKind::Permission { tool, .. } = &asked.kind else {
        panic!("{asked:?}")
    };
    assert_eq!(tool, "Permissions");
    c.decide(asked.id, true).await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let texts = system_texts(&seen);
    assert!(
        texts
            .contains(&"Forge wants more access: network, read gen, read / (outside the worktree, not granted) · build output".to_string()),
        "{texts:?}"
    );
    assert!(
        texts.contains(&"Declined access outside the worktree.".to_string()),
        "{texts:?}"
    );
    let pending: Vec<StoredApproval> = c
        .ok(Request::ListApprovals {
            thread: Some(thread),
        })
        .await;
    assert!(pending.is_empty(), "{pending:?}");
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMsg::Approval { approval, .. } if approval.id != asked.id)),
        "{seen:#?}"
    );
}

/// A link inside the folder that points out of it grants nothing, and an
/// ask whose network part would be cut off still shows it first.
#[tokio::test(flavor = "multi_thread")]
async fn access_through_links_is_refused_and_network_shows_first() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let d_tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d_tmp.path()).unwrap().join("repo");
    let long = format!("{}/{}", root.display(), "d".repeat(90));
    let ask = |id: i64, permissions: Value, reply: Value| {
        json!({"request": "item/permissions/requestApproval", "id": id,
               "params": {"threadId": TID, "turnId": "turn-1", "itemId": format!("p{id}"),
                          "cwd": root, "reason": null, "permissions": permissions},
               "reply": reply})
    };
    let mut steps = start();
    steps.extend([
        ask(
            0,
            json!({"fileSystem": {"read": ["escape", "escape/etc"]}}),
            json!({"permissions": {}, "scope": "turn"}),
        ),
        ask(
            1,
            json!({"network": {"enabled": true}, "fileSystem": {"read": ["gen\n", long]}}),
            json!({"permissions": {}, "scope": "turn"}),
        ),
    ]);
    steps.extend(finish("Done."));
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let thread = setup(&mut c, &root, PermissionMode::ReadOnly).await;
    std::os::unix::fs::symlink("/", root.join("escape")).unwrap();
    let run = ask_forge(&mut c, thread, "@Forge build").await;

    // The declined ask comes first, before the one you see.
    let mut seen = c
        .until(|m| {
            matches!(m, ServerMsg::Approval { approval, .. }
                if approval.status == ApprovalStatus::Pending)
        })
        .await;
    let Some(ServerMsg::Approval {
        approval: asked, ..
    }) = seen.last().cloned()
    else {
        unreachable!()
    };
    c.decide(asked.id, false).await;
    seen.extend(c.until_ended(run).await);
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let texts = system_texts(&seen);
    assert!(
        texts.contains(&"Declined access outside the worktree.".to_string()),
        "{texts:?}"
    );
    let shown = texts
        .iter()
        .find(|t| t.starts_with("Forge wants more access: "))
        .unwrap();
    assert!(
        shown.starts_with("Forge wants more access: network, read gen, "),
        "{shown}"
    );
    assert!(!shown.contains('\n'), "{shown}");
    assert!(
        shown.contains("..."),
        "the long path is cut in the middle: {shown}"
    );
    assert!(!shown.ends_with("..."), "the line is never cut: {shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn in_a_folder_of_repos_codex_writes_only_its_thread_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut steps = start();
    steps.extend(finish("Done."));
    scenario(dir, 1, steps);
    let d = Daemon::start(codex_script(dir, 0), None).await;
    let mut c = d.client().await;
    let root = d.tmp.path().join("platform");
    git_repo(&root.join("api"));
    git_repo(&root.join("web"));
    let project = c
        .ok(Request::CreateProject {
            name: "platform".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: String::new(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let channel = c
        .ok(Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        })
        .await;
    let _: crew_core::ids::AgentId = c
        .ok(Request::CreateAgent {
            spec: forge(PermissionMode::EditFiles),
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
    let run = ask_forge(&mut c, thread, "@Forge go").await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");

    let msgs = messages(dir, 1);
    let start = &find(&msgs, "thread/start")["params"];
    let folder = std::fs::canonicalize(&d.home)
        .unwrap()
        .join("worktrees/platform/work");
    assert_eq!(start["cwd"], json!(folder.to_string_lossy()));
    assert_eq!(
        start["config"]["sandbox_workspace_write"]["writable_roots"],
        json!([folder.to_string_lossy()])
    );
    let instructions = start["developerInstructions"].as_str().unwrap();
    assert!(
        instructions.contains(&format!(
            "The original folder {} is there to read; don't change files in it.",
            root.display()
        )),
        "{instructions}"
    );
}
