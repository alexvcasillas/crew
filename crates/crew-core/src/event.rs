use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Search,
    Edit,
    Create,
    Run,
    Other,
}

impl ToolKind {
    pub fn from_tool_name(name: &str) -> ToolKind {
        match name {
            "Read" => ToolKind::Read,
            "Grep" | "Glob" => ToolKind::Search,
            "Edit" | "MultiEdit" | "NotebookEdit" => ToolKind::Edit,
            "Write" => ToolKind::Create,
            "Bash" => ToolKind::Run,
            _ => ToolKind::Other,
        }
    }
}

/// `mcp__<server>__<tool>` reads as `<server> · <tool>` (underscores to spaces); a plugin's
/// `plugin_<plugin>_<server>` reads as `<server>`. Other names stay as they are.
pub fn tool_label(name: &str) -> String {
    let Some(rest) = name.strip_prefix("mcp__") else {
        return name.to_string();
    };
    if rest.starts_with("crew_run__") {
        return name.to_string();
    }
    let (server, tool) = match rest.split_once("__") {
        Some((server, tool)) => (server, Some(tool)),
        None => (rest, None),
    };
    let server = match server.strip_prefix("plugin_") {
        Some(plugin) => plugin.rsplit('_').next().unwrap_or(plugin),
        None => server,
    };
    if server.is_empty() {
        return name.to_string();
    }
    match tool
        .map(|t| t.replace('_', " "))
        .filter(|t| !t.trim().is_empty())
    {
        Some(tool) => format!("{server} · {}", tool.trim()),
        None => server.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    SessionStarted {
        session_id: String,
        model: String,
        cwd: String,
    },
    /// Only sent when the init line lists them.
    SkillsListed {
        skills: Vec<String>,
    },
    Message {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        kind: ToolKind,
        target: Option<String>,
        input: serde_json::Value,
    },
    ToolResult {
        id: String,
        is_error: bool,
        output: String,
    },
    /// A tool call that was refused. `reason` is set when Claude Code's
    /// auto mode safety check stopped it: the category it gave, such as
    /// `Destructive or unwanted actions`, or empty if it gave none.
    PermissionDenied {
        tool: String,
        input: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    TurnEnd {
        ok: bool,
        summary: String,
        duration_ms: u64,
        num_turns: u32,
    },
    Error {
        message: String,
    },
    /// `context_window` is the model's size when the runtime said so.
    Usage {
        context_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_window: Option<u64>,
        /// How long the prompt cache lasts from `at`, in seconds, when the runtime said so.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_ttl: Option<u32>,
        /// When the call was made, in Unix milliseconds. Kept with `cache_ttl` only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
    },
    /// The CLI summed up the conversation. The sizes are in tokens, when it gave them.
    Compacted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },
    /// How much of the plan's limits is used, per window. The newest one counts.
    PlanLimits {
        windows: Vec<PlanWindow>,
    },
    /// As the CLI reported it: Claude's covers the whole session. A later one for the same run
    /// replaces the one before.
    Spend {
        spend: Spend,
    },
    /// A picture the agent attached, kept under Crew's home.
    Image {
        path: String,
        caption: String,
    },
    /// A check Crew ran for the agent, or a test run it did in its shell.
    /// A later one with the same `key` replaces the one before.
    Check {
        check: Box<crate::checks::CheckRun>,
    },
    Raw {
        line: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanWindow {
    /// 300 for the 5-hour window, 10080 for the weekly one.
    pub minutes: u32,
    pub used_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
}

/// Tokens a run spent, over every request it made. `input_tokens` are
/// those read at full price; the cached ones are counted apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spend {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// What the runtime says it cost, in millionths of a dollar. On a
    /// subscription it is what the same work costs at API prices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros: Option<u64>,
}

impl Spend {
    pub fn input_total(&self) -> u64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }

    pub fn is_empty(&self) -> bool {
        self.input_total() + self.output_tokens + self.cost_micros.unwrap_or(0) == 0
    }

    /// Whether a running total started again after `before`: some count is lower.
    pub fn restarted(&self, before: &Spend) -> bool {
        self.input_tokens < before.input_tokens
            || self.output_tokens < before.output_tokens
            || self.cache_read_tokens < before.cache_read_tokens
            || self.cache_write_tokens < before.cache_write_tokens
            || matches!((self.cost_micros, before.cost_micros), (Some(c), Some(b)) if c < b)
    }

    /// What a running total grew by since `before`, or all of it if it started again.
    pub fn since(&self, before: &Spend) -> Spend {
        if self.restarted(before) {
            return *self;
        }
        Spend {
            input_tokens: self.input_tokens - before.input_tokens,
            output_tokens: self.output_tokens - before.output_tokens,
            cache_read_tokens: self.cache_read_tokens - before.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens - before.cache_write_tokens,
            cost_micros: self
                .cost_micros
                .map(|cost| cost - before.cost_micros.unwrap_or(0)),
        }
    }

    /// Adds `other`. The cost stays unknown only if neither has one.
    pub fn add(&mut self, other: &Spend) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        if let Some(cost) = other.cost_micros {
            self.cost_micros = Some(self.cost_micros.unwrap_or(0) + cost);
        }
    }
}

impl Event {
    /// A `TurnEnd` with no turns and no summary. A resumed Claude session prints one ahead of the result
    /// for its prompt.
    pub fn is_empty_turn_end(&self) -> bool {
        matches!(self, Event::TurnEnd { num_turns: 0, summary, .. } if summary.trim().is_empty())
    }
}

/// A safety check category as a short sentence: `[destructive_action]`
/// or `DestructiveAction` reads `Destructive action`.
pub fn humanize_reason(raw: &str) -> String {
    let raw = raw.trim().trim_start_matches('[').trim_end_matches(']');
    let mut spaced = String::new();
    let mut prev_lower = false;
    for c in raw.chars() {
        if c == '_' || c == '-' {
            spaced.push(' ');
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower {
            spaced.push(' ');
        }
        prev_lower = c.is_lowercase();
        spaced.push(c);
    }
    let words = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars.flat_map(char::to_lowercase))
            .collect(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Working,
    Done,
    Failed,
    Stopped,
    Interrupted,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_turn_end_has_no_turns_and_no_summary() {
        let end = |summary: &str, num_turns| Event::TurnEnd {
            ok: true,
            summary: summary.into(),
            duration_ms: 29,
            num_turns,
        };
        assert!(end("", 0).is_empty_turn_end());
        assert!(!end("", 2).is_empty_turn_end());
        assert!(!end("Done.", 0).is_empty_turn_end());
        assert!(
            !Event::Message {
                text: String::new()
            }
            .is_empty_turn_end()
        );
    }

    #[test]
    fn event_round_trips_through_json() {
        let events = vec![
            Event::SessionStarted {
                session_id: "s1".into(),
                model: "m".into(),
                cwd: "/work".into(),
            },
            Event::Message { text: "hi".into() },
            Event::Thinking { text: "hmm".into() },
            Event::ToolCall {
                id: "t1".into(),
                name: "Edit".into(),
                kind: ToolKind::Edit,
                target: Some("src/main.rs".into()),
                input: serde_json::json!({"file_path": "src/main.rs"}),
            },
            Event::ToolResult {
                id: "t1".into(),
                is_error: false,
                output: "ok".into(),
            },
            Event::PermissionDenied {
                tool: "Bash".into(),
                input: serde_json::json!({"command": "ls"}),
                reason: None,
            },
            Event::PermissionDenied {
                tool: "Bash".into(),
                input: serde_json::json!({"command": "rm -rf x"}),
                reason: Some("Destructive or unwanted actions".into()),
            },
            Event::TurnEnd {
                ok: true,
                summary: "done".into(),
                duration_ms: 12,
                num_turns: 3,
            },
            Event::Error {
                message: "boom".into(),
            },
            Event::Raw { line: "x".into() },
        ];
        for event in events {
            let json = serde_json::to_string(&event).unwrap();
            let back: Event = serde_json::from_str(&json).unwrap();
            assert_eq!(event, back);
        }

        let call = Event::ToolCall {
            id: "t1".into(),
            name: "Edit".into(),
            kind: ToolKind::Edit,
            target: None,
            input: serde_json::Value::Null,
        };
        let json = serde_json::to_string(&call).unwrap();
        assert!(json.contains(r#""type":"tool_call""#));
        assert!(json.contains(r#""kind":"edit""#));
    }

    #[test]
    fn an_older_denial_has_no_reason() {
        let old: Event = serde_json::from_str(
            r#"{"type":"permission_denied","tool":"Bash","input":{"command":"ls"}}"#,
        )
        .unwrap();
        assert_eq!(
            old,
            Event::PermissionDenied {
                tool: "Bash".into(),
                input: serde_json::json!({"command": "ls"}),
                reason: None,
            }
        );
    }

    #[test]
    fn mcp_tools_read_as_server_and_tool() {
        use super::tool_label;
        assert_eq!(
            tool_label("mcp__plugin_chrome-devtools-mcp_chrome-devtools__navigate_page"),
            "chrome-devtools · navigate page"
        );
        assert_eq!(
            tool_label("mcp__github__create_issue"),
            "github · create issue"
        );
        assert_eq!(tool_label("mcp__docs"), "docs");
        assert_eq!(
            tool_label("mcp__crew_run__handoff"),
            "mcp__crew_run__handoff"
        );
        assert_eq!(tool_label("Bash"), "Bash");
        assert_eq!(tool_label("mcp____x"), "mcp____x");
    }

    #[test]
    fn reasons_read_as_a_sentence() {
        assert_eq!(
            humanize_reason("[Destructive or unwanted actions]"),
            "Destructive or unwanted actions"
        );
        assert_eq!(humanize_reason("destructive_action"), "Destructive action");
        assert_eq!(humanize_reason("DataExfiltration"), "Data exfiltration");
        assert_eq!(humanize_reason("  "), "");
    }

    #[test]
    fn tool_kind_maps_claude_tools() {
        assert_eq!(ToolKind::from_tool_name("Read"), ToolKind::Read);
        assert_eq!(ToolKind::from_tool_name("Grep"), ToolKind::Search);
        assert_eq!(ToolKind::from_tool_name("Glob"), ToolKind::Search);
        assert_eq!(ToolKind::from_tool_name("Edit"), ToolKind::Edit);
        assert_eq!(ToolKind::from_tool_name("MultiEdit"), ToolKind::Edit);
        assert_eq!(ToolKind::from_tool_name("NotebookEdit"), ToolKind::Edit);
        assert_eq!(ToolKind::from_tool_name("Write"), ToolKind::Create);
        assert_eq!(ToolKind::from_tool_name("Bash"), ToolKind::Run);
        assert_eq!(ToolKind::from_tool_name("WebFetch"), ToolKind::Other);
    }
}
