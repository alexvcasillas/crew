//! `crewd debug-argv`: the command a new run of an agent would use, read from a copy of the
//! database, for checking a lean run against a bare CLI turn. Env values are never printed.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use crew_core::claude::{CrewContext, McpWiring, Teammate};
use crew_core::ids::RunId;
use crew_core::project_kind::WorkMode;
use crew_core::store::Store;
use uuid::Uuid;

use crate::adapters::{Invocation, RunRequest, adapter_for};
use crate::mcp_sources::CliHomes;
use crate::service::{CliBins, same_folder};

pub const PROMPT: &str = "Reply with just the word hi.";

pub struct ArgvOptions {
    pub db: PathBuf,
    pub agent: String,
    pub project: Option<PathBuf>,
    pub scratch: PathBuf,
    pub crew_home: PathBuf,
    pub crew_mcp_bin: Option<PathBuf>,
    pub bins: CliBins,
    pub homes: CliHomes,
}

/// Bash that sets `RUNTIME`, `MODEL`, `CWD`, `MCP_FILE`, `ENV_NAMES` and the array `CREW_CMD`.
/// A Codex run also sets `DEV_INSTRUCTIONS`, since Codex takes it over its app-server, and
/// `SANDBOX`, its sandbox mode as `codex exec -s` names it. A Grok run
/// also sets the array `CREW_ENV` with its `GROK_*` switches, which are never secret.
pub fn argv(opts: &ArgvOptions) -> Result<String> {
    let store = Store::open(&opts.db).context("open the database copy")?;
    let agents = store.agents()?;
    let Some((id, spec)) = agents
        .iter()
        .find(|(_, a)| a.name.eq_ignore_ascii_case(&opts.agent))
    else {
        bail!("No agent named {}.", opts.agent);
    };
    let projects = store.projects()?;
    let project = match &opts.project {
        Some(root) => projects
            .iter()
            .find(|p| same_folder(&p.root) == same_folder(root))
            .with_context(|| format!("No project at {}.", root.display()))?,
        None => match projects.as_slice() {
            [one] => one,
            _ => bail!("Pass --project: there's more than one."),
        },
    };
    let mut tools = store.agent_tools(*id)?;
    if !tools.migrated {
        tools = crew_core::lean::used_tools(&store, *id)?;
    }
    let context = CrewContext {
        project: project.name.clone(),
        team: agents
            .iter()
            .filter(|(other, _)| other != id)
            .map(|(_, a)| Teammate {
                edits: a.permission_mode.edits(),
                name: a.name.clone(),
                role: a.role.clone(),
            })
            .collect(),
        in_place: project.work_mode == WorkMode::InPlace,
        review: None,
    };
    let checks = match store.checks(project.id)? {
        Some(checks) => checks,
        None => crew_core::checks::detect(&project.root).checks,
    };
    let wired = crate::checks::wiring(&store.agent_checks(*id)?, &checks, &spec.runtime);
    let mcp = opts.crew_mcp_bin.as_ref().map(|bin| McpWiring {
        crew_mcp_bin: bin.clone(),
        run: RunId::new(),
        crew_home: opts.crew_home.clone(),
        report: false,
        review: false,
        approve_drafts: store.ai_approval().unwrap_or(false),
        checks: wired.as_ref().map(|w| w.0),
        block: wired.map(|w| w.1).unwrap_or_default(),
        view_image: spec.runtime != crew_core::agent::Runtime::Codex,
        ask: false,
        question: false,
    });
    let mut inv = adapter_for(&spec.runtime).prepare(RunRequest {
        agent: spec,
        prompt: PROMPT.into(),
        cwd: project.root.clone(),
        resume: None,
        new_session: Uuid::new_v4(),
        skill: None,
        mcp,
        context: &context,
        extra_allowed: &[],
        question: false,
        read_only_root: None,
        files_dir: None,
        project_root: None,
        bins: &opts.bins,
        tools: &tools,
        scratch: Some(&opts.scratch),
        homes: &opts.homes,
    })?;
    inv.push_env("CREW_RUN_ID", String::new());
    inv.push_env("TMPDIR", String::new());
    let mut out = vec![
        format!("MODEL={}", quote(&spec.model)),
        format!("CWD={}", quote(&project.root.to_string_lossy())),
    ];
    let (runtime, bin, args, env, extra) = match inv {
        Invocation::Claude(c) => ("claude_code", c.bin, c.args, c.env, None),
        Invocation::Grok(c, _) => {
            let switches: Vec<String> = c
                .env
                .iter()
                .filter(|(k, _)| k.starts_with("GROK_"))
                .map(|(k, v)| quote(&format!("{k}={v}")))
                .collect();
            out.push(format!("CREW_ENV=({})", switches.join(" ")));
            ("grok", c.bin, c.args, c.env, None)
        }
        Invocation::Gemini(c, _, input) => {
            out.push(format!("CREW_STDIN={}", quote(&input)));
            ("gemini", c.bin, c.args, c.env, None)
        }
        Invocation::Codex(c, lean) => {
            let mut args = c.args();
            args.extend(lean);
            let dev = c.developer_instructions.clone();
            let sandbox = serde_json::to_value(c.sandbox()).expect("a sandbox mode serializes");
            out.push(format!("SANDBOX={}", sandbox.as_str().unwrap_or_default()));
            ("codex", c.bin, args, c.env, Some(dev))
        }
    };
    let mcp_file = args
        .iter()
        .rfind(|a| a.ends_with(".json") && Path::new(a).starts_with(&opts.scratch))
        .cloned()
        .unwrap_or_default();
    out.push(format!("RUNTIME={runtime}"));
    out.push(format!("MCP_FILE={}", quote(&mcp_file)));
    let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    out.push(format!("ENV_NAMES={}", quote(&names.join(" "))));
    if let Some(dev) = extra {
        out.push(format!("DEV_INSTRUCTIONS={}", quote(&dev)));
    }
    let cmd: Vec<String> = std::iter::once(bin.to_string_lossy().into_owned())
        .chain(args)
        .map(|a| quote(&a))
        .collect();
    out.push(format!("CREW_CMD=({})", cmd.join(" ")));
    Ok(out.join("\n") + "\n")
}

/// One single-quoted shell word.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_with_checks_gets_the_check_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("web");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"jest"},"devDependencies":{"jest":"30.0.0"}}"#,
        )
        .unwrap();
        let db = tmp.path().join("crew.db");
        let store = Store::open(&db).unwrap();
        store.create_project("web", &root, "main").unwrap();
        let spec = crew_core::agent::AgentSpec {
            name: "Luna".into(),
            role: String::new(),
            runtime: crew_core::agent::Runtime::Codex,
            model: "gpt-5".into(),
            instructions: String::new(),
            permission_mode: crew_core::agent::PermissionMode::EditFiles,
            allowed_tools: vec![],
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
            effort: None,
            compact_at: None,
        };
        let agent = store.create_agent(&spec).unwrap();
        let opts = || ArgvOptions {
            db: db.clone(),
            agent: "Luna".into(),
            project: None,
            scratch: tmp.path().join("scratch"),
            crew_home: tmp.path().to_path_buf(),
            crew_mcp_bin: Some("/bin/crew-mcp".into()),
            bins: CliBins::default(),
            homes: CliHomes::default(),
        };
        let on = argv(&opts()).unwrap();
        assert!(on.contains("tool_timeout_sec"), "{on}");
        assert!(on.contains("\nSANDBOX=workspace-write\n"), "{on}");
        let off = crew_core::checks::AgentChecks {
            on: false,
            ..Default::default()
        };
        store.set_agent_checks(agent, &off).unwrap();
        assert!(!argv(&opts()).unwrap().contains("tool_timeout_sec"));
    }

    #[test]
    fn quote_survives_single_quotes() {
        assert_eq!(quote("it's"), r"'it'\''s'");
    }
}
