//! Once per agent: keep the MCP servers its past runs called, and nothing else.

use std::collections::BTreeSet;

use crate::agent::AgentTools;
use crate::ids::AgentId;
use crate::store::{Store, StoreError};
use serde_json::Value;

pub fn used_mcp_servers(store: &Store, agent: AgentId) -> Result<BTreeSet<String>, StoreError> {
    let mut used = BTreeSet::new();
    for body in store.mcp_call_bodies(agent)? {
        let Ok(event) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        if event.get("type").and_then(Value::as_str) != Some("tool_call") {
            continue;
        }
        let Some(name) = event.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(server) = name
            .strip_prefix("mcp__")
            .and_then(|rest| rest.split("__").next())
        else {
            continue;
        };
        if !server.is_empty() && server != "crew" && !server.starts_with("crew_") {
            used.insert(server.to_string());
        }
    }
    Ok(used)
}

/// Returns how many agents it filled.
pub fn migrate_lean(store: &Store) -> Result<usize, StoreError> {
    let mut changed = 0;
    for (id, _) in store.agents_with_deleted()? {
        let tools = store.agent_tools(id)?;
        if tools.migrated {
            continue;
        }
        let tools = AgentTools {
            mcp_servers: used_mcp_servers(store, id)?.into_iter().collect(),
            user_plugins: false,
            migrated: true,
        };
        store.set_agent_tools(id, &tools)?;
        changed += 1;
    }
    Ok(changed)
}
