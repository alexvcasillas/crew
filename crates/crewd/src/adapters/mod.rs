//! One adapter per runtime: how a run is built and started.

mod claude;
mod codex;
pub(crate) mod grok;

use std::path::{Path, PathBuf};

use crew_core::agent::{AgentSpec, AgentTools, Runtime};
use crew_core::claude::{ClaudeInvocation, CrewContext, McpWiring};
use crew_core::event::Event;
use crew_core::store::AgentPriority;
use crew_proto::SkillRef;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::codex_runner::{CodexInvocation, Hooks, spawn_codex_run_with};
use crate::mcp_sources::CliHomes;
use crate::runner::{RunHandle, RunOutcome, spawn_run_at, spawn_stream_run};
use crate::service::CliBins;

pub use claude::ClaudeAdapter;
pub use codex::CodexAdapter;
pub use grok::GrokAdapter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lean {
    Full,
    Partial(&'static str),
    None(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub steer_mid_turn: bool,
    pub effort: bool,
    pub plan_limits: bool,
    pub lean: Lean,
}

pub struct RunRequest<'a> {
    pub agent: &'a AgentSpec,
    /// The prompt of a new session.
    pub prompt: String,
    pub cwd: PathBuf,
    /// The session to continue and the prompt for it.
    pub resume: Option<(String, String)>,
    pub new_session: Uuid,
    pub skill: Option<SkillRef>,
    pub mcp: Option<McpWiring>,
    pub context: &'a CrewContext,
    pub extra_allowed: &'a [String],
    pub read_only_root: Option<&'a Path>,
    /// The project's own folder, when `cwd` is a worktree of it.
    pub project_root: Option<&'a Path>,
    pub bins: &'a CliBins,
    pub tools: &'a AgentTools,
    /// The thread's scratch folder, where a lean run's server file goes.
    pub scratch: Option<&'a Path>,
    pub homes: &'a CliHomes,
}

pub trait RuntimeAdapter: Send + Sync {
    fn runtime(&self) -> Runtime;
    fn caps(&self) -> Caps;
    /// The session id a run records when it starts. Empty when the CLI
    /// names it later.
    fn session_id(&self, resume: Option<&str>, new_session: Uuid) -> String;
    /// Whether its asks need crew-mcp.
    fn asks_through_crew_mcp(&self) -> bool;
    fn prepare(&self, req: RunRequest<'_>) -> Result<Invocation, PrepareError>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum PrepareError {
    NotYetSupported(Runtime),
}

impl std::error::Error for PrepareError {}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrepareError::NotYetSupported(r) => {
                write!(f, "{} agents arrive in a later Crew update.", r.label())
            }
        }
    }
}

/// For runtimes Crew detects but can't run yet.
pub struct UnsupportedAdapter(pub Runtime);

impl RuntimeAdapter for UnsupportedAdapter {
    fn runtime(&self) -> Runtime {
        self.0.clone()
    }

    fn caps(&self) -> Caps {
        Caps {
            steer_mid_turn: false,
            effort: false,
            plan_limits: false,
            lean: Lean::None("Not supported yet"),
        }
    }

    fn session_id(&self, _resume: Option<&str>, _new_session: Uuid) -> String {
        String::new()
    }

    fn asks_through_crew_mcp(&self) -> bool {
        false
    }

    fn prepare(&self, _req: RunRequest<'_>) -> Result<Invocation, PrepareError> {
        Err(PrepareError::NotYetSupported(self.0.clone()))
    }
}

pub fn adapter_for(r: &Runtime) -> &'static dyn RuntimeAdapter {
    static GEMINI: UnsupportedAdapter = UnsupportedAdapter(Runtime::Gemini);
    match r {
        Runtime::ClaudeCode => &ClaudeAdapter,
        Runtime::Codex => &CodexAdapter,
        Runtime::Grok => &GrokAdapter,
        Runtime::Gemini => &GEMINI,
    }
}

pub enum Invocation {
    Claude(ClaudeInvocation),
    /// With the lean `-c` overrides, which go after its own.
    Codex(Box<CodexInvocation>, Vec<String>),
    /// With the files it was given in its scratch folder.
    Grok(ClaudeInvocation, Vec<PathBuf>),
}

impl Invocation {
    pub fn push_env(&mut self, k: &str, v: String) {
        let env = match self {
            Invocation::Claude(inv) | Invocation::Grok(inv, _) => &mut inv.env,
            Invocation::Codex(inv, _) => &mut inv.env,
        };
        env.push((k.to_string(), v));
    }

    /// The files it was given that live in `dir`, its scratch folder.
    pub fn files_in(&self, dir: &Path) -> Vec<PathBuf> {
        let inv = match self {
            Invocation::Claude(inv) => inv,
            Invocation::Grok(_, files) => {
                return files
                    .iter()
                    .filter(|f| f.starts_with(dir))
                    .cloned()
                    .collect();
            }
            Invocation::Codex(..) => return Vec::new(),
        };
        inv.args
            .windows(2)
            .filter(|w| w[0] == "--mcp-config" && Path::new(&w[1]).starts_with(dir))
            .map(|w| PathBuf::from(&w[1]))
            .collect()
    }

    /// `hooks` are Codex's; a Claude run asks through crew-mcp instead.
    pub fn spawn(
        self,
        hooks: Hooks,
        priority: AgentPriority,
    ) -> (RunHandle, mpsc::Receiver<Event>, JoinHandle<RunOutcome>) {
        match self {
            Invocation::Claude(inv) => spawn_run_at(inv, priority),
            Invocation::Codex(inv, lean) => spawn_codex_run_with(*inv, lean, hooks, priority),
            Invocation::Grok(inv, _) => {
                let (handle, rx, join) = spawn_stream_run(inv, priority, &grok::GROK);
                let join = tokio::spawn(async move {
                    match join.await {
                        Ok(RunOutcome::Failed(why)) if why.contains("Not signed in") => {
                            RunOutcome::Failed(grok::GROK_SIGNED_OUT.to_string())
                        }
                        Ok(outcome) => outcome,
                        Err(e) => RunOutcome::Failed(format!("The run task ended: {e}")),
                    }
                });
                (handle, rx, join)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_for_matches_each_runtime() {
        assert_eq!(
            adapter_for(&Runtime::ClaudeCode).runtime(),
            Runtime::ClaudeCode
        );
        assert_eq!(adapter_for(&Runtime::Codex).runtime(), Runtime::Codex);
    }

    #[test]
    fn unsupported_runtime_refuses_runs() {
        let agent = AgentSpec {
            name: "Nova".into(),
            role: "Engineer".into(),
            runtime: Runtime::Gemini,
            model: "gemini".into(),
            instructions: String::new(),
            permission_mode: crew_core::agent::PermissionMode::EditFiles,
            allowed_tools: Vec::new(),
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
        };
        let context = CrewContext {
            project: "demo".into(),
            team: Vec::new(),
            in_place: false,
            review: None,
        };
        let (bins, tools, homes) = (
            CliBins::default(),
            AgentTools::default(),
            CliHomes::default(),
        );
        let req = RunRequest {
            agent: &agent,
            prompt: "hi".into(),
            cwd: PathBuf::from("/tmp"),
            resume: None,
            new_session: Uuid::new_v4(),
            skill: None,
            mcp: None,
            context: &context,
            extra_allowed: &[],
            read_only_root: None,
            project_root: None,
            bins: &bins,
            tools: &tools,
            scratch: None,
            homes: &homes,
        };
        let err = adapter_for(&Runtime::Gemini).prepare(req).err().unwrap();
        assert_eq!(err, PrepareError::NotYetSupported(Runtime::Gemini));
        assert_eq!(
            err.to_string(),
            "Gemini agents arrive in a later Crew update."
        );
        assert_eq!(adapter_for(&Runtime::Grok).runtime(), Runtime::Grok);
    }

    #[test]
    fn claude_caps() {
        assert_eq!(
            ClaudeAdapter.caps(),
            Caps {
                steer_mid_turn: true,
                effort: false,
                plan_limits: true,
                lean: Lean::Full,
            }
        );
    }

    #[test]
    fn codex_caps() {
        let caps = CodexAdapter.caps();
        assert!(caps.steer_mid_turn && caps.effort && caps.plan_limits);
    }
}
