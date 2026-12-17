//! Once per agent: keep the MCP servers its past runs called, and nothing else. Plugins stay on for
//! an agent that called a plugin skill.

use std::collections::BTreeSet;

use crate::agent::AgentTools;
use crate::ids::AgentId;
use crate::store::{Store, StoreError};
use serde_json::Value;

/// What the agent's past runs used, as tools to keep.
pub fn used_tools(store: &Store, agent: AgentId) -> Result<AgentTools, StoreError> {
    let mut servers = BTreeSet::new();
    let mut plugin_skill = false;
    for body in store.lean_call_bodies(agent)? {
        let Ok(event) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        if event.get("type").and_then(Value::as_str) != Some("tool_call") {
            continue;
        }
        let Some(name) = event.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name == "Skill" {
            let skill = event.pointer("/input/skill").and_then(Value::as_str);
            plugin_skill |= skill.is_some_and(|s| s.contains(':'));
            continue;
        }
        let Some(server) = name
            .strip_prefix("mcp__")
            .and_then(|rest| rest.split("__").next())
        else {
            continue;
        };
        if !server.is_empty() && server != "crew" && !server.starts_with("crew_") {
            servers.insert(server.to_string());
        }
    }
    Ok(AgentTools {
        mcp_servers: servers.into_iter().collect(),
        user_plugins: plugin_skill,
        migrated: true,
    })
}

/// Returns how many agents it filled.
pub fn migrate_lean(store: &Store) -> Result<usize, StoreError> {
    let mut changed = 0;
    for (id, _) in store.agents_with_deleted()? {
        if store.agent_tools(id)?.migrated {
            continue;
        }
        store.set_agent_tools(id, &used_tools(store, id)?)?;
        changed += 1;
    }
    Ok(changed)
}
