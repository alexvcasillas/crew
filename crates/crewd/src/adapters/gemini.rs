use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crew_core::agent::{PermissionMode, Runtime};
use crew_core::claude::ClaudeInvocation;
use crew_core::event::Event;
use crew_core::gemini::{CREW_SERVER, GeminiStream, PLUGIN};
use serde_json::{Value, json};
use uuid::Uuid;

use super::claude::write_private;
use super::{Caps, Invocation, Lean, PrepareError, RunRequest, RuntimeAdapter};
use crate::runner::{LineParser, StreamCli};
use crate::service::log;

pub const MISSING_AGY: &str = "Couldn't start `agy`. Is Antigravity installed?";
pub const GEMINI_SIGNED_OUT: &str = "Gemini is signed out. Run `agy login`.";

/// The agent a lean run uses, from its folder.
pub const AGENT: &str = "crew-run";

/// agy's built-in tools a lean run keeps: a coding agent's. Browser, image, schedule, workflow,
/// marketplace, inbox and messaging tools stay out. MCP tools come with the agent's servers.
pub const TOOLS: [&str; 21] = [
    "ask_permission",
    "command_status",
    "define_subagent",
    "find_by_name",
    "finish",
    "grep_search",
    "invoke_subagent",
    "list_dir",
    "manage_subagents",
    "manage_task",
    "multi_replace_file_content",
    "notebook_edit",
    "read_url_content",
    "replace_file_content",
    "run_command",
    "search_web",
    "send_command_input",
    "view_file",
    "wait",
    "write_to_file",
    "ask_custom_permission",
];

pub const GEMINI: StreamCli = StreamCli {
    name: "agy",
    missing: MISSING_AGY,
    parser: || Box::new(GeminiLines::default()),
};

/// What agy prints on stderr when it has no sign-in.
pub fn signed_out(why: &str) -> bool {
    why.contains("not logged in") || why.contains("agy login")
}

pub struct GeminiAdapter;

impl RuntimeAdapter for GeminiAdapter {
    fn runtime(&self) -> Runtime {
        Runtime::Gemini
    }

    fn caps(&self) -> Caps {
        Caps {
            // `--input-format stream-json` runs each message as a turn after the last.
            steer_mid_turn: Runtime::Gemini.steers_mid_turn(),
            // Each of agy's models is one effort level, so there's no separate one.
            effort: false,
            plan_limits: true,
            lean: Lean::Partial("A message that picks a skill runs with your own agy setup"),
        }
    }

    fn session_id(&self, _resume: Option<&str>, _new_session: Uuid) -> String {
        String::new()
    }

    fn asks_through_crew_mcp(&self) -> bool {
        false
    }

    fn prepare(&self, req: RunRequest<'_>) -> Result<Invocation, PrepareError> {
        let spec = req.agent;
        let (conversation, prompt) = match req.resume {
            Some((id, prompt)) => (Some(id), prompt),
            None => (None, req.prompt),
        };
        let prompt = match &req.skill {
            Some(skill) => format!("/{} {prompt}", skill.name),
            None => prompt,
        };
        // On stdin, as `ps` would show every thread's text in argv, and a long thread could pass
        // its size limit.
        let message = json!({
            "event": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
        });
        let input = format!("{message}\n");
        let mut args: Vec<String> = vec![
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--mode".into(),
            mode(&spec.permission_mode).into(),
            // A shared server the user set up would run Crew's turn in its own process.
            "--no-server".into(),
        ];
        if !spec.model.trim().is_empty() {
            args.extend(["--model".into(), spec.model.trim().into()]);
        }
        let resumed = conversation.is_some();
        if let Some(id) = conversation {
            args.extend(["--conversation".into(), id]);
        }

        let skill = req
            .skill
            .as_ref()
            .and_then(|s| Some((s.name.as_str(), Path::new(&s.path).parent()?)));
        let route = if skill.is_some() {
            Route::Plugin
        } else {
            Route::Agent
        };
        let mut allow: Vec<String> = Vec::new();
        if req.mcp.is_some() {
            allow.push("mcp(crew_run/*)".to_string());
        }
        for rule in spec.allowed_tools.iter().chain(req.extra_allowed) {
            match agy_rule_for(rule, &req.cwd, route) {
                Some(rule) => allow.push(rule),
                None => log(format!("Gemini has no rule like {rule}, so it's left out")),
            }
            // A resumed conversation may be on either; see `write_run_dir`.
            if resumed
                && route == Route::Agent
                && let Some(rule) = agy_rule_for(rule, &req.cwd, Route::Plugin)
                && !allow.contains(&rule)
            {
                allow.push(rule);
            }
        }
        if let Some(dir) = req.files_dir {
            allow.push(format!("read_file({})", dir.display()));
        }
        let mut deny = Vec::new();
        for root in req.read_only_root.into_iter().chain(req.files_dir) {
            deny.push(format!("write_file({})", root.display()));
        }
        for command in req.mcp.iter().flat_map(|m| &m.block) {
            deny.push(format!("command({command})"));
        }
        let settings = json!({ "permissions": { "allow": allow, "deny": deny } });

        let rules = [
            crew_core::claude::command::with_tools(
                req.context.render_codex(
                    spec,
                    req.mcp.as_ref().is_some_and(|m| !m.question),
                    crew_core::claude::command::ToolNames::Gemini,
                ),
                req.mcp.as_ref(),
                crew_core::claude::command::ToolNames::Gemini,
            ),
            spec.instructions.clone(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        let servers: Vec<(String, Value)> = super::grok::agent_servers(
            req.mcp.as_ref(),
            req.tools,
            &req.cwd,
            req.project_root.unwrap_or(&req.cwd),
            req.homes,
            "timeoutSeconds",
        )
        .into_iter()
        .map(|(name, def)| agy_server(name, def))
        .collect();

        let mut files = Vec::new();
        match req.scratch {
            Some(scratch) => {
                let dir = scratch.join(format!("agy-{}", req.new_session));
                match write_run_dir(&dir, &settings, &rules, &servers, skill, resumed) {
                    Ok(()) => {
                        args.extend([
                            "--settings".into(),
                            dir.join("settings.json").to_string_lossy().into_owned(),
                            "--add-dir".into(),
                            dir.to_string_lossy().into_owned(),
                        ]);
                        // A picked skill runs through agy's own setup, which loads it.
                        if skill.is_none() {
                            args.extend([
                                "--agent".into(),
                                AGENT.into(),
                                "--disable-slash-commands".into(),
                            ]);
                        }
                        files.push(dir);
                    }
                    Err(e) => {
                        log(format!("couldn't write the run's agy folder: {e}"));
                        let _ = std::fs::remove_dir_all(&dir);
                        args.extend(["--settings".into(), settings.to_string()]);
                    }
                }
            }
            None => {
                log("no scratch folder, so the run gets no MCP servers or rules".to_string());
                args.extend(["--settings".into(), settings.to_string()]);
            }
        }

        Ok(Invocation::Gemini(
            ClaudeInvocation {
                bin: crate::runtimes::bin_of(&Runtime::Gemini, req.bins),
                args,
                cwd: req.cwd,
                env: Vec::new(),
            },
            files,
            input,
        ))
    }
}

pub fn mode(mode: &PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "plan",
        PermissionMode::EditFiles => "accept-edits",
        PermissionMode::Auto => "auto",
    }
}

/// Where the run's servers are, which decides the names agy gives them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    /// The lean agent's own list: each server keeps its name.
    Agent,
    /// Crew's plugin, whose servers agy calls `crew_<name>`.
    Plugin,
}

#[cfg(test)]
fn agy_rule(rule: &str, cwd: &Path) -> Option<String> {
    agy_rule_for(rule, cwd, Route::Agent)
}

/// A Claude allow rule in agy's words, or `None` when agy can't say it. agy's `command(...)`
/// matches by first words, so only Claude's `Bash(<prefix>:*)` maps to it.
fn agy_rule_for(rule: &str, cwd: &Path, route: Route) -> Option<String> {
    if let Some(rest) = rule.strip_prefix("mcp__") {
        let (server, tool) = rest.split_once("__").unwrap_or((rest, "*"));
        if server.is_empty() || tool.is_empty() {
            return None;
        }
        let server = match route {
            Route::Plugin if server != "crew_run" => format!("{PLUGIN}_{server}"),
            _ => server.to_string(),
        };
        return Some(format!("mcp({server}/{tool})"));
    }
    let (tool, rest) = rule.split_once('(')?;
    let arg = rest.strip_suffix(')')?;
    let path = || -> Option<String> {
        if let Some(abs) = arg.strip_prefix("//") {
            return Some(format!("/{abs}"));
        }
        let rel = arg.strip_prefix("./").unwrap_or(arg);
        (!rel.starts_with('/') && !rel.contains('*')).then(|| cwd.join(rel).display().to_string())
    };
    match tool {
        "Bash" => Some(format!("command({})", arg.strip_suffix(":*")?)),
        "Read" => Some(format!("read_file({})", path()?)),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => Some(format!("write_file({})", path()?)),
        "WebFetch" => Some(format!("read_url({})", arg.strip_prefix("domain:")?)),
        _ => None,
    }
}

/// A server as agy takes it, which has no `type` for a command.
fn agy_server(name: String, def: Value) -> (String, Value) {
    let mut entry = def.as_object().cloned().unwrap_or_default();
    entry.remove("type");
    (name, Value::Object(entry))
}

/// The run's settings, and what agy loads from the folder it's given with `--add-dir`. Every file
/// Crew writes is 0600, as a server's env can hold secrets.
///
/// A resumed conversation keeps the agent it began with and ignores `--agent`. One a skill began
/// is on agy's own setup, which loads plugins, so a resumed run brings the plugin too.
fn write_run_dir(
    dir: &Path,
    settings: &Value,
    rules: &str,
    servers: &[(String, Value)],
    skill: Option<(&str, &Path)>,
    resumed: bool,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    write_private(&dir.join("settings.json"), settings.to_string().as_bytes())?;
    match skill {
        None if resumed => {
            write_agent(dir, rules, servers)?;
            write_plugin(dir, rules, servers)
        }
        None => write_agent(dir, rules, servers),
        Some((name, from)) => {
            write_plugin(dir, rules, servers)?;
            // agy doesn't follow a link to it.
            copy_dir(from, &dir.join(".agents/skills").join(name))
        }
    }
}

/// A lean run's agent: only Crew's rules, the agent's servers and a coding agent's tools, none of
/// your skills, rules, plugins or servers.
fn write_agent(dir: &Path, rules: &str, servers: &[(String, Value)]) -> std::io::Result<()> {
    let agents = dir.join(".agents/agents");
    std::fs::create_dir_all(&agents)?;
    let servers: Vec<Value> = servers
        .iter()
        .map(|(name, def)| {
            let mut entry = def.as_object().cloned().unwrap_or_default();
            entry.insert("name".into(), json!(name));
            Value::Object(entry)
        })
        .collect();
    let front = json!({
        "name": AGENT,
        "description": "A Crew run",
        "mainAgent": true,
        "hidden": true,
        "inheritCustomizations": false,
        "tools": TOOLS,
        "mcpServers": servers,
    });
    let text = format!("---\n{front}\n---\n# Crew\n{rules}\n");
    write_private(&agents.join(format!("{AGENT}.md")), text.as_bytes())
}

/// A plugin with Crew's rules and the agent's servers, for a run with agy's own setup. agy calls
/// its servers `<plugin>_<server>`, so Crew's is `run`.
fn write_plugin(dir: &Path, rules: &str, servers: &[(String, Value)]) -> std::io::Result<()> {
    let plugin = dir.join(".agents/plugins").join(PLUGIN);
    std::fs::create_dir_all(plugin.join("rules"))?;
    let manifest = json!({"name": PLUGIN, "description": "This Crew run's rules and tools"});
    write_private(&plugin.join("plugin.json"), manifest.to_string().as_bytes())?;
    if !rules.is_empty() {
        write_private(&plugin.join("rules/AGENTS.md"), rules.as_bytes())?;
    }
    if !servers.is_empty() {
        let map: serde_json::Map<String, Value> = servers
            .iter()
            .map(|(name, def)| match name.as_str() {
                "crew_run" => (CREW_SERVER.to_string(), def.clone()),
                _ => (name.clone(), def.clone()),
            })
            .collect();
        let config = json!({ "mcpServers": map });
        write_private(
            &plugin.join("mcp_config.json"),
            config.to_string().as_bytes(),
        )?;
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Logs each kind of line Crew doesn't know once, and drops it.
#[derive(Default)]
pub struct GeminiLines {
    stream: GeminiStream,
    unknown: HashSet<String>,
}

impl LineParser for GeminiLines {
    fn parse(&mut self, line: &str) -> Vec<Event> {
        let mut events = self.stream.parse(line);
        events.retain(|e| {
            let Event::Raw { line } = e else {
                return true;
            };
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            let kind = v
                .pointer("/step_update/step_type")
                .or_else(|| v.get("event"))
                .and_then(Value::as_str)
                .unwrap_or("text")
                .to_string();
            if self.unknown.insert(kind.clone()) {
                log(format!("skipped an agy line Crew doesn't know: {kind}"));
            }
            false
        });
        events
    }
}

/// The run's folder, or `None` for a path that isn't one.
pub fn run_dir(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    name.strip_prefix("agy-")
        .and_then(|id| Uuid::parse_str(id).ok())
        .map(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_map() {
        assert_eq!(mode(&PermissionMode::ReadOnly), "plan");
        assert_eq!(mode(&PermissionMode::EditFiles), "accept-edits");
        assert_eq!(mode(&PermissionMode::Auto), "auto");
    }

    #[test]
    fn claude_rules_in_agys_words() {
        let cwd = Path::new("/w");
        assert_eq!(
            agy_rule("Bash(npm test:*)", cwd).as_deref(),
            Some("command(npm test)")
        );
        assert_eq!(agy_rule("Bash(npm test)", cwd), None);
        assert_eq!(
            agy_rule("Edit(//etc/x)", cwd).as_deref(),
            Some("write_file(/etc/x)")
        );
        assert_eq!(
            agy_rule("Read(./a.txt)", cwd).as_deref(),
            Some("read_file(/w/a.txt)")
        );
        assert_eq!(agy_rule("Write(./**)", cwd), None);
        assert_eq!(
            agy_rule("WebFetch(domain:example.com)", cwd).as_deref(),
            Some("read_url(example.com)")
        );
        assert_eq!(agy_rule("Grep", cwd), None);
    }

    #[test]
    fn kept_mcp_tools_in_agys_words() {
        let cwd = Path::new("/w");
        let lean = |rule| agy_rule_for(rule, cwd, Route::Agent);
        let plugin = |rule| agy_rule_for(rule, cwd, Route::Plugin);
        assert_eq!(
            lean("mcp__linear__list_issues").as_deref(),
            Some("mcp(linear/list_issues)")
        );
        assert_eq!(lean("mcp__linear").as_deref(), Some("mcp(linear/*)"));
        assert_eq!(lean("mcp__linear__*").as_deref(), Some("mcp(linear/*)"));
        assert_eq!(
            plugin("mcp__linear__list_issues").as_deref(),
            Some("mcp(crew_linear/list_issues)")
        );
        assert_eq!(
            plugin("mcp__crew_run__report").as_deref(),
            Some("mcp(crew_run/report)")
        );
        assert_eq!(lean("mcp__").as_deref(), None);
    }

    #[test]
    fn only_run_folders_are_swept() {
        let id = Uuid::new_v4();
        assert!(run_dir(Path::new(&format!("/s/agy-{id}"))).is_some());
        assert!(run_dir(Path::new("/s/agy-notes")).is_none());
        assert!(run_dir(Path::new("/s/mcp-1.json")).is_none());
    }
}
