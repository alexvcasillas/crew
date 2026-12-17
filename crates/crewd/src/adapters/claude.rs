use std::collections::BTreeMap;
use std::path::Path;

use crew_core::agent::{AgentTools, Runtime};
use crew_core::claude::{KeepConnectors, LeanClaude, SessionArg, build_claude};
use serde_json::Value;
use uuid::Uuid;

use super::{Caps, Invocation, Lean, RunRequest, RuntimeAdapter};
use crate::mcp_sources::{CliHomes, Source, claude_servers, project_servers, resolve};
use crate::service::log;

pub struct ClaudeAdapter;

impl RuntimeAdapter for ClaudeAdapter {
    fn runtime(&self) -> Runtime {
        Runtime::ClaudeCode
    }

    fn caps(&self) -> Caps {
        Caps {
            steer_mid_turn: true,
            effort: false,
            plan_limits: true,
            lean: Lean::Full,
        }
    }

    fn session_id(&self, resume: Option<&str>, new_session: Uuid) -> String {
        resume.map_or_else(|| new_session.to_string(), str::to_string)
    }

    fn asks_through_crew_mcp(&self) -> bool {
        true
    }

    fn prepare(&self, req: RunRequest<'_>) -> Invocation {
        let (session, prompt) = match req.resume {
            Some((id, prompt)) => (SessionArg::Resume(id), prompt),
            None => (SessionArg::New(req.new_session), req.prompt),
        };
        // Claude Code runs a skill when the prompt starts with it.
        let prompt = match &req.skill {
            Some(skill) => format!("/{} {prompt}", skill.name),
            None => prompt,
        };
        let mut inv = build_claude(
            req.agent,
            &prompt,
            &req.cwd,
            session,
            req.mcp,
            Some(req.context),
            req.extra_allowed,
        );
        if let Some(bin) = &req.bins.claude {
            inv.bin = bin.clone();
        }
        if let Some(root) = req.read_only_root {
            inv.add_read_only_dir(root);
        }
        inv.make_lean(&lean(
            &req.cwd,
            req.tools,
            req.scratch,
            req.homes,
            req.new_session,
        ));
        Invocation::Claude(inv)
    }
}

fn lean(
    cwd: &Path,
    tools: &AgentTools,
    scratch: Option<&Path>,
    homes: &CliHomes,
    id: Uuid,
) -> LeanClaude {
    let kept: Vec<String> = tools
        .mcp_servers
        .iter()
        .filter(|n| !n.starts_with("crew"))
        .cloned()
        .collect();
    let resolved = resolve(&kept, cwd, homes);
    for name in &resolved.missing {
        log(format!("kept MCP server {name} isn't on this Mac"));
    }
    let mut lean = LeanClaude {
        user_plugins: tools.user_plugins,
        ..LeanClaude::default()
    };
    // A run that loads the user's settings gets their servers and the project's itself.
    let servers: BTreeMap<String, Value> = if resolved.connectors.is_empty() {
        let mut all = project_servers(cwd, homes);
        all.extend(resolved.servers);
        all
    } else {
        let known = claude_servers(cwd, homes);
        lean.connectors = Some(KeepConnectors {
            deny_servers: known
                .iter()
                .filter(|(n, source, _)| *source != Source::Project && !kept.contains(n))
                .map(|(n, _, _)| n.clone())
                .collect(),
            disable_plugins: known
                .iter()
                .filter_map(|(_, source, _)| match source {
                    Source::Plugin(id) => Some(id.clone()),
                    _ => None,
                })
                .fold(Vec::new(), |mut ids, id| {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                    ids
                }),
        });
        let from_plugins = known
            .iter()
            .filter(|(_, source, _)| matches!(source, Source::Plugin(_)))
            .map(|(n, _, _)| n)
            .collect::<Vec<_>>();
        resolved
            .servers
            .into_iter()
            .filter(|(n, _)| from_plugins.contains(&n))
            .collect()
    };
    if servers.is_empty() {
        return lean;
    }
    let Some(dir) = scratch else {
        log("no scratch folder, so the run's kept MCP servers are left out".to_string());
        return lean;
    };
    let path = dir.join(format!("mcp-{id}.json"));
    let config = serde_json::json!({ "mcpServers": servers });
    match write_private(&path, config.to_string().as_bytes()) {
        Ok(()) => lean.mcp_file = Some(path),
        Err(e) => log(format!("couldn't write the run's MCP server file: {e}")),
    }
    lean
}

/// Mode 0600 from the start: the file can hold a server's secrets.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use crew_core::agent::{AgentSpec, AgentTools, PermissionMode};
    use crew_core::claude::CrewContext;
    use serde_json::{Value, json};

    use super::*;
    use crate::mcp_sources::CliHomes;
    use crate::service::CliBins;

    fn spec() -> AgentSpec {
        AgentSpec {
            name: "Forge".into(),
            role: "Engineer".into(),
            runtime: Runtime::ClaudeCode,
            model: "haiku".into(),
            instructions: String::new(),
            permission_mode: PermissionMode::EditFiles,
            allowed_tools: Vec::new(),
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
        }
    }

    fn write(path: &Path, v: &Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, v.to_string()).unwrap();
    }

    fn prepare(tmp: &Path, kept: &[&str]) -> Vec<String> {
        let home = tmp.join(".claude");
        write(
            &tmp.join(".claude.json"),
            &json!({
                "mcpServers": {"linear": {"command": "l", "env": {"TOKEN": "s3cret"}}, "other": {"command": "o"}},
                "claudeAiMcpEverConnected": ["claude.ai Gmail", "claude.ai Linear"],
            }),
        );
        let cwd = tmp.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let scratch = tmp.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let context = CrewContext {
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
        let Invocation::Claude(inv) = ClaudeAdapter.prepare(RunRequest {
            agent: &spec(),
            prompt: "hi".into(),
            cwd,
            resume: None,
            new_session: Uuid::nil(),
            skill: None,
            mcp: None,
            context: &context,
            extra_allowed: &[],
            read_only_root: None,
            bins: &CliBins::default(),
            tools: &tools,
            scratch: Some(&scratch),
            homes: &CliHomes {
                claude: Some(home),
                codex: None,
            },
        }) else {
            panic!("not a Claude run")
        };
        inv.args
    }

    fn after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn mcp_config_is_a_file_not_inline_json() {
        let tmp = tempfile::tempdir().unwrap();
        let args = prepare(tmp.path(), &["linear"]);
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        assert!(!args.iter().any(|a| a.contains("s3cret")), "{args:?}");
        let file = after(&args, "--mcp-config");
        assert_eq!(file.len(), 1);
        let path = Path::new(file[0]);
        assert!(path.starts_with(tmp.path().join("scratch")));
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let config: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(
            config["mcpServers"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["linear"]
        );
    }

    #[test]
    fn nothing_kept_means_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        let args = prepare(tmp.path(), &[]);
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        assert!(after(&args, "--mcp-config").is_empty());
        assert!(
            std::fs::read_dir(tmp.path().join("scratch"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn a_kept_connector_denies_every_other_server() {
        let tmp = tempfile::tempdir().unwrap();
        let args = prepare(tmp.path(), &["claude_ai_Linear"]);
        assert!(!args.contains(&"--strict-mcp-config".to_string()));
        let settings: Value = serde_json::from_str(after(&args, "--settings")[0]).unwrap();
        assert_eq!(
            settings["permissions"]["deny"],
            json!(["mcp__linear", "mcp__other", "mcp__claude_ai_Gmail"])
        );
    }
}
