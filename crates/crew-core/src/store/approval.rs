use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError, enum_text, now_ms, parse_enum, uuid_col};
use crate::agent::Runtime;
use crate::event::{humanize_reason, tool_label};
use crate::ids::{AgentId, ApprovalId, AskId, RunId, ThreadId};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalKind {
    Handoff {
        from: AgentId,
        to: AgentId,
        brief: String,
        /// Approving it raises the budget by one, so just this handoff runs.
        #[serde(default)]
        paused: bool,
    },
    Permission {
        tool: String,
        input: serde_json::Value,
        /// Claude's id for the tool call, to match it in the run's events.
        #[serde(default)]
        tool_use_id: Option<String>,
    },
    /// Claude Code's auto mode safety check stopped a call. The run went
    /// on without it. Approving starts a run that may make that one call.
    Blocked {
        tool: String,
        input: serde_json::Value,
        /// Empty if none.
        #[serde(default)]
        reason: String,
        /// Declined by asking the agent for another way.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        another_way: bool,
    },
    /// An agent wants to ask another project, or give it work.
    Ask {
        ask: AskId,
        from: AgentId,
        /// Who the card starts on; the ask says who it went to.
        to: AgentId,
        project: String,
        body: String,
        work: bool,
        /// How often the thread asked before, when that is why there is a card.
        asked: u32,
        /// Who can be picked.
        agents: Vec<AgentId>,
    },
}

impl ApprovalKind {
    fn name(&self) -> &'static str {
        match self {
            ApprovalKind::Handoff { .. } => "handoff",
            ApprovalKind::Permission { .. } => "permission",
            ApprovalKind::Blocked { .. } => "blocked",
            ApprovalKind::Ask { .. } => "ask",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Declined,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredApproval {
    pub id: ApprovalId,
    pub thread: ThreadId,
    pub run: RunId,
    pub kind: ApprovalKind,
    pub status: ApprovalStatus,
    /// Unix ms.
    pub created_at: i64,
    /// Unix ms, set once the status leaves `Pending`.
    pub decided_at: Option<i64>,
}

const SHORT_INPUT: usize = 80;

/// For a read-only Codex agent: approved, it runs without the sandbox, in the thread's folder.
pub const OUTSIDE_SANDBOX: &str = " (runs outside the sandbox, in your folder)";

/// Its label, command or path if it has one, else its JSON.
pub fn short_input(input: &serde_json::Value) -> String {
    short_by(
        input,
        &["label", "command", "file_path", "path", "url", "pattern"],
    )
}

/// Like [`short_input`] for a tool's ask. A shell command shows the
/// command itself first, so a label can never hide part of it.
pub fn short_ask(tool: &str, input: &serde_json::Value) -> String {
    if tool != "Bash" {
        return short_input(input);
    }
    let shown = short_by(input, &["command", "label"]);
    let outside = input
        .get("label")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|l| l.ends_with(OUTSIDE_SANDBOX));
    if outside {
        format!("{shown}{OUTSIDE_SANDBOX}")
    } else {
        shown
    }
}

fn short_by(input: &serde_json::Value, keys: &[&str]) -> String {
    let text = keys
        .iter()
        .find_map(|k| input.get(k).and_then(serde_json::Value::as_str))
        .map(String::from)
        .unwrap_or_else(|| match input {
            serde_json::Value::Null => String::new(),
            serde_json::Value::Object(map) if map.is_empty() => String::new(),
            other => other.to_string(),
        });
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    let cut: String = first.chars().take(SHORT_INPUT).collect();
    if cut.len() < first.len() || lines.next().is_some() {
        format!("{cut}...")
    } else {
        cut
    }
}

/// MCP tools read as `server · tool`, see [`tool_label`]. A Codex `Permissions` ask shows its whole
/// label: crewd puts what is granted first, so cutting it could hide that.
pub fn permission_text(agent: &str, tool: &str, input: &serde_json::Value) -> String {
    if tool == "Permissions"
        && let Some(label) = input.get("label").and_then(serde_json::Value::as_str)
    {
        return format!("{agent} wants more access: {label}");
    }
    let shown = short_ask(tool, input);
    let verb = if tool.starts_with("mcp__") {
        "use"
    } else {
        "run"
    };
    let what = tool_label(tool);
    if shown.is_empty() {
        format!("{agent} wants to {verb} {what}.")
    } else {
        format!("{agent} wants to {verb} {what}: {shown}")
    }
}

pub fn blocked_text(agent: &str, tool: &str, input: &serde_json::Value) -> String {
    let shown = short_ask(tool, input);
    if shown.is_empty() {
        format!(
            "Claude's safety check stopped {agent}: {}.",
            tool_label(tool)
        )
    } else {
        format!("Claude's safety check stopped {agent}: {shown}")
    }
}

/// Grok and Gemini refuse a call that needs approval in a run themselves; Claude's safety check
/// stops the others.
pub fn blocked_text_for(
    runtime: &Runtime,
    agent: &str,
    tool: &str,
    input: &serde_json::Value,
) -> String {
    match stopper(runtime) {
        Some(cli) => stopped_text(cli, agent, tool, input),
        None => blocked_text(agent, tool, input),
    }
}

/// Who stops a call that needs approval: the CLI itself, or for Claude Code and Codex, Claude's safety check.
pub fn stopper_name(runtime: &Runtime) -> &'static str {
    stopper(runtime).unwrap_or("Claude's safety check")
}

/// The CLI when it stops its own calls, else `None`.
pub fn stopper(runtime: &Runtime) -> Option<&'static str> {
    match runtime {
        Runtime::Grok => Some("Grok"),
        Runtime::Gemini => Some("Gemini"),
        Runtime::ClaudeCode | Runtime::Codex => None,
    }
}

/// A CLI that refuses a call needing approval in a run, as nobody can answer it there.
pub fn stopped_text(cli: &str, agent: &str, tool: &str, input: &serde_json::Value) -> String {
    let shown = short_ask(tool, input);
    if shown.is_empty() {
        format!("{cli} stopped {agent} to ask first: {}.", tool_label(tool))
    } else {
        format!("{cli} stopped {agent} to ask first: {shown}")
    }
}

/// Posted as the user, so the mention starts a run of the agent.
pub fn another_way_text(
    runtime: &Runtime,
    agent: &str,
    tool: &str,
    input: &serde_json::Value,
    reason: &str,
) -> String {
    let shown = short_ask(tool, input);
    let shown = if shown.is_empty() {
        tool_label(tool)
    } else {
        shown
    };
    let reason = humanize_reason(reason);
    let why = if reason.is_empty() {
        String::new()
    } else {
        format!(" ({reason})")
    };
    let who = stopper_name(runtime);
    format!("@{agent} {who} stopped `{shown}`{why}. Find another way to do this.")
}

pub fn handoff_ask_text(from: &str, to: &str) -> String {
    format!("{from} wants to bring in {to}.")
}

pub fn paused_text(budget: u32) -> String {
    format!("Paused. This thread used its {budget} handoffs.")
}

const APPROVAL_COLUMNS: &str =
    "SELECT id, thread_id, run_id, payload_json, status, created_at, decided_at FROM approvals";

fn read_approval(r: &Row) -> rusqlite::Result<Result<StoredApproval>> {
    let payload: String = r.get(3)?;
    let status: String = r.get(4)?;
    let approval = StoredApproval {
        id: ApprovalId(uuid_col(r, 0)?),
        thread: ThreadId(uuid_col(r, 1)?),
        run: RunId(uuid_col(r, 2)?),
        kind: ApprovalKind::Permission {
            tool: String::new(),
            input: serde_json::Value::Null,
            tool_use_id: None,
        },
        status: ApprovalStatus::Pending,
        created_at: r.get(5)?,
        decided_at: r.get(6)?,
    };
    let kind = match serde_json::from_str(&payload) {
        Ok(kind) => kind,
        Err(e) => return Ok(Err(e.into())),
    };
    Ok(parse_enum(&status).map(|status| StoredApproval {
        kind,
        status,
        ..approval
    }))
}

impl Store {
    pub fn create_approval(
        &self,
        t: ThreadId,
        run: RunId,
        kind: &ApprovalKind,
    ) -> Result<ApprovalId> {
        let id = ApprovalId::new();
        self.conn.execute(
            "INSERT INTO approvals (id, thread_id, run_id, kind, payload_json, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id.to_string(),
                t.to_string(),
                run.to_string(),
                kind.name(),
                serde_json::to_string(kind)?,
                enum_text(&ApprovalStatus::Pending)?,
                now_ms()
            ],
        )?;
        Ok(id)
    }

    pub fn approval(&self, id: ApprovalId) -> Result<StoredApproval> {
        let row = self
            .conn
            .query_row(
                &format!("{APPROVAL_COLUMNS} WHERE id = ?1"),
                [id.to_string()],
                read_approval,
            )
            .optional()?;
        row.ok_or(StoreError::NotFound("approval"))?
    }

    /// `edited_brief` replaces a handoff's brief or an ask's text and is ignored for the rest. Fails with `NotFound`
    /// if the approval does not exist or is no longer pending.
    pub fn decide_approval(
        &self,
        id: ApprovalId,
        status: ApprovalStatus,
        edited_brief: Option<String>,
    ) -> Result<StoredApproval> {
        let mut approval = self.approval(id)?;
        if let (
            ApprovalKind::Handoff { brief: text, .. } | ApprovalKind::Ask { body: text, .. },
            Some(edited),
        ) = (&mut approval.kind, edited_brief)
        {
            *text = edited;
        }
        self.save_decision(approval, status)
    }

    /// Declines a pending stopped call, marked as asked for another way.
    pub fn ask_another_way(&self, id: ApprovalId) -> Result<StoredApproval> {
        let mut approval = self.approval(id)?;
        let ApprovalKind::Blocked { another_way, .. } = &mut approval.kind else {
            return Err(StoreError::NotFound("stopped call"));
        };
        *another_way = true;
        self.save_decision(approval, ApprovalStatus::Declined)
    }

    fn save_decision(
        &self,
        approval: StoredApproval,
        status: ApprovalStatus,
    ) -> Result<StoredApproval> {
        let id = approval.id;
        if approval.status != ApprovalStatus::Pending {
            return Err(StoreError::NotFound("pending approval"));
        }
        let changed = self.conn.execute(
            "UPDATE approvals SET status = ?2, payload_json = ?3, decided_at = ?4
             WHERE id = ?1 AND status = ?5",
            params![
                id.to_string(),
                enum_text(&status)?,
                serde_json::to_string(&approval.kind)?,
                now_ms(),
                enum_text(&ApprovalStatus::Pending)?
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound("pending approval"));
        }
        self.approval(id)
    }

    /// Oldest first; for one thread or all of them.
    pub fn pending_approvals(&self, thread: Option<ThreadId>) -> Result<Vec<StoredApproval>> {
        let mut stmt = self.conn.prepare(&format!(
            "{APPROVAL_COLUMNS} WHERE status = ?1 AND (?2 IS NULL OR thread_id = ?2)
             ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map(
            params![
                enum_text(&ApprovalStatus::Pending)?,
                thread.map(|t| t.to_string())
            ],
            read_approval,
        )?;
        rows.map(|r| r?).collect()
    }

    /// Oldest first.
    pub fn approvals(&self, thread: ThreadId) -> Result<Vec<StoredApproval>> {
        let mut stmt = self.conn.prepare(&format!(
            "{APPROVAL_COLUMNS} WHERE thread_id = ?1 ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([thread.to_string()], read_approval)?;
        rows.map(|r| r?).collect()
    }

    /// Returns how many changed.
    pub fn cancel_approvals_for_run(&self, run: RunId) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE approvals SET status = ?2, decided_at = ?3 WHERE run_id = ?1 AND status = ?4",
            params![
                run.to_string(),
                enum_text(&ApprovalStatus::Cancelled)?,
                now_ms(),
                enum_text(&ApprovalStatus::Pending)?
            ],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn short_input_picks_the_command_and_cuts_it() {
        assert_eq!(short_input(&json!({"command": "ls -la"})), "ls -la");
        // A shorter label wins over the full command.
        assert_eq!(
            short_input(&json!({"command": "/bin/zsh -lc 'ls'", "label": "ls"})),
            "ls"
        );
        assert_eq!(
            short_input(&json!({"file_path": "/work/demo/a"})),
            "/work/demo/a"
        );
        assert_eq!(short_input(&json!({})), "");
        assert_eq!(short_input(&json!({"n": 1})), r#"{"n":1}"#);
        assert_eq!(short_input(&json!({"command": "a\nb"})), "a...");
        let long = "x".repeat(100);
        assert_eq!(
            short_input(&json!({ "command": long })),
            format!("{}...", "x".repeat(80))
        );
    }

    #[test]
    fn a_command_ask_shows_the_command_first() {
        let input = json!({"command": "/bin/zsh -lc 'ls && rm -rf x'", "label": "ls (+ more)"});
        assert_eq!(
            permission_text("Ada", "Bash", &input),
            "Ada wants to run Bash: /bin/zsh -lc 'ls && rm -rf x'"
        );
        let input = json!({"command": "/bin/zsh -lc 'ls'",
                           "label": format!("ls{OUTSIDE_SANDBOX}")});
        assert_eq!(
            permission_text("Scout", "Bash", &input),
            "Scout wants to run Bash: /bin/zsh -lc 'ls' (runs outside the sandbox, in your folder)"
        );
        // Other tools keep the label first.
        assert_eq!(
            short_ask("Edit", &json!({"label": "a", "command": "b"})),
            "a"
        );
    }

    #[test]
    fn a_blocked_call_round_trips_and_names_the_check() {
        let kind = ApprovalKind::Blocked {
            tool: "Bash".into(),
            input: json!({"command": "rm -rf build"}),
            reason: "Destructive or unwanted actions".into(),
            another_way: false,
        };
        let text = serde_json::to_string(&kind).unwrap();
        assert!(text.contains(r#""kind":"blocked""#));
        assert!(
            !text.contains("another_way"),
            "older readers see what they know"
        );
        assert_eq!(serde_json::from_str::<ApprovalKind>(&text).unwrap(), kind);
        let bare: ApprovalKind =
            serde_json::from_str(r#"{"kind":"blocked","tool":"Bash","input":{}}"#).unwrap();
        assert!(
            matches!(bare, ApprovalKind::Blocked { reason, another_way: false, .. } if reason.is_empty())
        );
        assert_eq!(
            blocked_text("Forge", "Bash", &json!({"command": "rm -rf build"})),
            "Claude's safety check stopped Forge: rm -rf build"
        );
    }

    #[test]
    fn a_cli_that_stops_its_own_calls_is_named() {
        let ls = json!({"command": "ls -la"});
        let cases = [
            (
                Runtime::ClaudeCode,
                "Claude's safety check stopped Forge: ls -la",
            ),
            (
                Runtime::Codex,
                "Claude's safety check stopped Forge: ls -la",
            ),
            (Runtime::Grok, "Grok stopped Forge to ask first: ls -la"),
            (Runtime::Gemini, "Gemini stopped Forge to ask first: ls -la"),
        ];
        for (runtime, text) in cases {
            assert_eq!(blocked_text_for(&runtime, "Forge", "Bash", &ls), text);
        }
        assert_eq!(
            another_way_text(&Runtime::Grok, "Forge", "Bash", &ls, ""),
            "@Forge Grok stopped `ls -la`. Find another way to do this."
        );
    }

    #[test]
    fn asking_for_another_way_names_the_call_and_the_reason() {
        assert_eq!(
            another_way_text(
                &Runtime::ClaudeCode,
                "Forge",
                "Bash",
                &json!({"command": "git push --force origin main"}),
                "[Destructive or unwanted actions]"
            ),
            "@Forge Claude's safety check stopped `git push --force origin main` (Destructive or unwanted actions). Find another way to do this."
        );
        assert_eq!(
            another_way_text(&Runtime::ClaudeCode, "Forge", "Monitor", &json!({}), ""),
            "@Forge Claude's safety check stopped `Monitor`. Find another way to do this."
        );
        assert_eq!(
            another_way_text(
                &Runtime::ClaudeCode,
                "Forge",
                "Bash",
                &json!({"command": "a\nb"}),
                "x"
            ),
            "@Forge Claude's safety check stopped `a...` (X). Find another way to do this."
        );
    }

    #[test]
    fn mcp_tools_read_as_server_and_tool() {
        assert_eq!(
            permission_text("Ada", "Bash", &json!({"command": "ls"})),
            "Ada wants to run Bash: ls"
        );
        assert_eq!(
            permission_text("Ada", "mcp__github__create_issue", &json!({})),
            "Ada wants to use github · create issue."
        );
        assert_eq!(
            permission_text("Ada", "mcp__github__create_issue", &json!({"title": "x"})),
            r#"Ada wants to use github · create issue: {"title":"x"}"#
        );
        assert_eq!(
            permission_text("Ada", "mcp__github", &json!({})),
            "Ada wants to use github."
        );
        assert_eq!(
            permission_text(
                "Ada",
                "Permissions",
                &json!({"label": "write gen, network"})
            ),
            "Ada wants more access: write gen, network"
        );
        // An access ask shows its whole label, which crewd keeps short.
        let label = format!("network, write {}", "x".repeat(120));
        assert_eq!(
            permission_text(
                "Ada",
                "Permissions",
                &json!({"label": label, "command": "c"})
            ),
            format!("Ada wants more access: {label}")
        );
    }
}
