use std::collections::BTreeMap;
use std::path::Path;

use crew_core::agent::{AgentTools, Runtime};
use crew_core::claude::{LeanClaude, SessionArg, build_claude};
use serde_json::Value;
use uuid::Uuid;

use super::{Caps, Invocation, Lean, PrepareError, RunRequest, RuntimeAdapter};
use crate::mcp_sources::{
    CliHomes, Source, claude_servers, project_has_hooks, project_servers, resolve, user_has_hooks,
    user_plugin_ids,
};
use crate::service::log;

pub struct ClaudeAdapter;

impl RuntimeAdapter for ClaudeAdapter {
    fn runtime(&self) -> Runtime {
        Runtime::ClaudeCode
    }

    fn caps(&self) -> Caps {
        Caps {
            steer_mid_turn: Runtime::ClaudeCode.steers_mid_turn(),
            effort: true,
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

    fn prepare(&self, req: RunRequest<'_>) -> Result<Invocation, PrepareError> {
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
        for root in req.read_only_root.into_iter().chain(req.files_dir) {
            inv.add_read_only_dir(root);
        }
        if req.question {
            inv.read_only();
            return Ok(Invocation::Claude(inv));
        }
        inv.make_lean(&lean(
            &req.cwd,
            req.project_root.unwrap_or(&req.cwd),
            req.tools,
            req.scratch,
            req.homes,
            req.new_session,
        ));
        Ok(Invocation::Claude(inv))
    }
}

fn lean(
    cwd: &Path,
    main: &Path,
    tools: &AgentTools,
    scratch: Option<&Path>,
    homes: &CliHomes,
    id: Uuid,
) -> LeanClaude {
    let kept: Vec<String> = tools
        .mcp_servers
        .iter()
        .filter(|n| !is_crew(n))
        .cloned()
        .collect();
    let known = claude_servers(cwd, main, homes);
    let resolved = resolve(&kept, cwd, main, homes);
    for name in &resolved.missing {
        log(format!("kept MCP server {name} isn't on this Mac"));
    }
    let mut lean = LeanClaude {
        strict: resolved.connectors.is_empty(),
        ..LeanClaude::default()
    };
    if !tools.user_plugins {
        lean.disable_plugins = user_plugin_ids(homes);
        lean.disable_hooks = user_has_hooks(homes) && !project_has_hooks(cwd);
    }
    // A strict run loads only the file, so the project's approved servers go in it too. One that
    // keeps a connector loads the user's and project's servers itself and denies the rest.
    let servers: BTreeMap<String, Value> = if lean.strict {
        let mut all = project_servers(cwd, main, homes);
        all.extend(resolved.servers);
        all
    } else {
        lean.deny_servers = known
            .iter()
            .filter(|(n, source, _)| *source != Source::Project && !kept.contains(n))
            .map(|(n, _, _)| n.clone())
            .collect();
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

/// Crew's own servers, which a run always gets.
pub(crate) fn is_crew(name: &str) -> bool {
    name == "crew" || name.starts_with("crew_")
}

/// Mode 0600 from the start: the file can hold a server's secrets.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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
            effort: None,
            compact_at: None,
        }
    }

    fn write(path: &Path, v: &Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, v.to_string()).unwrap();
    }

    fn prepare(tmp: &Path, kept: &[&str]) -> Vec<String> {
        prepare_in(tmp, kept, &tmp.join("work"))
    }

    /// `cwd` may be a worktree of the project at `<tmp>/main`.
    fn prepare_in(tmp: &Path, kept: &[&str], cwd: &Path) -> Vec<String> {
        prepare_as(tmp, kept, cwd, false)
    }

    fn prepare_as(tmp: &Path, kept: &[&str], cwd: &Path, question: bool) -> Vec<String> {
        let home = tmp.join(".claude");
        write(
            &tmp.join(".claude.json"),
            &json!({
                "mcpServers": {"linear": {"command": "l", "env": {"TOKEN": "s3cret"}}, "other": {"command": "o"}},
                "projects": {tmp.join("main").to_str().unwrap(): {"mcpServers": {"stripe": {"command": "s"}}}},
                "claudeAiMcpEverConnected": ["claude.ai Gmail", "claude.ai Linear"],
            }),
        );
        write(
            &home.join("settings.json"),
            &json!({"enabledPlugins": {"skills@market": true, "off@market": false}, "hooks": {"Stop": []}}),
        );
        let cwd = cwd.to_path_buf();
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
        let Ok(Invocation::Claude(inv)) = ClaudeAdapter.prepare(RunRequest {
            agent: &spec(),
            prompt: "hi".into(),
            cwd,
            resume: None,
            new_session: Uuid::nil(),
            skill: None,
            mcp: None,
            context: &context,
            extra_allowed: &[],
            question,
            read_only_root: None,
            files_dir: None,
            project_root: Some(&tmp.join("main")),
            bins: &CliBins::default(),
            tools: &tools,
            scratch: Some(&scratch),
            homes: &CliHomes {
                claude: Some(home),
                ..Default::default()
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
        assert!(
            after(&args, "--setting-sources").is_empty(),
            "the user's settings still load"
        );
        let settings: Value = serde_json::from_str(after(&args, "--settings")[0]).unwrap();
        assert_eq!(settings["enabledPlugins"], json!({"skills@market": false}));
        assert_eq!(settings["disableAllHooks"], true);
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
    fn a_local_server_of_the_main_checkout_is_found_from_a_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let args = prepare_in(tmp.path(), &["stripe"], &tmp.path().join("worktrees/x"));
        let config: Value =
            serde_json::from_slice(&std::fs::read(after(&args, "--mcp-config")[0]).unwrap())
                .unwrap();
        assert!(config["mcpServers"].get("stripe").is_some());
    }

    #[test]
    fn a_project_with_hooks_keeps_them() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("work/.claude/settings.json"),
            &json!({"hooks": {"Stop": []}}),
        );
        let args = prepare(tmp.path(), &[]);
        let settings: Value = serde_json::from_str(after(&args, "--settings")[0]).unwrap();
        assert!(settings.get("disableAllHooks").is_none());
        assert_eq!(settings["enabledPlugins"], json!({"skills@market": false}));
    }

    #[test]
    fn a_question_gets_no_server_and_no_hook_whatever_the_agent_or_project_has() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        write(
            &work.join(".claude/settings.json"),
            &json!({"hooks": {"Stop": []}, "enableAllProjectMcpServers": true}),
        );
        write(
            &work.join(".mcp.json"),
            &json!({"mcpServers": {"db": {"command": "db"}}}),
        );
        for kept in ["linear", "claude_ai_Linear"] {
            let args = prepare_as(tmp.path(), &[kept], &work, true);
            assert!(after(&args, "--mcp-config").is_empty(), "{args:?}");
            let strict = args.iter().filter(|a| *a == "--strict-mcp-config").count();
            assert_eq!(strict, 1);
            assert_eq!(after(&args, "--tools"), ["Read,Grep,Glob"]);
            let settings: Value = serde_json::from_str(after(&args, "--settings")[0]).unwrap();
            assert_eq!(settings["disableAllHooks"], true);
        }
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
            json!([
                "mcp__linear",
                "mcp__other",
                "mcp__stripe",
                "mcp__claude_ai_Gmail"
            ])
        );
        assert_eq!(settings["enabledPlugins"], json!({"skills@market": false}));
        assert_eq!(settings["disableAllHooks"], true);
    }
}
