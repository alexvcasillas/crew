use crew_core::agent::{AgentTools, Runtime};
use uuid::Uuid;

use super::{Caps, Invocation, Lean, PrepareError, RunRequest, RuntimeAdapter};
use crate::codex_asks::CREW_SERVER;
use crate::codex_runner::{CodexInvocation, Resume};
use crate::mcp_sources::{codex_notifies, codex_servers};
use crate::service::log;

pub struct CodexAdapter;

impl RuntimeAdapter for CodexAdapter {
    fn runtime(&self) -> Runtime {
        Runtime::Codex
    }

    fn caps(&self) -> Caps {
        Caps {
            steer_mid_turn: Runtime::Codex.steers_mid_turn(),
            effort: true,
            plan_limits: true,
            lean: Lean::Partial("Codex still loads your own hooks and plugins"),
        }
    }

    /// Codex names its threads, so a run gets its session once the thread
    /// has started or resumed.
    fn session_id(&self, _resume: Option<&str>, _new_session: Uuid) -> String {
        String::new()
    }

    /// It asks through its app-server.
    fn asks_through_crew_mcp(&self) -> bool {
        false
    }

    fn prepare(&self, req: RunRequest<'_>) -> Result<Invocation, PrepareError> {
        let spec = req.agent;
        // Codex reads anywhere but writes only in its folder, so the
        // original folder needs no grant to be read.
        let original = req.read_only_root.map(|root| {
            format!(
                "Your folder holds a worktree of each repo. The original folder {} is there to read; don't change files in it.",
                root.display()
            )
        });
        let developer_instructions = [
            crew_core::claude::command::with_tools(
                req.context.render_codex(
                    spec,
                    req.mcp.as_ref().is_some_and(|m| !m.question),
                    crew_core::claude::command::ToolNames::Codex,
                ),
                req.mcp.as_ref(),
                crew_core::claude::command::ToolNames::Codex,
            ),
            original.unwrap_or_default(),
            spec.instructions.clone(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        let lean = lean_args(
            &codex_servers(req.homes),
            codex_notifies(req.homes),
            req.tools,
        );
        let trusted = req.project_root.unwrap_or(&req.cwd).to_path_buf();
        Ok(Invocation::Codex(
            Box::new(CodexInvocation {
                bin: crate::runtimes::codex_bin(req.bins),
                agent: spec.name.clone(),
                cwd: req.cwd,
                model: spec.model.clone(),
                effort: crew_core::agent::effort_for(spec).map(str::to_string),
                compact_at: crew_core::agent::compact_at_for(spec),
                permission_mode: spec.permission_mode.clone(),
                question: req.question,
                developer_instructions,
                prompt: req.prompt,
                skill: req.skill.map(|s| (s.name, s.path)),
                resume: req.resume.map(|(thread, prompt)| Resume { thread, prompt }),
                compact: false,
                images: Vec::new(),
                mcp: req.mcp,
                env: Vec::new(),
                trusted: Some(trusted),
            }),
            lean,
        ))
    }
}

/// Turns off each of the user's servers the agent doesn't keep and, unless it keeps the user's
/// plugins and hooks, the notify hook.
fn lean_args(user_servers: &[String], notifies: bool, tools: &AgentTools) -> Vec<String> {
    let mut args = Vec::new();
    for name in user_servers {
        if name == CREW_SERVER || tools.mcp_servers.contains(name) {
            continue;
        }
        // Codex splits `-c` keys on dots and doesn't read quotes.
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            log(format!(
                "can't turn off Codex MCP server {name} for one run"
            ));
            continue;
        }
        let key = name;
        args.extend(["-c".to_string(), format!("mcp_servers.{key}.enabled=false")]);
    }
    if notifies && !tools.user_plugins {
        args.extend(["-c".to_string(), "notify=[]".to_string()]);
    }
    args
}

#[cfg(test)]
mod tests {
    use crew_core::agent::{AgentSpec, AgentTools, PermissionMode};
    use crew_core::claude::CrewContext;

    use super::*;
    use crate::mcp_sources::CliHomes;
    use crate::service::CliBins;

    fn lean_args(kept: &[&str], user_plugins: bool) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            "notify = [\"say\"]\n[mcp_servers.a]\ncommand = \"a\"\n[mcp_servers.b]\ncommand = \"b\"\n",
        )
        .unwrap();
        let spec = AgentSpec {
            name: "Astra".into(),
            role: "Engineer".into(),
            runtime: Runtime::Codex,
            model: "gpt-5".into(),
            instructions: String::new(),
            permission_mode: PermissionMode::EditFiles,
            allowed_tools: Vec::new(),
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
            effort: None,
            compact_at: None,
        };
        let context = CrewContext {
            project: "demo".into(),
            team: Vec::new(),
            in_place: false,
            review: None,
        };
        let tools = AgentTools {
            mcp_servers: kept.iter().map(|s| s.to_string()).collect(),
            user_plugins,
            migrated: true,
        };
        let Ok(Invocation::Codex(_, lean)) = CodexAdapter.prepare(RunRequest {
            agent: &spec,
            prompt: "hi".into(),
            cwd: tmp.path().into(),
            resume: None,
            new_session: Uuid::nil(),
            skill: None,
            mcp: None,
            context: &context,
            extra_allowed: &[],
            question: false,
            read_only_root: None,
            files_dir: None,
            project_root: None,
            bins: &CliBins::default(),
            tools: &tools,
            scratch: None,
            homes: &CliHomes {
                claude: None,
                codex: Some(tmp.path().into()),
            },
        }) else {
            panic!("not a Codex run")
        };
        lean
    }

    #[test]
    fn lean_codex_disables_unkept_servers() {
        assert_eq!(
            lean_args(&["b"], false),
            ["-c", "mcp_servers.a.enabled=false", "-c", "notify=[]"]
        );
        assert_eq!(
            lean_args(&[], true),
            [
                "-c",
                "mcp_servers.a.enabled=false",
                "-c",
                "mcp_servers.b.enabled=false"
            ]
        );
        assert!(matches!(CodexAdapter.caps().lean, Lean::Partial(_)));
    }
}
