use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crew_core::agent::Runtime;
use crew_proto::UpdateState;
use crewd::cli_updates::{Latest, Updates, check, every_on, first_wait, merge};
use crewd::runtimes::{detect, spec};
use crewd::service::CliBins;

/// Copies the fake `name` into a folder of its own, so its state is the test's alone.
fn fake(dir: &Path, name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fake/{name}.sh"));
    let folder = dir.join(name);
    std::fs::create_dir_all(folder.join("state")).unwrap();
    let bin = folder.join(name);
    std::fs::copy(src, &bin).unwrap();
    bin
}

fn state(bin: &Path, file: &str, body: &str) {
    std::fs::write(bin.parent().unwrap().join("state").join(file), body).unwrap();
}

fn bins(dir: &Path) -> CliBins {
    CliBins {
        claude: Some(dir.join("no-claude")),
        codex: Some(dir.join("no-codex")),
        grok: Some(fake(dir, "grok")),
        agy: Some(fake(dir, "agy")),
        ..CliBins::default()
    }
}

#[tokio::test]
async fn detects_four_runtimes_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let found = detect(&bins(tmp.path())).await;
    let order: Vec<Runtime> = found.iter().map(|r| r.runtime.clone()).collect();
    assert_eq!(order, Runtime::ALL.to_vec());
    let grok = &found[2];
    assert!(grok.installed);
    assert_eq!(grok.version.as_deref(), Some("1.0.104"));
    assert_eq!(grok.signed_in, Some(true));
    let ids: Vec<&str> = grok.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["grok-4.7", "grok-4.7-build-fast", "grok-4.6"]);
    assert_eq!(found[3].version.as_deref(), Some("1.5.32"));
    assert_eq!(found[3].signed_in, Some(true));
    assert!(found.iter().all(|r| !r.install_url.is_empty()));
}

#[tokio::test]
async fn grok_signed_out_reads_not_authenticated() {
    let tmp = tempfile::tempdir().unwrap();
    let bins = bins(tmp.path());
    state(bins.grok.as_ref().unwrap(), "signed_out", "");
    let grok = &detect(&bins).await[2];
    assert_eq!(grok.signed_in, Some(false));
    assert!(grok.models.is_empty());
}

#[tokio::test]
async fn gemini_models_parse() {
    let tmp = tempfile::tempdir().unwrap();
    let gemini = &detect(&bins(tmp.path())).await[3];
    assert_eq!(gemini.models.len(), 4);
    assert_eq!(gemini.models[0].id, "gemini-4-hydrogen-high");
    assert_eq!(gemini.models[0].label, "Gemini 4 Hydrogen (High)");
}

#[tokio::test]
async fn gemini_signed_out_skips_models() {
    let tmp = tempfile::tempdir().unwrap();
    let bins = bins(tmp.path());
    state(bins.agy.as_ref().unwrap(), "signed_out", "");
    let gemini = &detect(&bins).await[3];
    assert_eq!(gemini.signed_in, Some(false));
    let calls = std::fs::read_to_string(tmp.path().join("agy/state/calls")).unwrap();
    assert!(!calls.contains("models"), "{calls}");
}

#[tokio::test]
async fn missing_cli_is_not_installed_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let bins = CliBins {
        claude: Some(tmp.path().join("a")),
        codex: Some(tmp.path().join("b")),
        grok: Some(tmp.path().join("c")),
        agy: Some(tmp.path().join("d")),
        ..CliBins::default()
    };
    let start = Instant::now();
    let found = detect(&bins).await;
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(found.len(), 4);
    assert!(found.iter().all(|r| !r.installed));
    assert_eq!(found[2].install_url, "https://x.ai/cli");
}

#[tokio::test]
async fn grok_update_available_parses() {
    let tmp = tempfile::tempdir().unwrap();
    let grok = fake(tmp.path(), "grok");
    let state = check(spec(&Runtime::Grok), &grok, None, &Latest::Off).await;
    assert_eq!(
        state,
        UpdateState::Available {
            to: Some("1.0.112".into())
        }
    );
}

#[tokio::test]
async fn offline_update_is_couldnt_check() {
    let tmp = tempfile::tempdir().unwrap();
    let grok = fake(tmp.path(), "grok");
    state(&grok, "offline", "");
    let state = check(spec(&Runtime::Grok), &grok, None, &Latest::Off).await;
    assert_eq!(state, UpdateState::CouldntCheck);
    // A known upgrade isn't forgotten over a failed check.
    let known = UpdateState::Available {
        to: Some("1.0.112".into()),
    };
    assert_eq!(merge(Some(&known), state.clone()), known);
    assert_eq!(
        merge(Some(&UpdateState::UpToDate), state),
        UpdateState::CouldntCheck
    );
}

/// A folder standing in for the web: each file is what a CLI's source serves.
fn feeds(dir: &Path, files: &[(&str, &str)]) -> Latest {
    let feeds = dir.join("feeds");
    std::fs::create_dir_all(&feeds).unwrap();
    for (name, body) in files {
        std::fs::write(feeds.join(name), body).unwrap();
    }
    Latest::Folder(feeds)
}

fn available(v: &str) -> UpdateState {
    UpdateState::Available { to: Some(v.into()) }
}

#[tokio::test]
async fn claude_reads_its_release_channel() {
    let tmp = tempfile::tempdir().unwrap();
    let latest = feeds(tmp.path(), &[("claude", "2.1.351\n")]);
    let claude = Path::new("/nonexistent/claude");
    let c = spec(&Runtime::ClaudeCode);
    assert_eq!(
        check(c, claude, Some("2.1.348"), &latest).await,
        available("2.1.351")
    );
    assert_eq!(
        check(c, claude, Some("2.1.351"), &latest).await,
        UpdateState::UpToDate
    );
}

#[tokio::test]
async fn codex_reads_the_npm_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let latest = feeds(
        tmp.path(),
        &[("codex", r#"{"name":"@openai/codex","version":"0.178.0"}"#)],
    );
    let codex = Path::new("/nonexistent/codex");
    let c = spec(&Runtime::Codex);
    assert_eq!(
        check(c, codex, Some("0.175.0"), &latest).await,
        available("0.178.0")
    );
    assert_eq!(
        check(c, codex, Some("0.180.0"), &latest).await,
        UpdateState::UpToDate,
        "newer than the registry"
    );
}

#[tokio::test]
async fn gemini_reads_the_releases_feed_and_only_asks_agy_its_version() {
    let tmp = tempfile::tempdir().unwrap();
    let agy = fake(tmp.path(), "agy");
    let c = spec(&Runtime::Gemini);
    let feed = |v: &str| {
        format!(r#"{{"latest":{{"cli":{{"version":"{v}"}},"ide":{{"version":"9.9.9"}}}}}}"#)
    };
    let behind = feeds(tmp.path(), &[("agy", &feed("1.5.30"))]);
    assert_eq!(check(c, &agy, None, &behind).await, UpdateState::UpToDate);
    let ahead = feeds(tmp.path(), &[("agy", &feed("1.5.40"))]);
    assert_eq!(check(c, &agy, None, &ahead).await, available("1.5.40"));
    let calls = std::fs::read_to_string(tmp.path().join("agy/state/calls")).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        ["--version", "--version"]
    );
}

#[tokio::test]
async fn versions_compare_by_number_and_a_bad_feed_couldnt_check() {
    let tmp = tempfile::tempdir().unwrap();
    let c = spec(&Runtime::ClaudeCode);
    let claude = Path::new("/nonexistent/claude");
    let ten = feeds(tmp.path(), &[("claude", "1.10.0")]);
    assert_eq!(
        check(c, claude, Some("1.9.9"), &ten).await,
        available("1.10.0")
    );
    let page = feeds(tmp.path(), &[("claude", "<html>Not available</html>")]);
    assert_eq!(
        check(c, claude, Some("1.9.9"), &page).await,
        UpdateState::CouldntCheck
    );
    let missing = Latest::Folder(tmp.path().join("nowhere"));
    assert_eq!(
        check(c, claude, Some("1.9.9"), &missing).await,
        UpdateState::CouldntCheck
    );
}

#[test]
fn a_curlrc_is_never_read() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join(".curlrc"), "write-out = \"LEAKED\"\n").unwrap();
    let feed = tmp.path().join("feed");
    std::fs::write(&feed, "2.1.351").unwrap();
    let out = std::process::Command::new("/usr/bin/curl")
        .args(crewd::cli_updates::curl_args(&format!(
            "file://{}",
            feed.display()
        )))
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2.1.351");
}

#[tokio::test]
async fn with_the_web_off_nothing_is_fetched_or_run() {
    let tmp = tempfile::tempdir().unwrap();
    let agy = fake(tmp.path(), "agy");
    let state = check(spec(&Runtime::Gemini), &agy, None, &Latest::Off).await;
    assert_eq!(state, UpdateState::CouldntCheck);
    assert!(!tmp.path().join("agy/state/calls").exists());
}

/// A clock that only moves when the loop sleeps: it notes each sleep and,
/// after `steps` of them, never wakes again.
type Nap = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
type Slept = std::sync::Arc<std::sync::Mutex<Vec<Duration>>>;

fn fake_clock(steps: usize) -> (Slept, impl FnMut(Duration) -> Nap) {
    let slept = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let s = slept.clone();
    let sleep = move |d: Duration| {
        let mut s = s.lock().unwrap();
        s.push(d);
        let wake = s.len() <= steps;
        Box::pin(async move {
            if !wake {
                std::future::pending::<()>().await;
            }
        }) as Nap
    };
    (slept, sleep)
}

#[tokio::test]
async fn update_checks_run_every_six_hours() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let ticks = std::sync::Arc::new(AtomicUsize::new(0));
    let t = ticks.clone();
    let (slept, sleep) = fake_clock(3);
    let six = Duration::from_secs(6 * 3600);
    let run = every_on(six, Duration::ZERO, sleep, move || {
        t.fetch_add(1, Ordering::SeqCst);
        async {}
    });
    let _ = tokio::time::timeout(Duration::from_millis(100), run).await;
    assert_eq!(*slept.lock().unwrap(), [Duration::ZERO, six, six, six]);
    assert_eq!(ticks.load(Ordering::SeqCst), 3, "at launch, 6 h and 12 h");
}

#[tokio::test]
async fn a_restart_waits_out_the_rest_of_six_hours() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hour = 3_600_000;
    let now = 100 * hour;
    let six = Duration::from_secs(6 * 3600);
    assert_eq!(
        first_wait(Some(now - 2 * hour), now),
        Duration::from_secs(4 * 3600)
    );
    assert_eq!(first_wait(Some(now - 7 * hour), now), Duration::ZERO);
    assert_eq!(first_wait(None, now), Duration::ZERO);
    assert_eq!(first_wait(Some(now + hour), now), six, "a clock set back");
    let ticks = std::sync::Arc::new(AtomicUsize::new(0));
    let t = ticks.clone();
    let (slept, sleep) = fake_clock(0);
    let run = every_on(
        six,
        first_wait(Some(now - 2 * hour), now),
        sleep,
        move || {
            t.fetch_add(1, Ordering::SeqCst);
            async {}
        },
    );
    let _ = tokio::time::timeout(Duration::from_millis(100), run).await;
    assert_eq!(ticks.load(Ordering::SeqCst), 0, "no check at the restart");
    assert_eq!(*slept.lock().unwrap(), [Duration::from_secs(4 * 3600)]);
}

#[test]
fn an_installed_version_that_caught_up_isnt_offered_again() {
    use crew_proto::RuntimeInfo;
    let updates = Updates::default();
    updates.record(&Runtime::Grok, available("1.0.112"), 42);
    let on = |version: &str| {
        let mut infos = vec![RuntimeInfo {
            checks_updates: true,
            version: Some(version.into()),
            ..RuntimeInfo::missing(Runtime::Grok)
        }];
        updates.apply(&mut infos);
        infos.remove(0).update
    };
    assert_eq!(on("1.0.104"), Some(available("1.0.112")));
    assert_eq!(on("1.0.112"), Some(UpdateState::UpToDate));
    assert_eq!(on("1.0.200"), Some(UpdateState::UpToDate));
}

#[test]
fn what_a_check_found_outlives_a_restart() {
    use crew_proto::RuntimeInfo;
    let before = Updates::default();
    before.record(&Runtime::Grok, available("1.0.112"), 42);
    let after = Updates::default();
    after.restore(&before.saved());
    let mut infos = vec![RuntimeInfo {
        checks_updates: true,
        ..RuntimeInfo::missing(Runtime::Grok)
    }];
    after.apply(&mut infos);
    assert_eq!(infos[0].update, Some(available("1.0.112")));
    assert_eq!(infos[0].checked_at, Some(42));
    after.restore("not json");
    assert_eq!(after.last_checked(), Some(42), "a bad save changes nothing");
}

mod upgrade {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
    use crew_core::event::RunStatus;
    use crew_core::ids::{AgentId, ChannelId, ProjectId, ThreadId};
    use crew_proto::{
        ClientMsg, CrewMcp, PROTO_VERSION, Request, RuntimeInfo, ServerMsg, UpgradeAnswer,
        read_frame, write_frame,
    };
    use crewd::{ServeOptions, serve};
    use tempfile::TempDir;
    use tokio::net::UnixStream;
    use tokio::time::timeout;

    const WAIT: Duration = Duration::from_secs(10);

    /// A claude whose runs wait for `state/release`, and whose `update`
    /// moves `--version` from 1.0.0 to 2.0.0.
    fn upgradable_claude(dir: &Path) -> PathBuf {
        let s = dir.join("state");
        std::fs::create_dir_all(&s).unwrap();
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let ok = manifest.join("tests/fake/claude_ok.sh");
        let fixture = manifest.join("../crew-core/tests/fixtures/claude/read_file.jsonl");
        let bin = dir.join("claude");
        std::fs::write(
            &bin,
            format!(
                r#"#!/bin/sh
S='{s}'
case "$1" in
  --version) cat "$S/version" 2>/dev/null || echo "1.0.0 (Claude Code)";;
  auth) exit 0;;
  update)
    echo update >> "$S/upgrades"
    echo "Updating Claude Code"
    sleep "$(cat "$S/upgrade_sleep" 2>/dev/null || echo 0)"
    echo "2.0.0 (Claude Code)" > "$S/version"
    if [ -f "$S/linger" ]; then sleep 600 & echo $! > "$S/linger_pid"; fi
    echo "Updated to 2.0.0" >&2;;
  *)
    echo run >> "$S/runs"
    while [ ! -f "$S/release" ]; do sleep 0.05; done
    exec '{ok}' '{fixture}';;
esac
"#,
                s = s.display(),
                ok = ok.display(),
                fixture = fixture.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    struct Daemon {
        _tmp: TempDir,
        home: PathBuf,
    }

    impl Daemon {
        async fn start(claude: PathBuf) -> Daemon {
            Daemon::start_bins(claude, PathBuf::from("/nonexistent/grok")).await
        }

        async fn start_bins(claude: PathBuf, grok: PathBuf) -> Daemon {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("crew");
            let path = home.clone();
            tokio::spawn(async move {
                let opts = ServeOptions {
                    no_title_runs: true,
                    claude_bin: Some(claude),
                    codex_bin: Some(PathBuf::from("/nonexistent/codex")),
                    grok_bin: Some(grok),
                    agy_bin: Some(PathBuf::from("/nonexistent/agy")),
                    crew_mcp_bin: None,
                    ..Default::default()
                };
                serve(&path, opts).await.unwrap();
            });
            let sock = home.join("crewd.sock");
            timeout(WAIT, async {
                while UnixStream::connect(&sock).await.is_err() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("crewd did not start");
            Daemon { _tmp: tmp, home }
        }

        async fn client(&self) -> Client {
            let stream = UnixStream::connect(self.home.join("crewd.sock"))
                .await
                .unwrap();
            let mut c = Client {
                stream,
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
        async fn call(&mut self, req: Request) -> Result<serde_json::Value, String> {
            let id = self.next_id;
            self.next_id += 1;
            write_frame(&mut self.stream, &ClientMsg::Request { id, req })
                .await
                .unwrap();
            loop {
                let msg = timeout(WAIT, read_frame(&mut self.stream))
                    .await
                    .expect("timed out waiting for a response")
                    .unwrap()
                    .expect("connection closed");
                match msg {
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
                    timeout(WAIT, read_frame(&mut self.stream))
                        .await
                        .expect("timed out waiting for crewd")
                        .unwrap()
                        .expect("connection closed")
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
    }

    #[tokio::test]
    async fn a_check_before_any_probe_runs_only_the_check() {
        let tmp = tempfile::tempdir().unwrap();
        let grok = super::fake(tmp.path(), "grok");
        let d = Daemon::start_bins(PathBuf::from("/nonexistent/claude"), grok).await;
        let mut c = d.client().await;
        let calls =
            || std::fs::read_to_string(tmp.path().join("grok/state/calls")).unwrap_or_default();
        let _: Vec<RuntimeInfo> = c.ok(Request::CheckUpdates).await;
        assert_eq!(
            calls().lines().collect::<Vec<_>>(),
            ["update --check --json"]
        );
        let later: Vec<RuntimeInfo> = c.ok(Request::Runtimes).await;
        let grok = later.iter().find(|i| i.runtime == Runtime::Grok).unwrap();
        assert!(
            matches!(grok.update, Some(crew_proto::UpdateState::Available { .. })),
            "{:?}",
            grok.update
        );
        assert!(grok.version.is_some(), "the probe still fills the rest");
    }

    #[tokio::test]
    async fn only_the_runtimes_page_asks_each_cli_for_its_mcp_list() {
        let tmp = tempfile::tempdir().unwrap();
        let grok = super::fake(tmp.path(), "grok");
        let d = Daemon::start_bins(PathBuf::from("/nonexistent/claude"), grok).await;
        let mut c = d.client().await;
        let calls =
            || std::fs::read_to_string(tmp.path().join("grok/state/calls")).unwrap_or_default();
        let grok_mcp = |list: Vec<RuntimeInfo>| {
            list.into_iter()
                .find(|i| i.runtime == Runtime::Grok)
                .unwrap()
                .crew_mcp
        };
        let _: Vec<RuntimeInfo> = c.ok(Request::Runtimes).await;
        assert!(!calls().contains("mcp "), "{}", calls());
        let page: Vec<RuntimeInfo> = c.ok(Request::RuntimeConnections).await;
        assert!(calls().contains("mcp list --json"), "{}", calls());
        assert_eq!(grok_mcp(page), CrewMcp::NotConnected);
        let again: Vec<RuntimeInfo> = c.ok(Request::Runtimes).await;
        assert_eq!(
            grok_mcp(again),
            CrewMcp::NotConnected,
            "kept, not asked again"
        );
        assert_eq!(calls().matches("mcp list").count(), 1);
    }

    async fn setup(c: &mut Client, root: &Path) -> ThreadId {
        std::fs::create_dir_all(root).unwrap();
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
        let _: AgentId = c
            .ok(Request::CreateAgent {
                spec: AgentSpec {
                    name: "Forge".into(),
                    role: "Builds things".into(),
                    runtime: Runtime::ClaudeCode,
                    model: "haiku".into(),
                    instructions: String::new(),
                    permission_mode: PermissionMode::ReadOnly,
                    allowed_tools: vec![],
                    handoff_policy: None,
                    handoff_budget: None,
                    max_run_minutes: 20,
                    effort: None,
                    compact_at: None,
                },
            })
            .await;
        let thread = c
            .ok(Request::CreateThread {
                channel,
                title: "t".into(),
                first_line: false,
            })
            .await;
        c.call(Request::SubscribeAll).await.unwrap();
        thread
    }

    async fn post(c: &mut Client, thread: ThreadId) {
        c.call(Request::PostMessage {
            thread,
            body: "@Forge look".into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        })
        .await
        .unwrap();
    }

    fn is_status(m: &ServerMsg, want: RunStatus) -> bool {
        matches!(m, ServerMsg::RunStatus { status, .. } if *status == want)
    }

    fn lines(path: &Path) -> usize {
        std::fs::read_to_string(path).map_or(0, |s| s.lines().count())
    }

    fn upgrade_req() -> Request {
        Request::UpgradeCli {
            runtime: Runtime::ClaudeCode,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn upgrade_waits_for_the_run_then_starts_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let d = Daemon::start(upgradable_claude(dir.path())).await;
        let mut c = d.client().await;
        let thread = setup(&mut c, &dir.path().join("repo")).await;
        post(&mut c, thread).await;
        c.until(|m| is_status(m, RunStatus::Working)).await;

        let answer: UpgradeAnswer = c.ok(upgrade_req()).await;
        assert_eq!(
            answer,
            UpgradeAnswer::UpgradeQueued {
                waiting_on: vec!["Forge".into()]
            }
        );
        let again: UpgradeAnswer = c.ok(upgrade_req()).await;
        assert_eq!(again, UpgradeAnswer::AlreadyPending);
        assert_eq!(lines(&state.join("upgrades")), 0, "not while Forge works");

        std::fs::write(state.join("upgrade_sleep"), "1").unwrap();
        std::fs::write(state.join("release"), "").unwrap();
        c.until(|m| matches!(m, ServerMsg::UpgradeOutput { .. }))
            .await;
        let during: UpgradeAnswer = c.ok(upgrade_req()).await;
        assert_eq!(during, UpgradeAnswer::AlreadyPending);
        c.until(|m| matches!(m, ServerMsg::UpgradeDone { .. }))
            .await;
        assert_eq!(lines(&state.join("upgrades")), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn run_waits_while_upgrading() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let d = Daemon::start(upgradable_claude(dir.path())).await;
        std::fs::write(state.join("release"), "").unwrap();
        std::fs::write(state.join("upgrade_sleep"), "1").unwrap();
        let mut c = d.client().await;
        let thread = setup(&mut c, &dir.path().join("repo")).await;

        let answer: UpgradeAnswer = c.ok(upgrade_req()).await;
        assert_eq!(answer, UpgradeAnswer::UpgradeStarted);
        post(&mut c, thread).await;
        let seen = c
            .until(|m| matches!(m, ServerMsg::UpgradeDone { .. }))
            .await;
        assert!(
            !seen.iter().any(|m| is_status(m, RunStatus::Working)),
            "the run waited"
        );
        assert_eq!(lines(&state.join("runs")), 0);
        let told = seen.iter().filter(|m| {
            matches!(m, ServerMsg::Message { message, .. }
                if message.body == "Waiting for the Claude Code upgrade.")
        });
        assert_eq!(told.count(), 1);
        c.until(|m| is_status(m, RunStatus::Done)).await;
        assert_eq!(lines(&state.join("runs")), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_updater_that_leaves_a_child_behind_still_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let claude = upgradable_claude(dir.path());
        std::fs::write(dir.path().join("state/linger"), "").unwrap();
        let d = Daemon::start(claude).await;
        let mut c = d.client().await;
        c.call(Request::SubscribeAll).await.unwrap();
        let _: UpgradeAnswer = c.ok(upgrade_req()).await;
        let seen = c
            .until(|m| matches!(m, ServerMsg::UpgradeDone { .. }))
            .await;
        assert!(matches!(
            seen.last(),
            Some(ServerMsg::UpgradeDone { ok: true, .. })
        ));
        let pid = std::fs::read_to_string(dir.path().join("state/linger_pid")).unwrap();
        let alive = || {
            std::process::Command::new("kill")
                .args(["-0", pid.trim()])
                .status()
                .unwrap()
                .success()
        };
        timeout(WAIT, async {
            while alive() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the updater's child was left running");
    }

    #[tokio::test]
    async fn an_upgrade_is_still_up_to_date_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let d = Daemon::start(upgradable_claude(dir.path())).await;
        let mut c = d.client().await;
        c.call(Request::SubscribeAll).await.unwrap();
        let _: UpgradeAnswer = c.ok(upgrade_req()).await;
        c.until(|m| matches!(m, ServerMsg::UpgradeDone { ok: true, .. }))
            .await;
        // What a restarted crewd starts from.
        let store = crew_core::store::Store::open(&d.home.join("crew.db")).unwrap();
        let saved = store.cli_updates_found().unwrap().unwrap_or_default();
        let after = crewd::cli_updates::Updates::default();
        after.restore(&saved);
        let mut infos = vec![RuntimeInfo {
            checks_updates: true,
            version: Some("2.0.0".into()),
            ..RuntimeInfo::missing(Runtime::ClaudeCode)
        }];
        after.apply(&mut infos);
        assert_eq!(infos[0].update, Some(crew_proto::UpdateState::UpToDate));
    }

    #[tokio::test]
    async fn upgrade_reprobes_version() {
        let dir = tempfile::tempdir().unwrap();
        let d = Daemon::start(upgradable_claude(dir.path())).await;
        let mut c = d.client().await;
        c.call(Request::SubscribeAll).await.unwrap();
        let answer: UpgradeAnswer = c.ok(upgrade_req()).await;
        assert_eq!(answer, UpgradeAnswer::UpgradeStarted);
        let seen = c
            .until(|m| matches!(m, ServerMsg::RuntimesChanged { .. }))
            .await;
        let done = seen.iter().find_map(|m| match m {
            ServerMsg::UpgradeDone { ok, version, .. } => Some((*ok, version.clone())),
            _ => None,
        });
        assert_eq!(done, Some((true, Some("2.0.0".into()))));
        let output: Vec<&str> = seen
            .iter()
            .filter_map(|m| match m {
                ServerMsg::UpgradeOutput { line, .. } => Some(line.as_str()),
                _ => None,
            })
            .collect();
        assert!(output.contains(&"Updating Claude Code"), "{output:?}");
        assert!(
            output.contains(&"Updated to 2.0.0"),
            "stderr too: {output:?}"
        );
        let Some(ServerMsg::RuntimesChanged { runtimes }) = seen.last() else {
            unreachable!()
        };
        assert_eq!(runtimes[0].version.as_deref(), Some("2.0.0"));
    }
}

mod connect {
    use std::path::Path;

    use crew_core::agent::Runtime;
    use crew_proto::{ConnectScopes, CrewMcp};
    use crewd::cli_connect::{connect, connect_command, crew_mcp_state, disconnect};

    use super::{fake, state};

    const CREW_MCP: &str = "/Applications/Crew.app/Contents/MacOS/crew-mcp";

    fn tail(r: &Runtime) -> Vec<String> {
        connect_command(r, Path::new(CREW_MCP), &ConnectScopes::default())
    }

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn connect_command_for_each_cli() {
        let end = format!("-- {CREW_MCP} --control --tools read,work");
        assert_eq!(
            tail(&Runtime::ClaudeCode),
            words(&format!("claude mcp add -s user crew {end}"))
        );
        assert_eq!(
            tail(&Runtime::Codex),
            words(&format!("codex mcp add crew {end}"))
        );
        assert_eq!(
            tail(&Runtime::Grok),
            words(&format!("grok mcp add crew {end}"))
        );
        assert_eq!(
            tail(&Runtime::Gemini),
            words(&format!("agy mcp add crew {end}"))
        );
        let all = ConnectScopes {
            read: true,
            work: true,
            window: true,
        };
        let argv = connect_command(&Runtime::Grok, Path::new(CREW_MCP), &all);
        assert_eq!(argv.last().unwrap(), "read,work,window");
    }

    #[test]
    fn window_scope_off_by_default() {
        let scopes = ConnectScopes::default();
        assert!(scopes.read && scopes.work && !scopes.window);
    }

    #[tokio::test]
    async fn stale_entry_is_replaced_not_duplicated() {
        let tmp = tempfile::tempdir().unwrap();
        let grok = fake(tmp.path(), "grok");
        let ours = tmp.path().join("crew-mcp");
        std::fs::write(&ours, "").unwrap();
        state(
            &grok,
            "mcp.json",
            r#"[{"name":"crew","command":"/old/Crew.app/Contents/MacOS/crew-mcp","args":["--control"],"enabled":true,"scope":"user"}]"#,
        );
        assert_eq!(
            crew_mcp_state(&Runtime::Grok, &grok, Some(&ours)).await,
            CrewMcp::Stale
        );
        connect(
            &Runtime::Grok,
            &grok,
            &ours,
            None,
            &ConnectScopes::default(),
        )
        .await
        .unwrap();
        let calls = std::fs::read_to_string(tmp.path().join("grok/state/calls")).unwrap();
        let mcp: Vec<&str> = calls.lines().filter(|l| l.starts_with("mcp ")).collect();
        assert_eq!(
            mcp,
            [
                "mcp list --json".to_string(),
                "mcp list --json".to_string(),
                "mcp remove crew".to_string(),
                format!(
                    "mcp add crew -- {} --control --tools read,work",
                    ours.display()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn connected_and_not_connected_read_from_mcp_list() {
        let tmp = tempfile::tempdir().unwrap();
        let agy = fake(tmp.path(), "agy");
        let ours = tmp.path().join("crew-mcp");
        std::fs::write(&ours, "").unwrap();
        assert_eq!(
            crew_mcp_state(&Runtime::Gemini, &agy, Some(&ours)).await,
            CrewMcp::NotConnected
        );
        state(
            &agy,
            "mcp_list",
            &format!(
                "NAME  TYPE   STATUS   COMMAND/URL\ncrew  stdio  enabled  {} --control --tools read,work\n",
                ours.display()
            ),
        );
        assert_eq!(
            crew_mcp_state(&Runtime::Gemini, &agy, Some(&ours)).await,
            CrewMcp::Connected
        );
    }

    #[tokio::test]
    async fn disconnect_removes() {
        let tmp = tempfile::tempdir().unwrap();
        let agy = fake(tmp.path(), "agy");
        disconnect(&Runtime::Gemini, &agy).await.unwrap();
        let calls = std::fs::read_to_string(tmp.path().join("agy/state/calls")).unwrap();
        assert_eq!(calls.lines().collect::<Vec<_>>(), ["mcp remove crew"]);
    }
}
