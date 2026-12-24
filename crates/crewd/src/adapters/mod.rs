//! One adapter per runtime: how a run is built and started.

mod claude;
mod codex;
pub(crate) mod gemini;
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
use crate::runner::{RunHandle, RunOutcome, spawn_run_at, spawn_stream_run, spawn_stream_run_with};
use crate::service::CliBins;

pub use claude::ClaudeAdapter;
pub use codex::CodexAdapter;
pub use gemini::GeminiAdapter;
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
    /// It answers another project's question, so it's held to reading whatever the agent may do.
    pub question: bool,
    pub read_only_root: Option<&'a Path>,
    /// The files sent in the thread: the agent may read them, never write there.
    pub files_dir: Option<&'a Path>,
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

pub const CODEX_RULES: &str = "Codex can't be held to reading here: your rules in ~/.codex/rules let commands run outside its sandbox.";

#[derive(Debug, Clone, PartialEq)]
pub enum PrepareError {
    NotYetSupported(Runtime),
    /// The user's own rules let some commands run outside Codex's sandbox.
    CodexRules,
    /// What this file says, or what can't be read in it, could let the run do more than read.
    NotHeld(Runtime, PathBuf),
}

impl std::error::Error for PrepareError {}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrepareError::NotYetSupported(r) => {
                write!(f, "{} agents arrive in a later Crew update.", r.label())
            }
            PrepareError::CodexRules => f.write_str(CODEX_RULES),
            PrepareError::NotHeld(r, path) => write!(
                f,
                "{} can't be held to reading here because of {}.",
                r.label(),
                path.display()
            ),
        }
    }
}

pub fn adapter_for(r: &Runtime) -> &'static dyn RuntimeAdapter {
    match r {
        Runtime::ClaudeCode => &ClaudeAdapter,
        Runtime::Codex => &CodexAdapter,
        Runtime::Grok => &GrokAdapter,
        Runtime::Gemini => &GeminiAdapter,
    }
}

pub enum Invocation {
    Claude(ClaudeInvocation),
    /// With the lean `-c` overrides, which go before its own.
    Codex(Box<CodexInvocation>, Vec<String>),
    /// With the files it was given in its scratch folder.
    Grok(ClaudeInvocation, Vec<PathBuf>),
    /// With its folder in its scratch folder, and the prompt for its stdin.
    Gemini(ClaudeInvocation, Vec<PathBuf>, String),
}

impl Invocation {
    pub fn push_env(&mut self, k: &str, v: String) {
        let env = match self {
            Invocation::Claude(inv) | Invocation::Grok(inv, _) | Invocation::Gemini(inv, _, _) => {
                &mut inv.env
            }
            Invocation::Codex(inv, _) => &mut inv.env,
        };
        env.push((k.to_string(), v));
    }

    /// The files it was given that live in `dir`, its scratch folder.
    pub fn files_in(&self, dir: &Path) -> Vec<PathBuf> {
        let inv = match self {
            Invocation::Claude(inv) => inv,
            Invocation::Grok(_, files) | Invocation::Gemini(_, files, _) => {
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
            Invocation::Gemini(inv, _, input) => {
                let (handle, rx, join) =
                    spawn_stream_run_with(inv, priority, &gemini::GEMINI, Some(input));
                let join = tokio::spawn(async move {
                    match join.await {
                        Ok(RunOutcome::Failed(why)) if gemini::signed_out(&why) => {
                            RunOutcome::Failed(gemini::GEMINI_SIGNED_OUT.to_string())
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
    fn gemini_has_its_adapter() {
        assert_eq!(adapter_for(&Runtime::Gemini).runtime(), Runtime::Gemini);
        assert_eq!(adapter_for(&Runtime::Grok).runtime(), Runtime::Grok);
    }

    #[test]
    fn claude_caps() {
        assert_eq!(
            ClaudeAdapter.caps(),
            Caps {
                steer_mid_turn: true,
                effort: true,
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

    #[test]
    fn steering_line_matches_caps_for_all_four() {
        for runtime in Runtime::ALL {
            let caps = adapter_for(&runtime).caps();
            assert_eq!(
                caps.steer_mid_turn,
                runtime.steers_mid_turn(),
                "{runtime:?}"
            );
            assert_eq!(
                caps.effort,
                !crew_core::agent::effort_levels(&runtime).is_empty(),
                "{runtime:?}"
            );
        }
    }
}
