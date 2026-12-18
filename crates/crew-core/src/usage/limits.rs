use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::tokens::Tool;
use crate::event::PlanWindow;

const SESSION_SECS: u32 = 18_000;
const WEEK_SECS: u32 = 604_800;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitWindow {
    /// "session", "weekly" or "weekly.<model>".
    pub id: String,
    pub label: String,
    /// 0 to 100.
    pub used_percent: f32,
    pub duration_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitProblem {
    SignInNeeded,
    Unreachable,
    RateLimited,
    /// The CLI said the plan's limit is used up, with no date it resets.
    UsedUp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitSource {
    Live,
    Runs,
    #[default]
    None,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderLimits {
    pub tool: Tool,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub windows: Vec<LimitWindow>,
    #[serde(default)]
    pub source: LimitSource,
    #[serde(default)]
    pub at_ms: Option<i64>,
    #[serde(default)]
    pub problem: Option<LimitProblem>,
}

impl ProviderLimits {
    pub fn none(tool: Tool) -> Self {
        ProviderLimits {
            tool,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeLogin {
    pub access_token: String,
    pub expires_at_ms: Option<i64>,
    pub plan: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexLogin {
    pub access_token: String,
    pub account_id: Option<String>,
}

fn window(
    id: &str,
    label: &str,
    used: f64,
    duration_secs: u32,
    resets_at_ms: Option<i64>,
) -> LimitWindow {
    LimitWindow {
        id: id.to_string(),
        label: label.to_string(),
        used_percent: used.clamp(0.0, 100.0) as f32,
        duration_secs,
        resets_at_ms,
    }
}

fn rfc3339_ms(v: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(v.as_str()?)
        .ok()
        .map(|t| t.timestamp_millis())
}

fn capitalised(s: &str) -> Option<String> {
    let mut chars = s.trim().chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

pub fn parse_claude_usage(body: &[u8]) -> Option<Vec<LimitWindow>> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let limits = v.get("limits").and_then(Value::as_array);
    let from_limits = |kind: &str| {
        limits?
            .iter()
            .find(|l| l.get("kind").and_then(Value::as_str) == Some(kind))
            .and_then(|l| Some((l.get("percent")?.as_f64()?, rfc3339_ms(&l["resets_at"]))))
    };
    let read = |key: &str, kind: &str| {
        let w = &v[key];
        match w.get("utilization").and_then(Value::as_f64) {
            Some(used) => Some((used, rfc3339_ms(&w["resets_at"]))),
            None => from_limits(kind),
        }
    };
    let mut out = Vec::new();
    if let Some((used, reset)) = read("five_hour", "session") {
        out.push(window("session", "Session", used, SESSION_SECS, reset));
    }
    if let Some((used, reset)) = read("seven_day", "weekly_all") {
        out.push(window("weekly", "Weekly", used, WEEK_SECS, reset));
    }
    for l in limits.into_iter().flatten() {
        if l.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
            continue;
        }
        let Some(name) = l
            .pointer("/scope/model/display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        let Some(used) = l.get("percent").and_then(Value::as_f64) else {
            continue;
        };
        let id = format!("weekly.{}", name.to_lowercase().replace(' ', "-"));
        if out.iter().any(|w| w.id == id) {
            continue;
        }
        out.push(window(
            &id,
            &format!("Weekly · {name}"),
            used,
            WEEK_SECS,
            rfc3339_ms(&l["resets_at"]),
        ));
    }
    (!out.is_empty()).then_some(out)
}

pub fn parse_codex_usage(body: &[u8]) -> Option<(Option<String>, Vec<LimitWindow>)> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let plan = v
        .get("plan_type")
        .and_then(Value::as_str)
        .and_then(capitalised);
    let mut out = Vec::new();
    for (key, id, label, fallback) in [
        ("primary_window", "session", "Session", SESSION_SECS),
        ("secondary_window", "weekly", "Weekly", WEEK_SECS),
    ] {
        let w = &v["rate_limit"][key];
        let Some(used) = w.get("used_percent").and_then(Value::as_f64) else {
            continue;
        };
        let duration = w
            .get("limit_window_seconds")
            .and_then(Value::as_u64)
            .and_then(|s| u32::try_from(s).ok())
            .unwrap_or(fallback);
        let reset = w.get("reset_at").and_then(Value::as_i64).map(|s| s * 1000);
        out.push(window(id, label, used, duration, reset));
    }
    (!out.is_empty()).then_some((plan, out))
}

pub fn parse_claude_credentials(secret: &str) -> Option<ClaudeLogin> {
    let v: Value = serde_json::from_str(secret.trim()).ok()?;
    let o = v.get("claudeAiOauth")?;
    let access_token = o.get("accessToken")?.as_str()?.to_string();
    if access_token.is_empty() {
        return None;
    }
    Some(ClaudeLogin {
        access_token,
        expires_at_ms: o.get("expiresAt").and_then(Value::as_i64),
        plan: o
            .get("subscriptionType")
            .and_then(Value::as_str)
            .and_then(capitalised),
    })
}

pub fn parse_codex_auth(json: &[u8]) -> Option<CodexLogin> {
    let v: Value = serde_json::from_slice(json).ok()?;
    let t = v.get("tokens")?;
    let access_token = t.get("access_token")?.as_str()?.to_string();
    if access_token.is_empty() {
        return None;
    }
    Some(CodexLogin {
        access_token,
        account_id: t
            .get("account_id")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim_end_matches('=').bytes() {
        let n = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | n as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub fn jwt_expiry_ms(jwt: &str) -> Option<i64> {
    let payload = jwt.split('.').nth(1)?;
    let v: Value = serde_json::from_slice(&base64url_decode(payload)?).ok()?;
    v.get("exp")?.as_i64()?.checked_mul(1000)
}

pub fn window_from_run(w: &PlanWindow, _tool: Tool) -> LimitWindow {
    let (id, label) = if w.minutes >= 10_080 {
        ("weekly", "Weekly")
    } else {
        ("session", "Session")
    };
    window(
        id,
        label,
        w.used_percent as f64,
        w.minutes.saturating_mul(60),
        w.resets_at_ms,
    )
}
