use serde_json::{Value, json};

use super::client::Incoming;
use super::proto::{
    AgentMessageItem, CommandExecutionItem, FileChange, FileChangeItem, ItemNotification,
    ItemStatus, McpToolCallItem, ServerNotification, ThreadItem, TurnCompleted, TurnStatus,
};
use crate::claude::parse::truncate;
use crate::event::{Event, PlanWindow, Spend, ToolKind};

/// Notifications that carry no chat content. They are dropped, not shown raw.
const QUIET: &[&str] = &[
    "thread/status/changed",
    "thread/readState/changed",
    "thread/settings/updated",
    "thread/goal/cleared",
    "turn/started",
    "turn/moderationMetadata",
    "account/updated",
    "account/rateLimits/updated",
    "remoteControl/status/changed",
    "mcpServer/startupStatus/updated",
    "serverRequest/resolved",
    // Streamed pieces; the whole item arrives on `item/completed`.
    "item/commandExecution/outputDelta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/summaryPartAdded",
    "item/reasoning/textDelta",
    "item/plan/delta",
    "turn/plan/updated",
    // The older form of the `contextCompaction` item, sent next to it.
    "thread/compacted",
];

/// One of Codex's token counts as a `Spend`. Its `inputTokens` hold the
/// cached ones, which are taken out. Codex gives no cost.
fn breakdown(v: &Value) -> Spend {
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    let (read, write) = (n("cachedInputTokens"), n("cacheWriteInputTokens"));
    Spend {
        input_tokens: n("inputTokens").saturating_sub(read + write),
        output_tokens: n("outputTokens"),
        cache_read_tokens: read,
        cache_write_tokens: write,
        cost_micros: None,
    }
}

fn less(a: &Spend, b: &Spend) -> Spend {
    Spend {
        input_tokens: a.input_tokens.saturating_sub(b.input_tokens),
        output_tokens: a.output_tokens.saturating_sub(b.output_tokens),
        cache_read_tokens: a.cache_read_tokens.saturating_sub(b.cache_read_tokens),
        cache_write_tokens: a.cache_write_tokens.saturating_sub(b.cache_write_tokens),
        cost_micros: None,
    }
}

#[derive(Debug, Default)]
pub struct CodexTranslator {
    open: Vec<(String, Vec<String>)>,
    final_answer: Option<String>,
    /// Set once `SessionStarted` was given, so a resume doesn't repeat it.
    session: bool,
    /// The last usage given, so a repeat is not given again.
    usage: Option<(u64, Option<u64>)>,
    turn: String,
    spent_before: Option<Spend>,
    /// The last spend given, so a repeat is not given again.
    spend: Spend,
}

impl CodexTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Server requests (approvals) are not events and give nothing here.
    pub fn on(&mut self, msg: &Incoming) -> Vec<Event> {
        let Incoming::Notification(n) = msg else {
            return vec![];
        };
        match n {
            ServerNotification::ItemStarted(n) => self.item_started(n),
            ServerNotification::ItemCompleted(n) => self.item_completed(n),
            ServerNotification::TurnCompleted(t) => self.turn_completed(t),
            // Text arrives whole on `item/completed`; diffs come from git.
            ServerNotification::AgentMessageDelta(_) | ServerNotification::TurnDiffUpdated(_) => {
                vec![]
            }
            ServerNotification::Raw(v) => self.raw_notification(v),
        }
    }

    /// `SessionStarted` for the thread, the first time only. For a driver
    /// that learns the thread from the `thread/start` or `thread/resume`
    /// reply before the notification arrives.
    pub fn session_started(&mut self, id: &str, model: &str, cwd: &str) -> Vec<Event> {
        if std::mem::replace(&mut self.session, true) {
            return vec![];
        }
        vec![Event::SessionStarted {
            session_id: id.to_string(),
            model: model.to_string(),
            cwd: cwd.to_string(),
        }]
    }

    /// The run's own turn, so a count repeated from an earlier one is known.
    pub fn turn_started(&mut self, id: &str) {
        self.turn = id.to_string();
    }

    pub fn close_open(&mut self, reason: &str) -> Vec<Event> {
        std::mem::take(&mut self.open)
            .into_iter()
            .flat_map(|(_, calls)| calls)
            .map(|id| Event::ToolResult {
                id,
                is_error: true,
                output: reason.to_string(),
            })
            .collect()
    }

    fn item_started(&mut self, n: &ItemNotification) -> Vec<Event> {
        match &n.item {
            ThreadItem::CommandExecution(c) => self.open_item(&c.id, command_calls(c)),
            ThreadItem::FileChange(f) => self.open_item(&f.id, file_calls(f)),
            ThreadItem::McpToolCall(m) => self.open_item(&m.id, vec![mcp_call(m)]),
            ThreadItem::AgentMessage(_) | ThreadItem::Other(_) => vec![],
        }
    }

    fn item_completed(&mut self, n: &ItemNotification) -> Vec<Event> {
        match &n.item {
            ThreadItem::AgentMessage(m) => self.agent_message(m),
            ThreadItem::CommandExecution(c) => {
                let mut events = self.ensure_open(&c.id, || command_calls(c));
                let id = c.id.clone();
                let failed = matches!(c.status, ItemStatus::Failed | ItemStatus::Declined)
                    || c.exit_code.is_some_and(|code| code != 0);
                let mut output = c.aggregated_output.clone().unwrap_or_default();
                if output.is_empty() && c.status == ItemStatus::Declined {
                    output = "Declined".into();
                }
                events.push(result(id, failed, output));
                self.close_item(&c.id);
                events
            }
            ThreadItem::FileChange(f) => {
                let mut events = self.ensure_open(&f.id, || file_calls(f));
                let failed = matches!(f.status, ItemStatus::Failed | ItemStatus::Declined);
                let output = match f.status {
                    ItemStatus::Failed => "Not applied",
                    ItemStatus::Declined => "Declined",
                    _ => "Applied",
                };
                events.extend(
                    (0..f.changes.len()).map(|i| result(call_id(&f.id, i), failed, output.into())),
                );
                self.close_item(&f.id);
                events
            }
            ThreadItem::McpToolCall(m) => {
                let mut events = self.ensure_open(&m.id, || vec![mcp_call(m)]);
                let failed = matches!(m.status, ItemStatus::Failed | ItemStatus::Declined)
                    || m.error.is_some();
                events.push(result(m.id.clone(), failed, mcp_output(m)));
                self.close_item(&m.id);
                events
            }
            ThreadItem::Other(v) => match v.get("type").and_then(Value::as_str) {
                Some("userMessage") => vec![],
                Some("reasoning") => thinking(reasoning_summary(v)),
                // It gives no sizes.
                Some("contextCompaction") => vec![Event::Compacted {
                    before: None,
                    after: None,
                }],
                Some("plan") => thinking(v.get("text").and_then(Value::as_str).unwrap_or("")),
                _ => vec![Event::Raw {
                    line: v.to_string(),
                }],
            },
        }
    }

    fn agent_message(&mut self, m: &AgentMessageItem) -> Vec<Event> {
        if m.phase.as_deref() == Some("final_answer") {
            self.final_answer = Some(m.text.clone());
            return vec![];
        }
        if m.text.is_empty() {
            return vec![];
        }
        vec![Event::Message {
            text: m.text.clone(),
        }]
    }

    fn turn_completed(&mut self, t: &TurnCompleted) -> Vec<Event> {
        let streamed = self.final_answer.take();
        let ok = t.turn.status == TurnStatus::Completed;
        let mut events = Vec::new();
        if t.turn.status == TurnStatus::Failed
            && let Some(e) = t.turn.error.as_ref().filter(|e| !e.message.is_empty())
        {
            events.push(Event::Error {
                message: e.message.clone(),
            });
        }
        let summary = if ok {
            streamed
                .or_else(|| {
                    // The turn's own summary view holds the final message.
                    t.turn.items.iter().rev().find_map(|i| match i {
                        ThreadItem::AgentMessage(m)
                            if m.phase.as_deref() == Some("final_answer") =>
                        {
                            Some(m.text.clone())
                        }
                        _ => None,
                    })
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        events.push(Event::TurnEnd {
            ok,
            summary,
            duration_ms: t.turn.duration_ms.unwrap_or(0),
            num_turns: 1,
        });
        events
    }

    fn raw_notification(&mut self, v: &Value) -> Vec<Event> {
        let method = v.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "thread/started" {
            let thread = &v["params"]["thread"];
            let text = |k: &str| thread.get(k).and_then(Value::as_str).unwrap_or("");
            return self.session_started(text("id"), text("model"), text("cwd"));
        }
        if method == "thread/tokenUsage/updated" {
            let params = &v["params"];
            let turn = params.get("turnId").and_then(Value::as_str);
            let earlier = !self.turn.is_empty() && turn.is_some_and(|t| t != self.turn);
            return self.token_usage(&params["tokenUsage"], earlier);
        }
        if method == "account/rateLimits/updated" {
            return plan_limits(&v["params"]["rateLimits"])
                .into_iter()
                .collect();
        }
        if QUIET.contains(&method) {
            return vec![];
        }
        vec![Event::Raw {
            line: v.to_string(),
        }]
    }

    /// `Usage` for a token count. `last.inputTokens` is the size of the
    /// latest request and already holds the cached tokens.
    fn token_usage(&mut self, usage: &Value, earlier: bool) -> Vec<Event> {
        let mut events = Vec::new();
        // A compaction reports no input, only the size it left.
        let last = |key| usage.pointer(key).and_then(Value::as_u64);
        let size = match last("/last/inputTokens") {
            Some(0) => last("/last/totalTokens"),
            input => input,
        };
        if let Some(tokens) = size {
            let window = usage.get("modelContextWindow").and_then(Value::as_u64);
            if self.usage.replace((tokens, window)) != Some((tokens, window)) {
                events.push(Event::Usage {
                    context_tokens: tokens,
                    context_window: window,
                    cache_ttl: None,
                    at: None,
                });
            }
        }
        events.extend(self.spend(usage, earlier));
        events
    }

    /// `Spend` for a token count, when it changed. `total` counts the
    /// whole thread, earlier runs too, so what it held before this run's
    /// first request is taken off. A resume first repeats the `earlier` turn's
    /// count, none of which is this run's.
    fn spend(&mut self, usage: &Value, earlier: bool) -> Option<Event> {
        let total = breakdown(usage.get("total")?);
        let before = *self.spent_before.get_or_insert_with(|| {
            if earlier {
                return total;
            }
            let last = usage.get("last").map(breakdown).unwrap_or_default();
            less(&total, &last)
        });
        let spend = less(&total, &before);
        if spend.is_empty() || spend == self.spend {
            return None;
        }
        self.spend = spend;
        Some(Event::Spend { spend })
    }

    fn open_item(&mut self, id: &str, calls: Vec<Event>) -> Vec<Event> {
        if self.open.iter().any(|(open, _)| open == id) {
            return vec![];
        }
        let ids = calls.iter().filter_map(call_event_id).collect();
        self.open.push((id.to_string(), ids));
        calls
    }

    fn ensure_open(&mut self, id: &str, calls: impl FnOnce() -> Vec<Event>) -> Vec<Event> {
        if self.open.iter().any(|(open, _)| open == id) {
            vec![]
        } else {
            self.open_item(id, calls())
        }
    }

    fn close_item(&mut self, id: &str) {
        self.open.retain(|(open, _)| open != id);
    }
}

fn reasoning_summary(v: &Value) -> String {
    v.get("summary")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn thinking(text: impl AsRef<str>) -> Vec<Event> {
    let text = text.as_ref().trim();
    if text.is_empty() {
        return vec![];
    }
    vec![Event::Thinking { text: text.into() }]
}

fn result(id: String, is_error: bool, output: String) -> Event {
    Event::ToolResult {
        id,
        is_error,
        output: truncate(output),
    }
}

fn call_event_id(e: &Event) -> Option<String> {
    match e {
        Event::ToolCall { id, .. } => Some(id.clone()),
        _ => None,
    }
}

fn command_calls(c: &CommandExecutionItem) -> Vec<Event> {
    vec![Event::ToolCall {
        id: c.id.clone(),
        name: "Bash".into(),
        kind: ToolKind::Run,
        target: Some(c.command.clone()),
        input: json!({"command": c.command}),
    }]
}

/// The first file keeps the item id, so an approval for the item points at it.
fn call_id(item_id: &str, index: usize) -> String {
    if index == 0 {
        item_id.to_string()
    } else {
        format!("{item_id}#{index}")
    }
}

fn file_calls(f: &FileChangeItem) -> Vec<Event> {
    f.changes
        .iter()
        .enumerate()
        .map(|(i, c)| file_call(call_id(&f.id, i), c))
        .collect()
}

fn file_call(id: String, c: &FileChange) -> Event {
    let added = c.kind.get("type").and_then(Value::as_str) == Some("add");
    let (name, kind) = if added {
        ("Write", ToolKind::Create)
    } else {
        ("Edit", ToolKind::Edit)
    };
    Event::ToolCall {
        id,
        name: name.into(),
        kind,
        target: Some(c.path.clone()),
        input: json!({"path": c.path, "diff": c.diff}),
    }
}

fn mcp_call(m: &McpToolCallItem) -> Event {
    Event::ToolCall {
        id: m.id.clone(),
        name: format!("mcp__{}__{}", m.server, m.tool),
        kind: ToolKind::Other,
        target: None,
        input: m.arguments.clone(),
    }
}

fn mcp_output(m: &McpToolCallItem) -> String {
    let refused = matches!(m.status, ItemStatus::Failed | ItemStatus::Declined);
    if refused && m.error.is_none() && m.result.as_ref().is_none_or(Value::is_null) {
        return "Declined".into();
    }
    if let Some(e) = &m.error {
        return match e.get("message").and_then(Value::as_str) {
            Some(msg) => msg.to_string(),
            None => e.as_str().map_or_else(|| e.to_string(), str::to_string),
        };
    }
    let Some(r) = &m.result else {
        return String::new();
    };
    match r.get("content").and_then(Value::as_array) {
        Some(parts) => parts
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        None => r.to_string(),
    }
}

/// Codex's primary and secondary windows. One without a length is left out.
fn plan_limits(limits: &Value) -> Option<Event> {
    // Other buckets are per-model quotas, not the plan's.
    if limits
        .get("limitId")
        .and_then(Value::as_str)
        .is_some_and(|id| id != "codex")
    {
        return None;
    }
    let windows: Vec<PlanWindow> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let w = limits.get(*key)?;
            Some(PlanWindow {
                minutes: u32::try_from(w.get("windowDurationMins")?.as_u64()?).ok()?,
                used_percent: w.get("usedPercent")?.as_u64()?.min(100) as u8,
                resets_at_ms: w.get("resetsAt").and_then(Value::as_i64).map(|s| s * 1000),
            })
        })
        .collect();
    (!windows.is_empty()).then_some(Event::PlanLimits { windows })
}
