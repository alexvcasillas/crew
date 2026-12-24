use std::collections::{HashMap, HashSet};
use std::path::Path;

use crew_core::agent::{AgentTools, PermissionMode, Runtime};
use crew_core::claude::{ClaudeInvocation, McpWiring, StreamParser};
use crew_core::event::Event;
use crew_core::grok::{SOURCE_DENIES, exact_bash_flags};
use serde_json::{Value, json};
use uuid::Uuid;

use super::claude::{is_crew, write_private};
use super::{Caps, Invocation, Lean, PrepareError, RunRequest, RuntimeAdapter};
use crate::mcp_sources::{CliHomes, Source, claude_servers, grok_servers, plain_name, resolve};
use crate::runner::{LineParser, StreamCli};
use crate::service::log;

pub const MISSING_GROK: &str = "Couldn't start `grok`. Is Grok installed?";
pub const GROK_SIGNED_OUT: &str = "Grok is signed out. Run `grok login`.";
/// What a Grok refusal is called on its blocked call.
pub const NEEDS_APPROVAL: &str = "Needs approval";
const REFUSED: &str = "User cancelled the execution for tool";
const CREW_SERVER: &str = "crew_run";
/// The only built-in tools of a run that answers another project.
const READS: &str = "read_file,grep,list_dir";

/// Grok reads these at startup. A lean run keeps Claude's skills and rules.
pub const LEAN_ENV: [(&str, &str); 9] = [
    ("GROK_CLAUDE_HOOKS_ENABLED", "0"),
    ("GROK_CURSOR_HOOKS_ENABLED", "0"),
    ("GROK_CLAUDE_MCPS_ENABLED", "0"),
    ("GROK_CURSOR_MCPS_ENABLED", "0"),
    ("GROK_CLAUDE_AGENTS_ENABLED", "0"),
    ("GROK_CURSOR_AGENTS_ENABLED", "0"),
    ("GROK_CURSOR_SKILLS_ENABLED", "0"),
    ("GROK_CURSOR_RULES_ENABLED", "0"),
    ("GROK_MEMORY", "0"),
];

/// Grok's answer once the plan's limit is used up: HTTP 402, "usage balance exhausted".
pub fn used_up(msg: &str) -> bool {
    msg.contains("usage balance exhausted") || msg.contains("402 Payment Required")
}

pub const GROK: StreamCli = StreamCli {
    name: "grok",
    missing: MISSING_GROK,
    parser: || Box::new(GrokStream::default()),
};

pub struct GrokAdapter;

impl RuntimeAdapter for GrokAdapter {
    fn runtime(&self) -> Runtime {
        Runtime::Grok
    }

    fn caps(&self) -> Caps {
        Caps {
            steer_mid_turn: Runtime::Grok.steers_mid_turn(),
            effort: true,
            // `grok usage` can't print the plan's limit outside Grok's background service.
            plan_limits: false,
            lean: Lean::Partial("Grok loads your Claude Code plugins and allow rules"),
        }
    }

    fn session_id(&self, resume: Option<&str>, new_session: Uuid) -> String {
        resume.map_or_else(|| new_session.to_string(), str::to_string)
    }

    fn asks_through_crew_mcp(&self) -> bool {
        false
    }

    fn prepare(&self, req: RunRequest<'_>) -> Result<Invocation, PrepareError> {
        let spec = req.agent;
        let (session, prompt) = match req.resume {
            Some((id, prompt)) => (vec!["-r".to_string(), id], prompt),
            None => (
                vec!["-s".to_string(), req.new_session.to_string()],
                req.prompt,
            ),
        };
        let prompt = match &req.skill {
            Some(skill) => format!("/{} {prompt}", skill.name),
            None => prompt,
        };
        let mut args: Vec<String> = vec![
            "--output-format".into(),
            "streaming-messages-json".into(),
            "--cwd".into(),
            req.cwd.to_string_lossy().into_owned(),
            "--permission-mode".into(),
            permission_mode(&spec.permission_mode).into(),
        ];
        args.extend(model_args(&spec.model));
        if let Some(effort) = crew_core::agent::effort_for(spec) {
            args.extend(["--reasoning-effort".into(), effort.into()]);
        }
        args.extend(session);
        let rules = [
            crew_core::claude::command::with_tools(
                req.context.render_codex(
                    spec,
                    req.mcp.as_ref().is_some_and(|m| !m.question),
                    crew_core::claude::command::ToolNames::Grok,
                ),
                req.mcp.as_ref(),
                crew_core::claude::command::ToolNames::Grok,
            ),
            spec.instructions.clone(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        if !rules.is_empty() {
            args.extend(["--rules".into(), rules]);
        }
        for rule in SOURCE_DENIES {
            args.extend(["--deny".into(), rule.into()]);
        }
        let main = req.project_root.unwrap_or(&req.cwd);
        // Plan mode alone still lets Grok edit and run what its own rules allow. A deny beats
        // every allow rule, and no hook can lift one.
        if req.question {
            args.extend(["--tools", READS, "--disallowed-tools", "Agent"].map(String::from));
            let folders: Vec<&Path> = req.cwd.ancestors().chain([main]).collect();
            let found = grok_servers(&folders, req.homes);
            if let Some(path) = found.unsure {
                return Err(PrepareError::NotHeld(Runtime::Grok, path));
            }
            let servers = found
                .names
                .into_iter()
                // Grok loads no server with another name, and a rule it can't read stops it.
                .filter(|n| *n != CREW_SERVER && plain_name(n))
                .map(|n| format!("MCPTool({n}__*)"));
            for rule in ["Edit", "Write", "Bash"]
                .map(String::from)
                .into_iter()
                .chain(servers)
            {
                args.extend(["--deny".into(), rule]);
            }
        }
        for command in req.mcp.iter().flat_map(|m| &m.block) {
            args.extend([
                "--deny".into(),
                crew_core::claude::command::block_rule(command),
            ]);
        }
        for root in req.read_only_root.into_iter().chain(req.files_dir) {
            args.extend(["--deny".into(), format!("Edit({}/**)", root.display())]);
            args.extend(["--deny".into(), format!("Write({}/**)", root.display())]);
        }
        let mut allowed: Vec<String> = spec.allowed_tools.clone();
        if req.mcp.is_some() {
            allowed.push(format!("MCPTool({CREW_SERVER}__*)"));
        }
        if let Some(dir) = req.files_dir {
            allowed.push(format!("Read({}/**)", dir.display()));
        }
        let mut retry = Vec::new();
        for rule in req.extra_allowed {
            match rule.strip_prefix("Bash(").and_then(|r| r.strip_suffix(')')) {
                // One Grok can't match exactly gets no rule, so it's refused again.
                Some(command) => retry.extend(exact_bash_flags(command).into_iter().flatten()),
                None => allowed.push(grok_rule(rule, &req.cwd)),
            }
        }
        for rule in allowed {
            args.extend(["--allow".into(), rule]);
        }
        for (flag, rule) in retry {
            args.extend([flag.into(), rule]);
        }

        let mut files = Vec::new();
        let none = AgentTools::default();
        let servers = agent_servers(
            req.mcp.as_ref(),
            if req.question { &none } else { req.tools },
            &req.cwd,
            main,
            req.homes,
            TOOL_TIMEOUT,
        );
        if !servers.is_empty() {
            match req.scratch {
                Some(dir) => {
                    let path = dir.join(format!("grok-agent-{}.md", req.new_session));
                    match write_private(&path, agent_file(&servers).as_bytes()) {
                        Ok(()) => {
                            args.extend(["--agent".into(), path.to_string_lossy().into_owned()]);
                            files.push(path);
                        }
                        Err(e) => log(format!("couldn't write the run's Grok agent file: {e}")),
                    }
                }
                None => log("no scratch folder, so the run gets no MCP servers".to_string()),
            }
        }
        let prompt_file = req.scratch.map(|dir| {
            let path = dir.join(format!("grok-prompt-{}.txt", req.new_session));
            write_private(&path, prompt.as_bytes()).map(|()| path)
        });
        match prompt_file {
            Some(Ok(path)) => {
                args.extend(["--prompt-file".into(), path.to_string_lossy().into_owned()]);
                files.push(path);
            }
            other => {
                if let Some(Err(e)) = other {
                    log(format!("couldn't write the run's prompt file: {e}"));
                }
                args.extend(["-p".into(), prompt]);
            }
        }

        let mut env: Vec<(String, String)> = LEAN_ENV
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        // Claude's `defaultMode` would otherwise seed Grok's auto mode over the flag.
        if spec.permission_mode != PermissionMode::Auto {
            env.push(("GROK_AUTO_PERMISSION_MODE".into(), "0".into()));
        }
        if req.question {
            env.push(("GROK_WORKFLOWS".into(), "0".into()));
        }
        Ok(Invocation::Grok(
            ClaudeInvocation {
                bin: crate::runtimes::bin_of(&Runtime::Grok, req.bins),
                args,
                cwd: req.cwd,
                env,
            },
            files,
        ))
    }
}

pub fn permission_mode(mode: &PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "plan",
        PermissionMode::EditFiles => "acceptEdits",
        PermissionMode::Auto => "auto",
    }
}

/// Claude's `Tool(//abs)` is `Tool(/abs)` to Grok, and `Tool(./rel)` is made absolute.
fn grok_rule(rule: &str, cwd: &Path) -> String {
    let Some((tool, rest)) = rule.split_once('(') else {
        return rule.to_string();
    };
    if let Some(abs) = rest.strip_prefix("//") {
        return format!("{tool}(/{abs}");
    }
    if let Some(rel) = rest.strip_prefix("./") {
        return format!("{tool}({}/{rel}", cwd.display());
    }
    rule.to_string()
}

/// Grok's per-server MCP tool timeout, in seconds.
const TOOL_TIMEOUT: &str = "tool_timeout_sec";

/// Crew's server plus the agent's kept ones Grok can't load itself: its Claude servers are off
/// in a lean run. Plugin servers come with the plugins, and connectors can't be reached.
pub(crate) fn agent_servers(
    mcp: Option<&McpWiring>,
    tools: &AgentTools,
    cwd: &Path,
    main: &Path,
    homes: &CliHomes,
    timeout_key: &str,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    if let Some(mcp) = mcp {
        let config: Value = serde_json::from_str(&mcp.config_json()).unwrap_or(Value::Null);
        if let Some(server) = config.pointer(&format!("/mcpServers/{CREW_SERVER}")) {
            let mut server = server.clone();
            if let (Some(secs), Some(def)) = (mcp.checks, server.as_object_mut()) {
                def.insert(timeout_key.into(), secs.into());
            }
            out.push((CREW_SERVER.to_string(), server));
        }
    }
    let kept: Vec<String> = tools
        .mcp_servers
        .iter()
        .filter(|n| !is_crew(n))
        .cloned()
        .collect();
    if kept.is_empty() {
        return out;
    }
    let plugins: HashSet<String> = claude_servers(cwd, main, homes)
        .into_iter()
        .filter(|(_, source, _)| matches!(source, Source::Plugin(_)))
        .map(|(n, _, _)| n)
        .collect();
    let resolved = resolve(&kept, cwd, main, homes);
    for name in resolved.missing.iter().chain(&resolved.connectors) {
        log(format!("kept MCP server {name} can't reach a Grok run"));
    }
    out.extend(
        resolved
            .servers
            .into_iter()
            .filter(|(n, _)| !plugins.contains(n)),
    );
    out
}

/// Grok's agent definition: its frontmatter is YAML, and JSON is YAML. No body keeps Grok's own
/// prompt as it is.
fn agent_file(servers: &[(String, Value)]) -> String {
    let servers: Vec<Value> = servers
        .iter()
        .map(|(name, def)| {
            let mut entry = def.as_object().cloned().unwrap_or_default();
            entry
                .remove("type")
                .filter(|t| t != "stdio")
                .map(|t| entry.insert("type".into(), t));
            entry.insert("name".into(), json!(name));
            Value::Object(entry)
        })
        .collect();
    let front = json!({
        "name": "crew-run",
        "description": "A Crew agent",
        "prompt_mode": "full",
        "model": "inherit",
        "mcpServers": servers,
    });
    format!("---\n{front}\n---\n")
}

/// Grok prints Claude Code's stream-json with its own tool names. Lines go to Claude's parser
/// with those names made Claude's, and a refused call becomes a denial.
#[derive(Default)]
pub struct GrokStream {
    claude: StreamParser,
    calls: HashMap<String, (String, Value)>,
    refused: bool,
    unknown: HashSet<String>,
}

impl LineParser for GrokStream {
    fn parse(&mut self, line: &str) -> Vec<Event> {
        if line.trim().is_empty() {
            return Vec::new();
        }
        let Ok(mut v) = serde_json::from_str::<Value>(line) else {
            self.skip("text");
            return Vec::new();
        };
        let kind = v
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut denials = Vec::new();
        match kind.as_str() {
            "assistant" => {
                for block in content_mut(&mut v) {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        claude_tool(block);
                        let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                        let input = block.get("input").cloned().unwrap_or(Value::Null);
                        self.calls.insert(id.to_string(), (name.to_string(), input));
                    }
                }
            }
            "user" => {
                for block in content_mut(&mut v) {
                    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let text = result_text(block);
                    block["content"] = json!(text);
                    if block.get("is_error").and_then(Value::as_bool) == Some(true)
                        && text.contains(REFUSED)
                    {
                        block["content"] = json!(NEEDS_APPROVAL);
                        let id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if let Some((tool, input)) = self.calls.get(id).cloned() {
                            self.refused = true;
                            denials.push(Event::PermissionDenied {
                                tool,
                                input,
                                reason: Some(NEEDS_APPROVAL.to_string()),
                            });
                        }
                    }
                }
            }
            // A refusal ends Grok's turn. The blocked call is the answer, not a failed run.
            "result" if self.refused && v.get("stop_reason") == Some(&json!("cancelled")) => {
                v["subtype"] = json!("success");
                v["is_error"] = json!(false);
            }
            // Signed out, Grok still starts with an init line, for a session it never made.
            "system" if v.get("session_id") == Some(&json!("")) => return Vec::new(),
            "system" | "result" => {}
            other => {
                self.skip(other);
                return Vec::new();
            }
        }
        let mut events = self.claude.parse(&v.to_string());
        events.retain(|e| match e {
            Event::Raw { .. } => {
                self.skip(&kind);
                false
            }
            _ => true,
        });
        events.extend(denials);
        events
    }
}

impl GrokStream {
    fn skip(&mut self, kind: &str) {
        if self.unknown.insert(kind.to_string()) {
            log(format!("skipped a Grok line Crew doesn't know: {kind}"));
        }
    }
}

fn model_args(model: &str) -> Vec<String> {
    match model.trim() {
        "" => Vec::new(),
        m => vec!["-m".into(), m.into()],
    }
}

fn content_mut(v: &mut Value) -> impl Iterator<Item = &mut Value> {
    v.pointer_mut("/message/content")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

/// The text of a tool result. Grok sends most as a JSON object or a list of text parts.
fn result_text(block: &Value) -> String {
    let content = match block.get("content") {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| json!(s)),
        Some(other) => other.clone(),
        None => return String::new(),
    };
    match &content {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|i| {
                    i.pointer("/content/text")
                        .or_else(|| i.get("text"))
                        .and_then(Value::as_str)
                })
                .collect();
            if texts.is_empty() {
                content.to_string()
            } else {
                texts.join("\n")
            }
        }
        Value::Object(_) => [
            "/output_for_prompt",
            "/content",
            "/Content/content",
            "/output/OkayOutput",
            "/output",
        ]
        .iter()
        .find_map(|p| content.pointer(p).and_then(Value::as_str))
        .map_or_else(|| content.to_string(), str::to_string),
        _ => match block.get("content") {
            Some(Value::String(s)) => s.clone(),
            _ => content.to_string(),
        },
    }
}

/// Renames a Grok tool call to Claude Code's tool and input keys, so Crew shows and allows it
/// the same way.
fn claude_tool(block: &mut Value) {
    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
    let input = block.get("input").cloned().unwrap_or(Value::Null);
    let path = ["file_path", "target_file", "path", "target_directory"]
        .iter()
        .find_map(|k| input.get(*k).and_then(Value::as_str))
        .map(str::to_string);
    let with_path = |mut input: Value| {
        if let (Some(path), Some(map)) = (&path, input.as_object_mut()) {
            map.entry("file_path").or_insert_with(|| json!(path));
        }
        input
    };
    let (claude, input) = match name {
        "run_terminal_command" | "run_terminal_cmd" => ("Bash".to_string(), input),
        "read_file" => ("Read".to_string(), with_path(input)),
        "search_replace" => ("Edit".to_string(), with_path(input)),
        "write" => ("Write".to_string(), with_path(input)),
        "grep" => ("Grep".to_string(), input),
        "list_dir" => ("LS".to_string(), input),
        "web_fetch" => ("WebFetch".to_string(), input),
        "web_search" => ("WebSearch".to_string(), input),
        "todo_write" => ("TodoWrite".to_string(), input),
        "use_tool" => {
            let tool = input.get("tool_name").and_then(Value::as_str).unwrap_or("");
            let args = input.get("tool_input").cloned().unwrap_or(json!({}));
            match tool.split_once("__") {
                Some((server, tool)) => (format!("mcp__{server}__{tool}"), args),
                None => return,
            }
        }
        _ => return,
    };
    block["name"] = json!(claude);
    block["input"] = input;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(lines: &[&str]) -> Vec<Event> {
        let mut p = GrokStream::default();
        lines.iter().flat_map(|l| p.parse(l)).collect()
    }

    #[test]
    fn tool_names_become_claudes() {
        let got = events(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"run_terminal_command","input":{"command":"ls"}},{"type":"tool_use","id":"b","name":"use_tool","input":{"tool_name":"crew_run__report","tool_input":{"text":"done"}}}]}}"#,
        ]);
        let names: Vec<&str> = got
            .iter()
            .filter_map(|e| match e {
                Event::ToolCall { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["Bash", "mcp__crew_run__report"]);
    }

    #[test]
    fn a_refused_call_reads_as_needs_approval() {
        let got = events(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"run_terminal_command","input":{"command":"cp a b"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","is_error":true,"content":"[{\"type\":\"content\",\"content\":{\"type\":\"text\",\"text\":\"User cancelled the execution for tool `run_terminal_command`\"}}]"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true,"content":"[{\"type\":\"content\",\"content\":{\"type\":\"text\",\"text\":\"No such file\"}}]"}]}}"#,
        ]);
        let outputs: Vec<&str> = got
            .iter()
            .filter_map(|e| match e {
                Event::ToolResult { output, .. } => Some(output.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(outputs, [NEEDS_APPROVAL, "No such file"]);
    }

    #[test]
    fn tool_results_read_as_text() {
        let result = |content: Value| {
            let line = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","is_error":false,"content":content.to_string()}]}});
            events(&[&line.to_string()])
                .into_iter()
                .find_map(|e| match e {
                    Event::ToolResult { output, .. } => Some(output),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            result(json!({"type":"Bash","output":[104,105],"output_for_prompt":"exit: 0\nhi"})),
            "exit: 0\nhi"
        );
        assert_eq!(
            result(json!({"type":"ListDir","Content":{"content":"- /w/\n  - a.txt"}})),
            "- /w/\n  - a.txt"
        );
        assert_eq!(
            result(json!({"type":"MCP","output":{"OkayOutput":"pong"}})),
            "pong"
        );
        assert_eq!(result(json!({"type":"SearchTool","content":"{}"})), "{}");
    }

    #[test]
    fn a_signed_out_init_starts_no_session() {
        let got =
            events(&[r#"{"type":"system","subtype":"init","session_id":"","model":"grok-4.7"}"#]);
        assert!(
            !got.iter()
                .any(|e| matches!(e, Event::SessionStarted { .. }))
        );
    }

    #[test]
    fn a_blank_model_is_left_to_grok() {
        assert!(model_args("").is_empty());
        assert!(model_args("  ").is_empty());
        assert_eq!(model_args("grok-4.7"), ["-m", "grok-4.7"]);
    }

    #[test]
    fn an_unknown_line_is_skipped() {
        assert!(events(&[r#"{"type":"surprise"}"#, "not json"]).is_empty());
    }

    #[test]
    fn rules_become_grok_paths() {
        let cwd = Path::new("/w");
        assert_eq!(grok_rule("Edit(//etc/x)", cwd), "Edit(/etc/x)");
        assert_eq!(grok_rule("Write(./a.txt)", cwd), "Write(/w/a.txt)");
    }

    #[test]
    fn agent_file_is_json_frontmatter() {
        let text = agent_file(&[(
            "crew_run".into(),
            json!({"type":"stdio","command":"c","args":["--run","1"],"env":{"CREW_HOME":"/h"}}),
        )]);
        let front = text.trim().trim_matches('-').trim();
        let v: Value = serde_json::from_str(front).unwrap();
        assert_eq!(
            v["mcpServers"],
            json!([{"name":"crew_run","command":"c","args":["--run","1"],"env":{"CREW_HOME":"/h"}}])
        );
    }

    #[test]
    fn modes_map() {
        assert_eq!(permission_mode(&PermissionMode::ReadOnly), "plan");
        assert_eq!(permission_mode(&PermissionMode::EditFiles), "acceptEdits");
        assert_eq!(permission_mode(&PermissionMode::Auto), "auto");
    }

    fn prepare(tmp: &Path, kept: &[&str], wired: bool) -> (Vec<String>, Vec<(String, String)>) {
        prepare_as(tmp, kept, wired, &[], false)
    }

    fn prepare_blocking(
        tmp: &Path,
        kept: &[&str],
        wired: bool,
        block: &[&str],
    ) -> (Vec<String>, Vec<(String, String)>) {
        prepare_as(tmp, kept, wired, block, false)
    }

    fn prepare_as(
        tmp: &Path,
        kept: &[&str],
        wired: bool,
        block: &[&str],
        question: bool,
    ) -> (Vec<String>, Vec<(String, String)>) {
        match try_prepare(tmp, kept, wired, block, question) {
            Ok(Invocation::Grok(inv, _)) => (inv.args, inv.env),
            _ => panic!("not a Grok run"),
        }
    }

    fn try_prepare(
        tmp: &Path,
        kept: &[&str],
        wired: bool,
        block: &[&str],
        question: bool,
    ) -> Result<Invocation, PrepareError> {
        let home = tmp.join(".claude");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            tmp.join(".claude.json"),
            json!({"mcpServers": {"linear": {"command": "l", "env": {"TOKEN": "s3cret"}}, "other": {"command": "o"}}})
                .to_string(),
        )
        .unwrap();
        let cwd = tmp.join("work");
        let scratch = tmp.join("scratch");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let agent = crew_core::agent::AgentSpec {
            name: "Forge".into(),
            role: String::new(),
            runtime: Runtime::Grok,
            model: "grok-4.7-build-fast".into(),
            instructions: String::new(),
            permission_mode: PermissionMode::EditFiles,
            allowed_tools: Vec::new(),
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
            effort: None,
            compact_at: None,
        };
        let context = crew_core::claude::CrewContext {
            project: "demo".into(),
            team: Vec::new(),
            in_place: false,
            review: None,
        };
        let tools = AgentTools {
            mcp_servers: kept.iter().map(|s| s.to_string()).collect(),
            user_plugins: false,
            migrated: true,
        };
        let mcp = wired.then(|| McpWiring {
            crew_mcp_bin: "/bin/crew-mcp".into(),
            run: crew_core::ids::RunId::new(),
            crew_home: "/h".into(),
            report: false,
            review: false,
            approve_drafts: false,
            checks: None,
            block: block.iter().map(|b| b.to_string()).collect(),
            view_image: true,
            ask: false,
            question: false,
        });
        GrokAdapter.prepare(RunRequest {
            agent: &agent,
            prompt: "hi".into(),
            cwd,
            resume: None,
            new_session: Uuid::nil(),
            skill: None,
            mcp,
            context: &context,
            extra_allowed: &[],
            question,
            read_only_root: None,
            files_dir: None,
            project_root: None,
            bins: &crate::service::CliBins::default(),
            tools: &tools,
            scratch: Some(&scratch),
            homes: &CliHomes {
                claude: Some(home),
                ..Default::default()
            },
        })
    }

    fn servers(args: &[String]) -> Vec<String> {
        let Some(at) = args.iter().position(|a| a == "--agent") else {
            return Vec::new();
        };
        let text = std::fs::read_to_string(&args[at + 1]).unwrap();
        let front: Value = serde_json::from_str(text.trim().trim_matches('-').trim()).unwrap();
        front["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_question_may_use_only_what_reads() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("work")).unwrap();
        std::fs::write(
            tmp.path().join("work/.mcp.json"),
            json!({"mcpServers": {"db": {"command": "db"}}}).to_string(),
        )
        .unwrap();
        let has = |args: &[String], flag: &str, value: &str| {
            args.windows(2).any(|w| w[0] == flag && w[1] == value)
        };
        let (args, env) = prepare_as(tmp.path(), &["linear"], true, &[], true);
        for (flag, value) in [
            ("--tools", "read_file,grep,list_dir"),
            ("--disallowed-tools", "Agent"),
            ("--deny", "Edit"),
            ("--deny", "Write"),
            ("--deny", "Bash"),
            ("--deny", "MCPTool(db__*)"),
        ] {
            assert!(has(&args, flag, value), "{flag} {value}: {args:?}");
        }
        assert_eq!(servers(&args), ["crew_run"], "not even the ones it keeps");
        assert!(env.contains(&("GROK_WORKFLOWS".into(), "0".into())));

        let (args, env) = prepare_as(tmp.path(), &["linear"], true, &[], false);
        assert!(
            !args
                .iter()
                .any(|a| a == "--tools" || a == "--disallowed-tools")
        );
        assert!(!has(&args, "--deny", "Bash"));
        assert_eq!(servers(&args), ["crew_run", "linear"]);
        assert!(!env.iter().any(|(k, _)| k == "GROK_WORKFLOWS"));
    }

    /// It may name a server that Crew then couldn't deny.
    #[test]
    fn a_config_that_cant_be_read_keeps_grok_from_answering_but_not_from_working() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("work/.grok/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[mcp_servers").unwrap();
        let run = |question| try_prepare(tmp.path(), &[], true, &[], question).map(|_| ());
        assert_eq!(run(true), Err(PrepareError::NotHeld(Runtime::Grok, config)));
        assert_eq!(run(false), Ok(()));
    }

    #[test]
    fn grok_lean_env_is_set() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, env) = prepare(tmp.path(), &[], true);
        for (k, v) in LEAN_ENV {
            assert!(env.contains(&(k.to_string(), v.to_string())), "{k}");
        }
        assert!(!env.iter().any(|(k, _)| k == "GROK_CLAUDE_SKILLS_ENABLED"));
        assert!(!env.iter().any(|(k, _)| k == "GROK_CLAUDE_RULES_ENABLED"));
    }

    #[test]
    fn grok_lean_keeps_only_the_agents_servers() {
        let tmp = tempfile::tempdir().unwrap();
        let (args, _) = prepare(tmp.path(), &[], true);
        assert_eq!(servers(&args), ["crew_run"]);
        let (args, _) = prepare(tmp.path(), &["linear"], true);
        assert_eq!(servers(&args), ["crew_run", "linear"]);
        assert!(!args.iter().any(|a| a.contains("s3cret")));
        let (args, _) = prepare(tmp.path(), &[], false);
        assert!(servers(&args).is_empty(), "no file without servers");
    }

    #[test]
    fn mcp_config_carries_checks_without_a_timeout() {
        let mcp = McpWiring {
            crew_mcp_bin: "/bin/crew-mcp".into(),
            run: crew_core::ids::RunId::new(),
            crew_home: "/h".into(),
            report: false,
            review: false,
            approve_drafts: false,
            checks: Some(630),
            block: Vec::new(),
            view_image: true,
            ask: false,
            question: false,
        };
        let tools = AgentTools {
            mcp_servers: Vec::new(),
            user_plugins: false,
            migrated: true,
        };
        let homes = CliHomes {
            claude: None,
            ..Default::default()
        };
        let servers = agent_servers(
            Some(&mcp),
            &tools,
            Path::new("/w"),
            Path::new("/w"),
            &homes,
            TOOL_TIMEOUT,
        );
        let (name, def) = &servers[0];
        assert_eq!(name, CREW_SERVER);
        assert!(def["args"].to_string().contains("checks"), "{def}");
        assert_eq!(def["tool_timeout_sec"], 630, "{def}");
    }

    #[test]
    fn block_denies_matching_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let (args, _) = prepare_blocking(tmp.path(), &[], true, &["pnpm run test"]);
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--deny" && w[1] == "Bash(pnpm run test*)"),
            "{args:?}"
        );
        let (args, _) = prepare(tmp.path(), &[], true);
        assert!(!args.iter().any(|a| a.contains("pnpm run test")));
    }
}
