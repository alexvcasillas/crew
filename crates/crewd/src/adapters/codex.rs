use crew_core::agent::{AgentTools, Runtime};
use uuid::Uuid;

use super::{Caps, Invocation, Lean, PrepareError, RunRequest, RuntimeAdapter};
use crate::codex_asks::CREW_SERVER;
use crate::codex_runner::{CodexInvocation, Resume};
use crate::mcp_sources::{codex_notifies, codex_reads_only, codex_servers, plain_name};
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
        if req.question && !codex_reads_only(req.homes) {
            return Err(PrepareError::CodexRules);
        }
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
        let servers = codex_servers(req.homes);
        let lean = if req.question {
            question_args(&servers)
        } else {
            lean_args(&servers, codex_notifies(req.homes), req.tools)
        };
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

/// The read-only sandbox holds commands and subagents, but not servers, hooks, apps or plugins.
const QUESTION_ARGS: [&str; 15] = [
    "notify=[]",
    "web_search=\"disabled\"",
    "agents.enabled=false",
    "features.multi_agent=false",
    "features.multi_agent_v2=false",
    "features.hooks=false",
    "features.plugins=false",
    "features.remote_plugin=false",
    "features.apps=false",
    "features.computer_use=false",
    "features.browser_use=false",
    "features.browser_use_external=false",
    "features.skill_mcp_dependency_install=false",
    "features.image_generation=false",
    "features.memories=false",
];

/// Turns off everything that could act for a question's run, whatever the agent keeps.
fn question_args(user_servers: &[String]) -> Vec<String> {
    let (simple, odd): (Vec<_>, Vec<_>) = user_servers
        .iter()
        .filter(|n| *n != CREW_SERVER)
        .partition(|n| plain_name(n));
    let odd: Vec<String> = odd
        .iter()
        .map(|n| {
            let key = serde_json::to_string(n).expect("a string serializes");
            format!("{key}={{enabled=false}}")
        })
        .collect();
    // The table replaces every `mcp_servers` setting before it, so it goes first.
    (!odd.is_empty())
        .then(|| format!("mcp_servers={{{}}}", odd.join(",")))
        .into_iter()
        .chain(
            simple
                .iter()
                .map(|n| format!("mcp_servers.{n}.enabled=false")),
        )
        .chain(QUESTION_ARGS.map(String::from))
        .flat_map(|setting| ["-c".to_string(), setting])
        .collect()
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
        if !plain_name(name) {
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
        args_for(kept, user_plugins, false, "").unwrap()
    }

    fn args_for(
        kept: &[&str],
        user_plugins: bool,
        question: bool,
        rules: &str,
    ) -> Result<Vec<String>, PrepareError> {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            "notify = [\"say\"]\n[mcp_servers.a]\ncommand = \"a\"\n[mcp_servers.b]\ncommand = \"b\"\n[mcp_servers.\"c.d\"]\ncommand = \"c\"\n",
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join("rules")).unwrap();
        std::fs::write(tmp.path().join("rules/default.rules"), rules).unwrap();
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
        let inv = CodexAdapter.prepare(RunRequest {
            agent: &spec,
            prompt: "hi".into(),
            cwd: tmp.path().into(),
            resume: None,
            new_session: Uuid::nil(),
            skill: None,
            mcp: None,
            context: &context,
            extra_allowed: &[],
            question,
            read_only_root: None,
            files_dir: None,
            project_root: None,
            bins: &CliBins::default(),
            tools: &tools,
            scratch: None,
            homes: &CliHomes {
                codex: Some(tmp.path().into()),
                ..Default::default()
            },
        })?;
        let Invocation::Codex(_, lean) = inv else {
            panic!("not a Codex run")
        };
        Ok(lean)
    }

    #[test]
    fn a_question_loads_nothing_that_could_act_for_it() {
        let args = args_for(&["b"], true, true, "").unwrap();
        for setting in [
            "mcp_servers.a.enabled=false",
            "mcp_servers.b.enabled=false",
            r#"mcp_servers={"c.d"={enabled=false}}"#,
            "notify=[]",
            r#"web_search="disabled""#,
            "agents.enabled=false",
            "features.multi_agent=false",
            "features.hooks=false",
            "features.plugins=false",
            "features.apps=false",
        ] {
            let at = args.iter().position(|a| a == setting);
            assert!(
                at.is_some_and(|i| args[i - 1] == "-c"),
                "{setting}: {args:?}"
            );
        }
        assert!(
            args[1].starts_with("mcp_servers={"),
            "it replaces what's before it"
        );
    }

    #[test]
    fn an_allow_rule_keeps_codex_from_answering_but_not_from_working() {
        let rule = "prefix_rule(pattern=[\"git\", \"push\"], decision=\"allow\")";
        assert_eq!(
            args_for(&[], false, true, rule),
            Err(PrepareError::CodexRules)
        );
        assert!(args_for(&[], false, false, rule).is_ok());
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
