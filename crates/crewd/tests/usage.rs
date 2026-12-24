use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::RunStatus;
use crew_core::ids::{ChannelId, ProjectId, ThreadId};
use crew_core::store::StoredRun;
use crew_proto::{
    ClientMsg, LimitProblem, LimitSource, PROTO_VERSION, Request, ServerMsg, UsageLimitsView,
    UsageSummary, read_frame, write_frame,
};
use crewd::{
    CredentialError, Credentials, HttpError, HttpGet, HttpReply, IndexOptions, SecurityCli,
    ServeOptions, UsageOptions, serve_until,
};
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(20);
const CLAUDE_USAGE: &str = include_str!("../../crew-core/tests/fixtures/usage/claude-usage.json");
/// 2026-10-20T00:00Z, the Claude fixture's day.
const OCT_20: i64 = 1_792_454_400_000;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crew-core/tests/fixtures/usage")
        .join(name)
}

/// Every test in this file runs with `HOME` in a temp dir holding a Claude
/// log, so a daemon that read the real folders would show it.
fn fake_home() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let home = tempfile::tempdir().unwrap().keep();
        let log = home.join(".claude/projects/-work-x/sess-0001.jsonl");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::copy(fixture("claude-session.jsonl"), &log).unwrap();
        // SAFETY: set once, before any daemon or thread in this file reads it.
        unsafe { std::env::set_var("HOME", &home) };
    });
}

#[derive(Debug)]
struct FakeCredentials {
    secret: Mutex<Result<String, CredentialError>>,
    reads: Mutex<u32>,
}

impl FakeCredentials {
    fn claude(expires_at_ms: i64) -> Arc<Self> {
        Arc::new(FakeCredentials {
            secret: Mutex::new(Ok(format!(
                r#"{{"claudeAiOauth":{{"accessToken":"tok","expiresAt":{expires_at_ms},"subscriptionType":"team"}}}}"#
            ))),
            reads: Mutex::new(0),
        })
    }

    fn denied() -> Arc<Self> {
        Arc::new(FakeCredentials {
            secret: Mutex::new(Err(CredentialError::Denied)),
            reads: Mutex::new(0),
        })
    }

    /// Keychain reads so far.
    fn reads(&self) -> u32 {
        *self.reads.lock().unwrap()
    }
}

impl Credentials for FakeCredentials {
    fn keychain(&self, _service: &str) -> Result<String, CredentialError> {
        *self.reads.lock().unwrap() += 1;
        self.secret.lock().unwrap().clone()
    }
    fn file(&self, _path: &Path) -> Result<Vec<u8>, CredentialError> {
        Err(CredentialError::NotFound)
    }
}

#[derive(Debug)]
struct FakeHttp {
    calls: Mutex<u32>,
    open: std::sync::atomic::AtomicBool,
    /// Status and `Retry-After` of every reply.
    reply: Mutex<(u16, Option<u64>)>,
}

impl Default for FakeHttp {
    fn default() -> Self {
        FakeHttp {
            calls: Mutex::new(0),
            open: true.into(),
            reply: Mutex::new((200, None)),
        }
    }
}

impl FakeHttp {
    fn calls(&self) -> u32 {
        *self.calls.lock().unwrap()
    }
}

impl HttpGet for FakeHttp {
    fn get(&self, _url: &str, _headers: &[(String, String)]) -> Result<HttpReply, HttpError> {
        while !self.open.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        *self.calls.lock().unwrap() += 1;
        let (status, retry_after_secs) = *self.reply.lock().unwrap();
        Ok(HttpReply {
            status,
            retry_after_secs,
            body: CLAUDE_USAGE.as_bytes().to_vec(),
        })
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

struct Setup {
    tmp: tempfile::TempDir,
    claude: Option<PathBuf>,
    usage: UsageOptions,
}

impl Setup {
    fn new() -> Setup {
        fake_home();
        let tmp = tempfile::tempdir().unwrap();
        let usage = UsageOptions {
            claude_roots: vec![tmp.path().join("claude")],
            codex_home: Some(tmp.path().join("codex")),
            rescan: Duration::from_millis(100),
            index: IndexOptions {
                pause: Duration::ZERO,
                background: false,
                ..IndexOptions::default()
            },
            ..UsageOptions::off()
        };
        Setup {
            tmp,
            claude: None,
            usage,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    fn put(&self, rel: &str, from: &Path) {
        let p = self.path(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::copy(from, p).unwrap();
    }

    fn live(mut self, creds: Arc<FakeCredentials>, http: Arc<FakeHttp>) -> Self {
        self.usage.credentials = Some(creds);
        self.usage.http = Some(http);
        self
    }

    /// A fake claude that prints `lines` and, when `log` is given, writes
    /// it as its session's log under the temp Claude root. `SID` in them is
    /// the `--session-id` Crew passed.
    fn fake_claude(mut self, lines: &[&str], log: Option<&str>) -> Self {
        let path = self.path("claude-fake.sh");
        let sid = |l: &str| l.replace("SID", "'\"$SID\"'");
        let mut body = String::from(
            "#!/bin/sh\nSID=s\nwhile [ $# -gt 0 ]; do [ \"$1\" = --session-id ] && SID=\"$2\"; shift; done\n",
        );
        if let Some(log) = log {
            let dir = self.path("claude/projects/-work-demo");
            std::fs::create_dir_all(&dir).unwrap();
            body.push_str(&format!(
                "printf '%s\\n' '{}' > '{}/'\"$SID\".jsonl\n",
                sid(log),
                dir.display()
            ));
        }
        for line in lines {
            body.push_str(&format!("printf '%s\\n' '{}'\n", sid(line)));
        }
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        self.claude = Some(path);
        self
    }

    fn options(&self) -> ServeOptions {
        ServeOptions {
            no_title_runs: true,
            claude_bin: self.claude.clone(),
            crew_mcp_bin: None,
            usage: self.usage.clone(),
            ..Default::default()
        }
    }
}

struct Daemon {
    stop: Option<oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<anyhow::Result<()>>,
    home: PathBuf,
}

impl Daemon {
    async fn start(home: &Path, opts: ServeOptions) -> Daemon {
        let (stop, stop_rx) = oneshot::channel::<()>();
        let path = home.to_path_buf();
        let server = tokio::spawn(async move {
            serve_until(&path, opts, async {
                let _ = stop_rx.await;
            })
            .await
        });
        let sock = home.join("crewd.sock");
        timeout(WAIT, async {
            while UnixStream::connect(&sock).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("crewd did not start");
        Daemon {
            stop: Some(stop),
            server,
            home: home.to_path_buf(),
        }
    }

    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        timeout(WAIT, self.server)
            .await
            .expect("crewd did not stop")
            .unwrap()
            .unwrap();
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

    async fn summary(&mut self, day_starts_ms: Vec<i64>, until_ms: i64) -> UsageSummary {
        self.ok(Request::UsageSummary {
            day_starts_ms,
            until_ms,
        })
        .await
    }

    async fn limits(&mut self) -> UsageLimitsView {
        self.ok(Request::UsageLimits).await
    }

    /// Asks again until `done` holds.
    async fn wait_for<T: serde::de::DeserializeOwned>(
        &mut self,
        req: Request,
        mut done: impl FnMut(&T) -> bool,
    ) -> T {
        let start = Instant::now();
        loop {
            let got: T = self.ok(req.clone()).await;
            if done(&got) {
                return got;
            }
            assert!(start.elapsed() < WAIT, "gave up waiting");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn summary_req(day_starts_ms: Vec<i64>, until_ms: i64) -> Request {
    Request::UsageSummary {
        day_starts_ms,
        until_ms,
    }
}

const DAY: i64 = 86_400_000;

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

/// Makes a project, channel, agent and thread, then runs the agent once.
async fn one_run(c: &mut Client, root: &Path) -> ThreadId {
    git_repo(root);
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
    let spec = AgentSpec {
        name: "Forge".into(),
        role: String::new(),
        runtime: Runtime::ClaudeCode,
        model: "claude-sonnet-5".into(),
        instructions: String::new(),
        permission_mode: PermissionMode::ReadOnly,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 0,
        effort: None,
        compact_at: None,
    };
    let _: crew_core::ids::AgentId = c.ok(Request::CreateAgent { spec }).await;
    let thread: ThreadId = c
        .ok(Request::CreateThread {
            channel,
            title: "work".into(),
            first_line: false,
        })
        .await;
    c.call(Request::PostMessage {
        thread,
        body: "@Forge go".into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    })
    .await
    .unwrap();
    let start = Instant::now();
    loop {
        let runs: Vec<StoredRun> = c.ok(Request::ListRuns { status: None }).await;
        if runs
            .iter()
            .any(|r| r.thread == thread && r.status == RunStatus::Done)
        {
            return thread;
        }
        assert!(start.elapsed() < WAIT, "the run did not end");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const INIT: &str = r#"{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"SID","model":"claude-sonnet-5","tools":[]}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"session_id":"SID"}"#;

#[tokio::test(flavor = "multi_thread")]
async fn usage_summary_answers_from_indexed_logs() {
    let s = Setup::new();
    s.put(
        "claude/projects/-work-demo/sess-0001.jsonl",
        &fixture("claude-session.jsonl"),
    );
    s.put(
        "codex/sessions/2026/10/14/rollout-x.jsonl",
        &fixture("codex-rollout.jsonl"),
    );
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    let days: Vec<i64> = (0..10).map(|i| OCT_20 - 9 * DAY + i * DAY).collect();
    let got: UsageSummary = c
        .wait_for(
            summary_req(days.clone(), OCT_20 + DAY),
            |s: &UsageSummary| s.totals.tokens.input == 9 + 19591,
        )
        .await;
    assert_eq!(got.days.len(), 10);
    assert_eq!(got.tools.len(), 2);
    assert!(got.tools.iter().all(|t| t.sessions == 1), "{:?}", got.tools);
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crew_run_is_tagged_to_its_log() {
    let log = r#"{"type":"assistant","sessionId":"SID","timestamp":"2026-10-20T10:00:00Z","message":{"id":"msg_crew_1","model":"claude-sonnet-5","usage":{"input_tokens":1000,"output_tokens":200}}}"#;
    let s = Setup::new().fake_claude(&[INIT, RESULT], Some(log));
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    one_run(&mut c, &s.path("repo")).await;
    let got: UsageSummary = c
        .wait_for(
            summary_req(vec![OCT_20], OCT_20 + DAY),
            |s: &UsageSummary| s.crew.runs == 1 && s.crew.cost_micros > 0,
        )
        .await;
    assert_eq!(got.agents.len(), 1);
    assert_eq!(got.agents[0].cost_micros, got.crew.cost_micros);
    assert!(!got.agents[0].from_record);
    d.stop().await;
}

/// The rescan waits a minute; the run's own log is read when it ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_run_is_read_at_once() {
    let log = r#"{"type":"assistant","sessionId":"SID","timestamp":"2026-10-20T10:00:00Z","message":{"id":"msg_crew_1","model":"claude-sonnet-5","usage":{"input_tokens":1000,"output_tokens":200}}}"#;
    let mut s = Setup::new().fake_claude(&[INIT, RESULT], Some(log));
    s.usage.rescan = Duration::from_secs(60);
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    one_run(&mut c, &s.path("repo")).await;
    c.wait_for(
        summary_req(vec![OCT_20], OCT_20 + DAY),
        |s: &UsageSummary| s.crew.runs == 1 && s.crew.cost_micros > 0,
    )
    .await;
    let started = Instant::now();
    d.stop().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stopping waited for the rescan"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_first_names_the_first_quarter_hour_with_data() {
    let s = Setup::new();
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    let none: Option<i64> = c.ok(Request::UsageFirst).await;
    assert_eq!(none, None);
    s.put(
        "claude/projects/-work-demo/sess-0001.jsonl",
        &fixture("claude-session.jsonl"),
    );
    let first: Option<i64> = c.wait_for(Request::UsageFirst, Option::is_some).await;
    assert_eq!(first, Some(1_792_486_800_000));
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_come_live_when_credentials_work() {
    let http = Arc::new(FakeHttp::default());
    http.open.store(false, std::sync::atomic::Ordering::SeqCst);
    let s = Setup::new().live(FakeCredentials::claude(now_ms() + 3_600_000), http.clone());
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    c.call(Request::SubscribeAll).await.unwrap();
    http.open.store(true, std::sync::atomic::Ordering::SeqCst);
    let view: UsageLimitsView = c
        .wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
            v.providers[0].source == LimitSource::Live
        })
        .await;
    assert!(view.live);
    assert_eq!(view.providers.len(), 4);
    assert_eq!(view.providers[0].tool, crew_proto::Tool::Claude);
    assert_eq!(view.providers[0].windows.len(), 3);
    assert_eq!(view.providers[0].plan.as_deref(), Some("Team"));
    assert_eq!(view.providers[1].source, LimitSource::None);
    let pushed = |c: &Client| {
        c.pending.iter().any(|m| {
            matches!(m, ServerMsg::UsageLimitsChanged { limits }
            if limits.providers[0].source == LimitSource::Live)
        })
    };
    let start = Instant::now();
    while !pushed(&c) {
        assert!(start.elapsed() < WAIT, "no UsageLimitsChanged");
        let msg = c.read().await;
        c.pending.push(msg);
    }
    assert!(http.calls() >= 1);
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_fall_back_to_the_last_run_when_the_token_is_expired() {
    let rate = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.37,"resetsAt":1797375600}}}}"#;
    let http = Arc::new(FakeHttp::default());
    let s = Setup::new()
        .live(FakeCredentials::claude(now_ms() - 1000), http.clone())
        .fake_claude(&[INIT, rate, RESULT], None);
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    one_run(&mut c, &s.path("repo")).await;
    let view: UsageLimitsView = c
        .wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
            v.providers[0].source == LimitSource::Runs
                && v.providers[0].problem == Some(LimitProblem::SignInNeeded)
        })
        .await;
    let session = &view.providers[0].windows[0];
    assert_eq!(session.id, "session");
    assert_eq!(session.used_percent, 37.0);
    assert!(view.providers[0].at_ms.is_some());
    assert_eq!(http.calls(), 0);
    d.stop().await;
}

fn signed_in(creds: &FakeCredentials, token: &str) {
    *creds.secret.lock().unwrap() = Ok(format!(
        r#"{{"claudeAiOauth":{{"accessToken":"{token}","expiresAt":{},"subscriptionType":"team"}}}}"#,
        now_ms() + 3_600_000
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_the_tab_after_signing_in_again_reads_the_new_login() {
    let http = Arc::new(FakeHttp::default());
    let creds = FakeCredentials::claude(now_ms() - 1000);
    let mut s = Setup::new().live(creds.clone(), http.clone());
    s.usage.open_recheck = Duration::ZERO;
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    c.wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
        v.providers[0].problem == Some(LimitProblem::SignInNeeded)
    })
    .await;
    assert_eq!(http.calls(), 0);
    signed_in(&creds, "fresh");
    c.wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
        v.providers[0].source == LimitSource::Live && v.providers[0].problem.is_none()
    })
    .await;
    assert_eq!(http.calls(), 1);
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_recheck_never_calls_before_the_providers_wait() {
    let http = Arc::new(FakeHttp::default());
    *http.reply.lock().unwrap() = (401, None);
    let creds = FakeCredentials::claude(now_ms() + 3_600_000);
    let mut s = Setup::new().live(creds.clone(), http.clone());
    s.usage.open_recheck = Duration::ZERO;
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    c.wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
        v.providers[0].problem == Some(LimitProblem::SignInNeeded)
    })
    .await;
    assert_eq!(http.calls(), 1);
    *http.reply.lock().unwrap() = (200, None);
    signed_in(&creds, "fresh");
    let view = c
        .wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
            v.providers[0].problem.is_none()
        })
        .await;
    assert_ne!(view.providers[0].source, LimitSource::Live);
    assert!(creds.reads() >= 2, "the Keychain was read again");
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.limits().await;
    assert_eq!(http.calls(), 1, "called inside the 30 s wait");
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_the_tab_rechecks_the_keychain_at_most_every_five_minutes() {
    let http = Arc::new(FakeHttp::default());
    let creds = FakeCredentials::claude(now_ms() - 1000);
    let s = Setup::new().live(creds.clone(), http.clone());
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    c.wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
        v.providers[0].problem == Some(LimitProblem::SignInNeeded)
    })
    .await;
    let reads = creds.reads();
    for _ in 0..5 {
        c.limits().await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(creds.reads(), reads);
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_live_limits_off_stops_the_calls() {
    let http = Arc::new(FakeHttp::default());
    let creds = FakeCredentials::claude(now_ms() + 3_600_000);
    let s = Setup::new().live(creds.clone(), http.clone());
    let home = s.path("crew");
    let d = Daemon::start(&home, s.options()).await;
    let mut c = d.client().await;
    c.wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
        v.providers[0].source == LimitSource::Live
    })
    .await;
    c.call(Request::SetLiveLimits { on: false }).await.unwrap();
    let (calls, reads) = (http.calls(), creds.reads());
    let view = c.limits().await;
    assert!(!view.live);
    assert_ne!(view.providers[0].source, LimitSource::Live);
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.limits().await;
    assert_eq!((http.calls(), creds.reads()), (calls, reads));
    d.stop().await;

    let d = Daemon::start(&home, s.options()).await;
    let mut c = d.client().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!c.limits().await.live);
    assert_eq!((http.calls(), creds.reads()), (calls, reads));
    c.call(Request::SetLiveLimits { on: true }).await.unwrap();
    c.wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
        v.live && v.providers[0].source == LimitSource::Live
    })
    .await;
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_that_said_wait_is_never_called_early() {
    let http = Arc::new(FakeHttp::default());
    *http.reply.lock().unwrap() = (429, Some(900));
    let creds = FakeCredentials::claude(now_ms() + 3_600_000);
    let s = Setup::new().live(creds.clone(), http.clone());
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    c.wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
        v.providers[0].problem == Some(LimitProblem::RateLimited)
    })
    .await;
    assert_eq!((http.calls(), creds.reads()), (1, 1));
    for _ in 0..10 {
        c.call(Request::SetLiveLimits { on: false }).await.unwrap();
        c.call(Request::SetLiveLimits { on: true }).await.unwrap();
        c.limits().await;
    }
    // A second app connecting asks for limits too.
    let mut other = d.client().await;
    other.limits().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!((http.calls(), creds.reads()), (1, 1));
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_denied_keychain_waits_for_the_switch_and_falls_back_quietly() {
    let rate = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.37,"resetsAt":1797375600}}}}"#;
    let http = Arc::new(FakeHttp::default());
    let creds = FakeCredentials::denied();
    let s = Setup::new()
        .live(creds.clone(), http.clone())
        .fake_claude(&[INIT, rate, RESULT], None);
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    one_run(&mut c, &s.path("repo")).await;
    let view: UsageLimitsView = c
        .wait_for(Request::UsageLimits, |v: &UsageLimitsView| {
            v.providers[0].source == LimitSource::Runs
        })
        .await;
    assert_eq!(view.providers[0].problem, None);
    for _ in 0..5 {
        c.limits().await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(creds.reads(), 1);
    c.call(Request::SetLiveLimits { on: false }).await.unwrap();
    c.call(Request::SetLiveLimits { on: true }).await.unwrap();
    let start = Instant::now();
    while creds.reads() < 2 {
        assert!(start.elapsed() < WAIT, "no read after the switch");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(creds.reads(), 2);
    assert_eq!(http.calls(), 0);
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_read_or_called_with_the_default_options() {
    fake_home();
    let tmp = tempfile::tempdir().unwrap();
    let opts = ServeOptions {
        crew_mcp_bin: None,
        ..Default::default()
    };
    let d = Daemon::start(&tmp.path().join("crew"), opts).await;
    let mut c = d.client().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s = c.summary(vec![OCT_20], OCT_20 + DAY).await;
    assert_eq!(s.totals.tokens.input, 0);
    assert!(s.scan.is_empty());
    let first: Option<i64> = c.ok(Request::UsageFirst).await;
    assert_eq!(first, None);
    let view = c.limits().await;
    assert_eq!(view.providers.len(), 4);
    assert!(view.providers.iter().all(|p| p.source == LimitSource::None));
    assert!(view.providers.iter().all(|p| p.problem.is_none()));
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_are_answered_during_a_big_first_scan() {
    // On a very busy machine they took up to 0.1 s and 65 s.
    const REQUEST: Duration = Duration::from_secs(5);
    const SCAN: Duration = Duration::from_secs(180);
    let mut s = Setup::new();
    s.usage.index = IndexOptions {
        chunk_bytes: 1024 * 1024,
        pause: Duration::from_millis(50),
        background: false,
        ..IndexOptions::default()
    };
    let path = s.path("claude/projects/-work-big/big.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
    let mut written = 0;
    let mut i = 0u64;
    while written < 40 * 1024 * 1024 {
        let line = format!(
            r#"{{"type":"assistant","sessionId":"big","timestamp":"2026-10-20T10:00:00Z","message":{{"id":"m{i}","model":"claude-sonnet-5","content":[{{"type":"text","text":"{pad}"}}],"usage":{{"input_tokens":1,"output_tokens":1}}}}}}"#,
            pad = "x".repeat(200)
        ) + "\n";
        f.write_all(line.as_bytes()).unwrap();
        written += line.len();
        i += 1;
    }
    drop(f);
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    c.call(Request::SubscribeAll).await.unwrap();
    let start = Instant::now();
    let scanning = loop {
        match c.read().await {
            ServerMsg::UsageChanged { scan } if !scan.is_empty() => break scan,
            _ => assert!(start.elapsed() < WAIT, "no scan progress"),
        }
    };
    assert!(scanning.iter().any(|p| p.done_bytes < p.total_bytes));
    let asked = Instant::now();
    let _: serde_json::Value = c.ok(Request::ListProjects).await;
    let listed = asked.elapsed();
    let mid = c.summary(vec![OCT_20], OCT_20 + DAY).await;
    let summed = asked.elapsed() - listed;
    assert!(listed.max(summed) < REQUEST, "{listed:?}, {summed:?}");
    assert!(!mid.scan.is_empty(), "answered only after the scan");
    let (mut read, mut moved) = (0, Instant::now());
    loop {
        if let ServerMsg::UsageChanged { scan } = c.read().await {
            if scan.is_empty() {
                break;
            }
            let done = scan.iter().map(|p| p.done_bytes).sum();
            if done > read {
                (read, moved) = (done, Instant::now());
            }
        }
        assert!(moved.elapsed() < WAIT, "the scan stopped at {read} bytes");
        assert!(start.elapsed() < SCAN, "the scan is at {read} bytes");
    }
    let done = c.summary(vec![OCT_20], OCT_20 + DAY).await;
    assert_eq!(done.totals.tokens.input, i);
    d.stop().await;
}

#[test]
fn usage_options_from_env_follow_the_folder_rules() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
        move |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| OsString::from(v))
        }
    };
    let o = UsageOptions::from_env(&env(&[("HOME", "/h")]));
    assert_eq!(o.claude_roots, [PathBuf::from("/h/.claude")]);
    assert_eq!(o.codex_home, Some(PathBuf::from("/h/.codex")));
    assert!(o.credentials.is_some() && o.http.is_some());
    assert!(o.scan);

    let o = UsageOptions::from_env(&env(&[
        ("HOME", "/h"),
        ("CLAUDE_CONFIG_DIR", "/cfg"),
        ("CODEX_HOME", "/cx"),
        ("CREW_LIVE_LIMITS", "off"),
        ("CREW_USAGE_SCAN_PAUSE_MS", "7"),
    ]));
    assert_eq!(
        o.claude_roots,
        [PathBuf::from("/cfg"), PathBuf::from("/h/.claude")]
    );
    assert_eq!(o.codex_home, Some(PathBuf::from("/cx")));
    assert!(o.credentials.is_none() && o.http.is_none());
    assert_eq!(o.index.pause, Duration::from_millis(7));

    let o = UsageOptions::from_env(&env(&[("CREW_CLAUDE_HOME", "/c")]));
    assert_eq!(o.claude_roots, [PathBuf::from("/c")]);
    assert_eq!(o.codex_home, None);

    let o = UsageOptions::from_env(&env(&[
        ("HOME", "/h"),
        ("CREW_USAGE_SCAN", "off"),
        ("CREW_LIVE_LIMITS", "off"),
    ]));
    assert!(!o.scan);
    assert!(o.credentials.is_none() && o.http.is_none());

    let o = UsageOptions::off();
    assert!(o.claude_roots.is_empty() && o.codex_home.is_none());
    assert!(o.credentials.is_none() && o.http.is_none());
}

#[test]
fn the_protocol_version_is_33() {
    assert_eq!(PROTO_VERSION, 33);
}

/// A `security` that never answers, as when macOS waits on a Keychain
/// prompt nobody sees.
#[test]
fn a_hanging_keychain_never_holds_up_requests_or_shutdown() {
    let started = Instant::now();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut s = Setup::new();
        let stub = s.path("security");
        std::fs::write(&stub, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        s.usage.credentials = Some(Arc::new(SecurityCli::with_binary(
            stub,
            Duration::from_secs(30),
        )));
        s.usage.http = Some(Arc::new(FakeHttp::default()));
        let d = Daemon::start(&s.path("crew"), s.options()).await;
        let mut c = d.client().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        for req in [
            Request::ListProjects,
            Request::UsageLimits,
            summary_req(vec![OCT_20], OCT_20 + DAY),
            Request::SetLiveLimits { on: false },
            Request::SetLiveLimits { on: true },
        ] {
            let asked = Instant::now();
            c.call(req.clone()).await.unwrap();
            assert!(
                asked.elapsed() < Duration::from_secs(10),
                "{req:?} was slow"
            );
        }
        d.stop().await;
    });
    drop(rt);
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "took {:?}",
        started.elapsed()
    );
}

/// A Keychain prompt left open when crewd quits must not stay on screen.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_ends_a_keychain_read_still_waiting() {
    let mut s = Setup::new();
    let stub = s.path("security");
    let pid_file = s.path("security.pid");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 60\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    s.usage.credentials = Some(Arc::new(SecurityCli::with_binary(
        stub,
        Duration::from_secs(60),
    )));
    s.usage.http = Some(Arc::new(FakeHttp::default()));
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let started = Instant::now();
    let pid: i32 = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|t| t.trim().parse().ok())
        {
            break pid;
        }
        assert!(started.elapsed() < WAIT, "security never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let alive = |pid: i32| {
        std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(alive(pid));
    d.stop().await;
    let stopped = Instant::now();
    while alive(pid) && stopped.elapsed() < WAIT {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(pid), "security {pid} outlived crewd");
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_scan_off_no_log_is_read() {
    let mut s = Setup::new();
    s.usage.scan = false;
    s.put(
        "claude/projects/-work-demo/sess-0001.jsonl",
        &fixture("claude-session.jsonl"),
    );
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let first: Option<i64> = c.ok(Request::UsageFirst).await;
    assert_eq!(first, None);
    d.stop().await;
}

fn check_row(
    project: ProjectId,
    name: &str,
    kind: crew_core::checks::CheckRunKind,
    at: i64,
    full: u64,
    summary: u64,
) -> crew_core::checks::CheckRun {
    use crew_core::checks::{CheckRun, CheckState, Reading};
    CheckRun {
        key: format!("{name}-{at}"),
        run: crew_core::ids::RunId::new(),
        thread: ThreadId::new(),
        project,
        check_id: name.to_lowercase(),
        name: name.into(),
        tool: "run_tests".into(),
        kind,
        started_at_ms: at,
        secs: 1,
        state: CheckState::Passed,
        cached: false,
        timed_out: false,
        reading: Reading::Structured,
        tokens_full: full,
        tokens_summary: summary,
        log: None,
        summary: String::new(),
        failures: 0,
        total: 0,
        cant_start: None,
        reminded: false,
        command: String::new(),
        filter: None,
        log_lines: 0,
        warnings: 0,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_savings_totals_match_check_runs() {
    use crew_core::checks::CheckRunKind::{Check, Image, Shell};
    let s = Setup::new();
    let d = Daemon::start(&s.path("crew"), s.options()).await;
    let mut c = d.client().await;
    let mut projects = Vec::new();
    for name in ["web", "api"] {
        let root = s.path(name);
        git_repo(&root);
        let id: ProjectId = c
            .ok(Request::CreateProject {
                name: name.into(),
                root: root.to_string_lossy().into_owned(),
                main_branch: "main".into(),
                work_mode: None,
                copy_files: vec![],
                setup_command: None,
            })
            .await;
        projects.push(id);
    }
    let (web, api) = (projects[0], projects[1]);
    let now = now_ms();
    let week = now - 7 * DAY;
    let rows = [
        check_row(web, "Tests", Check, now - 1000, 20_000, 300),
        check_row(web, "Tests", Check, now - 2000, 10_000, 200),
        check_row(web, "Build", Check, now - 3000, 5_000, 100),
        check_row(api, "Tests", Check, now - 4000, 4_000, 150),
        check_row(api, "Screenshot", Image, now - 5000, 2_049, 1_365),
        check_row(web, "Tests", Shell, now - 6000, 18_000, 0),
        // Out of range: last month.
        check_row(web, "Tests", Check, week - DAY, 99_999, 1),
    ];
    {
        let store = crew_core::store::Store::open(&s.path("crew").join("crew.db")).unwrap();
        for r in &rows {
            store.add_check_run(r).unwrap();
        }
    }
    let got: crew_proto::Savings = c
        .ok(Request::Savings {
            from_ms: week,
            to_ms: now + 1,
        })
        .await;
    let in_range: Vec<_> = rows.iter().filter(|r| r.started_at_ms >= week).collect();
    let kept: u64 = in_range
        .iter()
        .filter(|r| r.kind != Shell)
        .map(|r| r.tokens_full - r.tokens_summary)
        .sum();
    assert_eq!(got.totals.kept, kept);
    assert_eq!(got.totals.checks, 4);
    assert_eq!(got.totals.images, 1);
    assert_eq!(got.totals.image_tokens_saved, 2_049 - 1_365);
    assert_eq!(got.totals.shell_runs, 1);
    assert_eq!(got.totals.shell_tokens, 18_000);
    let by_project: Vec<(ProjectId, u64)> = got
        .by_project
        .iter()
        .map(|p| (p.project, p.saved))
        .collect();
    assert_eq!(
        by_project,
        vec![(web, 19_700 + 9_800 + 4_900), (api, 3_850 + 684)]
    );
    assert_eq!(by_project.iter().map(|p| p.1).sum::<u64>(), kept);
    let by_check: Vec<(String, u64, u64)> = got
        .by_check
        .iter()
        .map(|c| (c.name.clone(), c.runs, c.saved))
        .collect();
    assert_eq!(
        by_check,
        vec![
            ("Tests".into(), 3, 19_700 + 9_800 + 3_850),
            ("Build".into(), 1, 4_900)
        ]
    );
    d.stop().await;
}
