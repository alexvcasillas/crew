use serde::{Deserialize, Serialize};

use crate::policy::HandoffPolicy;

pub const DEFAULT_MAX_RUN_MINUTES: u32 = 0;

fn default_max_run_minutes() -> u32 {
    DEFAULT_MAX_RUN_MINUTES
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runtime {
    ClaudeCode,
    Codex,
    Grok,
    Gemini,
}

impl Runtime {
    pub const ALL: [Runtime; 4] = [
        Runtime::ClaudeCode,
        Runtime::Codex,
        Runtime::Grok,
        Runtime::Gemini,
    ];

    /// The name people know it by.
    pub fn label(&self) -> &'static str {
        match self {
            Runtime::ClaudeCode => "Claude Code",
            Runtime::Codex => "Codex",
            Runtime::Grok => "Grok",
            Runtime::Gemini => "Gemini",
        }
    }

    /// The command it runs as.
    pub fn cli(&self) -> &'static str {
        match self {
            Runtime::ClaudeCode => "claude",
            Runtime::Codex => "codex",
            Runtime::Grok => "grok",
            Runtime::Gemini => "agy",
        }
    }

    /// Whether a message sent mid-run reaches the running turn. Grok and agy take new messages
    /// only between runs.
    pub fn steers_mid_turn(&self) -> bool {
        matches!(self, Runtime::ClaudeCode | Runtime::Codex)
    }

    /// Whether it compacts a session when asked. Grok and agy do only in their own apps.
    pub fn compacts(&self) -> bool {
        matches!(self, Runtime::ClaudeCode | Runtime::Codex)
    }

    /// Whether Crew can run agents with it yet.
    pub fn runs(&self) -> bool {
        matches!(
            self,
            Runtime::ClaudeCode | Runtime::Codex | Runtime::Grok | Runtime::Gemini
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    ReadOnly,
    EditFiles,
    /// Edits files and runs commands a safety check finds safe. Claude
    /// Code's `auto` mode; Codex asks only when it needs more access.
    Auto,
}

impl PermissionMode {
    pub fn edits(&self) -> bool {
        *self != PermissionMode::ReadOnly
    }
}

/// The effort levels an agent can pick for `runtime`, lowest first. Gemini has none of its own:
/// each of agy's models is one effort level.
pub fn effort_levels(runtime: &Runtime) -> &'static [&'static str] {
    match runtime {
        Runtime::ClaudeCode => &["low", "medium", "high", "xhigh", "max"],
        Runtime::Codex => &["low", "medium", "high", "xhigh"],
        Runtime::Grok => &["low", "medium", "high"],
        Runtime::Gemini => &[],
    }
}

/// The effort to pass to the CLI: a level `runtime` knows, else nothing.
pub fn effort_for(spec: &AgentSpec) -> Option<&str> {
    let e = spec.effort.as_deref()?.trim();
    effort_levels(&spec.runtime).contains(&e).then_some(e)
}

/// When the CLI sums up a long conversation, if not at Crew's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactAt {
    /// Where the CLI does it by itself.
    Cli,
    Tokens(u64),
}

/// Crew's default for `runtime` with `model`; `None` is the CLI's own.
pub fn default_compact_at(runtime: &Runtime, model: &str) -> Option<u64> {
    match runtime {
        // Haiku's price per token goes up past 100k, and Claude compacts some way below the limit.
        Runtime::ClaudeCode if model.to_ascii_lowercase().contains("haiku") => Some(120_000),
        Runtime::ClaudeCode => Some(200_000),
        Runtime::Codex | Runtime::Grok | Runtime::Gemini => None,
    }
}

/// The limit to pass to the CLI, in tokens; `None` passes nothing. Grok takes only a percentage of
/// the model's window and agy has no setting.
pub fn compact_at_for(spec: &AgentSpec) -> Option<u64> {
    match (&spec.runtime, spec.compact_at) {
        (Runtime::Grok | Runtime::Gemini, _) | (_, Some(CompactAt::Cli)) => None,
        (_, Some(CompactAt::Tokens(tokens))) => Some(tokens),
        (runtime, None) => default_compact_at(runtime, &spec.model),
    }
}

/// Whether Claude Code's auto mode works with `model`: Opus and Sonnet
/// 4.6 or newer, Haiku 5.5 or newer and any Fable model. The aliases
/// name current models. Ids it can't read count as supported: the CLI
/// says so if they aren't.
pub fn auto_supported(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    if model.contains("fable") {
        return true;
    }
    if model.contains("claude-3") {
        return false;
    }
    let model = model.split('[').next().unwrap_or_default();
    let parts: Vec<&str> = model.split(['-', '.', '/', '@', ':', '_']).collect();
    let Some(at) = parts
        .iter()
        .position(|p| matches!(*p, "opus" | "sonnet" | "haiku"))
    else {
        return true;
    };
    let number = |i: usize| {
        parts
            .get(i)
            .filter(|p| (1..=2).contains(&p.len()))
            .and_then(|p| p.parse::<u32>().ok())
    };
    let Some(major) = number(at + 1) else {
        // A bare alias such as `opus`.
        return true;
    };
    let minor = number(at + 2).unwrap_or(0);
    let least = if parts[at] == "haiku" { (5, 5) } else { (4, 6) };
    (major, minor) >= least
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSpec {
    pub name: String,
    pub role: String,
    pub runtime: Runtime,
    pub model: String,
    pub instructions: String,
    pub permission_mode: PermissionMode,
    pub allowed_tools: Vec<String>,
    /// Overrides the channel's handoff policy for this agent's requests.
    #[serde(default)]
    pub handoff_policy: Option<HandoffPolicy>,
    #[serde(default)]
    pub handoff_budget: Option<u32>,
    /// 0 means no limit.
    #[serde(default = "default_max_run_minutes")]
    pub max_run_minutes: u32,
    /// The CLI's reasoning effort; `None` leaves it to the CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// `None` is Crew's default for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<CompactAt>,
}

/// What a lean run of the agent loads besides Crew's own MCP server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct AgentTools {
    /// Names as they appear in tool names (`mcp__<server>__<tool>`),
    /// such as `claude_ai_Linear`.
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    /// The user's own plugins and hooks.
    #[serde(default)]
    pub user_plugins: bool,
    /// False until the lean migration has filled `mcp_servers`.
    #[serde(default)]
    pub migrated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mode_reads_and_writes_as_auto() {
        assert_eq!(
            serde_json::to_string(&PermissionMode::Auto).unwrap(),
            r#""auto""#
        );
        let back: PermissionMode = serde_json::from_str(r#""edit_files""#).unwrap();
        assert_eq!(back, PermissionMode::EditFiles);
        assert!(PermissionMode::Auto.edits());
        assert!(!PermissionMode::ReadOnly.edits());
    }

    fn spec(runtime: Runtime, model: &str, compact_at: Option<CompactAt>) -> AgentSpec {
        AgentSpec {
            name: "Forge".into(),
            role: String::new(),
            runtime,
            model: model.into(),
            instructions: String::new(),
            permission_mode: PermissionMode::ReadOnly,
            allowed_tools: Vec::new(),
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
            effort: None,
            compact_at,
        }
    }

    #[test]
    fn compact_at_follows_the_model_until_one_is_picked() {
        use Runtime::*;
        let at = |runtime, model, pick| compact_at_for(&spec(runtime, model, pick));
        for model in ["opus", "sonnet", "claude-opus-5-6", "", "fable"] {
            assert_eq!(at(ClaudeCode, model, None), Some(200_000), "{model}");
        }
        for model in [
            "haiku",
            "claude-haiku-5-5",
            "us.anthropic.Claude-Haiku-5-5-v1:0",
        ] {
            assert_eq!(at(ClaudeCode, model, None), Some(120_000), "{model}");
        }
        assert_eq!(at(Codex, "gpt-6-luna", None), None);
        let picked = Some(CompactAt::Tokens(300_000));
        assert_eq!(at(ClaudeCode, "haiku", picked), Some(300_000));
        assert_eq!(at(Codex, "gpt-6-luna", picked), Some(300_000));
        assert_eq!(at(ClaudeCode, "opus", Some(CompactAt::Cli)), None);
        assert_eq!(at(Codex, "gpt-6-luna", Some(CompactAt::Cli)), None);
        for runtime in [Grok, Gemini] {
            assert_eq!(at(runtime.clone(), "x", None), None);
            assert_eq!(at(runtime, "x", picked), None);
        }
    }

    #[test]
    fn a_spec_saved_before_compact_at_still_loads() {
        let old = r#"{"name":"Forge","role":"","runtime":"claude_code","model":"opus",
            "instructions":"","permission_mode":"read_only","allowed_tools":[]}"#;
        let old: AgentSpec = serde_json::from_str(old).unwrap();
        assert_eq!(old.compact_at, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("compact_at"));
        for (pick, json) in [
            (CompactAt::Cli, r#""compact_at":"cli""#),
            (
                CompactAt::Tokens(150_000),
                r#""compact_at":{"tokens":150000}"#,
            ),
        ] {
            let text = serde_json::to_string(&spec(Runtime::Codex, "m", Some(pick))).unwrap();
            assert!(text.contains(json), "{text}");
            let back: AgentSpec = serde_json::from_str(&text).unwrap();
            assert_eq!(back.compact_at, Some(pick));
        }
    }

    #[test]
    fn auto_needs_a_recent_model() {
        for model in [
            "claude-opus-4-6",
            "claude-opus-4-7",
            "claude-opus-5",
            "claude-sonnet-4-6",
            "claude-sonnet-5",
            "claude-sonnet-4-6[1m]",
            "claude-haiku-5-5",
            "claude-haiku-6",
            "claude-fable-1",
            "fable",
            "opus",
            "sonnet",
            "haiku",
            "sonnet[1m]",
            "us.anthropic.claude-sonnet-4-6-v1:0",
            "some-new-model",
        ] {
            assert!(auto_supported(model), "{model} should support auto");
        }
        for model in [
            "claude-opus-4-5",
            "claude-opus-4-1",
            "claude-opus-4",
            "claude-sonnet-4-5",
            "claude-sonnet-4-5-20250929",
            "claude-haiku-4-5",
            "claude-haiku-5",
            "claude-3-5-sonnet-20241022",
            "claude-3-opus-20240229",
        ] {
            assert!(!auto_supported(model), "{model} should not support auto");
        }
    }
}
