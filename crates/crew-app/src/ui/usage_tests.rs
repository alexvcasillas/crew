use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crew_core::event::RunStatus;
use crew_core::store::StoredRun;
use crew_proto::{Request, UsageSummary};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::common::now_ms;
use super::test_ui::{
    WAIT, click, description_of, has, label_of, open_tall, press, wait_until, wait_within,
};
use super::thread_tests::{World, ask, world};
use super::usage::{day_starts, day_starts_between, money};
use super::workspace::Workspace;
use crate::client::ClientHandle;
use crate::test_support::{Daemon, fake_claude, short_home};

const HOUR: i64 = 3_600_000;

/// A temp folder with a Claude root and a Codex home for crewd to index,
/// and Crew's own home.
pub(super) struct Logs {
    pub tmp: tempfile::TempDir,
    pub home: tempfile::TempDir,
}

impl Logs {
    pub fn new() -> Logs {
        Logs {
            tmp: tempfile::tempdir().unwrap(),
            home: short_home(),
        }
    }

    pub fn claude_projects(&self) -> PathBuf {
        self.tmp.path().join("claude/projects/-work-demo")
    }

    pub fn put_claude(&self, name: &str, lines: &[String]) {
        let dir = self.claude_projects();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
    }

    pub fn append_claude(&self, name: &str, line: &str) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(self.claude_projects().join(name))
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    pub fn options(&self) -> crewd::UsageOptions {
        crewd::UsageOptions {
            claude_roots: vec![self.tmp.path().join("claude")],
            codex_home: Some(self.tmp.path().join("codex")),
            rescan: Duration::from_millis(100),
            index: crewd::IndexOptions {
                pause: Duration::ZERO,
                background: false,
                ..crewd::IndexOptions::default()
            },
            ..crewd::UsageOptions::off()
        }
    }

    pub fn start(&self, claude: Option<PathBuf>) -> Daemon {
        self.start_with(claude, self.options())
    }

    pub fn start_with(&self, claude: Option<PathBuf>, usage: crewd::UsageOptions) -> Daemon {
        Daemon::start_with_options(
            self.home.path().to_path_buf(),
            crewd::ServeOptions {
                no_title_runs: true,
                claude_bin: Some(claude.unwrap_or_else(|| "/nonexistent/claude".into())),
                usage,
                ..Default::default()
            },
        )
    }

    /// A fake claude that logs one assistant line for the session Crew gives it.
    pub fn crew_claude(&self, model: &str, input: u64, output: u64) -> PathBuf {
        let dir = self.claude_projects();
        std::fs::create_dir_all(&dir).unwrap();
        let log = claude_line("SID", "msg_SID", model, now_ms(), input, 0, output)
            .replace("SID", "'\"$SID\"'");
        let init = r#"{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"SID","model":"claude-sonnet-5","tools":[]}"#;
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"session_id":"SID"}"#;
        let quoted = |l: &str| format!("'{}'", l.replace("SID", "'\"$SID\"'"));
        let run = format!(
            "SID=s\nwhile [ $# -gt 0 ]; do [ \"$1\" = --session-id ] && SID=\"$2\"; shift; done\nprintf '%s\\n' '{log}' > '{}/'\"$SID\".jsonl\nprintf '%s\\n' {} {}\n",
            dir.display(),
            quoted(init),
            quoted(result),
        );
        fake_claude(self.tmp.path(), &run)
    }
}

pub(super) fn claude_line(
    session: &str,
    id: &str,
    model: &str,
    at_ms: i64,
    input: u64,
    cache_read: u64,
    output: u64,
) -> String {
    use chrono::{SecondsFormat, TimeZone as _, Utc};
    let at = Utc
        .timestamp_millis_opt(at_ms)
        .unwrap()
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    format!(
        r#"{{"type":"assistant","sessionId":"{session}","timestamp":"{at}","message":{{"id":"{id}","model":"{model}","usage":{{"input_tokens":{input},"cache_read_input_tokens":{cache_read},"output_tokens":{output}}}}}}}"#
    )
}

/// Two terminal sessions from the last day.
pub(super) fn terminal_logs(logs: &Logs) {
    let now = now_ms();
    logs.put_claude(
        "term-1.jsonl",
        &[
            claude_line(
                "term-1",
                "m1",
                "claude-sonnet-5",
                now - 2 * HOUR,
                200_000,
                900_000,
                20_000,
            ),
            claude_line(
                "term-1",
                "m2",
                "claude-opus-5",
                now - HOUR,
                100_000,
                0,
                10_000,
            ),
        ],
    );
    logs.put_claude(
        "term-2.jsonl",
        &[claude_line(
            "term-2",
            "m3",
            "claude-sonnet-5",
            now - HOUR,
            50_000,
            0,
            5_000,
        )],
    );
}

/// What crewd says now about the last `days` local days.
pub(super) fn summary_now(client: &ClientHandle, days: usize) -> UsageSummary {
    ask(
        client,
        Request::UsageSummary {
            day_starts_ms: day_starts(now_ms(), days),
            until_ms: now_ms(),
        },
    )
}

pub(super) fn run_done(w: &World) {
    let started = std::time::Instant::now();
    loop {
        let runs: Vec<StoredRun> = w.ask(Request::ListRuns { status: None });
        if runs
            .iter()
            .any(|r| r.thread == w.thread && r.status == RunStatus::Done)
        {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "the run did not end"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn open_usage(
    cx: &mut TestAppContext,
    home: &Path,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let (window, ws) = open_tall(cx, home);
    press(cx, window, "cmd-2");
    click(cx, window, "running-tab-usage");
    wait_until(cx, "the usage cards", |cx| {
        has(cx, window, "usage-card-total")
    });
    (window, ws)
}

pub(super) fn wait_description(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: &str,
    mut ok: impl FnMut(&str) -> bool,
) -> String {
    let mut last = String::new();
    wait_until(cx, &format!("{id} to read right"), |cx| {
        last = description_of(cx, window, id.to_string()).unwrap_or_default();
        ok(&last)
    });
    last
}

/// "$28.75 · …" in micros.
pub(super) fn money_micros(text: &str) -> u64 {
    let n = text
        .split(' ')
        .next()
        .unwrap()
        .trim_start_matches('$')
        .replace(',', "");
    (n.parse::<f64>().unwrap() * 1e6).round() as u64
}

fn crew_world(logs: &Logs) -> (Daemon, World) {
    terminal_logs(logs);
    let daemon = logs.start(Some(logs.crew_claude("claude-sonnet-5", 300_000, 30_000)));
    let w = world(logs.home.path(), &logs.tmp.path().join("repo"), &["Forge"]);
    w.post("@Forge go");
    run_done(&w);
    (daemon, w)
}

#[gpui_kit::test]
fn the_tab_shows_global_numbers_and_crews_share(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = crew_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let mut want = String::new();
    wait_until(cx, "the totals from crewd", |cx| {
        let s = summary_now(&w.client, 7);
        want = format!(
            "{} · API estimate ⓘ · {} sessions",
            money(s.totals.cost_micros),
            s.totals.sessions
        );
        s.crew.runs == 1
            && description_of(cx, window, "usage-card-total").as_deref() == Some(want.as_str())
    });
    assert_eq!(
        label_of(cx, window, "usage-card-total").as_deref(),
        Some("Total")
    );
    let s = summary_now(&w.client, 7);
    assert_eq!(s.totals.sessions, 3);
    let crew = description_of(cx, window, "usage-card-crew").unwrap();
    assert!(
        crew.contains("% of total · Crew vs your terminal"),
        "{crew}"
    );
    assert!(crew.starts_with(&money(s.crew.cost_micros)), "{crew}");
    let per_run = description_of(cx, window, "usage-card-per-run").unwrap();
    assert_eq!(per_run, format!("{} · 1 run", money(s.crew.cost_micros)));
    let savings = description_of(cx, window, "usage-card-savings").unwrap();
    assert_eq!(
        savings,
        format!("{} · saved by cached input", money(s.totals.savings_micros))
    );
    assert!(s.totals.savings_micros > 0);
    for key in ["total", "crew", "savings", "per-run"] {
        assert!(has(cx, window, format!("usage-trend-{key}")), "{key}");
    }
}

#[gpui_kit::test]
fn crews_share_is_never_more_than_the_total(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, _w) = crew_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_description(cx, window, "usage-card-crew", |d| !d.starts_with("$0.00"));
    let total = money_micros(&description_of(cx, window, "usage-card-total").unwrap());
    let crew = money_micros(&description_of(cx, window, "usage-card-crew").unwrap());
    assert!(crew > 0 && crew <= total, "crew {crew} of {total}");
}

#[gpui_kit::test]
fn changing_range_and_unit_asks_again_and_is_remembered(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    assert_eq!(
        label_of(cx, window, "usage-range-week").as_deref(),
        Some("7 days (selected)")
    );
    assert_eq!(
        label_of(cx, window, "usage-unit-cost").as_deref(),
        Some("$ (selected)")
    );
    let cost = wait_description(cx, window, "usage-card-total", |d| {
        d.starts_with('$') && !d.starts_with("$0.00")
    });
    click(cx, window, "usage-range-month");
    assert_eq!(
        label_of(cx, window, "usage-range-month").as_deref(),
        Some("30 days (selected)")
    );
    assert_eq!(
        label_of(cx, window, "usage-range-week").as_deref(),
        Some("7 days")
    );
    click(cx, window, "usage-unit-tokens");
    let tokens = wait_description(cx, window, "usage-card-total", |d| {
        d.contains("tokens processed")
    });
    assert_ne!(cost, tokens);
    assert!(tokens.starts_with("1.3M"), "{tokens}");
    let prefs = crate::prefs::read(logs.home.path(), "usage").unwrap();
    assert_eq!(prefs["range"], "month");
    assert_eq!(prefs["unit"], "tokens");

    let (again, _) = open_usage(cx, logs.home.path());
    assert_eq!(
        label_of(cx, again, "usage-range-month").as_deref(),
        Some("30 days (selected)")
    );
    assert_eq!(
        label_of(cx, again, "usage-unit-tokens").as_deref(),
        Some("Tokens (selected)")
    );
}

#[gpui_kit::test]
fn all_starts_at_the_first_day_with_data(cx: &mut TestAppContext) {
    use chrono::{Local, TimeZone as _};
    let logs = Logs::new();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crew-core/tests/fixtures/usage/claude-session.jsonl");
    std::fs::create_dir_all(logs.claude_projects()).unwrap();
    std::fs::copy(fixture, logs.claude_projects().join("sess-0001.jsonl")).unwrap();
    let _daemon = logs.start(None);
    let (window, ws) = open_usage(cx, logs.home.path());
    click(cx, window, "usage-range-all");
    // 2026-10-20T09:00Z, the fixture's first line.
    let first = 1_792_486_800_000;
    let day = |ms: i64| Local.timestamp_millis_opt(ms).unwrap().date_naive();
    let want = (day(now_ms()) - day(first)).num_days() as usize + 1;
    assert_eq!(day_starts_between(first, now_ms()).len(), want);
    wait_until(cx, "the whole history", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.running
                .as_ref()
                .and_then(|v| v.usage_tab.summary.as_ref())
                .is_some_and(|s| s.days.len() == want && s.totals.tokens.processed() > 0)
        })
    });
    let first_shown = ws.read_with(cx, |ws, _| ws.running.as_ref().unwrap().usage_tab.first_ms);
    assert_eq!(first_shown, Some(first));
}

#[gpui_kit::test]
fn an_empty_mac_says_no_usage_yet(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "the empty note", |cx| has(cx, window, "usage-empty"));
    assert_eq!(
        label_of(cx, window, "usage-empty").as_deref(),
        Some("No usage yet")
    );
    for key in ["total", "crew", "savings"] {
        let d = description_of(cx, window, format!("usage-card-{key}")).unwrap();
        assert!(d.starts_with("$0.00"), "{key}: {d}");
        assert!(!d.contains("NaN"), "{key}: {d}");
    }
    assert_eq!(
        description_of(cx, window, "usage-card-per-run").as_deref(),
        Some("— · No runs yet")
    );
    assert_eq!(
        description_of(cx, window, "usage-card-limit").as_deref(),
        Some("— · No limits yet")
    );
    assert_eq!(
        description_of(cx, window, "usage-chart").as_deref(),
        Some("$0.00")
    );
    assert!(!has(cx, window, "usage-error"));
}

/// The total once all of `terminal_logs` is in it, not just the first file.
fn both_sessions_read(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    wait_description(cx, window, "usage-card-total", |d| d.contains("2 sessions"))
}

#[gpui_kit::test]
fn a_failed_ask_keeps_what_was_shown(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let logs = Logs::new();
    terminal_logs(&logs);
    let crewd_home = short_home();
    let _daemon = Daemon::start_with_options(
        crewd_home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            usage: logs.options(),
            ..Default::default()
        },
    );
    let (failing, _) = crate::test_support::failing_proxy(
        &logs.home.path().join("crewd.sock"),
        crewd_home.path().join("crewd.sock"),
        |req| matches!(req, Request::UsageSummary { .. }),
    );
    let (window, _ws) = open_usage(cx, logs.home.path());
    let before = both_sessions_read(cx, window);
    failing.store(true, Ordering::SeqCst);
    click(cx, window, "usage-range-today");
    wait_until(cx, "the error", |cx| has(cx, window, "usage-error"));
    assert_eq!(
        description_of(cx, window, "usage-card-total").as_deref(),
        Some(before.as_str())
    );
    failing.store(false, Ordering::SeqCst);
    click(cx, window, "usage-range-week");
    wait_until(cx, "the error to clear", |cx| {
        !has(cx, window, "usage-error")
    });
}

#[gpui_kit::test]
fn a_new_log_line_updates_the_cards(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let before = both_sessions_read(cx, window);
    logs.append_claude(
        "term-2.jsonl",
        &claude_line(
            "term-2",
            "m4",
            "claude-opus-5",
            now_ms(),
            400_000,
            0,
            40_000,
        ),
    );
    let after = wait_description(cx, window, "usage-card-total", |d| d != before);
    assert!(
        money_micros(&after) > money_micros(&before),
        "{before} -> {after}"
    );
}

fn usage_fixture(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crew-core/tests/fixtures/usage")
            .join(name),
    )
    .unwrap()
}

fn iso(ms: i64) -> String {
    use chrono::{SecondsFormat, TimeZone as _, Utc};
    Utc.timestamp_millis_opt(ms)
        .unwrap()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Claude's usage reply with the session and weekly windows at these
/// percents, resetting at these times.
pub(super) fn claude_usage(session: (f32, i64), weekly: (f32, i64)) -> String {
    let mut v: serde_json::Value =
        serde_json::from_str(&usage_fixture("claude-usage.json")).unwrap();
    v["five_hour"]["utilization"] = session.0.into();
    v["five_hour"]["resets_at"] = iso(session.1).into();
    v["seven_day"]["utilization"] = weekly.0.into();
    v["seven_day"]["resets_at"] = iso(weekly.1).into();
    for l in v["limits"].as_array_mut().unwrap() {
        l["resets_at"] = iso(weekly.1).into();
    }
    v.to_string()
}

pub(super) fn codex_usage(session: (f32, i64), weekly: (f32, i64)) -> String {
    let mut v: serde_json::Value =
        serde_json::from_str(&usage_fixture("codex-usage.json")).unwrap();
    let r = &mut v["rate_limit"];
    r["primary_window"]["used_percent"] = session.0.into();
    r["primary_window"]["reset_at"] = (session.1 / 1000).into();
    r["secondary_window"]["used_percent"] = weekly.0.into();
    r["secondary_window"]["reset_at"] = (weekly.1 / 1000).into();
    v.to_string()
}

fn base64url(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

#[derive(Debug)]
pub(super) struct FakeLogin {
    pub claude: std::sync::Mutex<Result<String, crewd::CredentialError>>,
    pub codex: std::sync::Mutex<Result<Vec<u8>, crewd::CredentialError>>,
}

impl FakeLogin {
    pub fn new(claude_expires_ms: Option<i64>, codex: bool) -> std::sync::Arc<Self> {
        let claude = claude_expires_ms
            .map(|at| {
                format!(
                    r#"{{"claudeAiOauth":{{"accessToken":"tok","expiresAt":{at},"subscriptionType":"team"}}}}"#
                )
            })
            .ok_or(crewd::CredentialError::NotFound);
        let jwt = format!(
            "e30.{}.sig",
            base64url(format!(r#"{{"exp":{}}}"#, now_ms() / 1000 + 3600).as_bytes())
        );
        let codex = codex
            .then(|| {
                format!(r#"{{"tokens":{{"access_token":"{jwt}","account_id":"acct"}}}}"#)
                    .into_bytes()
            })
            .ok_or(crewd::CredentialError::NotFound);
        std::sync::Arc::new(FakeLogin {
            claude: claude.into(),
            codex: codex.into(),
        })
    }
}

impl crewd::Credentials for FakeLogin {
    fn keychain(&self, _service: &str) -> Result<String, crewd::CredentialError> {
        self.claude.lock().unwrap().clone()
    }
    fn file(&self, _path: &Path) -> Result<Vec<u8>, crewd::CredentialError> {
        self.codex.lock().unwrap().clone()
    }
}

#[derive(Debug, Default)]
pub(super) struct FakeHttp {
    pub claude: std::sync::Mutex<String>,
    pub codex: std::sync::Mutex<String>,
}

impl FakeHttp {
    pub fn new(claude: String, codex: String) -> std::sync::Arc<Self> {
        std::sync::Arc::new(FakeHttp {
            claude: claude.into(),
            codex: codex.into(),
        })
    }
}

impl crewd::HttpGet for FakeHttp {
    fn get(
        &self,
        url: &str,
        _headers: &[(String, String)],
    ) -> Result<crewd::HttpReply, crewd::HttpError> {
        let body = if url.contains("anthropic") {
            self.claude.lock().unwrap().clone()
        } else {
            self.codex.lock().unwrap().clone()
        };
        Ok(crewd::HttpReply {
            status: 200,
            retry_after_secs: None,
            body: body.into_bytes(),
        })
    }
}

impl Logs {
    pub fn start_live(
        &self,
        claude: Option<PathBuf>,
        login: std::sync::Arc<FakeLogin>,
        http: std::sync::Arc<FakeHttp>,
    ) -> Daemon {
        self.start_with(
            claude,
            crewd::UsageOptions {
                credentials: Some(login),
                http: Some(http),
                ..self.options()
            },
        )
    }
}

fn wait_limit(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> String {
    wait_until(cx, id, |cx| has(cx, window, id.to_string()));
    description_of(cx, window, id.to_string()).unwrap_or_default()
}

const WEEK: i64 = 7 * 24 * HOUR;

#[gpui_kit::test]
fn limits_sit_under_the_cards_and_show_pace_tick_and_source(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let now = now_ms();
    // 40% of the 5 hours gone: 18% used is under pace.
    let http = FakeHttp::new(
        claude_usage((18., now + 3 * HOUR), (8., now + WEEK / 2)),
        String::new(),
    );
    let _daemon = logs.start_live(None, FakeLogin::new(Some(now + HOUR), false), http);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let session = wait_limit(cx, window, "usage-limit-claude-session");
    assert!(
        session.starts_with("18% · Under pace · Resets in 2h 5"),
        "{session}"
    );
    assert_eq!(
        label_of(cx, window, "usage-limit-claude-session").as_deref(),
        Some("Session 5h")
    );
    assert!(has(cx, window, "usage-limit-claude-weekly"));
    assert!(has(cx, window, "usage-limit-claude-weekly.fable"));
    assert!(has(cx, window, "usage-limit-claude-session-tick"));
    assert!(!has(cx, window, "usage-limit-claude-session-hatch"));
    assert_eq!(
        label_of(cx, window, "usage-limit-source-claude").as_deref(),
        Some("Live from Claude Code · updated just now")
    );
    assert_eq!(
        label_of(cx, window, "usage-limit-source-codex").as_deref(),
        Some("No limits yet. They show after a run.")
    );
    let card = super::test_ui::bounds_of(cx, window, "usage-card-total").unwrap();
    let row = super::test_ui::bounds_of(cx, window, "usage-limit-claude-session").unwrap();
    assert!(card.bottom() <= row.top(), "{card:?} vs {row:?}");
    assert_eq!(
        description_of(cx, window, "usage-card-limit").as_deref(),
        Some("18% · Claude Code · Session 5h")
    );
}

#[gpui_kit::test]
fn a_window_past_its_reset_shows_zero(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let now = now_ms();
    let http = FakeHttp::new(
        claude_usage((97., now - 60_000), (8., now + WEEK / 2)),
        String::new(),
    );
    let _daemon = logs.start_live(None, FakeLogin::new(Some(now + HOUR), false), http);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let session = wait_limit(cx, window, "usage-limit-claude-session");
    assert_eq!(session, "0% · Resets now");
    assert!(!has(cx, window, "usage-limit-claude-session-tick"));
    assert!(!has(cx, window, "usage-limit-claude-session-hatch"));
    assert!(!has(cx, window, "usage-limit-claude-warning"));
}

#[gpui_kit::test]
fn an_ahead_of_pace_bar_is_hatched_and_warns_near_the_limit(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let now = now_ms();
    let http = FakeHttp::new(
        claude_usage((86., now + 3 * HOUR), (8., now + WEEK / 2)),
        String::new(),
    );
    let _daemon = logs.start_live(None, FakeLogin::new(Some(now + HOUR), false), http);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let session = wait_limit(cx, window, "usage-limit-claude-session");
    assert!(
        session.starts_with("86% · Ahead of pace, may run out "),
        "{session}"
    );
    assert!(has(cx, window, "usage-limit-claude-session-hatch"));
    assert_eq!(
        label_of(cx, window, "usage-limit-claude-warning").as_deref(),
        Some("Close to the limit: new runs may wait")
    );
}

#[gpui_kit::test]
fn expired_login_says_open_the_cli(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let now = now_ms();
    let rate = format!(
        r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"allowed","unifiedWindows":{{"five_hour":{{"utilization":0.37,"resetsAt":{}}}}}}}}}"#,
        now / 1000 + 3600
    );
    let init =
        r#"{"type":"system","subtype":"init","session_id":"s-1","model":"m","cwd":"/work/demo"}"#;
    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"session_id":"s-1"}"#;
    let claude = fake_claude(
        logs.tmp.path(),
        &format!("printf '%s\\n' '{init}' '{rate}' '{result}'"),
    );
    let _daemon = logs.start_live(
        Some(claude),
        FakeLogin::new(Some(now - 1000), false),
        FakeHttp::new(String::new(), String::new()),
    );
    let w = world(logs.home.path(), &logs.tmp.path().join("repo"), &["Forge"]);
    w.post("@Forge go");
    run_done(&w);
    let (window, ws) = open_usage(cx, logs.home.path());
    let mut line = String::new();
    wait_until(cx, "the sign-in line", |cx| {
        line = label_of(cx, window, "usage-limit-source-claude").unwrap_or_default();
        line.contains("from the last run at")
    });
    let at = ws.read_with(cx, |ws, _| {
        ws.state().usage_limits().unwrap().providers[0]
            .at_ms
            .unwrap()
    });
    let hhmm = {
        use chrono::{Local, TimeZone as _};
        Local
            .timestamp_millis_opt(at)
            .unwrap()
            .format("%H:%M")
            .to_string()
    };
    assert_eq!(
        line,
        format!("Open Claude Code to sign in again · from the last run at {hhmm}")
    );
    let session = description_of(cx, window, "usage-limit-claude-session").unwrap();
    assert!(session.starts_with("37% · "), "{session}");
}

#[gpui_kit::test]
fn no_login_and_no_runs_says_so(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let _daemon = logs.start_live(
        None,
        FakeLogin::new(None, false),
        FakeHttp::new(String::new(), String::new()),
    );
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "the source line", |cx| {
        has(cx, window, "usage-limit-source-claude")
    });
    assert_eq!(
        label_of(cx, window, "usage-limit-source-claude").as_deref(),
        Some("No limits yet. They show after a run.")
    );
    assert!(!has(cx, window, "usage-limit-claude-session"));
    assert!(!has(cx, window, "usage-limit-claude-warning"));
}

#[gpui_kit::test]
fn codex_windows_have_their_own_block(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let now = now_ms();
    let http = FakeHttp::new(
        String::new(),
        codex_usage((12., now + 3 * HOUR), (46., now + WEEK / 2)),
    );
    let _daemon = logs.start_live(None, FakeLogin::new(None, true), http);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let session = wait_limit(cx, window, "usage-limit-codex-session");
    assert!(session.starts_with("12% · "), "{session}");
    assert_eq!(
        label_of(cx, window, "usage-limit-codex-session").as_deref(),
        Some("5h")
    );
    let weekly = wait_limit(cx, window, "usage-limit-codex-weekly");
    assert!(weekly.starts_with("46% · On pace · "), "{weekly}");
    assert_eq!(
        label_of(cx, window, "usage-limit-source-codex").as_deref(),
        Some("Live from Codex · updated just now")
    );
}

pub(super) fn codex_lines(
    session: &str,
    model: &str,
    records: &[(i64, &str, u64, u64)],
) -> Vec<String> {
    let mut lines = vec![format!(
        r#"{{"timestamp":"{}","type":"turn_context","payload":{{"model":"{model}"}}}}"#,
        iso(records.first().map_or(0, |r| r.0))
    )];
    for (at, id, input, output) in records {
        lines.push(format!(
            r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"session_id":"{session}","response_id":"{id}","usage":{{"input_tokens":{input},"cached_input_tokens":0,"output_tokens":{output}}}}}}}"#,
            iso(*at)
        ));
    }
    lines
}

impl Logs {
    pub fn put_codex_lines(&self, name: &str, lines: &[String]) {
        let dir = self.tmp.path().join("codex/sessions/2026/12/01");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
    }
}

/// Today costs most; two days ago has the most tokens.
fn two_peaks(logs: &Logs) {
    let now = now_ms();
    let midnight = super::running_view::local_midnight(now);
    let today = (now - 30_000).max(midnight);
    let two_days_ago = super::running_view::local_midnight(midnight - 36 * HOUR) + 12 * HOUR;
    logs.put_claude(
        "peaks.jsonl",
        &[
            claude_line("peaks", "p1", "claude-opus-5", today, 1_000_000, 0, 0),
            claude_line(
                "peaks",
                "p2",
                "claude-sonnet-5",
                two_days_ago,
                0,
                10_000_000,
                0,
            ),
        ],
    );
    logs.put_codex_lines(
        "rollout-peaks.jsonl",
        &codex_lines("cx-1", "gpt-5.6-sol", &[(today, "r1", 500_000, 0)]),
    );
}

fn bar_height(cx: &mut TestAppContext, window: AnyWindowHandle, i: usize) -> f32 {
    super::test_ui::bounds_of(cx, window, format!("usage-day-{i}-bar"))
        .map_or(0., |b| b.size.height.as_f32())
}

fn tallest(cx: &mut TestAppContext, window: AnyWindowHandle, n: usize) -> usize {
    (0..n)
        .max_by(|a, b| bar_height(cx, window, *a).total_cmp(&bar_height(cx, window, *b)))
        .unwrap()
}

#[gpui_kit::test]
fn the_chart_has_a_column_per_day_stacked_by_tool(cx: &mut TestAppContext) {
    let logs = Logs::new();
    two_peaks(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let (w, _events) = crate::client::spawn(crate::connection::ConnectionConfig {
        crew_home: logs.home.path().to_path_buf(),
    });
    wait_until(cx, "both tools today", |cx| {
        let s = summary_now(&w, 7);
        s.days[6].codex.cost_micros > 0
            && s.days[4].claude.tokens > 0
            && description_of(cx, window, "usage-day-6").as_deref()
                == Some(
                    super::usage::day_line(&s.days[6], crate::prefs::UsageUnit::Cost, false)
                        .as_str(),
                )
    });
    assert!(has(cx, window, "usage-day-6"));
    assert!(!has(cx, window, "usage-day-7"));
    assert_eq!(tallest(cx, window, 7), 6);
    let slot = super::test_ui::bounds_of(cx, window, "usage-day-6").unwrap();
    assert!((bar_height(cx, window, 6) - slot.size.height.as_f32()).abs() < 0.5);
    assert!(bar_height(cx, window, 5) < 1.);
    let line = description_of(cx, window, "usage-day-6").unwrap();
    assert!(
        line.contains(" · Claude Code $5.00 · Codex $2.00 · Crew $0.00"),
        "{line}"
    );
    super::test_ui::hover(cx, window, "usage-day-6");
}

#[gpui_kit::test]
fn the_chart_switches_with_the_unit(cx: &mut TestAppContext) {
    let logs = Logs::new();
    two_peaks(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "the peaks", |cx| {
        description_of(cx, window, "usage-chart").is_some_and(|d| d.ends_with("$7.00"))
    });
    assert_eq!(tallest(cx, window, 7), 6);
    click(cx, window, "usage-unit-tokens");
    assert_eq!(
        description_of(cx, window, "usage-chart").as_deref(),
        Some("0 · 5M · 10M")
    );
    assert_eq!(
        label_of(cx, window, "usage-chart").as_deref(),
        Some("Tokens per day")
    );
    assert_eq!(tallest(cx, window, 7), 4);
}

#[gpui_kit::test]
fn today_shows_hours(cx: &mut TestAppContext) {
    let logs = Logs::new();
    two_peaks(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    click(cx, window, "usage-range-today");
    let hours = super::usage::hours_today(now_ms());
    wait_until(cx, "hourly columns", |cx| {
        label_of(cx, window, "usage-chart").as_deref() == Some("Cost per hour")
    });
    assert!(has(cx, window, format!("usage-day-{}", hours - 1)));
    assert!(!has(cx, window, format!("usage-day-{hours}")));
    assert_eq!(label_of(cx, window, "usage-x-0").as_deref(), Some("00:00"));
    assert_eq!(
        label_of(cx, window, "usage-day-0").as_deref(),
        Some("00:00")
    );
}

#[gpui_kit::test]
fn the_chart_sits_under_the_limits(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let limits = super::test_ui::bounds_of(cx, window, "usage-limits").unwrap();
    let chart = super::test_ui::bounds_of(cx, window, "usage-chart").unwrap();
    assert!(limits.bottom() <= chart.top(), "{limits:?} vs {chart:?}");
}

fn y_of(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> f32 {
    super::test_ui::bounds_of(cx, window, id.to_string())
        .unwrap_or_else(|| panic!("{id} is not shown"))
        .top()
        .as_f32()
}

fn tools_world(logs: &Logs) -> (Daemon, World) {
    two_peaks(logs);
    crew_world(logs)
}

fn settled(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    client: &ClientHandle,
) -> UsageSummary {
    let mut s = UsageSummary::default();
    wait_until(cx, "the numbers to settle", |cx| {
        s = summary_now(client, 7);
        s.crew.runs == 1
            && s.tools.iter().all(|t| t.cost_micros > 0)
            && description_of(cx, window, "usage-card-total")
                .is_some_and(|d| d.starts_with(&format!("{} ", money(s.totals.cost_micros))))
    });
    s
}

#[gpui_kit::test]
fn tool_rows_show_sessions_value_share_and_the_other_unit(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = tools_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let s = settled(cx, window, &w.client);
    for (tool, key) in [(0, "claude"), (1, "codex")] {
        let t = &s.tools[tool];
        let d = description_of(cx, window, format!("usage-tool-{key}")).unwrap();
        let want_share = super::usage::share(t.cost_micros, s.totals.cost_micros);
        assert_eq!(
            d,
            format!(
                "{} · {} · {want_share} · {} tokens",
                if t.sessions == 1 {
                    "1 session".to_string()
                } else {
                    format!("{} sessions", t.sessions)
                },
                money(t.cost_micros),
                super::usage::short_tokens(t.tokens)
            )
        );
    }
    assert_eq!(
        label_of(cx, window, "usage-tool-codex").as_deref(),
        Some("Codex")
    );
    click(cx, window, "usage-unit-tokens");
    let d = description_of(cx, window, "usage-tool-codex").unwrap();
    assert!(d.ends_with(&money(s.tools[1].cost_micros)), "{d}");
}

#[gpui_kit::test]
fn the_crew_split_adds_to_the_total(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = tools_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let s = settled(cx, window, &w.client);
    let split = description_of(cx, window, "usage-split").unwrap();
    assert_eq!(
        split,
        format!(
            "Crew {} · Your terminal {}",
            money(s.crew.cost_micros),
            money(s.totals.cost_micros - s.crew.cost_micros)
        )
    );
    let (crew, terminal) = split.split_once(" · Your terminal ").unwrap();
    let sum = money_micros(crew.trim_start_matches("Crew ")) + money_micros(terminal);
    let total = money_micros(&description_of(cx, window, "usage-card-total").unwrap());
    assert!(sum.abs_diff(total) <= 10_000, "{sum} vs {total}");
}

#[gpui_kit::test]
fn cost_by_type_items_add_to_the_total(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = tools_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let s = settled(cx, window, &w.client);
    let c = &s.cost_by_type;
    assert_eq!(
        c.input_micros + c.cache_read_micros + c.cache_write_micros + c.output_micros,
        s.totals.cost_micros
    );
    for (key, name, micros) in [
        ("input", "Input", c.input_micros),
        ("cache-read", "Cache read", c.cache_read_micros),
        ("cache-write", "Cache write", c.cache_write_micros),
        ("output", "Output", c.output_micros),
    ] {
        assert_eq!(
            label_of(cx, window, format!("usage-by-type-{key}")),
            Some(format!("{name} {}", money(micros)))
        );
    }
}

#[gpui_kit::test]
fn totals_list_every_token_kind(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = tools_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let s = settled(cx, window, &w.client);
    let t = &s.totals.tokens;
    assert_eq!(
        t.processed(),
        t.input + t.cache_read + t.cache_write() + t.output
    );
    let short = super::usage::short_tokens;
    for (key, want) in [
        ("processed", short(t.processed())),
        ("uncached-input", short(t.input)),
        ("output", short(t.output)),
    ] {
        assert_eq!(
            description_of(cx, window, format!("usage-total-{key}")),
            Some(want)
        );
    }
    let cached = description_of(cx, window, "usage-total-cached-input").unwrap();
    assert!(
        cached.starts_with(&format!("{} · ", short(t.cache_read))),
        "{cached}"
    );
    assert_eq!(
        description_of(cx, window, "usage-total-savings"),
        Some(format!(
            "{} · vs. no caching",
            money(s.totals.savings_micros)
        ))
    );
}

#[gpui_kit::test]
fn an_unpriced_model_is_named_and_left_out(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crew-core/tests/fixtures/usage/claude-session.jsonl");
    std::fs::create_dir_all(logs.claude_projects()).unwrap();
    std::fs::copy(fixture, logs.claude_projects().join("sess-0001.jsonl")).unwrap();
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    click(cx, window, "usage-range-all");
    wait_until(cx, "the unpriced note", |cx| {
        has(cx, window, "usage-unpriced")
    });
    assert_eq!(
        label_of(cx, window, "usage-unpriced").as_deref(),
        Some("Left out of cost: claude-opus-4-1, claude-sonnet-4-5 have no published price.")
    );
    let claude = description_of(cx, window, "usage-tool-claude").unwrap();
    assert!(claude.starts_with("1 session · $0.00 · 0% · "), "{claude}");
    assert!(!claude.ends_with(" 0 tokens"), "{claude}");
    assert!(!has(cx, window, "usage-from-record"));
}

#[gpui_kit::test]
fn older_runs_are_marked_from_crews_record(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let init =
        r#"{"type":"system","subtype":"init","session_id":"s-1","model":"m","cwd":"/work/demo"}"#;
    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"Done.","duration_ms":1,"num_turns":1,"total_cost_usd":0.25,"modelUsage":{"m":{"inputTokens":1000,"outputTokens":500,"contextWindow":200000}},"session_id":"s-1"}"#;
    let claude = fake_claude(
        logs.tmp.path(),
        &format!("printf '%s\\n' '{init}' '{result}'"),
    );
    let _daemon = logs.start(Some(claude));
    let w = world(logs.home.path(), &logs.tmp.path().join("repo"), &["Forge"]);
    w.post("@Forge go");
    run_done(&w);
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "the record note", |cx| {
        has(cx, window, "usage-from-record")
    });
    assert_eq!(
        label_of(cx, window, "usage-from-record").as_deref(),
        Some("1 older Crew run is counted from Crew's record.")
    );
    assert!(
        description_of(cx, window, "usage-card-crew")
            .unwrap()
            .starts_with("$0.25 · 100% of total")
    );
}

#[gpui_kit::test]
fn the_sections_follow_board_b(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let order = [
        "usage-range-week",
        "usage-card-total",
        "usage-limits",
        "usage-chart",
        "usage-tool-claude",
        "usage-totals",
    ];
    let ys: Vec<f32> = order.iter().map(|id| y_of(cx, window, id)).collect();
    assert!(ys.windows(2).all(|w| w[0] < w[1]), "{order:?} at {ys:?}");
    assert!(y_of(cx, window, "usage-by-type") < y_of(cx, window, "usage-totals"));
}

fn crew_settled(cx: &mut TestAppContext, window: AnyWindowHandle, client: &ClientHandle) {
    wait_until(cx, "Crew's share", |cx| {
        let s = summary_now(client, 7);
        s.crew.runs >= 1
            && description_of(cx, window, "usage-card-crew")
                .is_some_and(|d| d.starts_with(&format!("{} ", money(s.crew.cost_micros))))
    });
}

fn breakdown(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    click(cx, window, format!("usage-breakdown-{key}"));
    wait_until(cx, &format!("the {key} breakdown"), |cx| {
        label_of(cx, window, format!("usage-breakdown-{key}"))
            .is_some_and(|l| l.ends_with("(selected)"))
    });
}

const BREAKDOWNS: [&str; 5] = ["models", "agents", "projects", "threads", "jobs"];

#[gpui_kit::test]
fn models_switch_between_by_model_and_by_day(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = tools_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    let s = settled(cx, window, &w.client);
    let m = s
        .models
        .iter()
        .find(|m| m.model == "claude-sonnet-5")
        .unwrap();
    let cost = m.cost_micros.unwrap();
    assert_eq!(
        description_of(cx, window, "usage-model-claude-claude-sonnet-5"),
        Some(format!(
            "{} · {} · {}",
            super::usage::short_tokens(m.tokens.processed()),
            money(cost),
            super::usage::share(cost, s.totals.cost_micros)
        ))
    );
    assert_eq!(
        label_of(cx, window, "usage-models-by-model").as_deref(),
        Some("By model (selected)")
    );
    click(cx, window, "usage-models-by-day");
    wait_until(cx, "the days", |cx| has(cx, window, "usage-day-row-0"));
    assert!(!has(cx, window, "usage-model-claude-claude-sonnet-5"));
    let newest = s.days.iter().rev().find(|d| d.sessions > 0).unwrap();
    assert_eq!(
        label_of(cx, window, "usage-day-row-0"),
        Some(super::usage::day_label(newest.start_ms))
    );
    let d = description_of(cx, window, "usage-day-row-0").unwrap();
    let cost = newest.claude.cost_micros + newest.codex.cost_micros;
    assert!(d.ends_with(&format!(" · {}", money(cost))), "{d}");
    let rows = (0..s.days.len())
        .filter(|i| has(cx, window, format!("usage-day-row-{i}")))
        .count();
    assert_eq!(rows, s.days.iter().filter(|d| d.sessions > 0).count());
}

#[gpui_kit::test]
fn agents_total_equals_crews_share(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = crew_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    crew_settled(cx, window, &w.client);
    breakdown(cx, window, "agents");
    let s = summary_now(&w.client, 7);
    assert_eq!(s.agents.len(), 1);
    let sum: u64 = s
        .agents
        .iter()
        .map(|a| {
            let d = description_of(cx, window, format!("usage-agent-{}", a.agent)).unwrap();
            assert!(d.starts_with(&format!("{} run", a.runs)), "{d}");
            money_micros(d.split(" · ").nth(1).unwrap())
        })
        .sum();
    let crew = money_micros(&description_of(cx, window, "usage-card-crew").unwrap());
    assert!(sum.abs_diff(crew) <= 10_000, "{sum} vs {crew}");
    assert_eq!(
        label_of(cx, window, format!("usage-agent-{}", w.agents[0])).as_deref(),
        Some("Forge")
    );
}

#[gpui_kit::test]
fn projects_list_their_channels(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = crew_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    crew_settled(cx, window, &w.client);
    breakdown(cx, window, "projects");
    let project = format!("usage-project-{}", w.project);
    let channel = format!("usage-channel-{}", w.channel);
    assert!(has(cx, window, project.clone()));
    assert!(has(cx, window, channel.clone()));
    assert!(y_of(cx, window, &project) < y_of(cx, window, &channel));
}

#[gpui_kit::test]
fn a_thread_row_opens_the_thread(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = crew_world(&logs);
    let (window, ws) = open_usage(cx, logs.home.path());
    crew_settled(cx, window, &w.client);
    breakdown(cx, window, "threads");
    let row = format!("usage-thread-{}", w.thread);
    super::test_ui::wait_to_settle(cx, window, &row);
    let d = description_of(cx, window, row.clone()).unwrap();
    assert!(d.starts_with("Forge · $"), "{d}");
    click(cx, window, row);
    wait_until(cx, "the thread", |cx| {
        ws.read_with(cx, |ws, _| ws.open_thread_id()) == Some(w.thread)
            && has(cx, window, "thread-title")
    });
}

#[gpui_kit::test]
fn jobs_show_cost_per_week(cx: &mut TestAppContext) {
    use crew_core::ids::JobId;
    use crew_core::schedule::Repeat;
    use crew_core::store::{Missed, NewJob, OnAsk, Tell};
    let logs = Logs::new();
    let (_daemon, w) = crew_world(&logs);
    let job: JobId = w.ask(Request::CreateJob {
        job: NewJob {
            name: "Morning sweep".into(),
            body: "Look around".into(),
            skill: None,
            model_override: None,
            agent: w.agents[0],
            channel: w.channel,
            repeat: Repeat::Every {
                minutes: 60,
                days: None,
                window: None,
            },
            tell: Tell::Changes,
            on_ask: OnAsk::Wait,
            missed: Missed::OnceOnWake,
            enabled: false,
        },
    });
    let _: serde_json::Value = w.ask(Request::RunJobNow { job });
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "the job's run", |_| {
        summary_now(&w.client, 7).jobs.iter().any(|j| j.job == job)
    });
    breakdown(cx, window, "jobs");
    let row = format!("usage-job-{job}");
    wait_until(cx, "the job row", |cx| has(cx, window, row.clone()));
    assert_eq!(
        label_of(cx, window, row.clone()).as_deref(),
        Some("Morning sweep")
    );
    let d = description_of(cx, window, row.clone()).unwrap();
    assert!(
        d.starts_with("1 run · $") && d.ends_with(" this range"),
        "{d}"
    );
    let week = label_of(cx, window, format!("{row}-week-0")).unwrap();
    assert!(week.starts_with("Week of "), "{week}");
}

#[gpui_kit::test]
fn the_choice_is_remembered_across_restarts(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    breakdown(cx, window, "threads");
    let (again, _ws) = open_usage(cx, logs.home.path());
    assert_eq!(
        label_of(cx, again, "usage-breakdown-threads").as_deref(),
        Some("Threads (selected)")
    );
}

#[gpui_kit::test]
fn only_one_breakdown_is_open(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    for key in BREAKDOWNS.iter().rev() {
        breakdown(cx, window, key);
        let open: Vec<&str> = BREAKDOWNS
            .iter()
            .copied()
            .filter(|k| {
                label_of(cx, window, format!("usage-breakdown-{k}"))
                    .is_some_and(|l| l.ends_with("(selected)"))
            })
            .collect();
        assert_eq!(open, [*key]);
    }
}

#[gpui_kit::test]
fn crew_breakdowns_say_so_and_models_does_not(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    assert!(has(cx, window, "usage-everything"));
    assert!(!has(cx, window, "usage-crew-only"));
    assert_eq!(
        label_of(cx, window, "usage-everything").as_deref(),
        Some("Everything on this Mac.")
    );
    for key in &BREAKDOWNS[1..] {
        breakdown(cx, window, key);
        assert_eq!(
            label_of(cx, window, "usage-crew-only").as_deref(),
            Some("Crew's own runs only."),
            "{key}"
        );
        assert!(!has(cx, window, "usage-everything"));
    }
}

#[gpui_kit::test]
fn a_deleted_agent_is_named_as_such(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = crew_world(&logs);
    let _: serde_json::Value = w.ask(Request::DeleteAgent { agent: w.agents[0] });
    let (window, _ws) = open_usage(cx, logs.home.path());
    breakdown(cx, window, "agents");
    let row = format!("usage-agent-{}", w.agents[0]);
    wait_until(cx, "the agent row", |cx| has(cx, window, row.clone()));
    assert_eq!(
        label_of(cx, window, row).as_deref(),
        Some("Forge (deleted)")
    );
}

fn limits_view(used: f32, resets_in: i64) -> crew_proto::UsageLimitsView {
    use crew_core::usage::{LimitSource, LimitWindow, ProviderLimits, Tool};
    let now = now_ms();
    crew_proto::UsageLimitsView {
        live: true,
        providers: vec![ProviderLimits {
            tool: Tool::Claude,
            plan: Some("Max".into()),
            windows: vec![LimitWindow {
                id: "session".into(),
                label: "Session".into(),
                used_percent: used,
                duration_secs: 5 * 3600,
                resets_at_ms: Some(now + resets_in),
            }],
            source: LimitSource::Live,
            at_ms: Some(now),
            problem: None,
        }],
    }
}

fn feed_limits(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    limits: crew_proto::UsageLimitsView,
) {
    use crate::client::ClientEvent;
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.take_in(
                vec![ClientEvent::Msg(
                    crew_proto::ServerMsg::UsageLimitsChanged { limits },
                )],
                window,
                cx,
            );
        });
    })
    .unwrap();
}

/// Opens breakdown `to` without letting the clock run on.
fn switch_now(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    to: crate::prefs::Breakdown,
) {
    cx.update_window(window, |_, _, cx| {
        ws.update(cx, |ws, cx| ws.set_usage_breakdown(to, cx));
    })
    .unwrap();
}

/// The most an ease begun no earlier than `since` can have done by now: a
/// slow frame on a busy machine shows a change further along.
fn eased(since: Instant) -> f32 {
    super::usage::progress(since.elapsed(), Duration::ZERO)
}

fn frame_after(cx: &mut TestAppContext, window: AnyWindowHandle, ms: u64) {
    use gpui_kit::test::TestWindowExt as _;
    std::thread::sleep(Duration::from_millis(ms));
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

fn bounds(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: &str,
) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    super::test_ui::bounds_of(cx, window, id.to_string())
        .unwrap_or_else(|| panic!("{id} is not shown"))
}

/// Bounds of each of `ids` in one frame, so none is drawn later than another.
fn in_one_frame(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ids: &[String],
) -> Vec<gpui_kit::Bounds<gpui_kit::Pixels>> {
    use gpui_kit::test::TestWindowExt as _;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        ids.iter()
            .map(|id| {
                window
                    .try_find(id.clone())
                    .unwrap_or_else(|| panic!("{id} is not shown"))
                    .bounds()
            })
            .collect()
    })
    .unwrap()
}

fn width(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> f32 {
    bounds(cx, window, id).size.width.as_f32()
}

fn left(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> f32 {
    bounds(cx, window, id).left().as_f32()
}

fn reduce_motion(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| cx.set_reduce_motion(on));
}

/// The tab with limits from crewd shown, ready for limits fed by hand.
fn limits_tab(cx: &mut TestAppContext, logs: &Logs) -> (AnyWindowHandle, Entity<Workspace>) {
    terminal_logs(logs);
    let (window, ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "crewd's limits", |cx| {
        has(cx, window, "usage-limit-source-claude")
    });
    (window, ws)
}

const FILL: &str = "usage-limit-claude-session-fill";
const TRACK: &str = "usage-limit-claude-session-track";
const TICK: &str = "usage-limit-claude-session-tick";

#[gpui_kit::test]
fn numbers_roll_when_the_unit_changes(cx: &mut TestAppContext) {
    use super::common::test_motion::ROLLS;
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "a total", |cx| {
        label_of(cx, window, "usage-card-total-value").is_some_and(|v| v != "$0.00")
    });
    frame_after(cx, window, 300);
    ROLLS.with(|r| r.borrow_mut().clear());
    click(cx, window, "usage-unit-tokens");
    let roll = ROLLS.with(|r| {
        r.borrow()
            .iter()
            .rev()
            .find(|(id, _, _)| id == "usage-card-total-value")
            .cloned()
    });
    let (_, from, to) = roll.expect("the total rolled");
    assert!(from.starts_with('$'), "{from}");
    assert!(!to.starts_with('$'), "{to}");
}

#[gpui_kit::test]
fn bars_grow_from_zero_the_first_time(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let _daemon = logs.start(None);
    let (window, ws) = limits_tab(cx, &logs);
    let fed = Instant::now();
    feed_limits(cx, window, &ws, limits_view(40., 3 * HOUR));
    let [track, first] = in_one_frame(cx, window, &[TRACK.into(), FILL.into()])[..] else {
        unreachable!()
    };
    let (track, first) = (track.size.width.as_f32(), first.size.width.as_f32());
    let gone = eased(fed);
    assert!(first <= track * 0.4 * gone + 1., "{first} of {track}");
    if gone < 0.9 {
        assert!(first < track * 0.4 - 1., "{first} of {track}");
    }
    frame_after(cx, window, 400);
    let grown = width(cx, window, FILL);
    assert!((grown - track * 0.4).abs() < 1., "{grown} of {track}");
    let fed = Instant::now();
    feed_limits(cx, window, &ws, limits_view(80., 3 * HOUR));
    let easing = width(cx, window, FILL);
    let gone = eased(fed);
    let most = grown + (track * 0.8 - grown) * gone;
    assert!(
        easing >= grown - 1. && easing <= most + 1.,
        "{easing} between {grown} and {most}"
    );
    if gone < 0.9 {
        assert!(easing < track * 0.8 - 1., "{easing} arrived at once");
    }
    frame_after(cx, window, 400);
    assert!((width(cx, window, FILL) - track * 0.8).abs() < 1.);
}

#[gpui_kit::test]
fn the_pace_tick_slides_to_its_new_spot(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let _daemon = logs.start(None);
    let (window, ws) = limits_tab(cx, &logs);
    feed_limits(cx, window, &ws, limits_view(40., 3 * HOUR));
    frame_after(cx, window, 400);
    let (track, start) = (width(cx, window, TRACK), left(cx, window, TRACK));
    let old = left(cx, window, TICK) - start;
    assert!((old - track * 0.4).abs() < 2., "{old} of {track}");
    let fed = Instant::now();
    feed_limits(cx, window, &ws, limits_view(40., 2 * HOUR));
    let first = left(cx, window, TICK) - start;
    let gone = eased(fed);
    let most = old + (track * 0.6 - old) * gone;
    assert!(
        first >= old - 1. && first <= most + 1.,
        "{first} from {old}, at most {most}"
    );
    if gone < 0.9 {
        assert!(first < track * 0.6 - 2., "{first} arrived at once");
    }
    frame_after(cx, window, 400);
    let new = left(cx, window, TICK) - start;
    assert!((new - track * 0.6).abs() < 2., "{new} of {track}");
}

#[gpui_kit::test]
fn chart_columns_rise_one_after_another(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "a total", |cx| summary_now_has_days(cx, window));
    frame_after(cx, window, 600);
    let month = crew_proto::UsageSummary {
        days: day_starts(now_ms(), 30)
            .into_iter()
            .map(|start_ms| crew_core::usage::DayUsage {
                start_ms,
                claude: crew_core::usage::Part {
                    cost_micros: 1_000_000,
                    tokens: 1_000,
                },
                sessions: 1,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    cx.update_window(window, |_, _, cx| {
        ws.update(cx, |ws, cx| {
            let tab = &mut ws.running.as_mut().unwrap().usage_tab;
            tab.summary = Some(month);
            tab.shown = crate::prefs::UsageRange::Month;
            cx.notify();
        });
    })
    .unwrap();
    let ids: Vec<String> = (0..30).map(|i| format!("usage-day-{i}-bar")).collect();
    let first: Vec<f32> = in_one_frame(cx, window, &ids)
        .iter()
        .map(|b| b.size.height.as_f32())
        .collect();
    frame_after(cx, window, 30 * 30 + 450);
    let last: Vec<f32> = (0..30).map(|i| bar_height(cx, window, i)).collect();
    let full = last[0];
    assert!(full > 50., "{last:?}");
    assert!(last.iter().all(|h| (h - full).abs() < 1.), "{last:?}");
    assert!(first[0] >= first[2] && first[2] >= first[5], "{first:?}");
    assert!(first[29] < 1., "{first:?}");
}

fn summary_now_has_days(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    description_of(cx, window, "usage-card-total").is_some_and(|d| !d.starts_with("$0.00"))
}

#[gpui_kit::test]
fn a_live_limit_pulses_once_when_new_numbers_arrive(cx: &mut TestAppContext) {
    use super::common::test_motion::PHASES;
    const PULSE: &str = "usage-limit-claude-session-pulse";
    let logs = Logs::new();
    let _daemon = logs.start(None);
    let (window, ws) = limits_tab(cx, &logs);
    feed_limits(cx, window, &ws, limits_view(40., 3 * HOUR));
    frame_after(cx, window, 700);
    PHASES.with(|p| p.borrow_mut().remove(PULSE));
    feed_limits(cx, window, &ws, limits_view(40., 3 * HOUR));
    frame_after(cx, window, 50);
    assert!(PHASES.with(|p| p.borrow().get(PULSE).is_none()));
    feed_limits(cx, window, &ws, limits_view(45., 3 * HOUR));
    frame_after(cx, window, 50);
    assert!(PHASES.with(|p| p.borrow().get(PULSE).is_some()));
}

#[gpui_kit::test]
fn switching_breakdowns_slides_14_px_in_the_direction_of_the_change(cx: &mut TestAppContext) {
    const CONTENT: &str = "usage-breakdown-content";
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, ws) = open_usage(cx, logs.home.path());
    breakdown(cx, window, "agents");
    frame_after(cx, window, 300);
    let rest = left(cx, window, CONTENT);
    let switched = Instant::now();
    switch_now(cx, window, &ws, crate::prefs::Breakdown::Threads);
    let ahead = left(cx, window, CONTENT) - rest;
    let least = super::usage::slide_offset(switched.elapsed());
    assert!(
        ahead >= least - 0.5 && ahead <= 14.01,
        "{ahead}, at least {least}"
    );
    frame_after(cx, window, 300);
    assert!((left(cx, window, CONTENT) - rest).abs() < 0.5);
    let switched = Instant::now();
    switch_now(cx, window, &ws, crate::prefs::Breakdown::Agents);
    let back = left(cx, window, CONTENT) - rest;
    let least = super::usage::slide_offset(switched.elapsed());
    assert!(
        back <= 0.5 - least && back >= -14.01,
        "{back}, at least {least} back"
    );
    frame_after(cx, window, 300);
    assert!((left(cx, window, CONTENT) - rest).abs() < 0.5);
}

#[gpui_kit::test]
fn reduce_motion_makes_every_change_instant(cx: &mut TestAppContext) {
    use super::common::test_motion::{PHASES, ROLLS};
    let logs = Logs::new();
    let _daemon = logs.start(None);
    reduce_motion(cx, true);
    let (window, ws) = limits_tab(cx, &logs);
    wait_until(cx, "a total", |cx| summary_now_has_days(cx, window));
    feed_limits(cx, window, &ws, limits_view(40., 3 * HOUR));
    let (track, start) = (width(cx, window, TRACK), left(cx, window, TRACK));
    assert!((width(cx, window, FILL) - track * 0.4).abs() < 1.);
    assert!((left(cx, window, TICK) - start - track * 0.4).abs() < 2.);
    PHASES.with(|p| p.borrow_mut().clear());
    feed_limits(cx, window, &ws, limits_view(60., 2 * HOUR));
    assert!((width(cx, window, FILL) - track * 0.6).abs() < 1.);
    assert!((left(cx, window, TICK) - start - track * 0.6).abs() < 2.);
    assert!(PHASES.with(|p| p.borrow().get("usage-limit-claude-session-pulse").is_none()));
    let heights: Vec<f32> = (0..7).map(|i| bar_height(cx, window, i)).collect();
    frame_after(cx, window, 500);
    let later: Vec<f32> = (0..7).map(|i| bar_height(cx, window, i)).collect();
    assert_eq!(heights, later);
    assert!(heights.iter().any(|h| *h > 50.), "{heights:?}");
    ROLLS.with(|r| r.borrow_mut().clear());
    click(cx, window, "usage-unit-tokens");
    assert!(ROLLS.with(|r| r.borrow().is_empty()));
    breakdown(cx, window, "agents");
    let rest = left(cx, window, "usage-breakdown-content");
    breakdown(cx, window, "threads");
    assert_eq!(left(cx, window, "usage-breakdown-content"), rest);
}

/// About `kib` KiB of Claude Code lines, a cent of input each.
fn big_claude_log(logs: &Logs, kib: usize) {
    let now = now_ms();
    let line = |i: usize| {
        claude_line(
            "big",
            &format!("big-{i}"),
            "claude-sonnet-5",
            now - HOUR,
            5_000,
            0,
            0,
        )
    };
    let per = line(0).len() + 1;
    let lines: Vec<String> = (0..kib * 1024 / per).map(line).collect();
    logs.put_claude("big.jsonl", &lines);
}

/// Sixteen chunks with a pause after each, so a scan lasts as long on a
/// loaded runner as on a quiet one, give or take the parsing.
fn scanning(logs: &Logs, pause_ms: u64) -> Daemon {
    logs.start_with(
        None,
        crewd::UsageOptions {
            index: crewd::IndexOptions {
                chunk_bytes: 64 * 1024,
                pause: Duration::from_millis(pause_ms),
                progress_from_bytes: 0,
                background: false,
            },
            rescan: Duration::from_secs(60),
            ..logs.options()
        },
    )
}

#[gpui_kit::test]
fn the_first_scan_shows_progress_and_numbers_fill_in(cx: &mut TestAppContext) {
    // A busy machine may draw too rarely to see a short scan twice.
    let seen = [200, 800, 3200]
        .into_iter()
        .any(|pause_ms| a_scan_is_seen_growing(cx, pause_ms));
    assert!(seen, "never saw more read while the scan ran");
}

fn a_scan_is_seen_growing(cx: &mut TestAppContext, pause_ms: u64) -> bool {
    const ROW: &str = "usage-scan-claude";
    const FILL: &str = "usage-scan-claude-bar-fill";
    let logs = Logs::new();
    big_claude_log(&logs, 1024);
    let _daemon = scanning(&logs, pause_ms);
    let (window, ws) = open_usage(cx, logs.home.path());
    let client = ws.read_with(cx, |ws, _| ws.client.clone());
    let total = |cx: &mut TestAppContext| {
        description_of(cx, window, "usage-card-total").map_or(0, |d| money_micros(&d))
    };
    let (mut first, mut grew) = (None, false);
    let limit = WAIT + Duration::from_millis(pause_ms * 16);
    wait_within(cx, "the scan to end", limit, |cx| {
        if !has(cx, window, ROW) {
            let s = summary_now(&client, 7);
            return s.scan.is_empty()
                && s.totals.cost_micros > 0
                && total(cx) == money_micros(&money(s.totals.cost_micros));
        }
        let line = label_of(cx, window, ROW).unwrap_or_default();
        let bar = super::test_ui::bounds_of(cx, window, FILL).map_or(0., |b| b.size.width.as_f32());
        let cost = total(cx);
        match first {
            None if bar > 0. => {
                let percent = line
                    .strip_prefix("Reading your Claude Code history… ")
                    .and_then(|p| p.strip_suffix('%'))
                    .and_then(|p| p.parse::<u32>().ok());
                assert!(percent.is_some_and(|p| p < 100), "{line}");
                first = Some((bar, cost));
            }
            Some((b, c)) => grew |= bar > b + 1. && cost > c && has(cx, window, ROW),
            None => {}
        }
        false
    });
    grew && first.is_some_and(|(_, cost)| total(cx) > cost)
}

#[gpui_kit::test]
fn no_scan_row_when_nothing_is_pending(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "a total", |cx| summary_now_has_days(cx, window));
    frame_after(cx, window, 200);
    assert!(!has(cx, window, "usage-scan-claude"));
    assert!(!has(cx, window, "usage-scan-codex"));
}

#[gpui_kit::test]
fn reduce_motion_sets_the_bar_without_easing(cx: &mut TestAppContext) {
    const FILL: &str = "usage-scan-claude-bar-fill";
    let logs = Logs::new();
    big_claude_log(&logs, 1024);
    let _daemon = scanning(&logs, 400);
    reduce_motion(cx, true);
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "the scan row", |cx| {
        has(cx, window, "usage-scan-claude") && width(cx, window, FILL) > 0.
    });
    let ids = [
        "usage-scan-claude-bar".to_string(),
        FILL.to_string(),
        "usage-scan-claude".to_string(),
    ];
    let b = in_one_frame(cx, window, &ids);
    let shown: f32 = label_of(cx, window, "usage-scan-claude")
        .unwrap()
        .rsplit(' ')
        .next()
        .unwrap()
        .trim_end_matches('%')
        .parse()
        .unwrap();
    let want = b[0].size.width.as_f32() * shown / 100.;
    assert!(
        (b[1].size.width.as_f32() - want).abs() <= b[0].size.width.as_f32() / 100. + 1.,
        "{} vs {want}",
        b[1].size.width.as_f32()
    );
}

#[gpui_kit::test]
fn tool_bars_line_up(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let (_daemon, w) = tools_world(&logs);
    let (window, _ws) = open_usage(cx, logs.home.path());
    settled(cx, window, &w.client);
    let tracks = in_one_frame(
        cx,
        window,
        &[
            "usage-tool-claude-track".into(),
            "usage-tool-codex-track".into(),
        ],
    );
    assert_eq!(tracks[0].left(), tracks[1].left());
    assert_eq!(tracks[0].size.width, tracks[1].size.width);
}

#[gpui_kit::test]
fn coming_back_to_the_tab_reads_a_new_sign_in(cx: &mut TestAppContext) {
    let logs = Logs::new();
    terminal_logs(&logs);
    let now = now_ms();
    let login = FakeLogin::new(Some(now - 1000), false);
    let http = FakeHttp::new(
        claude_usage((18., now + 3 * HOUR), (8., now + WEEK / 2)),
        String::new(),
    );
    let _daemon = logs.start_with(
        None,
        crewd::UsageOptions {
            credentials: Some(login.clone()),
            http: Some(http),
            open_recheck: Duration::ZERO,
            ..logs.options()
        },
    );
    let (window, _ws) = open_usage(cx, logs.home.path());
    wait_until(cx, "the sign-in line", |cx| {
        label_of(cx, window, "usage-limit-source-claude")
            .is_some_and(|l| l.starts_with("Open Claude Code to sign in again"))
    });
    *login.claude.lock().unwrap() = Ok(format!(
        r#"{{"claudeAiOauth":{{"accessToken":"tok","expiresAt":{},"subscriptionType":"team"}}}}"#,
        now + HOUR
    ));
    // A check begun by the first open may have read the old login, so each try opens the tab again.
    let mut reopened = Instant::now() - Duration::from_secs(1);
    wait_until(cx, "live limits", |cx| {
        if reopened.elapsed() > Duration::from_millis(500) {
            click(cx, window, "running-tab-history");
            click(cx, window, "running-tab-usage");
            reopened = Instant::now();
        }
        label_of(cx, window, "usage-limit-source-claude")
            .is_some_and(|l| l.starts_with("Live from Claude Code"))
    });
}

#[gpui_kit::test]
fn today_rolls_over_at_midnight_with_the_tab_open(cx: &mut TestAppContext) {
    use super::common::test_motion::CLOCK_SHIFT;
    let logs = Logs::new();
    terminal_logs(&logs);
    let _daemon = logs.start(None);
    let (window, ws) = open_usage(cx, logs.home.path());
    click(cx, window, "usage-range-today");
    let first_hour = |cx: &mut TestAppContext| {
        ws.read_with(cx, |ws, _| {
            ws.running
                .as_ref()
                .and_then(|v| v.usage_tab.summary.as_ref())
                .and_then(|s| s.days.first())
                .map(|d| d.start_ms)
        })
    };
    let today = super::running_view::local_midnight(now_ms());
    wait_until(cx, "today's hours", |cx| first_hour(cx) == Some(today));
    let tomorrow = super::running_view::local_midnight(today + 36 * HOUR);
    CLOCK_SHIFT.set(tomorrow + 60_000 - now_ms());
    cx.executor().advance_clock(Duration::from_secs(61));
    wait_until(cx, "tomorrow's hours", |cx| {
        cx.executor().advance_clock(Duration::from_secs(1));
        first_hour(cx) == Some(tomorrow)
    });
    CLOCK_SHIFT.set(0);
}
