use crew_core::agent::Runtime;
use crew_core::claude::{SessionArg, build_claude};
use uuid::Uuid;

use super::{Caps, Invocation, Lean, RunRequest, RuntimeAdapter};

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
        Invocation::Claude(inv)
    }
}
