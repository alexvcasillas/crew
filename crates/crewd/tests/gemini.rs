use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{Event, RunStatus, Spend};
use crew_core::ids::{ChannelId, RunId, ThreadId};
use crew_core::store::{ApprovalKind, Author, StoredApproval, StoredRun};
use crew_proto::{ClientMsg, PROTO_VERSION, Request, ServerMsg, read_frame, write_frame};
use crewd::{ServeOptions, serve};
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(30);
const SIGNED_OUT: &str = "Forge failed: Gemini is signed out. Run `agy login`.";
const CONVERSATION: &str = "42753a8c-ca47-4f7e-981e-e73fc601b6a6";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gemini")
}

/// A fake agy. It logs its arguments to `args.log` (each ends with 0x1e, each call with 0x1f), its
/// environment to `env-<n>`, its settings file to `settings-<n>.json` with its mode in
/// `settings-<n>.mode`, and the folder it was given with `--add-dir` to `add-<n>/`, with each
/// file's mode in `add-<n>.modes`. Then it replays a recorded stream, with the conversation it was
/// given in place of the recorded one: `resume.jsonl` for a prompt with TOOL in it,
/// `blocked.jsonl` for BLOCK, `mcp.jsonl` for MCP, else `hi.jsonl`. With SIGNEDOUT it fails as a
/// signed-out agy does, with UNKNOWN it adds a line Crew doesn't know, and with WAIT it prints the
/// first line and waits to be stopped. `agy usage` prints `usage.txt` and logs its run to
/// `usage.log`.
fn fake_agy(dir: &Path) -> PathBuf {
    let path = dir.join("agy-fake.sh");
    let script = format!(
        r#"#!/bin/sh
d='{dir}'
case "$1" in
  usage) echo "$CREW_RUN_ID" >> "$d/usage.log"; cat '{fixtures}/usage.txt'; exit 0 ;;
esac
n=$(cat "$d/count" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$d/count"
for a in "$@"; do printf '%s\036' "$a" >> "$d/args.log"; done
printf '\037' >> "$d/args.log"
env > "$d/env-$n"
prompt=''; conv=''; settings=''; add=''; stream=''
while [ $# -gt 0 ]; do
  case "$1" in
    -p) prompt=$2; shift ;;
    --input-format) stream=$2; shift ;;
    --conversation) conv=$2; shift ;;
    --settings) settings=$2; shift ;;
    --add-dir) add=$2; shift ;;
  esac
  shift
done
if [ "$stream" = stream-json ]; then
  cat > "$d/stdin-$n"
  prompt=$(cat "$d/stdin-$n")
fi
if [ -n "$settings" ]; then
  cp "$settings" "$d/settings-$n.json"
  stat -f '%Lp' "$settings" > "$d/settings-$n.mode"
fi
if [ -n "$add" ]; then
  cp -R "$add" "$d/add-$n"
  (cd "$add" && find . -type f -exec stat -f '%Lp %N' {{}} \;) > "$d/add-$n.modes"
fi
case "$prompt" in
  *SIGNEDOUT*)
    echo "Error: You are not logged into Antigravity. Run 'agy login'." >&2
    exit 1 ;;
esac
f=hi
case "$prompt" in
  *TOOL*) f=resume ;;
  *BLOCK*) f=blocked ;;
  *MCP*) f=mcp ;;
esac
old=$(head -1 '{fixtures}/'$f.jsonl | sed 's/.*"conversation_id":"\([^"]*\)".*/\1/')
new=${{conv:-$old}}
case "$prompt" in
  *WAIT*)
    head -1 '{fixtures}/'$f.jsonl | sed "s/$old/$new/g"
    while :; do sleep 0.05; done ;;
  *UNKNOWN*) echo '{{"event":"surprise","surprise":{{}}}}' ;;
esac
sed "s/$old/$new/g" '{fixtures}/'$f.jsonl
"#,
        dir = dir.display(),
        fixtures = fixtures().display(),
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn calls(dir: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(dir.join("args.log")).unwrap_or_default();
    let mut calls: Vec<&str> = text.split('\u{1f}').collect();
    calls.pop();
    calls
        .into_iter()
        .map(|call| call.split_terminator('\u{1e}').map(String::from).collect())
        .collect()
}

/// The prompt agy read from stdin on call `n`: one stream-json user message.
fn prompt_of(dir: &Path, n: usize) -> String {
    let text = std::fs::read_to_string(dir.join(format!("stdin-{n}"))).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "one message, one turn");
    let message: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(message["event"], "user");
    assert_eq!(message["message"]["role"], "user");
    message["message"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

fn flags<'a>(call: &'a [String], flag: &str) -> Vec<&'a str> {
    call.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].as_str())
        .collect()
}

fn flag<'a>(call: &'a [String], flag: &str) -> Option<&'a str> {
    flags(call, flag).first().copied()
}

struct Daemon {
    tmp: TempDir,
    home: PathBuf,
}

impl Daemon {
    async fn start(crew_mcp: Option<PathBuf>) -> Daemon {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let agy = fake_agy(tmp.path());
        let path = home.clone();
        tokio::spawn(async move {
            let opts = ServeOptions {
                no_title_runs: true,
                max_runs: 4,
                claude_bin: Some(PathBuf::from("/nonexistent/claude")),
                codex_bin: Some(PathBuf::from("/nonexistent/codex")),
                grok_bin: Some(PathBuf::from("/nonexistent/grok")),
                agy_bin: Some(agy),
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

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    fn scratch_files(&self, prefix: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(dirs) = std::fs::read_dir(self.home.join("tmp")) else {
            return found;
        };
        for dir in dirs.flatten() {
            for file in std::fs::read_dir(dir.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                if file.file_name().to_string_lossy().starts_with(prefix) {
                    found.push(file.path());
                }
            }
        }
        found
    }

    /// A run's folder goes as its task ends, just after its status.
    async fn run_folders_gone(&self) {
        timeout(WAIT, async {
            while !self.scratch_files("agy-").is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the run's folder is removed");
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

    async fn until_working(&mut self) -> RunId {
        let seen = self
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
        match seen.last() {
            Some(ServerMsg::RunStatus { run, .. }) => *run,
            _ => unreachable!(),
        }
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

    async fn runs(&mut self, thread: ThreadId) -> Vec<StoredRun> {
        let runs: Vec<StoredRun> = self.ok(Request::ListRuns { status: None }).await;
        runs.into_iter().filter(|r| r.thread == thread).collect()
    }
}

/// The frontmatter and body of the agent file the `n`th call was given.
fn agent_file(dir: &Path, n: usize) -> (Value, String) {
    let text =
        std::fs::read_to_string(dir.join(format!("add-{n}/.agents/agents/crew-run.md"))).unwrap();
    let rest = text.strip_prefix("---\n").unwrap();
    let (front, body) = rest.split_once("\n---\n").unwrap();
    (serde_json::from_str(front).unwrap(), body.to_string())
}

fn spec(name: &str, runtime: Runtime, mode: PermissionMode) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: "Builds things".into(),
        runtime,
        model: "gemini-4-hydrogen-low".into(),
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

/// Forge on Gemini in `mode`, and Scout on Claude to hand off to. The client subscribes.
async fn setup(d: &Daemon, c: &mut Client, mode: PermissionMode) -> ThreadId {
    let root = d.dir().join("repo");
    git_repo(&root);
    let project: crew_core::ids::ProjectId = c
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
    for spec in [
        spec("Forge", Runtime::Gemini, mode),
        spec("Scout", Runtime::ClaudeCode, PermissionMode::ReadOnly),
    ] {
        let _: crew_core::ids::AgentId = c.ok(Request::CreateAgent { spec }).await;
    }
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

fn texts(seen: &[ServerMsg], system: bool) -> Vec<String> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMsg::Message { message, .. }
                if (message.author == Author::System) == system
                    && message.author != Author::You =>
            {
                Some(message.body.clone())
            }
            _ => None,
        })
        .collect()
}

async fn ask(c: &mut Client, thread: ThreadId, body: &str) -> (RunId, Vec<ServerMsg>) {
    c.post(thread, body).await;
    let run = c.until_working().await;
    (run, c.until_ended(run).await)
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_run_reads_events() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (run, seen) = ask(&mut c, thread, "@Forge TOOL list the files").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let events = events_of(&seen, run);
    assert!(events.iter().any(|e| matches!(e,
        Event::ToolCall { name, target, .. } if name == "Bash" && target.as_deref() == Some("ls -la"))));
    assert!(events.iter().any(|e| matches!(e,
        Event::ToolResult { is_error: false, output, .. } if output.contains("a.txt"))));
    let spend = events.iter().find_map(|e| match e {
        Event::Spend { spend } => Some(*spend),
        _ => None,
    });
    assert_eq!(
        spend,
        Some(Spend {
            input_tokens: 4861,
            output_tokens: 222,
            cache_read_tokens: 15964,
            ..Spend::default()
        })
    );
    let said = texts(&seen, false);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("The workspace contains:"), "{said:?}");
    assert_eq!(c.runs(thread).await[0].runtime, Runtime::Gemini);
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_records_conversation_id() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hello there").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert_eq!(c.runs(thread).await[0].session_id, CONVERSATION);
    let (_, seen) = ask(&mut c, thread, "@Forge and again").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");

    let calls = calls(d.dir());
    assert_eq!(calls.len(), 2);
    let first = &calls[0];
    assert!(flag(first, "--conversation").is_none());
    assert_eq!(flag(first, "--model"), Some("gemini-4-hydrogen-low"));
    assert_eq!(flag(first, "--output-format"), Some("stream-json"));
    assert!(
        first.iter().any(|a| a == "--no-server"),
        "never joins a shared agy server the user runs"
    );
    assert_eq!(flag(first, "--input-format"), Some("stream-json"));
    assert!(flag(first, "-p").is_none(), "the prompt isn't in argv");
    assert!(!first.iter().any(|a| a.contains("hello there")));
    assert!(prompt_of(d.dir(), 1).contains("hello there"));
    assert_eq!(flag(&calls[1], "--conversation"), Some(CONVERSATION));
    assert!(prompt_of(d.dir(), 2).contains("and again"));
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_takes_a_prompt_longer_than_argv_can() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let long = "x".repeat(1_200_000);
    let (_, seen) = ask(&mut c, thread, &format!("@Forge {long}")).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(prompt_of(d.dir(), 1).contains(&long));
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_unknown_event_is_skipped() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (run, seen) = ask(&mut c, thread, "@Forge UNKNOWN").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(
        !events_of(&seen, run)
            .iter()
            .any(|e| matches!(e, Event::Raw { .. }))
    );
    assert_eq!(texts(&seen, false), ["hi"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_signed_out_fails_clearly() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge SIGNEDOUT").await;
    assert_eq!(status_of(&seen), RunStatus::Failed);
    assert!(
        texts(&seen, true).contains(&SIGNED_OUT.to_string()),
        "{:?}",
        texts(&seen, true)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_settings_file_is_removed() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    assert_eq!(
        std::fs::read_to_string(d.dir().join("settings-1.mode"))
            .unwrap()
            .trim(),
        "600"
    );
    d.run_folders_gone().await;

    c.post(thread, "@Forge WAIT").await;
    let run = c.until_working().await;
    timeout(WAIT, async {
        while !d.dir().join("settings-2.json").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(d.scratch_files("agy-").len(), 1);
    c.call(Request::StopRun { run }).await.unwrap();
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Stopped);
    d.run_folders_gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_gets_crew_mcp_privately() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (run, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let call = &calls(d.dir())[0];
    assert!(flag(call, "--add-dir").unwrap().contains("/agy-"));
    assert_eq!(flag(call, "--agent"), Some("crew-run"));
    assert!(!call.iter().any(|a| a.contains("/bin/echo")), "{call:?}");
    let (front, body) = agent_file(d.dir(), 1);
    let server = &front["mcpServers"][0];
    assert_eq!(server["name"], "crew_run");
    assert_eq!(server["command"], "/bin/echo");
    assert_eq!(server["args"][1], run.to_string());
    assert!(server["env"]["CREW_HOME"].is_string());
    assert!(server.get("type").is_none());
    assert!(body.contains("You are Forge, Builds things"), "{body}");
    let modes = std::fs::read_to_string(d.dir().join("add-1.modes")).unwrap();
    assert!(modes.lines().count() >= 2, "{modes}");
    assert!(modes.lines().all(|l| l.starts_with("600 ")), "{modes}");
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(d.dir().join("settings-1.json")).unwrap())
            .unwrap();
    assert_eq!(
        settings["permissions"]["allow"],
        serde_json::json!(["mcp(crew_run/*)"])
    );
    d.run_folders_gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_modes_map() {
    for (mode, want) in [
        (PermissionMode::ReadOnly, "plan"),
        (PermissionMode::EditFiles, "accept-edits"),
        (PermissionMode::Auto, "auto"),
    ] {
        let d = Daemon::start(None).await;
        let mut c = d.client().await;
        let thread = setup(&d, &mut c, mode.clone()).await;
        let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
        assert_eq!(status_of(&seen), RunStatus::Done);
        assert_eq!(flag(&calls(d.dir())[0], "--mode"), Some(want), "{mode:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_refused_call_is_a_blocked_call() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    c.post(thread, "@Forge BLOCK list the files").await;
    let mut seen = c
        .until(|m| {
            matches!(m, ServerMsg::Approval { approval, .. }
                if matches!(approval.kind, ApprovalKind::Blocked { .. }))
        })
        .await;
    let Some(ServerMsg::Approval { approval, .. }) = seen.last() else {
        unreachable!()
    };
    let approval: StoredApproval = approval.clone();
    let ApprovalKind::Blocked { tool, input, .. } = &approval.kind else {
        unreachable!()
    };
    assert_eq!(tool, "Bash");
    assert_eq!(input["command"], "ls -la");
    seen.extend(c.until_ended(approval.run).await);
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(
        texts(&seen, true).contains(&"Gemini stopped Forge to ask first: ls -la".to_string()),
        "{:?}",
        texts(&seen, true)
    );
    let decided = c
        .call(Request::Decide {
            approval: approval.id,
            approve: true,
            brief: None,
        })
        .await;
    assert_eq!(decided, Err(crew_core::gemini::CANT_APPROVE.to_string()));
    assert_eq!(calls(d.dir()).len(), 1, "no retry");

    c.call(Request::AskAnotherWay {
        approval: approval.id,
    })
    .await
    .unwrap();
    let text = "@Forge Gemini stopped `ls -la` (Needs approval). Find another way to do this.";
    c.until(|m| matches!(m, ServerMsg::Message { message, .. } if message.body == text))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_handoff_and_report_work() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (run, seen) = ask(&mut c, thread, "@Forge MCP").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(events_of(&seen, run).iter().any(|e| matches!(e,
        Event::ToolCall { name, .. } if name == "mcp__crew_run__ping")));

    c.post(thread, "@Forge WAIT").await;
    let run = c.until_working().await;
    let answer = c
        .call(Request::Handoff {
            run,
            agent: "Scout".into(),
            brief: "Look at the diff.".into(),
        })
        .await;
    assert!(answer.is_ok(), "{answer:?}");
    c.call(Request::StopRun { run }).await.unwrap();
    c.until_ended(run).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_lean_settings() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    let first = &calls(d.dir())[0];
    assert!(first.iter().any(|a| a == "--disable-slash-commands"));
    assert_eq!(flag(first, "--agent"), Some("crew-run"));
    let (front, _) = agent_file(d.dir(), 1);
    assert_eq!(front["mainAgent"], true);
    assert_eq!(front["inheritCustomizations"], false);
    let tools: Vec<&str> = front["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    assert!(tools.contains(&"run_command") && tools.contains(&"view_file"));
    for gone in [
        "generate_image",
        "browser_subagent",
        "open_browser_url",
        "schedule",
    ] {
        assert!(!tools.contains(&gone), "{gone}");
    }

    // A picked skill comes in the run's folder, for agy's own setup, which loads it.

    let skill = d.dir().join("skills/tidy");
    std::fs::create_dir_all(skill.join("scripts")).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: tidy\ndescription: t\n---\nTidy up.\n",
    )
    .unwrap();
    std::fs::write(skill.join("scripts/run.sh"), "echo tidy\n").unwrap();
    c.call(Request::PostMessage {
        thread,
        body: "@Forge the readme".into(),
        skill: Some(crew_proto::SkillRef {
            runtime: Runtime::Gemini,
            name: "tidy".into(),
            path: skill.join("SKILL.md").to_string_lossy().into_owned(),
            agent: None,
        }),
        model_override: None,
        attachments: vec![],
    })
    .await
    .unwrap();
    let run = c.until_working().await;
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let second = &calls(d.dir())[1];
    assert!(!second.iter().any(|a| a == "--disable-slash-commands"));
    assert!(flag(second, "--agent").is_none());
    assert!(
        d.dir()
            .join("add-2/.agents/plugins/crew/rules/AGENTS.md")
            .exists()
    );
    assert!(prompt_of(d.dir(), 2).starts_with("/tidy "));
    let copied = d.dir().join("add-2/.agents/skills/tidy");
    assert_eq!(
        std::fs::read_to_string(copied.join("scripts/run.sh")).unwrap(),
        "echo tidy\n"
    );
    assert!(copied.join("SKILL.md").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_run_spend_counts_in_usage() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    let usage: Vec<crew_proto::RuntimeUsage> = c.ok(Request::UsageSince { since_ms: 0 }).await;
    let gemini: Vec<_> = usage
        .iter()
        .filter(|u| u.runtime == Runtime::Gemini)
        .collect();
    assert_eq!(gemini.len(), 1, "{usage:?}");
    assert_eq!(gemini[0].runs, 1);
    assert_eq!(gemini[0].spend.input_tokens, 9909);
    assert_eq!(gemini[0].spend.output_tokens, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_usage_limit_parses() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    let limits = timeout(WAIT, async {
        loop {
            let all: Vec<crew_proto::RuntimeLimits> = c.ok(Request::PlanLimits).await;
            if let Some(l) = all.into_iter().find(|l| l.runtime == Runtime::Gemini) {
                return l;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Gemini's limits");
    assert_eq!(
        limits.windows,
        [crew_core::event::PlanWindow {
            minutes: 10080,
            used_percent: 2,
            resets_at_ms: Some(1_798_101_775_000),
        }]
    );
    let asked = std::fs::read_to_string(d.dir().join("usage.log")).unwrap();
    assert_eq!(asked.lines().count(), 1, "once, as the run ended");
    // Another run soon after doesn't ask again.
    ask(&mut c, thread, "@Forge hi").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let asked = std::fs::read_to_string(d.dir().join("usage.log")).unwrap();
    assert_eq!(asked.lines().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_limits_include_gemini_weekly() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    let gemini = timeout(WAIT, async {
        loop {
            let view: crew_proto::UsageLimitsView = c.ok(Request::UsageLimits).await;
            if let Some(p) = view
                .providers
                .into_iter()
                .find(|p| p.tool == crew_core::usage::Tool::Gemini && !p.windows.is_empty())
            {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Gemini in Plan limits");
    assert_eq!(gemini.source, crew_core::usage::LimitSource::Runs);
    assert_eq!(gemini.windows[0].id, "weekly");
    assert_eq!(gemini.windows[0].used_percent, 2.0);
    assert_eq!(gemini.windows[0].resets_at_ms, Some(1_798_101_775_000));
}

/// An open Usage tab learns Gemini's limits from the event, without asking again.
#[tokio::test(flavor = "multi_thread")]
async fn gemini_limits_reach_an_open_usage_tab() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    // As the app does: global notices reach it.
    c.call(Request::SubscribeAll).await.unwrap();
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    let seen = c
        .until(|m| {
            matches!(m, ServerMsg::UsageLimitsChanged { limits } if limits.providers.iter().any(|p|
                p.tool == crew_core::usage::Tool::Gemini && !p.windows.is_empty()))
        })
        .await;
    let Some(ServerMsg::UsageLimitsChanged { limits }) = seen.last() else {
        unreachable!()
    };
    let gemini = limits
        .providers
        .iter()
        .find(|p| p.tool == crew_core::usage::Tool::Gemini)
        .unwrap();
    assert_eq!(gemini.windows[0].id, "weekly");
    assert_eq!(gemini.windows[0].used_percent, 2.0);
}

/// A conversation a skill began runs on agy's own setup, and resuming it keeps that setup, not
/// `--agent`. So the next turn brings Crew's plugin too, or it would have no Crew tools.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_after_a_skill_still_has_crews_tools() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let skill = d.dir().join("skills/tidy");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: tidy\ndescription: t\n---\nTidy up.\n",
    )
    .unwrap();
    c.call(Request::PostMessage {
        thread,
        body: "@Forge the readme".into(),
        skill: Some(crew_proto::SkillRef {
            runtime: Runtime::Gemini,
            name: "tidy".into(),
            path: skill.join("SKILL.md").to_string_lossy().into_owned(),
            agent: None,
        }),
        model_override: None,
        attachments: vec![],
    })
    .await
    .unwrap();
    let run = c.until_working().await;
    assert_eq!(status_of(&c.until_ended(run).await), RunStatus::Done);
    let (_, seen) = ask(&mut c, thread, "@Forge hand this to Scout").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let resumed = &calls(d.dir())[1];
    assert_eq!(flag(resumed, "--conversation"), Some(CONVERSATION));
    let plugin = d.dir().join("add-2/.agents/plugins/crew");
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(plugin.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(config["mcpServers"]["run"]["command"], "/bin/echo");
    assert!(
        std::fs::read_to_string(plugin.join("rules/AGENTS.md"))
            .unwrap()
            .contains("You are Forge")
    );
    // A conversation Crew's agent began still has it.
    assert_eq!(flag(resumed, "--agent"), Some("crew-run"));
    assert!(d.dir().join("add-2/.agents/agents/crew-run.md").exists());
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(d.dir().join("settings-2.json")).unwrap())
            .unwrap();
    assert_eq!(
        settings["permissions"]["allow"],
        serde_json::json!(["mcp(crew_run/*)"])
    );
    d.run_folders_gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn block_denies_matching_commands() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let projects: Vec<crew_core::store::StoredProject> = c.ok(Request::ListProjects).await;
    let agents: Vec<crew_core::store::StoredAgent> = c
        .ok(Request::ListAgents {
            include_deleted: false,
        })
        .await;
    let forge = agents.iter().find(|a| a.spec.name == "Forge").unwrap().id;
    let check = crew_core::checks::Check {
        id: "tests".into(),
        name: "Tests".into(),
        kind: crew_core::checks::CheckKind::Tests,
        command: vec!["pnpm".into(), "run".into(), "test".into()],
        package: None,
        runner: None,
        report_flags: Vec::new(),
        reading: crew_core::checks::Reading::Basic,
        allow_filter: false,
        timeout_secs: 600,
        cache: true,
        on: true,
    };
    c.call(Request::SetProjectChecks {
        project: projects[0].id,
        checks: Some(vec![check]),
    })
    .await
    .unwrap();
    c.call(Request::SetAgentChecks {
        agent: forge,
        checks: crew_core::checks::AgentChecks {
            shell: crew_core::checks::ShellChecks::Block,
            ..Default::default()
        },
    })
    .await
    .unwrap();
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(d.dir().join("settings-1.json")).unwrap())
            .unwrap();
    assert_eq!(
        settings["permissions"]["deny"],
        serde_json::json!(["command(pnpm run test)", "command(pnpm test)"])
    );
    let (front, body) = agent_file(d.dir(), 1);
    assert_eq!(front["mcpServers"][0]["timeoutSeconds"], 630, "{front}");
    assert_eq!(
        body.matches("Use crew_run's run_tests, crew_run's run_build and crew_run's run_check for tests, builds and lint, not the shell; crew_run's view_image for screenshots.")
            .count(),
        1,
        "{body}"
    );
}
