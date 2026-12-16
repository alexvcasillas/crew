use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{TokenCounts, Tool, UsageEvent};

/// Carries the model and session seen so far in one rollout file, so a later
/// read can resume mid-file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexParser {
    #[serde(default)]
    model: String,
    #[serde(default)]
    session: String,
}

const UNKNOWN_MODEL: &str = "unknown";

impl CodexParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn restore(context: &str) -> Self {
        serde_json::from_str(context).unwrap_or_default()
    }

    pub fn context(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn consume(&mut self, line: &[u8]) -> Option<UsageEvent> {
        let v: Value = serde_json::from_slice(line).ok()?;
        let payload = v.get("payload")?;
        let text = |p: &str| payload.pointer(p).and_then(Value::as_str);
        match v.get("type")?.as_str()? {
            "session_meta" => {
                if let Some(s) = text("/session_id").or_else(|| text("/id")) {
                    self.session = s.to_string();
                }
                None
            }
            "turn_context" => {
                if let Some(m) = text("/model").filter(|m| !m.is_empty()) {
                    self.model = m.to_string();
                }
                None
            }
            "token_usage_record" => {
                let key = text("/response_id").filter(|k| !k.is_empty())?;
                let at_ms = chrono::DateTime::parse_from_rfc3339(v.get("timestamp")?.as_str()?)
                    .ok()?
                    .timestamp_millis();
                let usage = payload.get("usage")?;
                let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
                let cached = n("cached_input_tokens");
                let tokens = TokenCounts {
                    input: n("input_tokens").saturating_sub(cached),
                    cache_read: cached,
                    cache_write_5m: n("cache_write_input_tokens"),
                    cache_write_1h: 0,
                    output: n("output_tokens"),
                    reasoning: n("reasoning_output_tokens"),
                };
                if tokens.is_empty() {
                    return None;
                }
                let session = text("/session_id").unwrap_or(&self.session);
                let model = if self.model.is_empty() {
                    UNKNOWN_MODEL
                } else {
                    &self.model
                };
                Some(UsageEvent {
                    tool: Tool::Codex,
                    model: model.to_string(),
                    session: session.to_string(),
                    key: key.to_string(),
                    at_ms,
                    tokens,
                })
            }
            _ => None,
        }
    }
}
