use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::event::RunStatus;
use crew_core::store::StoredRun;
use crew_proto::{Request, UsageSummary};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

use super::common::now_ms;
use super::test_ui::{click, description_of, has, label_of, open_tall, press, wait_until};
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
        let log = claude_line("SID", "msg_crew_1", model, now_ms(), input, 0, output)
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
            started.elapsed() < Duration::from_secs(20),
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
    for key in ["total", "crew", "savings", "per-run"] {
        let d = description_of(cx, window, format!("usage-card-{key}")).unwrap();
        assert!(d.starts_with("$0.00"), "{key}: {d}");
        assert!(!d.contains("NaN"), "{key}: {d}");
    }
    assert_eq!(
        description_of(cx, window, "usage-card-limit").as_deref(),
        Some("0% · No limits yet")
    );
    assert!(!has(cx, window, "usage-error"));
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
    let before = wait_description(cx, window, "usage-card-total", |d| !d.starts_with("$0.00"));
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
    let before = wait_description(cx, window, "usage-card-total", |d| !d.starts_with("$0.00"));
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
