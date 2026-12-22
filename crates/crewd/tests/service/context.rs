use super::*;
use crew_core::ids::JobId;
use crew_core::schedule::Repeat;
use crew_core::store::{
    Limits, Missed, NewJob, OnAsk, StartingContext, StoredChannel, StoredProject, StoredThread,
    Tell,
};

/// Like Claude 2.1.355: `/compact` prints a boundary and no message, and the cost counts the whole
/// session. While `hold` exists a run waits before it ends.
fn script(dir: &Path) -> (PathBuf, PathBuf) {
    let path = dir.join("claude-context.sh");
    let log = dir.join("args.log");
    let body = r#"#!/bin/sh
for a in "$@"; do printf '%s\036' "$a" >> 'DIR/args.log'; last=$a; done
printf '\037' >> 'DIR/args.log'
n=$(cat 'DIR/n' 2>/dev/null || echo 0); n=$((n+1)); echo $n > 'DIR/n'
printf '{"type":"system","subtype":"init","cwd":"/w","session_id":"s","model":"m","tools":[]}\n'
while [ -e 'DIR/hold' ]; do sleep 0.05; done
if [ "$last" = /compact ]; then
  printf '{"type":"system","subtype":"compact_boundary","session_id":"s","compact_metadata":{"trigger":"manual","pre_tokens":38976,"post_tokens":12340}}\n'
  text=; turns=0
else
  printf '{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":400,"cache_read_input_tokens":89100,"cache_creation_input_tokens":500,"cache_creation":{"ephemeral_1h_input_tokens":500,"ephemeral_5m_input_tokens":0},"output_tokens":7}}}\n'
  text=ok; turns=1
fi
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s","duration_ms":1,"num_turns":%d,"total_cost_usd":0.%d,"modelUsage":{"m":{"inputTokens":%d,"outputTokens":%d,"contextWindow":200000}},"session_id":"s"}\n' "$text" $turns $((n*25)) $((n*400)) $((n*70))
"#;
    std::fs::write(&path, body.replace("DIR", &dir.to_string_lossy())).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    (path, log)
}

struct Setup {
    tmp: TempDir,
    log: PathBuf,
    opts: ServeOptions,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<()>,
    c: Client,
    agent: AgentId,
    thread: ThreadId,
}

async fn serve_in(
    home: &Path,
    opts: ServeOptions,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
    Client,
) {
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let path = home.to_path_buf();
    let server = tokio::spawn(async move {
        crewd::serve_until(&path, opts, async {
            let _ = stopped.await;
        })
        .await
        .unwrap();
    });
    let sock = home.join("crewd.sock");
    timeout(WAIT, async {
        while UnixStream::connect(&sock).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("crewd did not start");
    let mut c = Client::raw(&sock).await;
    c.call(Request::Hello {
        version: PROTO_VERSION,
    })
    .await
    .unwrap();
    (stop, server, c)
}

impl Setup {
    /// Forge has answered one message in the thread.
    async fn new() -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let (claude, log) = script(tmp.path());
        let opts = ServeOptions {
            no_title_runs: true,
            max_runs: 4,
            claude_bin: Some(claude),
            ..Default::default()
        };
        let (stop, server, mut c) = serve_in(&tmp.path().join("crew"), opts.clone()).await;
        let (agent, threads) = setup(&mut c, &tmp.path().join("repo"), 1).await;
        let thread = threads[0];
        c.call(Request::Subscribe { thread }).await.unwrap();
        let mut s = Setup {
            tmp,
            log,
            opts,
            stop: Some(stop),
            server,
            c,
            agent,
            thread,
        };
        s.say("@Forge one").await;
        let runs = s.ended().await;
        s.told(&runs[0]).await;
        s
    }

    async fn restart(&mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        timeout(WAIT, &mut self.server).await.unwrap().unwrap();
        let (stop, server, c) = serve_in(&self.tmp.path().join("crew"), self.opts.clone()).await;
        (self.stop, self.server, self.c) = (Some(stop), server, c);
    }

    fn hold(&self, on: bool) {
        let hold = self.tmp.path().join("hold");
        if on {
            std::fs::write(hold, "").unwrap();
        } else {
            std::fs::remove_file(hold).unwrap();
        }
    }

    async fn say(&mut self, body: &str) {
        self.c
            .call(Request::PostMessage {
                thread: self.thread,
                body: body.into(),
                skill: None,
                model_override: None,
                attachments: vec![],
            })
            .await
            .unwrap();
    }

    async fn compact(&mut self) -> Result<serde_json::Value, String> {
        let (thread, agent) = (self.thread, self.agent);
        self.c.call(Request::CompactContext { thread, agent }).await
    }

    async fn fresh(&mut self) -> Result<serde_json::Value, String> {
        let (thread, agent) = (self.thread, self.agent);
        self.c.call(Request::StartFresh { thread, agent }).await
    }

    async fn undo(&mut self) -> Result<serde_json::Value, String> {
        let (thread, agent) = (self.thread, self.agent);
        self.c.call(Request::UndoStartFresh { thread, agent }).await
    }

    /// Every run, oldest first, once none is working or queued.
    async fn ended(&mut self) -> Vec<StoredRun> {
        timeout(WAIT, async {
            loop {
                let mut runs: Vec<StoredRun> = self.c.ok(Request::ListRuns { status: None }).await;
                let busy =
                    |r: &StoredRun| matches!(r.status, RunStatus::Queued | RunStatus::Working);
                if !runs.iter().any(busy) {
                    runs.sort_by_key(|r| r.ord);
                    return runs;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a run did not end")
    }

    /// `ListRuns` can say a run ended before its last events get here.
    async fn told(&mut self, run: &StoredRun) {
        let mut seen = self
            .c
            .until(|m| {
                matches!(m, ServerMsg::RunStatus { run: r, status, .. }
                    if *r == run.id && *status == run.status)
            })
            .await;
        seen.append(&mut self.c.pending);
        self.c.pending = seen;
    }

    /// What was posted since the last call.
    fn posted(&mut self) -> Vec<(Author, String)> {
        messages(&std::mem::take(&mut self.c.pending))
    }

    fn last_call(&self) -> Vec<String> {
        logged_calls(&self.log).pop().unwrap()
    }
}

const BUSY: &str = "Wait until Forge's run here ends.";

#[tokio::test(flavor = "multi_thread")]
async fn compact_is_a_run_that_counts_and_posts_nothing() {
    let mut s = Setup::new().await;
    s.posted();
    s.compact().await.unwrap();
    let runs = s.ended().await;
    s.told(&runs[1]).await;
    assert_eq!(runs.len(), 2);
    assert!(runs[1].compact);
    assert_eq!(runs[1].status, RunStatus::Done);
    assert_eq!(runs[1].session_id, runs[0].session_id);
    assert_eq!(runs[1].spend.cost_micros, Some(250_000), "its own share");
    let call = s.last_call();
    assert_eq!(prompt_of(&call), "/compact");
    assert_eq!(
        arg_after(&call, "--resume"),
        Some(runs[0].session_id.clone())
    );
    let seen = std::mem::take(&mut s.c.pending);
    assert!(messages(&seen).is_empty(), "{seen:?}");
    assert!(seen.iter().any(|m| matches!(m,
        ServerMsg::Event { run, event: Event::Compacted { after: Some(12340), .. }, .. }
            if *run == runs[1].id)));

    // A reply to nobody still goes to Forge, in the compacted session.
    s.say("and two").await;
    let runs = s.ended().await;
    assert_eq!(runs.len(), 3);
    let call = s.last_call();
    assert_eq!(prompt_of(&call), "and two");
    assert_eq!(
        arg_after(&call, "--resume"),
        Some(runs[0].session_id.clone())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn compact_can_be_stopped_and_nothing_else_starts_meanwhile() {
    let mut s = Setup::new().await;
    s.posted();
    s.hold(true);
    s.compact().await.unwrap();
    assert_eq!(s.compact().await, Err(BUSY.into()));
    assert_eq!(s.fresh().await, Err(BUSY.into()));
    let runs: Vec<StoredRun> = s.c.ok(Request::ListRuns { status: None }).await;
    let run = runs.iter().find(|r| r.compact).unwrap().id;
    s.c.call(Request::StopRun { run }).await.unwrap();
    let runs = s.ended().await;
    assert_eq!(runs[1].status, RunStatus::Stopped);
    s.told(&runs[1]).await;
    assert_eq!(s.posted(), []);
    s.hold(false);

    s.say("@Forge two").await;
    let runs = s.ended().await;
    assert_eq!(
        arg_after(&s.last_call(), "--resume"),
        Some(runs[0].session_id.clone())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn compact_needs_a_session_and_a_runtime_that_can() {
    let mut s = Setup::new().await;
    s.fresh().await.unwrap();
    assert_eq!(
        s.compact().await,
        Err("There is no session to compact here yet.".into())
    );
    s.undo().await.unwrap();
    for runtime in [Runtime::Grok, Runtime::Gemini] {
        let spec = AgentSpec {
            name: runtime.label().into(),
            runtime: runtime.clone(),
            ..forge()
        };
        let agent = s.c.ok(Request::CreateAgent { spec }).await;
        let thread = s.thread;
        let refused = s.c.call(Request::CompactContext { thread, agent }).await;
        assert_eq!(
            refused,
            Err(format!("{} can't compact when asked.", runtime.label()))
        );
    }
    assert_eq!(s.ended().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn start_fresh_opens_a_new_session_even_after_a_restart() {
    let mut s = Setup::new().await;
    s.fresh().await.unwrap();
    s.restart().await;

    s.say("@Forge two").await;
    let runs = s.ended().await;
    assert_eq!(runs.len(), 2, "the old run stays");
    assert_ne!(runs[1].session_id, runs[0].session_id);
    let call = s.last_call();
    assert_eq!(arg_after(&call, "--resume"), None);
    let prompt = prompt_of(&call);
    assert!(prompt.contains("@Forge one"), "{prompt}");
    assert!(prompt.ends_with("@Forge two"), "{prompt}");
    assert_eq!(s.undo().await, Err("It has started fresh already.".into()));

    // The one after goes on in the new session.
    s.say("@Forge three").await;
    let runs = s.ended().await;
    assert_eq!(runs[2].session_id, runs[1].session_id);
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_goes_back_to_the_session() {
    let mut s = Setup::new().await;
    assert_eq!(s.undo().await, Err("There is nothing to undo.".into()));
    s.fresh().await.unwrap();
    s.undo().await.unwrap();
    s.say("@Forge two").await;
    let runs = s.ended().await;
    assert_eq!(runs[1].session_id, runs[0].session_id);
    assert!(arg_after(&s.last_call(), "--resume").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_says_until_when_the_cache_lasts_and_what_a_session_starts_with() {
    let mut s = Setup::new().await;
    let agent = s.agent;
    let calls: Vec<_> =
        s.c.pending
            .iter()
            .filter_map(|m| match m {
                ServerMsg::Event {
                    event: Event::Usage { cache_ttl, at, .. },
                    ..
                } => Some((*cache_ttl, *at)),
                _ => None,
            })
            .collect();
    assert!(!calls.is_empty());
    assert!(
        calls.iter().all(|c| *c == (Some(3600), calls[0].1)),
        "{calls:?}"
    );
    assert!(calls[0].1.is_some());

    let starts: Vec<StartingContext> = s.c.ok(Request::StartingContext { agent }).await;
    assert_eq!(
        starts.iter().map(|s| s.tokens).collect::<Vec<_>>(),
        [90_000]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_compact_is_stopped_without_a_word() {
    let mut s = Setup::new().await;
    let thread = s.thread;
    let limits = Limits {
        paused: true,
        ..Limits::default()
    };
    s.c.call(Request::SetLimits { limits }).await.unwrap();
    s.posted();
    s.compact().await.unwrap();
    let runs: Vec<StoredRun> = s.c.ok(Request::ListRuns { status: None }).await;
    let run = runs.iter().find(|r| r.compact).unwrap().id;
    s.c.call(Request::StopRun { run }).await.unwrap();
    s.ended().await;
    assert_eq!(s.posted(), []);

    s.compact().await.unwrap();
    s.say("@Forge two").await;
    s.c.call(Request::StopThread { thread }).await.unwrap();
    s.ended().await;
    assert_eq!(
        s.posted(),
        [(Author::System, "Stopped before starting.".to_string())],
        "for the message"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launch_that_fails_leaves_start_fresh_to_undo() {
    let mut s = Setup::new().await;
    s.fresh().await.unwrap();
    let claude = s.opts.claude_bin.clone().unwrap();
    let works = std::fs::read(&claude).unwrap();
    std::fs::write(&claude, "#!/bin/sh\nexit 1\n").unwrap();
    s.say("@Forge two").await;
    let runs = s.ended().await;
    assert_eq!(runs[1].status, RunStatus::Failed);
    s.undo().await.unwrap();
    std::fs::write(&claude, works).unwrap();
    s.say("@Forge three").await;
    s.ended().await;
    assert_eq!(
        arg_after(&s.last_call(), "--resume"),
        Some(runs[0].session_id.clone())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_run_leaves_start_fresh_to_the_next_message() {
    let mut s = Setup::new().await;
    let projects: Vec<StoredProject> = s.c.ok(Request::ListProjects).await;
    let project = projects[0].id;
    let channels: Vec<StoredChannel> = s.c.ok(Request::ListChannels { project }).await;
    let job = NewJob {
        name: "Nightly".into(),
        body: "check the build".into(),
        skill: None,
        model_override: None,
        agent: s.agent,
        channel: channels[0].id,
        repeat: Repeat::Daily {
            at: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
        },
        tell: Tell::EveryRun,
        on_ask: OnAsk::Deny,
        missed: Missed::Skip,
        enabled: false,
    };
    let job: JobId = s.c.ok(Request::CreateJob { job }).await;
    let channel = channels[0].id;
    let threads: Vec<StoredThread> = s.c.ok(Request::ListThreads { channel }).await;
    s.thread = threads.iter().find(|t| t.id != s.thread).unwrap().id;
    s.say("@Forge the build is in ci.yml").await;
    s.ended().await;
    s.fresh().await.unwrap();

    s.c.call(Request::RunJobNow { job }).await.unwrap();
    let runs = s.ended().await;
    assert_eq!(runs.len(), 3);
    s.say("@Forge what failed?").await;
    let runs = s.ended().await;
    let call = s.last_call();
    assert_eq!(arg_after(&call, "--resume"), None);
    assert_ne!(runs[3].session_id, runs[2].session_id);
    let prompt = prompt_of(&call);
    assert!(prompt.contains("the build is in ci.yml"), "{prompt}");
    assert_eq!(s.undo().await, Err("It has started fresh already.".into()));
}
