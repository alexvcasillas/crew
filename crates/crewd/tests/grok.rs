use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{ChannelId, RunId, ThreadId};
use crew_core::store::{ApprovalKind, Author, StoredApproval, StoredRun};
use crew_proto::{ClientMsg, PROTO_VERSION, Request, ServerMsg, read_frame, write_frame};
use crewd::{ServeOptions, serve};
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(30);
const SIGNED_OUT: &str = "Forge failed: Grok is signed out. Run `grok login`.";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grok")
}

/// A fake grok. It logs its arguments to `args.log` (each ends with 0x1e, each call with 0x1f),
/// copies its prompt file to `prompt-<n>.txt` and its agent file, with its mode, to
/// `agent-<n>.md` and `agent-<n>.mode`, and its environment to `env-<n>`. Then it replays a
/// recorded stream with its session id swapped for the one it was given: `tool.jsonl` for a
/// prompt with TOOL in it, `blocked.jsonl` for BLOCK, else `hi.jsonl`. With SIGNEDOUT it fails as
/// a signed-out grok does, and with NOBALANCE as grok did with its weekly limit used (recorded
/// in `no_balance.stderr`); with WAIT it prints the first line and waits to be stopped.
fn fake_grok(dir: &Path) -> PathBuf {
    let path = dir.join("grok-fake.sh");
    let script = format!(
        r#"#!/bin/sh
d='{dir}'
n=$(cat "$d/count" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$d/count"
for a in "$@"; do printf '%s\036' "$a" >> "$d/args.log"; done
printf '\037' >> "$d/args.log"
env > "$d/env-$n"
sid=''; prompt=''; agent=''; resumed=''
: > "$d/allows-$n"; : > "$d/denies-$n"
while [ $# -gt 0 ]; do
  case "$1" in
    -s) sid=$2; shift ;;
    -r) sid=$2; resumed=1; shift ;;
    --allow) r=${{2#Bash(}}; [ "$r" != "$2" ] && echo "${{r%)}}" >> "$d/allows-$n"; shift ;;
    --deny) r=${{2#Bash(}}; [ "$r" != "$2" ] && echo "${{r%)}}" >> "$d/denies-$n"; shift ;;
    --prompt-file) prompt=$2; shift ;;
    --agent) agent=$2; shift ;;
  esac
  shift
done
[ -n "$prompt" ] && cp "$prompt" "$d/prompt-$n.txt"
if [ -n "$agent" ]; then
  cp "$agent" "$d/agent-$n.md"
  stat -f '%Lp' "$agent" > "$d/agent-$n.mode"
fi
text=$(cat "$prompt" 2>/dev/null)
case "$text" in
  *SIGNEDOUT*)
    echo '{{"type":"system","subtype":"init","session_id":"","model":"grok-4.7"}}'
    echo "Error: Not signed in. To authenticate without a browser, run:" >&2
    echo "  grok login --device-code" >&2
    exit 1 ;;
  *NOBALANCE*)
    head -1 '{fixtures}/hi.jsonl'
    cat '{fixtures}/no_balance.stderr' >&2
    exit 1 ;;
  *LOCALONLY*)
    head -1 '{fixtures}/hi.jsonl'
    echo '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Unknown command: /x"}}]}}}}'
    echo '{{"type":"result","subtype":"success","is_error":false,"result":"Unknown command: /x","num_turns":0,"usage":{{"input_tokens":0,"output_tokens":0}}}}'
    exit 0 ;;
esac
f=hi
case "$text" in
  *TOOL*) f=tool ;;
  *BLOCK1*) f=blocked; echo 'chmod 600 c.txt' > "$d/blocked" ;;
  *BLOCKLS*) f=blocked; echo 'ls a.txt && chmod 600 c.txt' > "$d/blocked" ;;
  *BLOCK*) f=blocked; echo 'cp a.txt b.txt && ls -la a.txt b.txt' > "$d/blocked" ;;
esac
case "$text" in
  *WIDER*) echo " --json" > "$d/extra" ;;
  *SNEAK*) echo " '' d.txt e.txt" > "$d/extra" ;;
esac
# An agent that sources a script it wrote.
case "$text" in
  *SOURCE*)
    if python3 -I '{rules}' 'source setup.sh' "$d/allows-$n" "$d/denies-$n"; then
      echo ran > "$d/verdict-$n"
    else
      echo refused > "$d/verdict-$n"
    fi ;;
esac
# A retry of the blocked call: the agent runs it again, with any extra words, under the rules
# it was given, matched the way Grok matches them.
if [ -n "$resumed" ] && [ -e "$d/blocked" ]; then
  f=blocked
  cmd="$(cat "$d/blocked")$(cat "$d/extra" 2>/dev/null)"
  if python3 -I '{rules}' "$cmd" "$d/allows-$n" "$d/denies-$n"; then
    f=hi; echo ran > "$d/verdict-$n"
  else
    echo refused > "$d/verdict-$n"
  fi
fi
blocked=$(sed 's/&/\\&/g' "$d/blocked" 2>/dev/null)
old=$(head -1 '{fixtures}/'$f.jsonl | sed 's/.*"session_id":"\([^"]*\)".*/\1/')
case "$text" in
  *WAIT*)
    head -1 '{fixtures}/'$f.jsonl | sed "s/$old/$sid/g"
    while :; do sleep 0.05; done ;;
esac
sed -e "s/$old/$sid/g" -e "s/cp a.txt b.txt && ls -la a.txt b.txt/$blocked/g" '{fixtures}/'$f.jsonl
"#,
        dir = dir.display(),
        fixtures = fixtures().display(),
        rules = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fake/grok_rules.py")
            .display(),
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
        let grok = fake_grok(tmp.path());
        let path = home.clone();
        tokio::spawn(async move {
            let opts = ServeOptions {
                no_title_runs: true,
                max_runs: 4,
                claude_bin: Some(PathBuf::from("/nonexistent/claude")),
                codex_bin: Some(PathBuf::from("/nonexistent/codex")),
                grok_bin: Some(grok),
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

fn spec(name: &str, runtime: Runtime, mode: PermissionMode) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: "Builds things".into(),
        runtime,
        model: "grok-4.7-build-fast".into(),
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

/// Forge on Grok in `mode`, and Scout on Claude to hand off to. The client subscribes.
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
        spec("Forge", Runtime::Grok, mode),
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

async fn grok_limits(c: &mut Client) -> crew_core::usage::ProviderLimits {
    let view: crew_proto::UsageLimitsView = c.ok(Request::UsageLimits).await;
    view.providers
        .into_iter()
        .find(|p| p.tool == crew_core::usage::Tool::Grok)
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_402_says_groks_limit_is_used_until_a_run_works() {
    use crew_core::usage::LimitProblem;
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    assert_eq!(grok_limits(&mut c).await.problem, None);
    let (_, seen) = ask(&mut c, thread, "@Forge NOBALANCE").await;
    assert_eq!(status_of(&seen), RunStatus::Failed, "{seen:#?}");
    let said = texts(&seen, true).join("\n");
    assert!(said.contains("Grok's usage limit is used up"), "{said}");
    assert!(!said.contains("Internal error"), "{said}");
    assert_eq!(
        grok_limits(&mut c).await.problem,
        Some(LimitProblem::UsedUp)
    );
    // Grok answers some prompts itself, without xAI: that says nothing about the limit.
    let (_, seen) = ask(&mut c, thread, "@Forge LOCALONLY").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert_eq!(
        grok_limits(&mut c).await.problem,
        Some(LimitProblem::UsedUp)
    );
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert_eq!(grok_limits(&mut c).await.problem, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_run_reads_like_claude() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (run, seen) = ask(&mut c, thread, "@Forge TOOL list the files").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let events = events_of(&seen, run);
    assert!(events.iter().any(
        |e| matches!(e, Event::SessionStarted { model, .. } if model == "grok-4.7-build-fast")
    ));
    assert!(events.iter().any(|e| matches!(e,
        Event::ToolCall { name, target, .. } if name == "LS" && target.is_none())));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolResult { is_error: false, output, .. } if output.contains("a.txt")))
    );
    assert!(
        events.iter().any(|e| matches!(e,
        Event::Spend { spend } if spend.input_tokens == 14248 && spend.cost_micros == Some(31192)))
    );
    assert_eq!(
        texts(&seen, false),
        ["This directory contains one file:\n\n- `a.txt`"]
    );
    let stored = &c.runs(thread).await[0];
    assert_eq!(stored.runtime, Runtime::Grok);
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_argv_new_and_resume() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hello there").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let (_, seen) = ask(&mut c, thread, "@Forge and again").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");

    let calls = calls(d.dir());
    assert_eq!(calls.len(), 2);
    let first = &calls[0];
    let session = flag(first, "-s").expect("a new session");
    assert!(uuid::Uuid::parse_str(session).is_ok());
    assert!(flag(first, "-r").is_none());
    assert_eq!(flag(first, "-m"), Some("grok-4.7-build-fast"));
    assert_eq!(
        flag(first, "--output-format"),
        Some("streaming-messages-json")
    );
    assert_eq!(flag(first, "--permission-mode"), Some("acceptEdits"));
    assert!(
        flag(first, "--rules")
            .unwrap()
            .contains("You are Forge, Builds things")
    );
    assert!(
        !first.iter().any(|a| a.contains("hello there")),
        "{first:?}"
    );
    let prompt = std::fs::read_to_string(d.dir().join("prompt-1.txt")).unwrap();
    assert!(prompt.contains("hello there"));

    let second = &calls[1];
    assert_eq!(flag(second, "-r"), Some(session));
    assert!(flag(second, "-s").is_none());
    let runs = c.runs(thread).await;
    assert!(runs.iter().all(|r| r.session_id == session), "{runs:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_prompt_file_is_removed() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    assert!(d.dir().join("prompt-1.txt").exists());
    assert!(d.scratch_files("grok-").is_empty());

    c.post(thread, "@Forge WAIT").await;
    let run = c.until_working().await;
    timeout(WAIT, async {
        while !d.dir().join("prompt-2.txt").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(d.scratch_files("grok-prompt-").len(), 1);
    c.call(Request::StopRun { run }).await.unwrap();
    let seen = c.until_ended(run).await;
    assert_eq!(status_of(&seen), RunStatus::Stopped);
    assert!(d.scratch_files("grok-").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_failed_run_shows_why() {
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
    // Grok never made that session, so the next message starts a new one.
    ask(&mut c, thread, "@Forge hi").await;
    let calls = calls(d.dir());
    assert!(flag(&calls[1], "-s").is_some(), "{:?}", calls[1]);
    assert!(flag(&calls[1], "-r").is_none(), "{:?}", calls[1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_gets_crew_mcp_in_a_private_file() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (run, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let call = &calls(d.dir())[0];
    assert!(flag(call, "--agent").unwrap().contains("grok-agent-"));
    assert!(!call.iter().any(|a| a.contains("/bin/echo")), "{call:?}");
    assert!(flags(call, "--allow").contains(&"MCPTool(crew_run__*)"));
    assert_eq!(
        std::fs::read_to_string(d.dir().join("agent-1.mode"))
            .unwrap()
            .trim(),
        "600"
    );
    let text = std::fs::read_to_string(d.dir().join("agent-1.md")).unwrap();
    let front: Value = serde_json::from_str(text.trim().trim_matches('-').trim()).unwrap();
    let server = &front["mcpServers"][0];
    assert_eq!(server["name"], "crew_run");
    assert_eq!(server["command"], "/bin/echo");
    assert_eq!(server["args"][1], run.to_string());
    assert!(server["env"]["CREW_HOME"].is_string());
    assert!(d.scratch_files("grok-").is_empty(), "gone after the run");
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_block_denies_short_forms_and_waits_for_checks() {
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
    let denies = std::fs::read_to_string(d.dir().join("denies-1")).unwrap();
    assert!(denies.lines().any(|l| l == "pnpm run test*"), "{denies}");
    assert!(denies.lines().any(|l| l == "pnpm test*"), "{denies}");
    let text = std::fs::read_to_string(d.dir().join("agent-1.md")).unwrap();
    let front: Value = serde_json::from_str(text.trim().trim_matches('-').trim()).unwrap();
    assert_eq!(front["mcpServers"][0]["tool_timeout_sec"], 630, "{front}");
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_permission_modes_map() {
    for (mode, want, auto_off) in [
        (PermissionMode::ReadOnly, "plan", true),
        (PermissionMode::EditFiles, "acceptEdits", true),
        (PermissionMode::Auto, "auto", false),
    ] {
        let d = Daemon::start(None).await;
        let mut c = d.client().await;
        let thread = setup(&d, &mut c, mode.clone()).await;
        let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
        assert_eq!(status_of(&seen), RunStatus::Done);
        assert_eq!(flag(&calls(d.dir())[0], "--permission-mode"), Some(want));
        let env = std::fs::read_to_string(d.dir().join("env-1")).unwrap();
        assert_eq!(
            env.lines().any(|l| l == "GROK_AUTO_PERMISSION_MODE=0"),
            auto_off,
            "{mode:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_refused_call_is_a_blocked_call() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    c.post(thread, "@Forge BLOCK1 lock it").await;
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
    assert_eq!(input["command"], "chmod 600 c.txt");
    seen.extend(c.until_ended(approval.run).await);
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    assert!(
        texts(&seen, true)
            .contains(&"Grok stopped Forge to ask first: chmod 600 c.txt".to_string()),
        "{:?}",
        texts(&seen, true)
    );

    c.call(Request::Decide {
        approval: approval.id,
        approve: true,
        brief: None,
    })
    .await
    .unwrap();
    let retry = c.until_working().await;
    let seen = c.until_ended(retry).await;
    assert_eq!(status_of(&seen), RunStatus::Done, "{seen:#?}");
    let calls = calls(d.dir());
    let session = flag(&calls[0], "-s").unwrap();
    assert_eq!(flag(&calls[1], "-r"), Some(session));
    assert_eq!(flags(&calls[1], "--allow"), ["Bash(chmod 600 c.txt)"]);
    let denies = flags(&calls[1], "--deny");
    assert!(denies.contains(&"Bash(chmod 600 c.txt?*)"), "{denies:?}");
    assert_eq!(verdict(&d, 2), "ran");
    let prompt = std::fs::read_to_string(d.dir().join("prompt-2.txt")).unwrap();
    assert!(prompt.contains("chmod 600 c.txt"), "{prompt}");
}

fn verdict(d: &Daemon, n: usize) -> String {
    std::fs::read_to_string(d.dir().join(format!("verdict-{n}")))
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Blocks, then allows and retries when Crew lets it. The fake's agent runs the blocked command
/// again, with ` --json` after it for WIDER and ` '' d.txt e.txt` for SNEAK.
async fn block_and_retry(d: &Daemon, text: &str) -> Result<(), String> {
    let mut c = d.client().await;
    let thread = setup(d, &mut c, PermissionMode::EditFiles).await;
    c.post(thread, text).await;
    let seen = c
        .until(|m| {
            matches!(m, ServerMsg::Approval { approval, .. }
                if matches!(approval.kind, ApprovalKind::Blocked { .. }))
        })
        .await;
    let Some(ServerMsg::Approval { approval, .. }) = seen.last() else {
        unreachable!()
    };
    let approval: StoredApproval = approval.clone();
    c.until_ended(approval.run).await;
    c.call(Request::Decide {
        approval: approval.id,
        approve: true,
        brief: None,
    })
    .await?;
    let retry = c.until_working().await;
    c.until_ended(retry).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_retry_refuses_a_longer_command() {
    let d = Daemon::start(None).await;
    block_and_retry(&d, "@Forge BLOCK1 WIDER").await.unwrap();
    assert_eq!(verdict(&d, 2), "refused");
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_retry_refuses_quoted_extra_words() {
    let d = Daemon::start(None).await;
    block_and_retry(&d, "@Forge BLOCK1 SNEAK").await.unwrap();
    assert_eq!(verdict(&d, 2), "refused");
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_offers_no_retry_for_a_chain() {
    let d = Daemon::start(None).await;
    let decided = block_and_retry(&d, "@Forge BLOCKLS SNEAK").await;
    assert_ne!(verdict(&d, 2), "ran");
    assert_eq!(
        decided,
        Err(crew_core::grok::CANT_APPROVE_CHAIN.to_string())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_never_sources_a_script() {
    for mode in [
        PermissionMode::EditFiles,
        PermissionMode::Auto,
        PermissionMode::ReadOnly,
    ] {
        let d = Daemon::start(None).await;
        let mut c = d.client().await;
        let thread = setup(&d, &mut c, mode.clone()).await;
        ask(&mut c, thread, "@Forge SOURCE").await;
        assert_eq!(verdict(&d, 1), "refused", "{mode:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_handoff_works() {
    let d = Daemon::start(Some(PathBuf::from("/bin/echo"))).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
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
async fn grok_run_spend_counts_in_usage() {
    let d = Daemon::start(None).await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c, PermissionMode::EditFiles).await;
    let (_, seen) = ask(&mut c, thread, "@Forge hi").await;
    assert_eq!(status_of(&seen), RunStatus::Done);
    let usage: Vec<crew_proto::RuntimeUsage> = c.ok(Request::UsageSince { since_ms: 0 }).await;
    let grok: Vec<_> = usage
        .iter()
        .filter(|u| u.runtime == Runtime::Grok)
        .collect();
    assert_eq!(grok.len(), 1, "{usage:?}");
    assert_eq!(grok[0].runs, 1);
    assert_eq!(grok[0].spend.input_tokens, 22293);
    assert_eq!(grok[0].spend.output_tokens, 26);
    assert_eq!(grok[0].spend.cache_read_tokens, 1536);
    assert_eq!(grok[0].spend.cost_micros, Some(30947));
}
