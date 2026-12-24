use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;
use uuid::Uuid;

use crate::agent::{AgentSpec, PermissionMode};
use crate::ids::RunId;

/// Distinct from a plain `crew` so a user's own server never shares its name, settings or auto-accepted asks.
pub const MCP_SERVER: &str = "crew_run";

pub const APPROVE_TOOL: &str = "mcp__crew_run__approve";

/// Beats the flag, `/autocompact` and the `autoCompactWindow` setting, but an `env` block in the
/// user's settings.json can replace it. A CLI too old for it ignores it.
pub const COMPACT_WINDOW: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// Every wired agent may use it.
pub const HANDOFF_TOOL: &str = "mcp__crew_run__handoff";
pub const ATTACH_TOOL: &str = "mcp__crew_run__attach_image";

pub const REPORT_TOOL: &str = "mcp__crew_run__report";
pub const VIEW_TOOL: &str = "mcp__crew_run__view_image";
pub const CHECK_TOOLS: [&str; 3] = [
    "mcp__crew_run__run_tests",
    "mcp__crew_run__run_build",
    "mcp__crew_run__run_check",
];
/// The only built-in tools of a run that answers another project.
const READS: &str = "Read,Grep,Glob";
pub const ASK_TOOL: &str = "mcp__crew_run__ask_project";
/// Added to a Claude agent's Crew instructions when its checks are on.
pub const CHECKS_LINE: &str = "Use run_tests, run_build and run_check for tests, builds and lint, not the shell; view_image for screenshots.";

/// How the instructions name a crew_run tool, as each CLI shows it to the model. A bare name
/// is enough only for Claude, whose tool search finds it; Codex lists just the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolNames {
    Claude,
    Codex,
    Grok,
    Gemini,
}

impl ToolNames {
    pub fn tool(self, name: &str) -> String {
        match self {
            ToolNames::Claude => name.to_string(),
            ToolNames::Codex => format!("mcp__{MCP_SERVER}__{name}"),
            ToolNames::Grok => format!("{MCP_SERVER}__{name}"),
            ToolNames::Gemini => format!("{MCP_SERVER}'s {name}"),
        }
    }
}

/// `text` with a line for each tool the run was given: asking other projects, and its checks. Codex has its own image
/// viewer, so its line leaves out Crew's.
pub fn with_tools(text: String, mcp: Option<&McpWiring>, names: ToolNames) -> String {
    let t = |name| names.tool(name);
    let asks = mcp.filter(|m| m.ask).map(|_| {
        format!(
            "To ask another of the user's projects, use {}.",
            t("ask_project")
        )
    });
    let checks = mcp
        .filter(|m| m.checks.is_some())
        .map(|m| checks_line(m, names));
    [Some(text), asks, checks]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn checks_line(m: &McpWiring, names: ToolNames) -> String {
    let t = |name| names.tool(name);
    let mut line = format!(
        "Use {}, {} and {} for tests, builds and lint, not the shell",
        t("run_tests"),
        t("run_build"),
        t("run_check")
    );
    if m.view_image {
        line += &format!("; {} for screenshots", t("view_image"));
    }
    line.push('.');
    line
}

/// Edits an `EditFiles` agent may make without asking when crew-mcp is
/// wired: only under its working folder. Edits anywhere else ask.
const EDIT_TOOLS: [&str; 4] = [
    "Edit(./**)",
    "Write(./**)",
    "MultiEdit(./**)",
    "NotebookEdit(./**)",
];

/// The `(./**)` form of a bare edit tool, else `tool` as it is.
fn scoped_edit(tool: &str) -> &str {
    EDIT_TOOLS
        .iter()
        .find(|scoped| scoped.strip_suffix("(./**)") == Some(tool))
        .copied()
        .unwrap_or(tool)
}

fn call_path(input: &serde_json::Value) -> Option<&str> {
    ["file_path", "notebook_path", "path"]
        .iter()
        .find_map(|k| input.get(*k).and_then(serde_json::Value::as_str))
        .filter(|p| !p.is_empty())
}

pub const MONITOR_CANT_ALLOW: &str = "Claude Code ignores allow rules for Monitor in auto mode, so this can't be approved from Crew.";

pub const CANT_ALLOW: &str =
    "Crew can allow only Bash and file calls, so this can't be approved from Crew.";

/// Characters that would let a rule match more than one call, or that
/// Claude Code reads as part of the rule's own syntax.
const NOT_EXACT: [char; 12] = [
    '*', ',', '(', ')', '\\', '{', '}', '?', '[', ']', '\n', '\r',
];

const PATH_TOOLS: [&str; 5] = ["Read", "Edit", "Write", "MultiEdit", "NotebookEdit"];

/// Why a stopped call of `tool` can't be retried, or `None` for a Bash or file call.
pub fn cant_retry(tool: &str) -> Option<&'static str> {
    match tool {
        "Bash" => None,
        "Monitor" => Some(MONITOR_CANT_ALLOW),
        _ if PATH_TOOLS.contains(&tool) => None,
        _ => Some(CANT_ALLOW),
    }
}

/// An allow rule for exactly one call, or `None`: `Bash(<command>)`, else a file tool with its file.
/// MCP and web tools, and text with a wildcard, separator or line break, get no rule.
pub fn retry_rule(tool: &str, input: &serde_json::Value) -> Option<String> {
    let exact = |text: &str| !text.trim().is_empty() && !text.contains(NOT_EXACT);
    if tool == "Bash" {
        let command = input
            .get("command")
            .and_then(serde_json::Value::as_str)
            .filter(|c| exact(c))?;
        return Some(format!("Bash({command})"));
    }
    if !PATH_TOOLS.contains(&tool) {
        return None;
    }
    let path = call_path(input).filter(|p| exact(p))?;
    if path.starts_with(['~', '!', '#']) || path.split('/').any(|part| part == "..") {
        return None;
    }
    Some(path_rule(tool, path))
}

/// An absolute path is `//path` (a single `/` is relative to the settings), a relative one `./path`.
fn path_rule(tool: &str, path: &str) -> String {
    if path.starts_with("//") || path.starts_with("./") {
        format!("{tool}({path})")
    } else if path.starts_with('/') {
        format!("{tool}(/{path})")
    } else {
        format!("{tool}(./{path})")
    }
}

fn allow_settings(rules: &[String]) -> String {
    serde_json::json!({ "permissions": { "allow": rules } }).to_string()
}

/// Names the call exactly and says the user approved it, so the safety check can see the user wants it.
pub fn retry_prompt(tool: &str, input: &serde_json::Value) -> String {
    retry_prompt_by("The safety check", tool, input)
}

/// Like [`retry_prompt`], for a call `who` stopped.
pub fn retry_prompt_by(who: &str, tool: &str, input: &serde_json::Value) -> String {
    let what = match input.get("command").and_then(serde_json::Value::as_str) {
        Some(command) if tool == "Bash" => command.to_string(),
        _ => match call_path(input) {
            Some(path) => format!("{tool} {path}"),
            None => tool.to_string(),
        },
    };
    if !what.contains(['`', '\n', '\r']) {
        return format!(
            "{who} stopped `{what}`. The user approved it: run exactly that now if you still need it, then carry on."
        );
    }
    let mut longest = 0;
    let mut run = 0;
    for c in what.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!(
        "{who} stopped this command. The user approved it: run exactly this now if you still need it, then carry on.\n\n{fence}\n{what}\n{fence}"
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpWiring {
    pub crew_mcp_bin: PathBuf,
    pub run: RunId,
    pub crew_home: PathBuf,
    pub report: bool,
    /// A run in a review thread, which also gets the draft tools.
    pub review: bool,
    /// It may approve drafts too: you let AI approve.
    pub approve_drafts: bool,
    /// The agent's checks are on: the check tools, and how long in seconds the
    /// CLI should wait for one of them.
    pub checks: Option<u64>,
    /// Check commands the agent may not run in its shell.
    pub block: Vec<String>,
    /// Serve Crew's `view_image`. Off for Codex, which has its own.
    pub view_image: bool,
    /// It may ask other projects.
    pub ask: bool,
    /// It answers another project's question: no handoffs, and nobody to ask for permission.
    pub question: bool,
}

/// The deny rule for a blocked check command, in Claude's and Grok's words.
pub fn block_rule(command: &str) -> String {
    format!("Bash({command}*)")
}

#[derive(Serialize)]
struct McpConfig<'a> {
    #[serde(rename = "mcpServers")]
    mcp_servers: McpServers<'a>,
}

#[derive(Serialize)]
struct McpServers<'a> {
    /// Keep in step with [`MCP_SERVER`].
    #[serde(rename = "crew_run")]
    crew: StdioServer<'a>,
}

#[derive(Serialize)]
struct StdioServer<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    command: String,
    args: Vec<String>,
    env: CrewEnv,
}

#[derive(Serialize)]
struct CrewEnv {
    #[serde(rename = "CREW_HOME")]
    crew_home: String,
}

impl McpWiring {
    /// What crew-mcp serves this run. Codex asks through its own app-server and reviews without
    /// drafts, so it gets neither of those.
    pub fn tools(&self, names: ToolNames) -> Vec<&'static str> {
        let codex = names == ToolNames::Codex;
        let review = self.review && !codex;
        let mut tools = vec![if self.question { "question" } else { "handoff" }];
        tools.extend((!self.question && !codex).then_some("approve"));
        tools.extend(self.ask.then_some("ask_project"));
        tools.extend((!self.view_image).then_some("no_view_image"));
        tools.extend(self.report.then_some("report"));
        tools.extend(self.checks.map(|_| "checks"));
        tools.extend(review.then_some("review"));
        tools.extend((review && self.approve_drafts).then_some("approve_draft"));
        tools
    }

    pub fn config_json(&self) -> String {
        let mut args = vec!["--run".into(), self.run.to_string()];
        let tools = self.tools(ToolNames::Claude);
        if tools != ["handoff", "approve"] {
            args.extend(["--tools".into(), tools.join(",")]);
        }
        let config = McpConfig {
            mcp_servers: McpServers {
                crew: StdioServer {
                    kind: "stdio",
                    command: self.crew_mcp_bin.to_string_lossy().into_owned(),
                    args,
                    env: CrewEnv {
                        crew_home: self.crew_home.to_string_lossy().into_owned(),
                    },
                },
            },
        };
        serde_json::to_string(&config).expect("the MCP config always serializes")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Teammate {
    pub name: String,
    pub role: String,
    pub edits: bool,
}

/// Read by [`crate::review::parse_findings`].
const REVIEW_FORMAT: &str = "List each review finding on its own line as `path:line: comment`.";

const FOREGROUND: &str = "Your run ends when your turn does, and anything you left running in the background stops with it. Run builds, tests and checks in the foreground, and don't end your turn to wait for background work.";

const TESTS: &str = "Run tests for code you change as you work, and the full suite once, at hand-back (pull request or done): CI reruns it.";

/// Each worktree starts with a clone of the project's build folder (#42), so builds stay there.
/// Crew sets `TMPDIR` to the thread's scratch folder for every run.
const SCRATCH: &str = "Build in this folder's own build folder, never a new CARGO_TARGET_DIR or output folder. Other throwaway files (screenshots, logs) go under $TMPDIR, never /tmp. Before your turn ends, stop app windows and servers you started.";

/// How to hand off and attach screenshots, with the tools as the CLI names them.
fn handoff_lines(handoff: &str, attach: &str) -> String {
    format!(
        "To bring in another agent, call {handoff} with its name and a short brief, or write @Name in your final reply.\n\
         After a change you can see, run it, screenshot what changed, attach each with {attach} and a caption, and say what you checked."
    )
}

/// The pull request a review thread's agent reviews.
#[derive(Debug, Clone, PartialEq)]
pub struct Reviewing {
    pub number: u64,
    pub title: String,
    pub author: String,
    /// The branch it comes from.
    pub head: String,
    /// The branch it merges into.
    pub base: String,
}

/// The tools crew-mcp serves a review run, as Claude names them.
pub const REVIEW_TOOLS: [&str; 9] = [
    "mcp__crew_run__pr_files",
    "mcp__crew_run__pr_threads",
    "mcp__crew_run__draft_comment",
    "mcp__crew_run__draft_reply",
    "mcp__crew_run__drafts",
    "mcp__crew_run__edit_draft",
    "mcp__crew_run__drop_draft",
    "mcp__crew_run__set_review",
    "mcp__crew_run__send_review",
];

/// Where the agent works and with whom. Told to it in the system prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct CrewContext {
    pub project: String,
    pub team: Vec<Teammate>,
    pub in_place: bool,
    /// A review thread: the pull request it reviews.
    pub review: Option<Reviewing>,
}

impl CrewContext {
    /// `wired` adds how to hand off.
    pub fn render(&self, agent: &AgentSpec, wired: bool) -> String {
        let handoff = wired.then(|| handoff_lines(HANDOFF_TOOL, ATTACH_TOOL));
        self.render_with(agent, handoff, wired, true)
    }

    /// For a Codex, Grok or Gemini agent, with crew-mcp's tools named as that CLI names them.
    pub fn render_codex(&self, agent: &AgentSpec, wired: bool, names: ToolNames) -> String {
        let handoff =
            wired.then(|| handoff_lines(&names.tool("handoff"), &names.tool("attach_image")));
        // Codex runs get no draft tools.
        self.render_with(agent, handoff, false, false)
    }

    /// `drafts`: the agent has crew-mcp's draft tools.
    fn render_with(
        &self,
        agent: &AgentSpec,
        handoff: Option<String>,
        drafts: bool,
        claude: bool,
    ) -> String {
        let who = if agent.role.trim().is_empty() {
            agent.name.clone()
        } else {
            format!("{}, {}", agent.name, agent.role.trim())
        };
        let mut lines = vec![format!(
            "You are {who}, working in Crew on project {}.",
            self.project
        )];
        let place = if self.in_place {
            "You can edit files in the project folder itself. Other threads share it and may have changes of their own there; leave those alone."
        } else {
            "You can edit files in this thread's worktree."
        };
        lines.push(match agent.permission_mode {
            PermissionMode::EditFiles => place.into(),
            PermissionMode::Auto => {
                format!("{place} Commands run without asking unless a safety check stops them.")
            }
            PermissionMode::ReadOnly => {
                "You are read-only: review and report, don't change files.".into()
            }
        });
        if claude {
            lines.push(FOREGROUND.into());
        }
        if agent.permission_mode != PermissionMode::ReadOnly && self.review.is_none() {
            lines.push(TESTS.into());
        }
        lines.push(SCRATCH.into());
        match &self.review {
            Some(r) => {
                lines.push(format!(
                    "You are reviewing pull request #{} ({}) by {}, {} → {}. Its code is checked out read-only in your working folder.",
                    r.number, r.title, r.author, r.head, r.base
                ));
                lines.push(if drafts {
                    "Leave every comment with the draft_comment or draft_reply tool, as a draft the person using Crew reads before it goes: never post to GitHub with gh.".into()
                } else {
                    format!("{REVIEW_FORMAT} Never post to GitHub with gh: the person using Crew sends the review.")
                });
            }
            None => lines.push(REVIEW_FORMAT.into()),
        }
        if !self.team.is_empty() {
            let mates: Vec<String> = self
                .team
                .iter()
                .map(|mate| {
                    let notes: Vec<&str> =
                        [mate.role.trim(), if mate.edits { "" } else { "read-only" }]
                            .into_iter()
                            .filter(|n| !n.is_empty())
                            .collect();
                    if notes.is_empty() {
                        mate.name.clone()
                    } else {
                        format!("{} ({})", mate.name, notes.join(", "))
                    }
                })
                .collect();
            lines.push(format!(
                "Other agents here, who edit files unless read-only: {}.",
                mates.join("; ")
            ));
        }
        lines.extend(handoff);
        lines.join("\n")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionArg {
    New(Uuid),
    Resume(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeInvocation {
    pub bin: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

impl ClaudeInvocation {
    /// Adds `dir` with `--add-dir` and denies edits there. Deny rules go in `--settings` as JSON, so a path
    /// with spaces or commas stays one rule; glob characters are escaped.
    pub fn add_read_only_dir(&mut self, dir: &Path) {
        let at = self
            .args
            .iter()
            .rposition(|a| a == "--")
            .unwrap_or(self.args.len());
        let text = dir.to_string_lossy().into_owned();
        let mut escaped = String::new();
        for c in text.trim_end_matches('/').chars() {
            if matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '\\') {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        let deny: Vec<serde_json::Value> = ["Edit", "Write", "MultiEdit", "NotebookEdit"]
            .iter()
            .map(|tool| serde_json::Value::String(format!("{tool}(/{escaped}/**)")))
            .collect();
        let settings = self.args[..at].iter().rposition(|a| a == "--settings");
        match settings {
            Some(i) if i + 1 < at => {
                let mut value: serde_json::Value = serde_json::from_str(&self.args[i + 1])
                    .unwrap_or_else(|_| serde_json::json!({}));
                let list = value["permissions"]["deny"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                value["permissions"]["deny"] =
                    serde_json::Value::Array(list.into_iter().chain(deny).collect());
                self.args[i + 1] = value.to_string();
                self.args.splice(at..at, ["--add-dir".to_string(), text]);
            }
            _ => {
                let value = serde_json::json!({ "permissions": { "deny": deny } });
                self.args.splice(
                    at..at,
                    [
                        "--add-dir".to_string(),
                        text,
                        "--settings".into(),
                        value.to_string(),
                    ],
                );
            }
        }
    }
}

/// What a lean run loads besides Crew's own server. The user's settings still load, so their
/// guard rules, attribution and skills stay; their plugins and hooks are turned off by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LeanClaude {
    /// The kept servers, as a file so their env and headers stay off the command line.
    pub mcp_file: Option<PathBuf>,
    /// Off only when a claude.ai connector is kept: `--strict-mcp-config` drops those.
    pub strict: bool,
    /// Servers the user's config loads that the run doesn't keep, when it isn't strict.
    pub deny_servers: Vec<String>,
    pub disable_plugins: Vec<String>,
    /// Also turns off the project's hooks, so it's left off when the project has some.
    pub disable_hooks: bool,
}

impl ClaudeInvocation {
    /// Holds a question's run to [`READS`] and Crew's own tools. Deny rules beat every allow rule,
    /// and no hook can lift one. Hooks run commands themselves, so they're off; only an
    /// organisation's managed ones can't be.
    pub fn read_only(&mut self) {
        self.make_lean(&LeanClaude {
            strict: true,
            disable_hooks: true,
            ..LeanClaude::default()
        });
        self.merge_settings(|value| {
            let mut deny = value["permissions"]["deny"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            deny.extend(
                [
                    "Edit",
                    "Write",
                    "MultiEdit",
                    "NotebookEdit",
                    "Bash",
                    "Agent",
                ]
                .map(Into::into),
            );
            value["permissions"]["deny"] = deny.into();
        });
        let at = self.prompt_at();
        self.args.splice(
            at..at,
            ["--tools", READS, "--disable-slash-commands"].map(String::from),
        );
        self.env
            .push(("CLAUDE_CODE_DISABLE_ARTIFACT".into(), "1".into()));
    }

    pub fn make_lean(&mut self, lean: &LeanClaude) {
        let mut flags: Vec<String> = Vec::new();
        if lean.strict {
            flags.push("--strict-mcp-config".into());
        }
        if !lean.deny_servers.is_empty() || !lean.disable_plugins.is_empty() || lean.disable_hooks {
            self.merge_settings(|value| {
                if !lean.deny_servers.is_empty() {
                    let deny = value["permissions"]["deny"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    let more = lean
                        .deny_servers
                        .iter()
                        .map(|s| serde_json::Value::String(format!("mcp__{s}")));
                    value["permissions"]["deny"] = deny.into_iter().chain(more).collect();
                }
                for id in &lean.disable_plugins {
                    value["enabledPlugins"][id] = false.into();
                }
                if lean.disable_hooks {
                    value["disableAllHooks"] = true.into();
                }
            });
        }
        if let Some(file) = &lean.mcp_file {
            flags.extend(["--mcp-config".into(), file.to_string_lossy().into_owned()]);
        }
        let at = self.prompt_at();
        self.args.splice(at..at, flags);
    }

    fn prompt_at(&self) -> usize {
        self.args
            .iter()
            .rposition(|a| a == "--")
            .unwrap_or(self.args.len())
    }

    fn merge_settings(&mut self, change: impl FnOnce(&mut serde_json::Value)) {
        let at = self.prompt_at();
        match self.args[..at].iter().rposition(|a| a == "--settings") {
            Some(i) if i + 1 < at => {
                let mut value: serde_json::Value = serde_json::from_str(&self.args[i + 1])
                    .unwrap_or_else(|_| serde_json::json!({}));
                change(&mut value);
                self.args[i + 1] = value.to_string();
            }
            _ => {
                let mut value = serde_json::json!({});
                change(&mut value);
                self.args
                    .splice(at..at, ["--settings".to_string(), value.to_string()]);
            }
        }
    }
}

pub fn claude_bin_from(env: Option<OsString>) -> PathBuf {
    match env {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from("claude"),
    }
}

/// The prompt goes last, after `--`.
///
/// With `mcp`, an `EditFiles` agent runs in `default` mode and asks crewd through
/// `mcp__crew_run__approve` before anything but file edits under its working folder; an `Auto` agent
/// runs in `auto` mode, wired the same way. Every wired agent may use `mcp__crew_run__handoff` freely.
///
/// `context` goes before the agent's own instructions in one `--append-system-prompt`. `extra_allowed`
/// go in `--settings` as JSON, so a rule is never split on a comma the way `--allowedTools` splits its list.
pub fn build_claude(
    agent: &AgentSpec,
    prompt: &str,
    cwd: &Path,
    session: SessionArg,
    mcp: Option<McpWiring>,
    context: Option<&CrewContext>,
    extra_allowed: &[String],
) -> ClaudeInvocation {
    let edits = agent.permission_mode.edits();
    let mode = match (&agent.permission_mode, &mcp) {
        (PermissionMode::ReadOnly, _) => "plan",
        (PermissionMode::EditFiles, None) => "acceptEdits",
        (PermissionMode::EditFiles, Some(_)) => "default",
        (PermissionMode::Auto, _) => "auto",
    };
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        &agent.model,
        "--permission-mode",
        mode,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(effort) = crate::agent::effort_for(agent) {
        args.push("--effort".into());
        args.push(effort.into());
    }
    if mcp.is_none() {
        args.push("--permission-prompts".into());
        args.push("none".into());
    }
    match session {
        SessionArg::New(id) => {
            args.push("--session-id".into());
            args.push(id.to_string());
        }
        SessionArg::Resume(id) => {
            args.push("--resume".into());
            args.push(id);
        }
    }
    let system = [
        context.map(|c| c.render(agent, mcp.as_ref().is_some_and(|m| !m.question))),
        Some(agent.instructions.clone()),
        Some(with_tools(String::new(), mcp.as_ref(), ToolNames::Claude)),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    if !system.is_empty() {
        args.push("--append-system-prompt".into());
        args.push(system);
    }
    let mut allowed = agent.allowed_tools.clone();
    if let Some(mcp) = &mcp {
        // The agent's own list first, then what wiring adds, each once.
        // A bare edit rule reaches outside the working folder, so it is
        // scoped like the ones wiring adds.
        let extra: &[&str] = if edits { &EDIT_TOOLS } else { &[] };
        let mut merged: Vec<String> = Vec::new();
        for tool in allowed
            .iter()
            .map(|t| scoped_edit(t))
            .chain(extra.iter().copied())
            .chain((!mcp.question).then_some(HANDOFF_TOOL))
            .chain(mcp.ask.then_some(ASK_TOOL))
            .chain([ATTACH_TOOL, VIEW_TOOL])
            .chain(CHECK_TOOLS.iter().copied().filter(|_| mcp.checks.is_some()))
            .chain(mcp.report.then_some(REPORT_TOOL))
            .chain(REVIEW_TOOLS.iter().copied().filter(|_| mcp.review))
            .chain((mcp.review && mcp.approve_drafts).then_some("mcp__crew_run__approve_draft"))
        {
            if !merged.iter().any(|t| t == tool) {
                merged.push(tool.to_string());
            }
        }
        allowed = merged;
    }
    if !allowed.is_empty() {
        args.push("--allowedTools".into());
        args.push(allowed.join(","));
    }
    let mut extra: Vec<String> = Vec::new();
    for rule in extra_allowed {
        if !allowed.contains(rule) && !extra.contains(rule) {
            extra.push(rule.clone());
        }
    }
    if !extra.is_empty() {
        args.push("--settings".into());
        args.push(allow_settings(&extra));
    }
    if let Some(mcp) = mcp.as_ref().filter(|m| !m.block.is_empty()) {
        args.push("--disallowedTools".into());
        args.push(
            mcp.block
                .iter()
                .map(|c| block_rule(c))
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(mcp) = &mcp {
        args.push("--mcp-config".into());
        args.push(mcp.config_json());
        if edits {
            args.push("--permission-prompt-tool".into());
            args.push(APPROVE_TOOL.into());
        }
    }
    // Last, after `--`, so a prompt that starts with `-` is never a flag.
    args.push("--".into());
    args.push(prompt.to_string());
    // Claude Code reads its MCP tool timeout in milliseconds.
    let timeout = mcp
        .as_ref()
        .and_then(|m| m.checks)
        .map(|secs| ("MCP_TOOL_TIMEOUT".to_string(), (secs * 1000).to_string()));
    let window = crate::agent::compact_at_for(agent)
        .map(|tokens| (COMPACT_WINDOW.to_string(), tokens.to_string()));
    let env = timeout.into_iter().chain(window).collect();
    ClaudeInvocation {
        bin: claude_bin_from(std::env::var_os("CREW_CLAUDE_BIN")),
        args,
        cwd: cwd.to_path_buf(),
        env,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Runtime;

    fn agent(mode: PermissionMode) -> AgentSpec {
        AgentSpec {
            name: "reviewer".into(),
            role: "Reviews code".into(),
            runtime: Runtime::ClaudeCode,
            model: "claude-haiku-4-5".into(),
            instructions: "Be brief.".into(),
            permission_mode: mode,
            allowed_tools: vec!["Read".into(), "Grep".into()],
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 20,
            effort: None,
            compact_at: None,
        }
    }

    #[test]
    fn a_read_only_dir_goes_before_the_prompt() {
        let mut inv = build_claude(
            &agent(PermissionMode::EditFiles),
            "-p fix it",
            Path::new("/work/crew/platform/fix"),
            SessionArg::New(Uuid::nil()),
            None,
            None,
            &[],
        );
        inv.add_read_only_dir(Path::new("/work/platform"));
        let n = inv.args.len();
        assert_eq!(&inv.args[n - 2..], ["--", "-p fix it"]);
        assert_eq!(
            &inv.args[n - 6..n - 3],
            ["--add-dir", "/work/platform", "--settings"]
        );
        let settings: serde_json::Value = serde_json::from_str(&inv.args[n - 3]).unwrap();
        assert_eq!(
            settings["permissions"]["deny"],
            serde_json::json!([
                "Edit(//work/platform/**)",
                "Write(//work/platform/**)",
                "MultiEdit(//work/platform/**)",
                "NotebookEdit(//work/platform/**)"
            ])
        );
        // A path with spaces and glob characters stays one escaped rule,
        // and joins allow rules already given.
        let mut odd = build_claude(
            &agent(PermissionMode::EditFiles),
            "go",
            Path::new("/work/crew/x"),
            SessionArg::New(Uuid::nil()),
            None,
            None,
            &["Bash(ls)".to_string()],
        );
        odd.add_read_only_dir(Path::new("/work/my notes, [old]"));
        let at = odd.args.iter().position(|a| a == "--settings").unwrap();
        assert_eq!(odd.args.iter().filter(|a| *a == "--settings").count(), 1);
        let settings: serde_json::Value = serde_json::from_str(&odd.args[at + 1]).unwrap();
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!(["Bash(ls)"])
        );
        assert_eq!(
            settings["permissions"]["deny"][0],
            r"Edit(//work/my notes, \[old\]/**)"
        );
        let n = odd.args.len();
        assert_eq!(
            &odd.args[n - 4..n - 2],
            ["--add-dir", "/work/my notes, [old]"]
        );
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn read_only_new_session_args_in_order() {
        let id = Uuid::new_v4();
        let inv = build_claude(
            &agent(PermissionMode::ReadOnly),
            "- hi",
            Path::new("/work/demo"),
            SessionArg::New(id),
            None,
            None,
            &[],
        );
        let id = id.to_string();
        assert_eq!(
            inv.args,
            args(&[
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "claude-haiku-4-5",
                "--permission-mode",
                "plan",
                "--permission-prompts",
                "none",
                "--session-id",
                &id,
                "--append-system-prompt",
                "Be brief.",
                "--allowedTools",
                "Read,Grep",
                "--",
                "- hi",
            ])
        );
        assert_eq!(inv.cwd, Path::new("/work/demo"));
    }

    #[test]
    fn edit_agent_resumes_with_bare_args_in_order() {
        let mut a = agent(PermissionMode::EditFiles);
        a.instructions.clear();
        a.allowed_tools.clear();
        let inv = build_claude(
            &a,
            "--help",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            None,
            None,
            &[],
        );
        assert_eq!(
            inv.args,
            args(&[
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "claude-haiku-4-5",
                "--permission-mode",
                "acceptEdits",
                "--permission-prompts",
                "none",
                "--resume",
                "abc",
                "--",
                "--help",
            ])
        );
    }

    fn wiring(run: RunId) -> McpWiring {
        McpWiring {
            review: false,
            approve_drafts: false,
            checks: None,
            block: Vec::new(),
            view_image: true,
            crew_mcp_bin: PathBuf::from("/work/bin/crew-mcp"),
            run,
            crew_home: PathBuf::from("/work/crew \"home\""),
            report: false,
            ask: false,
            question: false,
        }
    }

    #[test]
    fn tool_names_use_the_server_name() {
        assert_eq!(APPROVE_TOOL, format!("mcp__{MCP_SERVER}__approve"));
        assert_eq!(HANDOFF_TOOL, format!("mcp__{MCP_SERVER}__handoff"));
        assert_eq!(REPORT_TOOL, format!("mcp__{MCP_SERVER}__report"));
    }

    fn expected_mcp_config(run: RunId) -> String {
        format!(
            r#"{{"mcpServers":{{"crew_run":{{"type":"stdio","command":"/work/bin/crew-mcp","args":["--run","{run}"],"env":{{"CREW_HOME":"/work/crew \"home\""}}}}}}}}"#
        )
    }

    #[test]
    fn edit_agent_with_wiring_asks_through_crew() {
        let run = RunId::new();
        let mut a = agent(PermissionMode::EditFiles);
        a.allowed_tools = vec!["Read".into(), "Write".into(), "Grep".into(), "Read".into()];
        let inv = build_claude(
            &a,
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            Some(wiring(run)),
            None,
            &[],
        );
        let config = expected_mcp_config(run);
        assert_eq!(
            inv.args,
            args(&[
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "claude-haiku-4-5",
                "--permission-mode",
                "default",
                "--resume",
                "abc",
                "--append-system-prompt",
                "Be brief.",
                "--allowedTools",
                "Read,Write(./**),Grep,Edit(./**),MultiEdit(./**),NotebookEdit(./**),mcp__crew_run__handoff,mcp__crew_run__attach_image,mcp__crew_run__view_image",
                "--mcp-config",
                &config,
                "--permission-prompt-tool",
                "mcp__crew_run__approve",
                "--",
                "go",
            ])
        );
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert_eq!(
            parsed["mcpServers"]["crew_run"]["env"]["CREW_HOME"],
            "/work/crew \"home\""
        );
    }

    #[test]
    fn read_only_agent_with_wiring_gets_handoff_but_no_prompt_tool() {
        let run = RunId::new();
        let mut a = agent(PermissionMode::ReadOnly);
        a.allowed_tools.clear();
        let inv = build_claude(
            &a,
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            Some(wiring(run)),
            None,
            &[],
        );
        let config = expected_mcp_config(run);
        assert_eq!(
            inv.args,
            args(&[
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "claude-haiku-4-5",
                "--permission-mode",
                "plan",
                "--resume",
                "abc",
                "--append-system-prompt",
                "Be brief.",
                "--allowedTools",
                "mcp__crew_run__handoff,mcp__crew_run__attach_image,mcp__crew_run__view_image",
                "--mcp-config",
                &config,
                "--",
                "go",
            ])
        );
    }

    #[test]
    fn wiring_scopes_an_agents_own_edit_rules() {
        let mut a = agent(PermissionMode::ReadOnly);
        a.allowed_tools = [
            "Read",
            "Edit",
            "Write(src/**)",
            "MultiEdit",
            "Edit(./**)",
            "NotebookEdit",
        ]
        .map(String::from)
        .to_vec();
        let inv = build_claude(
            &a,
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            Some(wiring(RunId::new())),
            None,
            &[],
        );
        let allowed = inv
            .args
            .iter()
            .skip_while(|a| *a != "--allowedTools")
            .nth(1)
            .unwrap();
        assert_eq!(
            allowed,
            "Read,Edit(./**),Write(src/**),MultiEdit(./**),NotebookEdit(./**),mcp__crew_run__handoff,mcp__crew_run__attach_image,mcp__crew_run__view_image"
        );

        // Without wiring the agent's list is passed as it is.
        let inv = build_claude(
            &a,
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            None,
            None,
            &[],
        );
        assert!(
            inv.args
                .contains(&"Read,Edit,Write(src/**),MultiEdit,Edit(./**),NotebookEdit".to_string())
        );
    }

    fn context() -> CrewContext {
        CrewContext {
            project: "demo".into(),
            team: vec![
                Teammate {
                    name: "Forge".into(),
                    role: "Builds features".into(),
                    edits: true,
                },
                Teammate {
                    name: "Scout".into(),
                    role: String::new(),
                    edits: false,
                },
            ],
            in_place: false,
            review: None,
        }
    }

    fn system_prompt(inv: &ClaudeInvocation) -> Vec<&String> {
        inv.args
            .windows(2)
            .filter(|w| w[0] == "--append-system-prompt")
            .map(|w| &w[1])
            .collect()
    }

    #[test]
    fn a_review_run_gets_the_draft_tools_and_is_told_what_it_reviews() {
        let agent = agent(PermissionMode::ReadOnly);
        let wiring = |approve_drafts| McpWiring {
            crew_mcp_bin: "/bin/crew-mcp".into(),
            run: RunId::new(),
            crew_home: "/h".into(),
            report: false,
            review: true,
            approve_drafts,
            checks: None,
            block: Vec::new(),
            view_image: true,
            ask: false,
            question: false,
        };
        let context = CrewContext {
            review: Some(Reviewing {
                number: 1766,
                title: "Fix flaky sync".into(),
                author: "nick".into(),
                head: "nick/fix-sync".into(),
                base: "main".into(),
            }),
            ..context()
        };
        let inv = build_claude(
            &agent,
            "go",
            Path::new("/w"),
            SessionArg::New(Uuid::new_v4()),
            Some(wiring(false)),
            Some(&context),
            &[],
        );
        let joined = inv.args.join(" ");
        assert!(
            joined.contains(r#""--tools","handoff,approve,review""#),
            "{joined}"
        );
        assert!(joined.contains("mcp__crew_run__draft_comment"));
        assert!(!joined.contains("approve_draft"));
        let system = system_prompt(&inv).into_iter().cloned().collect::<String>();
        assert!(system.contains(
            "You are reviewing pull request #1766 (Fix flaky sync) by nick, nick/fix-sync → main."
        ));
        assert!(system.contains("never post to GitHub with gh"));
        let inv = build_claude(
            &agent,
            "go",
            Path::new("/w"),
            SessionArg::New(Uuid::new_v4()),
            Some(wiring(true)),
            Some(&context),
            &[],
        );
        assert!(
            inv.args
                .join(" ")
                .contains(r#""--tools","handoff,approve,review,approve_draft""#)
        );
    }

    #[test]
    fn crew_context_joins_instructions_in_one_system_prompt() {
        let inv = build_claude(
            &agent(PermissionMode::ReadOnly),
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            Some(wiring(RunId::new())),
            Some(&context()),
            &[],
        );
        assert_eq!(
            system_prompt(&inv),
            vec![
                "You are reviewer, Reviews code, working in Crew on project demo.\n\
                 You are read-only: review and report, don't change files.\n\
                 Your run ends when your turn does, and anything you left running in the background stops with it. Run builds, tests and checks in the foreground, and don't end your turn to wait for background work.\n\
                 Build in this folder's own build folder, never a new CARGO_TARGET_DIR or output folder. Other throwaway files (screenshots, logs) go under $TMPDIR, never /tmp. Before your turn ends, stop app windows and servers you started.\n\
                 List each review finding on its own line as `path:line: comment`.\n\
                 Other agents here, who edit files unless read-only: Forge (Builds features); Scout (read-only).\n\
                 To bring in another agent, call mcp__crew_run__handoff with its name and a short brief, or write @Name in your final reply.\n\
                 After a change you can see, run it, screenshot what changed, attach each with mcp__crew_run__attach_image and a caption, and say what you checked.\n\
                 \n\
                 Be brief."
            ]
        );
    }

    #[test]
    fn crew_context_without_wiring_or_instructions() {
        let mut a = agent(PermissionMode::EditFiles);
        a.instructions.clear();
        let ctx = CrewContext {
            project: "demo".into(),
            team: vec![],
            in_place: false,
            review: None,
        };
        let inv = build_claude(
            &a,
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            None,
            Some(&ctx),
            &[],
        );
        assert_eq!(
            system_prompt(&inv),
            vec![
                "You are reviewer, Reviews code, working in Crew on project demo.\n\
                 You can edit files in this thread's worktree.\n\
                 Your run ends when your turn does, and anything you left running in the background stops with it. Run builds, tests and checks in the foreground, and don't end your turn to wait for background work.\n\
                 Run tests for code you change as you work, and the full suite once, at hand-back (pull request or done): CI reruns it.\n\
Build in this folder's own build folder, never a new CARGO_TARGET_DIR or output folder. Other throwaway files (screenshots, logs) go under $TMPDIR, never /tmp. Before your turn ends, stop app windows and servers you started.\n\
                 List each review finding on its own line as `path:line: comment`."
            ]
        );
    }

    #[test]
    fn codex_context_names_the_handoff_tool_of_the_crew_server() {
        let a = agent(PermissionMode::EditFiles);
        assert_eq!(
            context().render_codex(&a, true, ToolNames::Codex),
            "You are reviewer, Reviews code, working in Crew on project demo.\n\
             You can edit files in this thread's worktree.\n\
             Run tests for code you change as you work, and the full suite once, at hand-back (pull request or done): CI reruns it.\n\
Build in this folder's own build folder, never a new CARGO_TARGET_DIR or output folder. Other throwaway files (screenshots, logs) go under $TMPDIR, never /tmp. Before your turn ends, stop app windows and servers you started.\n\
             List each review finding on its own line as `path:line: comment`.\n\
             Other agents here, who edit files unless read-only: Forge (Builds features); Scout (read-only).\n\
             To bring in another agent, call mcp__crew_run__handoff with its name and a short brief, or write @Name in your final reply.\n\
             After a change you can see, run it, screenshot what changed, attach each with mcp__crew_run__attach_image and a caption, and say what you checked."
        );
        // Each CLI gets the names its model sees: Codex lists only the server, so a bare
        // `handoff` points at nothing there.
        let grok = context().render_codex(&a, true, ToolNames::Grok);
        assert!(grok.contains("call crew_run__handoff with"), "{grok}");
        assert!(grok.contains("with crew_run__attach_image and"), "{grok}");
        let gemini = context().render_codex(&a, true, ToolNames::Gemini);
        assert!(gemini.contains("call crew_run's handoff with"), "{gemini}");
        assert!(
            gemini.contains("with crew_run's attach_image and"),
            "{gemini}"
        );
        let plain = context().render_codex(&a, false, ToolNames::Codex);
        assert!(!plain.contains("handoff"));
        assert!(!plain.contains("background"));
        assert_eq!(
            context().render(&a, false),
            plain.replacen("worktree.\n", &format!("worktree.\n{FOREGROUND}\n"), 1)
        );
    }

    #[test]
    fn auto_agent_runs_in_auto_mode_wired_like_an_edit_agent() {
        let run = RunId::new();
        let mut a = agent(PermissionMode::Auto);
        a.instructions.clear();
        a.allowed_tools = vec!["Read".into(), "Bash(npm test)".into()];
        let extra = vec!["Bash(rm -rf build)".to_string(), "Read".to_string()];
        let inv = build_claude(
            &a,
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            Some(wiring(run)),
            None,
            &extra,
        );
        let config = expected_mcp_config(run);
        assert_eq!(
            inv.args,
            args(&[
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "claude-haiku-4-5",
                "--permission-mode",
                "auto",
                "--resume",
                "abc",
                "--allowedTools",
                "Read,Bash(npm test),Edit(./**),Write(./**),MultiEdit(./**),NotebookEdit(./**),mcp__crew_run__handoff,mcp__crew_run__attach_image,mcp__crew_run__view_image",
                "--settings",
                r#"{"permissions":{"allow":["Bash(rm -rf build)"]}}"#,
                "--mcp-config",
                &config,
                "--permission-prompt-tool",
                "mcp__crew_run__approve",
                "--",
                "go",
            ])
        );
    }

    #[test]
    fn auto_agent_without_wiring_turns_prompts_off() {
        let mut a = agent(PermissionMode::Auto);
        a.instructions.clear();
        a.allowed_tools.clear();
        let extra = vec!["Bash(ls)".to_string(), "Bash(ls)".to_string()];
        let inv = build_claude(
            &a,
            "go",
            Path::new("/work/demo"),
            SessionArg::Resume("abc".into()),
            None,
            None,
            &extra,
        );
        assert_eq!(
            inv.args,
            args(&[
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "claude-haiku-4-5",
                "--permission-mode",
                "auto",
                "--permission-prompts",
                "none",
                "--resume",
                "abc",
                "--settings",
                r#"{"permissions":{"allow":["Bash(ls)"]}}"#,
                "--",
                "go",
            ])
        );
    }

    #[test]
    fn in_place_context_says_the_folder_is_shared() {
        let ctx = CrewContext {
            project: "notes".into(),
            team: vec![],
            in_place: true,
            review: None,
        };
        let text = ctx.render(&agent(PermissionMode::EditFiles), false);
        assert!(
            text.contains("You can edit files in the project folder itself."),
            "{text}"
        );
        assert!(!text.contains("worktree"), "{text}");
    }

    #[test]
    fn auto_context_says_commands_run_unless_stopped() {
        let ctx = CrewContext {
            project: "demo".into(),
            team: vec![],
            in_place: false,
            review: None,
        };
        assert_eq!(
            ctx.render(&agent(PermissionMode::Auto), false),
            "You are reviewer, Reviews code, working in Crew on project demo.\n\
             You can edit files in this thread's worktree. Commands run without asking unless a safety check stops them.\n\
             Your run ends when your turn does, and anything you left running in the background stops with it. Run builds, tests and checks in the foreground, and don't end your turn to wait for background work.\n\
             Run tests for code you change as you work, and the full suite once, at hand-back (pull request or done): CI reruns it.\n\
Build in this folder's own build folder, never a new CARGO_TARGET_DIR or output folder. Other throwaway files (screenshots, logs) go under $TMPDIR, never /tmp. Before your turn ends, stop app windows and servers you started.\n\
             List each review finding on its own line as `path:line: comment`."
        );
    }

    #[test]
    fn a_retry_allows_exactly_the_stopped_call() {
        use serde_json::json;
        let bash = |command: &str| retry_rule("Bash", &json!({ "command": command }));
        assert_eq!(bash("rm -rf build").as_deref(), Some("Bash(rm -rf build)"));
        assert_eq!(
            retry_rule("Write", &json!({"file_path": "/work/demo/a.txt"})).as_deref(),
            Some("Write(//work/demo/a.txt)")
        );
        assert_eq!(
            retry_rule("Edit", &json!({"file_path": "src/a.rs"})).as_deref(),
            Some("Edit(./src/a.rs)")
        );
        assert_eq!(
            retry_rule("Read", &json!({"file_path": "a.rs"})).as_deref(),
            Some("Read(./a.rs)"),
            "never any a.rs in another folder"
        );
        // Anything that could match more, or split, is refused.
        for command in [
            "rm -rf *",
            "git log --format=%h,%s",
            "echo (x)",
            "echo a)",
            "rm a\nrm b",
            "ls ?",
            "ls [ab]",
            "echo {a,b}",
            "echo a\\b",
            "   ",
        ] {
            assert_eq!(bash(command), None, "{command:?}");
        }
        assert_eq!(retry_rule("Bash", &json!({})), None, "no command");
        assert_eq!(
            retry_rule("mcp__github__create_issue", &json!({"title": "x"})),
            None
        );
        assert_eq!(retry_rule("WebFetch", &json!({"url": "https://x"})), None);
        assert_eq!(retry_rule("WebSearch", &json!({"query": "x"})), None);
        assert_eq!(retry_rule("Glob", &json!({"path": "src"})), None);
        assert_eq!(retry_rule("Write", &json!({})), None, "no path");
        for path in ["src/**/a.rs", "../a.rs", "~/a.rs", "a\nb"] {
            assert_eq!(
                retry_rule("Write", &json!({ "file_path": path })),
                None,
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_retry_names_the_call_and_says_the_user_approved_it() {
        use serde_json::json;
        assert_eq!(
            retry_prompt("Bash", &json!({"command": "rm -rf build"})),
            "The safety check stopped `rm -rf build`. The user approved it: run exactly that now if you still need it, then carry on."
        );
        assert_eq!(
            retry_prompt("Write", &json!({"file_path": "/work/demo/a.txt"})),
            "The safety check stopped `Write /work/demo/a.txt`. The user approved it: run exactly that now if you still need it, then carry on."
        );
        assert_eq!(
            retry_prompt(
                "Bash",
                &json!({"command": "for f in a b; do\n  rustfmt \"$f\"\ndone"})
            ),
            "The safety check stopped this command. The user approved it: run exactly this now if you still need it, then carry on.\n\n```\nfor f in a b; do\n  rustfmt \"$f\"\ndone\n```"
        );
        assert_eq!(
            retry_prompt("Bash", &json!({"command": "echo ```"})),
            "The safety check stopped this command. The user approved it: run exactly this now if you still need it, then carry on.\n\n````\necho ```\n````",
            "the fence is longer than any run of backticks in the command"
        );
        assert_eq!(
            retry_prompt_by("Gemini", "Bash", &json!({"command": "ls -la"})),
            "Gemini stopped `ls -la`. The user approved it: run exactly that now if you still need it, then carry on."
        );
    }

    #[test]
    fn only_bash_and_file_calls_can_be_retried() {
        for tool in ["Bash", "Read", "Edit", "Write", "MultiEdit", "NotebookEdit"] {
            assert_eq!(cant_retry(tool), None, "{tool}");
        }
        assert_eq!(cant_retry("Monitor"), Some(MONITOR_CANT_ALLOW));
        assert_eq!(
            MONITOR_CANT_ALLOW,
            "Claude Code ignores allow rules for Monitor in auto mode, so this can't be approved from Crew."
        );
        for tool in ["WebFetch", "mcp__github__create_issue"] {
            assert_eq!(cant_retry(tool), Some(CANT_ALLOW), "{tool}");
        }
    }

    #[test]
    fn bin_honours_crew_claude_bin_env() {
        assert_eq!(claude_bin_from(None), PathBuf::from("claude"));
        assert_eq!(
            claude_bin_from(Some("/work/fake-claude".into())),
            PathBuf::from("/work/fake-claude")
        );
    }

    fn wired() -> McpWiring {
        McpWiring {
            crew_mcp_bin: "/work/bin/crew-mcp".into(),
            run: RunId::new(),
            crew_home: "/work/home".into(),
            report: false,
            review: false,
            approve_drafts: false,
            checks: None,
            block: Vec::new(),
            view_image: true,
            ask: false,
            question: false,
        }
    }

    fn lean_inv(session: SessionArg, lean: &LeanClaude) -> ClaudeInvocation {
        let mut inv = build_claude(
            &agent(PermissionMode::EditFiles),
            "hi",
            Path::new("/work/demo"),
            session,
            Some(wired()),
            None,
            &["Bash(ls)".to_string()],
        );
        inv.make_lean(lean);
        inv
    }

    fn after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].as_str())
            .collect()
    }

    fn strict() -> LeanClaude {
        LeanClaude {
            strict: true,
            disable_plugins: vec!["cloudflare@cloudflare".into()],
            disable_hooks: true,
            ..LeanClaude::default()
        }
    }

    #[test]
    fn lean_argv_is_strict_and_turns_user_plugins_off() {
        let inv = lean_inv(SessionArg::New(Uuid::nil()), &strict());
        assert!(inv.args.contains(&"--strict-mcp-config".to_string()));
        assert!(
            after(&inv.args, "--setting-sources").is_empty(),
            "user settings still load"
        );
        let n = inv.args.len();
        assert_eq!(&inv.args[n - 2..], ["--", "hi"]);
        // Crew's own server stays inline, and one --settings holds the allow list and the switches.
        assert_eq!(after(&inv.args, "--mcp-config").len(), 1);
        let all = after(&inv.args, "--settings");
        assert_eq!(all.len(), 1);
        let settings: serde_json::Value = serde_json::from_str(all[0]).unwrap();
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!(["Bash(ls)"])
        );
        assert_eq!(
            settings["enabledPlugins"],
            serde_json::json!({"cloudflare@cloudflare": false})
        );
        assert_eq!(settings["disableAllHooks"], true);
    }

    #[test]
    fn kept_servers_come_from_a_file() {
        let lean = LeanClaude {
            mcp_file: Some("/work/tmp/mcp-1.json".into()),
            ..strict()
        };
        let inv = lean_inv(SessionArg::New(Uuid::nil()), &lean);
        let configs = after(&inv.args, "--mcp-config");
        assert_eq!(configs.len(), 2);
        assert!(configs[0].contains("crew_run"));
        assert_eq!(configs[1], "/work/tmp/mcp-1.json");
    }

    #[test]
    fn resume_keeps_lean_flags() {
        let inv = lean_inv(SessionArg::Resume("abc".into()), &strict());
        assert_eq!(after(&inv.args, "--resume"), ["abc"]);
        assert!(inv.args.contains(&"--strict-mcp-config".to_string()));
    }

    #[test]
    fn project_hooks_and_user_plugins_can_stay() {
        let lean = LeanClaude {
            strict: true,
            ..LeanClaude::default()
        };
        let inv = lean_inv(SessionArg::New(Uuid::nil()), &lean);
        let settings: serde_json::Value =
            serde_json::from_str(after(&inv.args, "--settings")[0]).unwrap();
        assert!(settings.get("disableAllHooks").is_none());
        assert!(settings.get("enabledPlugins").is_none());
    }

    #[test]
    fn a_kept_connector_turns_the_rest_off_by_name() {
        let lean = LeanClaude {
            strict: false,
            deny_servers: vec!["supapulse".into(), "claude_ai_Gmail".into()],
            ..strict()
        };
        let mut inv = build_claude(
            &agent(PermissionMode::EditFiles),
            "hi",
            Path::new("/work/demo"),
            SessionArg::New(Uuid::nil()),
            Some(wired()),
            None,
            &["Bash(ls)".to_string()],
        );
        inv.add_read_only_dir(Path::new("/work/original"));
        inv.make_lean(&lean);
        assert!(!inv.args.contains(&"--strict-mcp-config".to_string()));
        let all = after(&inv.args, "--settings");
        assert_eq!(all.len(), 1);
        let settings: serde_json::Value = serde_json::from_str(all[0]).unwrap();
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!(["Bash(ls)"])
        );
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert_eq!(deny.len(), 6, "{deny:?}");
        assert_eq!(
            deny[4..],
            [
                serde_json::json!("mcp__supapulse"),
                serde_json::json!("mcp__claude_ai_Gmail")
            ]
        );
        assert_eq!(settings["disableAllHooks"], true);
    }

    fn checks_inv(checks: Option<u64>) -> ClaudeInvocation {
        let mut w = wired();
        w.checks = checks;
        build_claude(
            &agent(PermissionMode::EditFiles),
            "hi",
            Path::new("/work/demo"),
            SessionArg::New(Uuid::nil()),
            Some(w),
            None,
            &[],
        )
    }

    #[test]
    fn mcp_config_sets_tool_timeout() {
        let inv = checks_inv(Some(630));
        assert!(
            inv.env
                .contains(&("MCP_TOOL_TIMEOUT".into(), "630000".into()))
        );
        let config: serde_json::Value =
            serde_json::from_str(after(&inv.args, "--mcp-config")[0]).unwrap();
        let tools = config["mcpServers"]["crew_run"]["args"].to_string();
        assert!(tools.contains("checks"), "{tools}");
        let allowed = after(&inv.args, "--allowedTools")[0];
        for tool in CHECK_TOOLS.iter().chain([&VIEW_TOOL]) {
            assert!(allowed.contains(tool), "{tool} not allowed: {allowed}");
        }

        let off = checks_inv(None);
        assert!(off.env.iter().all(|(k, _)| k != "MCP_TOOL_TIMEOUT"));
        assert!(!after(&off.args, "--allowedTools")[0].contains("run_tests"));
        assert!(!after(&off.args, "--mcp-config")[0].contains("checks"));
    }

    #[test]
    fn asking_adds_one_tool_and_one_short_line() {
        let mut w = wired();
        assert!(!w.config_json().contains("--tools"));
        w.ask = true;
        assert!(w.config_json().contains("\"handoff,approve,ask_project\""));
        let line = with_tools(String::new(), Some(&w), ToolNames::Codex);
        assert_eq!(
            line,
            "To ask another of the user's projects, use mcp__crew_run__ask_project."
        );
        assert!(line.len().div_ceil(4) < 20);
        let inv = build_claude(
            &agent(PermissionMode::Auto),
            "hi",
            Path::new("/work/demo"),
            SessionArg::New(Uuid::nil()),
            Some(w),
            None,
            &[],
        );
        assert!(after(&inv.args, "--allowedTools")[0].contains(ASK_TOOL));
    }

    #[test]
    fn a_question_run_can_neither_hand_off_nor_ask_for_permission() {
        let mut w = wired();
        w.question = true;
        let context = CrewContext {
            project: "supakit".into(),
            team: Vec::new(),
            in_place: false,
            review: None,
        };
        let inv = build_claude(
            &agent(PermissionMode::ReadOnly),
            "hi",
            Path::new("/work/demo"),
            SessionArg::New(Uuid::nil()),
            Some(w),
            Some(&context),
            &[],
        );
        let config = after(&inv.args, "--mcp-config")[0];
        assert!(config.contains("\"--tools\",\"question\""), "{config}");
        assert!(!after(&inv.args, "--allowedTools")[0].contains(HANDOFF_TOOL));
        assert!(!after(&inv.args, "--append-system-prompt")[0].contains("handoff"));
        assert_eq!(after(&inv.args, "--permission-mode"), ["plan"]);
    }

    #[test]
    fn a_question_may_use_only_what_reads() {
        let mut inv = lean_inv(SessionArg::New(Uuid::nil()), &LeanClaude::default());
        inv.read_only();
        assert_eq!(after(&inv.args, "--tools"), ["Read,Grep,Glob"]);
        for flag in ["--strict-mcp-config", "--disable-slash-commands"] {
            assert!(inv.args.contains(&flag.to_string()), "{flag}");
        }
        let settings: serde_json::Value =
            serde_json::from_str(after(&inv.args, "--settings")[0]).unwrap();
        assert_eq!(settings["disableAllHooks"], true);
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        for tool in [
            "Edit",
            "Write",
            "MultiEdit",
            "NotebookEdit",
            "Bash",
            "Agent",
        ] {
            assert!(deny.contains(&tool.into()), "{tool}");
        }
        assert!(
            inv.env
                .contains(&("CLAUDE_CODE_DISABLE_ARTIFACT".into(), "1".into()))
        );
        assert_eq!(inv.args.last().unwrap(), "hi");
    }

    #[test]
    fn guidance_line_added_once() {
        let on = checks_inv(Some(630));
        let prompts = after(&on.args, "--append-system-prompt");
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].matches(CHECKS_LINE).count(), 1);
        let off = checks_inv(None);
        assert!(off.args.iter().all(|a| !a.contains(CHECKS_LINE)));
        // Under 40 tokens at four characters a token.
        assert!(CHECKS_LINE.len().div_ceil(4) < 40);
        let mut w = wired();
        w.checks = Some(1);
        assert_eq!(
            with_tools(String::new(), Some(&w), ToolNames::Claude),
            CHECKS_LINE
        );
        assert_eq!(with_tools("x".into(), None, ToolNames::Codex), "x");
        assert_eq!(
            with_tools(String::new(), Some(&w), ToolNames::Grok),
            "Use crew_run__run_tests, crew_run__run_build and crew_run__run_check for tests, builds and lint, not the shell; crew_run__view_image for screenshots."
        );
        w.view_image = false;
        assert_eq!(
            with_tools("x".into(), Some(&w), ToolNames::Codex),
            "x\nUse mcp__crew_run__run_tests, mcp__crew_run__run_build and mcp__crew_run__run_check for tests, builds and lint, not the shell."
        );
        assert!(
            w.config_json()
                .contains("handoff,approve,no_view_image,checks")
        );
        w.checks = None;
        assert!(
            w.config_json()
                .contains("\"handoff,approve,no_view_image\"")
        );
    }

    #[test]
    fn block_denies_matching_commands() {
        let mut w = wired();
        w.checks = Some(630);
        w.block = vec!["pnpm run test".into(), "pnpm run lint".into()];
        let inv = build_claude(
            &agent(PermissionMode::EditFiles),
            "hi",
            Path::new("/work/demo"),
            SessionArg::New(Uuid::nil()),
            Some(w),
            None,
            &[],
        );
        assert_eq!(
            after(&inv.args, "--disallowedTools"),
            ["Bash(pnpm run test*),Bash(pnpm run lint*)"]
        );
        assert!(after(&checks_inv(Some(630)).args, "--disallowedTools").is_empty());
    }

    #[test]
    fn codex_reminds_where_it_cant_block() {
        use crate::agent::Runtime;
        use crate::checks::{CODEX_CANT_BLOCK, ShellChecks};
        assert_eq!(ShellChecks::Block.on(&Runtime::Codex), ShellChecks::Remind);
        assert_eq!(ShellChecks::Block.on(&Runtime::Grok), ShellChecks::Block);
        assert_eq!(ShellChecks::Let.on(&Runtime::Codex), ShellChecks::Let);
        assert_eq!(
            CODEX_CANT_BLOCK,
            "Codex can't block shell commands, so Crew reminds instead"
        );
    }

    #[test]
    fn shell_commands_match_their_check() {
        use crate::checks::shell_runs;
        assert!(shell_runs("pnpm run test", "pnpm test"));
        assert!(shell_runs(
            "pnpm run test",
            "cd web && pnpm run test -- auth"
        ));
        assert!(shell_runs("cargo test", "cargo test -p crewd 2>&1 | tail"));
        assert!(!shell_runs("pnpm run test", "pnpm run test:e2e"));
        assert!(!shell_runs("pnpm run test", "echo pnpm run test"));
        assert!(!shell_runs("cargo test", "cargo testx"));
        assert!(!shell_runs("", "ls"));
    }
}
