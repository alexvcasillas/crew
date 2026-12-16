use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::{PlanWindow, RunStatus, Spend};
use crew_core::ids::{ChannelId, ProjectId, ThreadId};
use crew_core::store::StoredRun;
use crew_proto::{
    ClientMsg, PROTO_VERSION, Request, RunUsage, RuntimeLimits, RuntimeUsage, ServerMsg,
    read_frame, write_frame,
};
use crewd::{ServeOptions, serve};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);

fn fake_claude(dir: &Path) -> PathBuf {
    let path = dir.join("claude-fake.sh");
    let script = String::from(
        r#"#!/bin/sh
printf '{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}\n'
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":400,"cache_read_input_tokens":89100,"cache_creation_input_tokens":500,"output_tokens":7}}}\n'
printf '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.37,"resetsAt":1797375600},"seven_day":{"utilization":0.61,"resetsAt":1797454800}}}}\n'
printf '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"total_cost_usd":0.25,"modelUsage":{"m":{"inputTokens":400,"outputTokens":70,"cacheReadInputTokens":89100,"cacheCreationInputTokens":500,"contextWindow":200000},"small":{"inputTokens":100,"outputTokens":30}},"session_id":"s"}\n'
"#,
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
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
            agents: Vec::new(),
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

async fn post(c: &mut Client, thread: ThreadId, body: &str, n: usize) {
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
}

#[tokio::test]
async fn what_a_run_spent_shows_in_todays_usage() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;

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

    post(&mut c, thread, "@Forge again", 2).await;
    let usage: Vec<RuntimeUsage> = c.ok(Request::UsageSince { since_ms: 0 }).await;
    assert_eq!(usage[0].runs, 2);
    assert_eq!(usage[0].spend.output_tokens, 200);
    assert_eq!(usage[0].spend.cost_micros, Some(500_000));
}

#[tokio::test]
async fn a_runs_plan_limits_are_kept_and_sent() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let none: Vec<RuntimeLimits> = c.ok(Request::PlanLimits).await;
    assert!(none.is_empty());
    c.call(Request::SubscribeAll).await.unwrap();
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;

    let limits: Vec<RuntimeLimits> = c.ok(Request::PlanLimits).await;
    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0].runtime, Runtime::ClaudeCode);
    assert_eq!(
        limits[0].windows,
        vec![
            PlanWindow {
                minutes: 300,
                used_percent: 37,
                resets_at_ms: Some(1_797_375_600_000)
            },
            PlanWindow {
                minutes: 10080,
                used_percent: 61,
                resets_at_ms: Some(1_797_454_800_000)
            },
        ]
    );
    assert!(c.pending.iter().any(|m| matches!(
        m,
        ServerMsg::PlanLimitsChanged { limits } if limits.windows.len() == 2
    )));
}

#[tokio::test]
async fn usage_runs_list_each_run_with_its_agent_and_thread() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let thread = setup(&d, &mut c).await;
    post(&mut c, thread, "@Forge hello", 1).await;
    post(&mut c, thread, "@Forge again", 2).await;

    let runs: Vec<RunUsage> = c.ok(Request::UsageRuns { since_ms: 0 }).await;
    assert_eq!(runs.len(), 2);
    let agent = c.runs(thread).await[0].agent;
    for r in &runs {
        assert_eq!(r.thread, thread);
        assert_eq!(r.agent, agent);
        assert_eq!(r.runtime, Runtime::ClaudeCode);
        assert_eq!(r.spend.cost_micros, Some(250_000));
        assert!(r.ended_at > 0);
    }
    let later: Vec<RunUsage> = c
        .ok(Request::UsageRuns {
            since_ms: runs[1].ended_at + 1,
        })
        .await;
    assert!(later.is_empty());
}
