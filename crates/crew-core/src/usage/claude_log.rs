use serde_json::Value;

use super::{TokenCounts, Tool, UsageEvent};

pub fn parse_claude_line(line: &[u8]) -> Option<UsageEvent> {
    let v: Value = serde_json::from_slice(line).ok()?;
    if v.get("type")?.as_str()? != "assistant" {
        return None;
    }
    let message = v.get("message")?;
    let usage = message.get("usage")?;
    let model = message.get("model")?.as_str()?;
    if model.is_empty() || model == "<synthetic>" {
        return None;
    }
    let key = message
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| v.get("requestId").and_then(Value::as_str))
        .filter(|k| !k.is_empty())?;
    let at_ms = chrono::DateTime::parse_from_rfc3339(v.get("timestamp")?.as_str()?)
        .ok()?
        .timestamp_millis();

    let n = |p: &str| usage.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    let (cache_write_5m, cache_write_1h) = if usage.get("cache_creation").is_some() {
        (
            n("/cache_creation/ephemeral_5m_input_tokens"),
            n("/cache_creation/ephemeral_1h_input_tokens"),
        )
    } else {
        (n("/cache_creation_input_tokens"), 0)
    };
    let tokens = TokenCounts {
        input: n("/input_tokens"),
        cache_read: n("/cache_read_input_tokens"),
        cache_write_5m,
        cache_write_1h,
        output: n("/output_tokens"),
        reasoning: n("/output_tokens_details/thinking_tokens"),
    };
    if tokens.is_empty() {
        return None;
    }
    Some(UsageEvent {
        tool: Tool::Claude,
        model: model.to_string(),
        session: v
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        key: key.to_string(),
        at_ms,
        tokens,
    })
}
