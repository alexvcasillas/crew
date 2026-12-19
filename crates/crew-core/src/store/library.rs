//! Where library agents came from, the user's team templates and the agents a channel starts with.

use rusqlite::{OptionalExtension as _, Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, uuid_col};
use crate::ids::{AgentId, ChannelId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryItem {
    pub slug: String,
    /// The library hash of what was added.
    pub hash: String,
    /// The instructions as added, to tell whether the user has edited them since.
    pub text: String,
    pub added_at_ms: i64,
    /// The library hash the user chose "Keep mine" for.
    pub dismissed_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTeam {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub agents: Vec<String>,
}

const ITEM_COLUMNS: &str =
    "SELECT agent_id, slug, hash, text, added_at, dismissed_hash FROM library_items";

fn read_item(r: &Row) -> rusqlite::Result<(AgentId, LibraryItem)> {
    Ok((
        AgentId(uuid_col(r, 0)?),
        LibraryItem {
            slug: r.get(1)?,
            hash: r.get(2)?,
            text: r.get(3)?,
            added_at_ms: r.get(4)?,
            dismissed_hash: r.get(5)?,
        },
    ))
}

impl Store {
    pub fn library_item_set(&self, agent: AgentId, item: &LibraryItem) -> Result<()> {
        self.conn.execute(
            "INSERT INTO library_items (agent_id, slug, hash, text, added_at, dismissed_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(agent_id) DO UPDATE SET slug = ?2, hash = ?3, text = ?4,
                 added_at = ?5, dismissed_hash = ?6",
            params![
                agent.to_string(),
                item.slug,
                item.hash,
                item.text,
                item.added_at_ms,
                item.dismissed_hash
            ],
        )?;
        Ok(())
    }

    pub fn library_item(&self, agent: AgentId) -> Result<Option<LibraryItem>> {
        Ok(self
            .conn
            .query_row(
                &format!("{ITEM_COLUMNS} WHERE agent_id = ?1"),
                [agent.to_string()],
                read_item,
            )
            .optional()?
            .map(|(_, item)| item))
    }

    pub fn library_items(&self) -> Result<Vec<(AgentId, LibraryItem)>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{ITEM_COLUMNS} ORDER BY added_at, rowid"))?;
        let rows = stmt.query_map([], read_item)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn library_dismiss(&self, agent: AgentId, hash: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE library_items SET dismissed_hash = ?2 WHERE agent_id = ?1",
            params![agent.to_string(), hash],
        )?;
        Ok(())
    }

    pub fn team_template_put(&self, t: &StoredTeam) -> Result<()> {
        self.conn.execute(
            "INSERT INTO team_templates (slug, name, description, agents) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(slug) DO UPDATE SET name = ?2, description = ?3, agents = ?4",
            params![
                t.slug,
                t.name,
                t.description,
                serde_json::to_string(&t.agents)?
            ],
        )?;
        Ok(())
    }

    pub fn team_templates(&self) -> Result<Vec<StoredTeam>> {
        let mut stmt = self
            .conn
            .prepare("SELECT slug, name, description, agents FROM team_templates ORDER BY rowid")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (slug, name, description, agents) = row?;
            Ok(StoredTeam {
                slug,
                name,
                description,
                agents: serde_json::from_str(&agents)?,
            })
        })
        .collect()
    }

    pub fn set_channel_agents(&self, channel: ChannelId, agents: &[AgentId]) -> Result<()> {
        self.in_transaction(|s| {
            s.conn.execute(
                "DELETE FROM channel_agents WHERE channel_id = ?1",
                [channel.to_string()],
            )?;
            s.conn.execute(
                "UPDATE channels SET own_agents = 1 WHERE id = ?1",
                [channel.to_string()],
            )?;
            for (position, agent) in agents.iter().enumerate() {
                s.conn.execute(
                    "INSERT OR IGNORE INTO channel_agents (channel_id, agent_id, position)
                     VALUES (?1, ?2, ?3)",
                    params![channel.to_string(), agent.to_string(), position as i64],
                )?;
            }
            Ok(())
        })
    }

    pub fn channel_agents(&self, channel: ChannelId) -> Result<Vec<AgentId>> {
        let mut stmt = self.conn.prepare(
            "SELECT agent_id FROM channel_agents WHERE channel_id = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map([channel.to_string()], |r| Ok(AgentId(uuid_col(r, 0)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
