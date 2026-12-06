//! Saving tokens: what a run spent is kept, a session gone cold is left
//! for a new one, a new session gets a shortened thread, and agents are
//! asked for short replies. Each only when turned on.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{RunStatus, Spend};
use crew_core::ids::{ChannelId, ProjectId, ThreadId};
use crew_core::store::StoredRun;
use crew_proto::{
    ClientMsg, Limits, PROTO_VERSION, Request, RuntimeUsage, Saving, ServerMsg, read_frame,
    write_frame,
};
use crewd::{ServeOptions, serve};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);

/// A fake claude. It logs its arguments to `args.log` (each argument ends
/// with byte 0x1e, each call with 0x1f), reports a context of 90,000
/// tokens, or of 900 when its prompt has `SMALL` in it, and says what it
/// spent.
fn fake_claude(dir: &Path) -> PathBuf {
    let path = dir.join("claude-fake.sh");
    let script = format!(
        r#"#!/bin/sh
for last in "$@"; do :; done
for a in "$@"; do printf '%s\036' "$a" >> '{dir}/args.log'; done
printf '\037' >> '{dir}/args.log'
printf '{{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}}\n'
read=89100
case "$last" in
  *SMALL*) read=0 ;;
esac
printf '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"ok"}}],"usage":{{"input_tokens":400,"cache_read_input_tokens":%s,"cache_creation_input_tokens":500,"output_tokens":7}}}}}}\n' "$read"
printf '{{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"total_cost_usd":0.25,"modelUsage":{{"m":{{"inputTokens":400,"outputTokens":70,"cacheReadInputTokens":89100,"cacheCreationInputTokens":500,"contextWindow":200000}},"small":{{"inputTokens":100,"outputTokens":30}}}},"session_id":"s"}}\n'
"#,
        dir = dir.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The arguments of each call logged in full, in order.
fn logged_calls(dir: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(dir.join("args.log")).unwrap_or_default();
    let mut calls: Vec<&str> = text.split('\u{1f}').collect();
    calls.pop();
    calls
        .into_iter()
        .map(|call| call.split_terminator('\u{1e}').map(String::from).collect())
        .collect()
}

/// The value after `flag` in one call's arguments.
fn flag<'a>(call: &'a [String], flag: &str) -> Option<&'a str> {
    call.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

struct Daemon {
    tmp: TempDir,
    home: PathBuf,
}

impl Daemon {
    async fn start() -> Daemon {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let claude = fake_claude(tmp.path());
        let path = home.clone();
        tokio::spawn(async move {
            let opts = ServeOptions {
                no_title_runs: true,
                max_runs: 4,
                claude_bin: Some(claude),
                crew_mcp_bin: None,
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
}

fn agent(name: &str, mode: PermissionMode) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: String::new(),
        runtime: Runtime::ClaudeCode,
        model: "claude-sonnet-4-6".into(),
        instructions: String::new(),
        permission_mode: mode,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 0,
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

/// A thread with Forge and Scout. The client subscribes to it.
async fn setup(d: &Daemon, c: &mut Client) -> ThreadId {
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
        })
        .await;
    for name in ["Forge", "Scout"] {
        let spec = agent(name, PermissionMode::EditFiles);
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

/// Posts `body`, waits for the run it starts to end and returns that
/// run's call, the `n`th logged.
async fn post(d: &Daemon, c: &mut Client, thread: ThreadId, body: &str, n: usize) -> Vec<String> {
    c.call(Request::PostMessage {
        thread,
        body: body.into(),
        skill: None,
        model_override: None,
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
    let calls = logged_calls(d.dir());
    assert_eq!(calls.len(), n, "one call per run");
    calls[n - 1].clone()
}

async fn save(c: &mut Client, saving: Saving) {
    c.call(Request::SetLimits {
        limits: Limits {
            saving,
            ..Default::default()
        },
    })
    .await
    .unwrap();
}

/// Moves the thread two hours into the past: its messages and its runs,
/// all ended by now.
fn age_runs(d: &Daemon) {
    let conn = rusqlite::Connection::open(d.home.join("crew.db")).unwrap();
    conn.busy_timeout(WAIT).unwrap();
    conn.execute_batch(
        "UPDATE runs SET started_at = started_at - 7200000, ended_at = ended_at - 7200000;
         UPDATE messages SET created_at = created_at - 7200000;",
    )
    .unwrap();
}

#[tokio::test]
async fn what_a_run_spent_shows_in_todays_usage() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&d, &mut c, thread, "@Forge hello", 1).await;

    let usage: Vec<RuntimeUsage> = c.ok(Request::UsageSince { since_ms: 0 }).await;
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].runs, 1);
    // Both models of the result count; the cost is the result's own.
    assert_eq!(
        usage[0].spend,
        Spend {
            input_tokens: 500,
            output_tokens: 100,
            cache_read_tokens: 89100,
            cache_write_tokens: 500,
            cost_micros: Some(250_000),
        }
    );

    post(&d, &mut c, thread, "@Forge again", 2).await;
    let usage: Vec<RuntimeUsage> = c.ok(Request::UsageSince { since_ms: 0 }).await;
    assert_eq!(usage[0].runs, 2);
    assert_eq!(usage[0].spend.output_tokens, 200);
    assert_eq!(usage[0].spend.cost_micros, Some(500_000));
}

#[tokio::test]
async fn a_cold_large_session_is_left_for_a_new_one_only_when_asked() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;

    let first = post(&d, &mut c, thread, "@Forge first", 1).await;
    let session = flag(&first, "--session-id").unwrap().to_string();

    // Off: an old session is resumed however large it is.
    age_runs(&d);
    let second = post(&d, &mut c, thread, "@Forge second", 2).await;
    assert_eq!(flag(&second, "--resume"), Some(session.as_str()));
    assert_eq!(second.last().unwrap(), "@Forge second");

    // On: it is left, and the new session gets the thread so far.
    save(
        &mut c,
        Saving {
            fresh_sessions: true,
            ..Default::default()
        },
    )
    .await;
    age_runs(&d);
    let third = post(&d, &mut c, thread, "@Forge third", 3).await;
    assert_eq!(flag(&third, "--resume"), None);
    let fresh = flag(&third, "--session-id").unwrap().to_string();
    assert_ne!(fresh, session);
    let prompt = third.last().unwrap();
    assert!(
        prompt.starts_with("You: @Forge first\nForge: ok\n"),
        "{prompt}"
    );
    assert!(prompt.ends_with("\n\n@Forge third"), "{prompt}");

    // The new session is warm, so the next run resumes it.
    let fourth = post(&d, &mut c, thread, "@Forge fourth SMALL", 4).await;
    assert_eq!(flag(&fourth, "--resume"), Some(fresh.as_str()));

    // That run left the session small: old, but cheap to resume.
    age_runs(&d);
    let fifth = post(&d, &mut c, thread, "@Forge fifth", 5).await;
    assert_eq!(flag(&fifth, "--resume"), Some(fresh.as_str()));
}

#[tokio::test]
async fn short_replies_and_a_shortened_thread_reach_the_agent_when_on() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    let long = "a".repeat(5000);

    // Off: the system prompt and the thread are as they were.
    let first = post(&d, &mut c, thread, &format!("@Forge {long} END"), 1).await;
    let system = flag(&first, "--append-system-prompt").unwrap();
    assert!(!system.contains("Keep replies short"), "{system}");
    let second = post(&d, &mut c, thread, "@Scout look", 2).await;
    assert!(second.last().unwrap().contains(&long));

    save(
        &mut c,
        Saving {
            trim_context: true,
            short_replies: true,
            ..Default::default()
        },
    )
    .await;
    // Scout's session has seen the thread; a new agent has not.
    let spec = agent("Nova", PermissionMode::EditFiles);
    let _: crew_core::ids::AgentId = c.ok(Request::CreateAgent { spec }).await;
    let third = post(&d, &mut c, thread, "@Nova look again", 3).await;
    let system = flag(&third, "--append-system-prompt").unwrap();
    assert!(system.contains("Keep replies short"), "{system}");
    let prompt = third.last().unwrap();
    assert!(prompt.starts_with("You: @Forge aaaa"), "{prompt}");
    assert!(prompt.contains("\n[... cut ...]\n"), "{prompt}");
    assert!(prompt.contains("aaaa END\n"), "{prompt}");
    assert!(!prompt.contains(&long));
    assert!(prompt.ends_with("\n\n@Nova look again"), "{prompt}");
}
