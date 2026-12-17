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
            steer_mid_turn: false,
            // Each of agy's models is one effort level.
            effort: true,
            plan_limits: true,
            lean: Lean::Partial("agy keeps its built-in tools, and can't turn them off per run"),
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
        let mut args: Vec<String> = vec![
            "-p".into(),
            prompt,
            "--output-format".into(),
            "stream-json".into(),
            "--mode".into(),
            mode(&spec.permission_mode).into(),
        ];
        if !spec.model.trim().is_empty() {
            args.extend(["--model".into(), spec.model.trim().into()]);
        }
        if let Some(id) = conversation {
            args.extend(["--conversation".into(), id]);
        }

        let mut allow: Vec<String> = Vec::new();
        if req.mcp.is_some() {
            allow.push(format!("mcp({PLUGIN}_{CREW_SERVER}/*)"));
        }
        for rule in spec.allowed_tools.iter().chain(req.extra_allowed) {
            match agy_rule(rule, &req.cwd) {
                Some(rule) => allow.push(rule),
                None => log(format!("Gemini has no rule like {rule}, so it's left out")),
            }
        }
        let mut deny = Vec::new();
        if let Some(root) = req.read_only_root {
            deny.push(format!("write_file({})", root.display()));
        }
        let settings = json!({ "permissions": { "allow": allow, "deny": deny } });

        let rules = [
            req.context.render_codex(spec, req.mcp.is_some()),
            spec.instructions.clone(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        let servers = crew_server(req.mcp.as_ref());

        let mut files = Vec::new();
        match req.scratch {
            Some(scratch) => {
                let dir = scratch.join(format!("agy-{}", req.new_session));
                match write_run_dir(&dir, &settings, &rules, &servers) {
                    Ok(()) => {
                        args.extend([
                            "--settings".into(),
                            dir.join("settings.json").to_string_lossy().into_owned(),
                            "--add-dir".into(),
                            dir.to_string_lossy().into_owned(),
                        ]);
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

/// A Claude allow rule in agy's words, or `None` when agy can't say it. agy's `command(...)`
/// matches by first words, so only Claude's `Bash(<prefix>:*)` maps to it.
fn agy_rule(rule: &str, cwd: &Path) -> Option<String> {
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

/// Crew's own server, by the name it has in Crew's plugin.
fn crew_server(mcp: Option<&crew_core::claude::McpWiring>) -> Vec<(String, Value)> {
    let Some(mcp) = mcp else {
        return Vec::new();
    };
    let config: Value = serde_json::from_str(&mcp.config_json()).unwrap_or(Value::Null);
    config
        .pointer("/mcpServers/crew_run")
        .map(|server| {
            let mut entry = server.as_object().cloned().unwrap_or_default();
            entry.remove("type");
            vec![(CREW_SERVER.to_string(), Value::Object(entry))]
        })
        .unwrap_or_default()
}

/// The run's settings, and a plugin agy loads from the folder it's given with `--add-dir`: Crew's
/// rules for the agent and its MCP servers. Every file is 0600, as a server's env can hold secrets.
fn write_run_dir(
    dir: &Path,
    settings: &Value,
    rules: &str,
    servers: &[(String, Value)],
) -> std::io::Result<()> {
    let plugin = dir.join(".agents/plugins").join(PLUGIN);
    std::fs::create_dir_all(plugin.join("rules"))?;
    write_private(&dir.join("settings.json"), settings.to_string().as_bytes())?;
    let manifest = json!({"name": PLUGIN, "description": "This Crew run's rules and tools"});
    write_private(&plugin.join("plugin.json"), manifest.to_string().as_bytes())?;
    if !rules.is_empty() {
        write_private(&plugin.join("rules/AGENTS.md"), rules.as_bytes())?;
    }
    if !servers.is_empty() {
        let map: serde_json::Map<String, Value> = servers.iter().cloned().collect();
        let config = json!({ "mcpServers": map });
        write_private(
            &plugin.join("mcp_config.json"),
            config.to_string().as_bytes(),
        )?;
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
    fn only_run_folders_are_swept() {
        let id = Uuid::new_v4();
        assert!(run_dir(Path::new(&format!("/s/agy-{id}"))).is_some());
        assert!(run_dir(Path::new("/s/agy-notes")).is_none());
        assert!(run_dir(Path::new("/s/mcp-1.json")).is_none());
    }
}
