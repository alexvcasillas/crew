use crew_core::agent::Runtime;
use uuid::Uuid;

use super::{Caps, Invocation, Lean, RunRequest, RuntimeAdapter};
use crate::codex_runner::{CodexInvocation, Resume};

pub struct CodexAdapter;

impl RuntimeAdapter for CodexAdapter {
    fn runtime(&self) -> Runtime {
        Runtime::Codex
    }

    fn caps(&self) -> Caps {
        Caps {
            steer_mid_turn: true,
            effort: true,
            plan_limits: true,
            lean: Lean::None("Lean Codex runs aren't built yet"),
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

    fn prepare(&self, req: RunRequest<'_>) -> Invocation {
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
            req.context.render_codex(spec, req.mcp.is_some()),
            original.unwrap_or_default(),
            spec.instructions.clone(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        Invocation::Codex(Box::new(CodexInvocation {
            bin: crate::runtimes::codex_bin(req.bins),
            agent: spec.name.clone(),
            cwd: req.cwd,
            model: spec.model.clone(),
            permission_mode: spec.permission_mode.clone(),
            developer_instructions,
            prompt: req.prompt,
            skill: req.skill.map(|s| (s.name, s.path)),
            resume: req.resume.map(|(thread, prompt)| Resume { thread, prompt }),
            mcp: req.mcp,
            env: Vec::new(),
        }))
    }
}
