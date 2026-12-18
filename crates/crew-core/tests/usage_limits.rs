use crew_core::event::PlanWindow;
use crew_core::usage::{
    LimitProblem, Pace, RefreshPolicy, Tool, jwt_expiry_ms, pace, parse_claude_credentials,
    parse_claude_usage, parse_codex_auth, parse_codex_usage, window_from_run,
};

const CLAUDE: &str = include_str!("fixtures/usage/claude-usage.json");
const CODEX: &str = include_str!("fixtures/usage/codex-usage.json");

fn ms(rfc3339: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .timestamp_millis()
}

fn b64url(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

pub fn jwt(payload: &str) -> String {
    format!(
        "{}.{}.sig",
        b64url(br#"{"alg":"none"}"#),
        b64url(payload.as_bytes())
    )
}

#[test]
fn claude_usage_gives_session_weekly_and_scoped_windows() {
    let w = parse_claude_usage(CLAUDE.as_bytes()).unwrap();
    assert_eq!(w.len(), 3);
    assert_eq!(w[0].id, "session");
    assert_eq!(w[0].label, "Session");
    assert_eq!(w[0].used_percent, 18.0);
    assert_eq!(w[0].duration_secs, 18_000);
    assert_eq!(w[0].resets_at_ms, Some(1_793_293_199_788));
    assert_eq!(w[1].id, "weekly");
    assert_eq!(w[1].used_percent, 8.0);
    assert_eq!(w[1].duration_secs, 604_800);
    assert_eq!(w[2].id, "weekly.fable");
    assert_eq!(w[2].label, "Weekly · Fable");
    assert_eq!(w[2].used_percent, 0.0);
    assert_eq!(w[2].duration_secs, 604_800);
    assert_eq!(w[2].resets_at_ms, Some(ms("2026-11-04T21:00:00Z")));
}

#[test]
fn claude_usage_without_limits_array_still_reads_five_hour_and_seven_day() {
    let mut v: serde_json::Value = serde_json::from_str(CLAUDE).unwrap();
    v.as_object_mut().unwrap().remove("limits");
    let w = parse_claude_usage(v.to_string().as_bytes()).unwrap();
    let ids: Vec<_> = w.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids, ["session", "weekly"]);
    assert_eq!(w[0].used_percent, 18.0);
    assert_eq!(w[1].used_percent, 8.0);
}

#[test]
fn claude_usage_falls_back_to_the_limits_array() {
    let mut v: serde_json::Value = serde_json::from_str(CLAUDE).unwrap();
    v["five_hour"] = serde_json::Value::Null;
    v["seven_day"] = serde_json::Value::Null;
    let w = parse_claude_usage(v.to_string().as_bytes()).unwrap();
    let ids: Vec<_> = w.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids, ["session", "weekly", "weekly.fable"]);
    assert_eq!(w[0].used_percent, 18.0);
    assert_eq!(w[1].resets_at_ms, Some(ms("2026-11-04T20:59:59.788472Z")));
}

#[test]
fn codex_usage_gives_session_and_weekly() {
    let (plan, w) = parse_codex_usage(CODEX.as_bytes()).unwrap();
    assert_eq!(plan.as_deref(), Some("Team"));
    assert_eq!(w.len(), 2);
    assert_eq!(w[0].id, "session");
    assert_eq!(w[0].used_percent, 0.0);
    assert_eq!(w[0].duration_secs, 18_000);
    assert_eq!(w[0].resets_at_ms, Some(1_793_296_618_000));
    assert_eq!(w[1].id, "weekly");
    assert_eq!(w[1].used_percent, 1.0);
    assert_eq!(w[1].duration_secs, 604_800);
}

#[test]
fn garbage_bodies_give_none() {
    for body in [&b""[..], b"{}", b"<html>"] {
        assert!(parse_claude_usage(body).is_none());
        assert!(parse_codex_usage(body).is_none());
    }
}

#[test]
fn a_run_window_is_scaled_to_a_percent() {
    let w = window_from_run(
        &PlanWindow {
            minutes: 300,
            used_percent: 37,
            resets_at_ms: Some(5),
        },
        Tool::Claude,
    );
    assert_eq!(w.id, "session");
    assert_eq!(w.used_percent, 37.0);
    assert_eq!(w.duration_secs, 18_000);
    assert_eq!(w.resets_at_ms, Some(5));
    let w = window_from_run(
        &PlanWindow {
            minutes: 10080,
            used_percent: 2,
            resets_at_ms: None,
        },
        Tool::Codex,
    );
    assert_eq!(w.id, "weekly");
    assert_eq!(w.duration_secs, 604_800);
}

#[test]
fn claude_credentials_read_only_the_oauth_part() {
    let secret = r#"{"claudeAiOauth":{"accessToken":"tok","refreshToken":"r","expiresAt":1793300000000,"scopes":["a"],"subscriptionType":"team"},"mcpOAuth":{"x|y":{"accessToken":"other"}}}"#;
    let login = parse_claude_credentials(secret).unwrap();
    assert_eq!(login.access_token, "tok");
    assert_eq!(login.expires_at_ms, Some(1_793_300_000_000));
    assert_eq!(login.plan.as_deref(), Some("Team"));
    assert!(parse_claude_credentials(r#"{"mcpOAuth":{}}"#).is_none());
    assert!(parse_claude_credentials("not json").is_none());
}

#[test]
fn codex_auth_reads_token_and_account() {
    let auth = br#"{"OPENAI_API_KEY":null,"tokens":{"id_token":"i","access_token":"a.b.c","refresh_token":"r","account_id":"acct"},"last_refresh":"2026-12-01T00:00:00Z"}"#;
    let login = parse_codex_auth(auth).unwrap();
    assert_eq!(login.access_token, "a.b.c");
    assert_eq!(login.account_id.as_deref(), Some("acct"));
    assert!(parse_codex_auth(br#"{"OPENAI_API_KEY":"sk"}"#).is_none());
}

#[test]
fn a_jwt_expiry_is_read_from_its_payload() {
    assert_eq!(
        jwt_expiry_ms(&jwt(r#"{"exp":1793300000}"#)),
        Some(1_793_300_000_000)
    );
    assert_eq!(jwt_expiry_ms(&jwt(r#"{"sub":"x"}"#)), None);
    assert_eq!(jwt_expiry_ms("abc"), None);
}

#[test]
fn pace_on_under_and_over() {
    let now = 1_000_000_000;
    let reset = Some(now + 9_000_000);
    let p = |used: f64| pace(used, reset, 18_000, now).pace;
    assert_eq!(p(50.0), Pace::OnPace);
    assert_eq!(p(30.0), Pace::Under);
    assert_eq!(p(56.0), Pace::Over);
    assert_eq!(p(55.0), Pace::OnPace);
    assert_eq!(p(35.0), Pace::OnPace);
    assert!((pace(50.0, reset, 18_000, now).elapsed - 0.5).abs() < 1e-9);
}

#[test]
fn pace_predicts_when_the_window_runs_out() {
    let now = 1_000_000;
    let reset = Some(now + 60_000);
    assert_eq!(
        pace(80.0, reset, 100, now).runs_out_at_ms,
        Some(now + 10_000)
    );
    assert_eq!(pace(30.0, reset, 100, now).runs_out_at_ms, None);
    assert_eq!(
        pace(80.0, Some(now + 10_000), 100, now).runs_out_at_ms,
        None
    );
}

#[test]
fn a_window_past_its_reset_has_no_pace() {
    let now = 1_000_000;
    for reset in [Some(now), Some(now - 1), None] {
        let p = pace(90.0, reset, 18_000, now);
        assert_eq!(p.pace, Pace::Unknown);
        assert_eq!(p.runs_out_at_ms, None);
    }
    assert_eq!(pace(90.0, Some(now + 1), 0, now).pace, Pace::Unknown);
}

#[test]
fn refresh_delays() {
    use LimitProblem::*;
    let next = RefreshPolicy::next_delay;
    assert_eq!(next(None, None, 300, None), 300);
    assert_eq!(next(None, Some(RateLimited), 1800, None), 300);
    assert_eq!(next(Some(RateLimited), None, 300, None), 600);
    assert_eq!(next(Some(Unreachable), Some(Unreachable), 1000, None), 1800);
    assert_eq!(next(Some(RateLimited), None, 300, Some(3000)), 3000);
    assert_eq!(next(Some(Unreachable), Some(SignInNeeded), 30, None), 300);
}

#[test]
fn sign_in_rechecks_back_off() {
    use LimitProblem::*;
    let next = RefreshPolicy::next_delay;
    assert_eq!(next(Some(SignInNeeded), None, 600, None), 30);
    assert_eq!(next(Some(SignInNeeded), Some(RateLimited), 1800, None), 30);
    assert_eq!(next(Some(SignInNeeded), Some(SignInNeeded), 30, None), 60);
    assert_eq!(
        next(Some(SignInNeeded), Some(SignInNeeded), 1200, None),
        1800
    );
    assert_eq!(
        next(Some(SignInNeeded), Some(SignInNeeded), 1800, None),
        1800
    );
}

#[test]
fn opening_the_tab_refreshes_only_stale_data() {
    let t = 10_000_000_000;
    assert!(RefreshPolicy::refresh_on_open(None, None, t));
    assert!(!RefreshPolicy::refresh_on_open(None, Some(t - 299_000), t));
    assert!(!RefreshPolicy::refresh_on_open(
        Some(t - 59_000),
        Some(t - 400_000),
        t
    ));
    assert!(RefreshPolicy::refresh_on_open(
        Some(t - 61_000),
        Some(t - 301_000),
        t
    ));
}

#[test]
fn plan_limits_include_gemini_weekly() {
    let windows = crew_core::gemini::plan_windows(
        "Gemini Models\tWeekly Limit Remaining\t83%\t2026-12-24T08:42:55Z\n",
    );
    let w = crew_core::usage::window_from_run(&windows[0], crew_core::usage::Tool::Gemini);
    assert_eq!(w.id, "weekly");
    assert_eq!(w.label, "Weekly");
    assert_eq!(w.used_percent, 17.0);
    let reset = chrono::DateTime::parse_from_rfc3339("2026-12-24T08:42:55Z").unwrap();
    assert_eq!(w.resets_at_ms, Some(reset.timestamp_millis()));
    assert_eq!(crew_core::usage::Tool::Gemini.name(), "Gemini");
    assert_eq!(crew_core::usage::Tool::Grok.name(), "Grok");
}
