//! Adding library agents, and telling when the library has a newer version of one.

use crew_core::agent::{AgentSpec, DEFAULT_MAX_RUN_MINUTES, PermissionMode, Runtime};
use crew_core::ids::AgentId;
use crew_core::store::{LibraryItem, StoreError};
use crew_library::{AgentFile, IndexEntry, Kind, estimate_tokens, parse_agent_text, sha256_hex};
use crew_proto::{
    LIBRARY_CHANGED, LIBRARY_EDITS_WOULD_BE_REPLACED, LIBRARY_NAME_TAKEN, LibraryUpdate,
};

use super::{Library, LibraryError};
use crate::service::{Service, log};

pub(crate) struct NewAgent {
    pub slug: String,
    pub name: Option<String>,
    pub runtime: Runtime,
    pub model: String,
    pub permission_mode: PermissionMode,
    pub bundled: bool,
    pub hash: String,
}

/// The parsed file and the hash it is known by.
pub(crate) struct Fetched {
    pub file: AgentFile,
    pub hash: String,
}

fn parse(slug: &str, name: &str, bytes: &[u8]) -> Result<AgentFile, LibraryError> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| parse_agent_text(slug, text).ok())
        .ok_or_else(|| LibraryError::Download(name.to_string()))
}

impl Library {
    pub(crate) fn agent_file(&self, slug: &str, bundled: bool) -> Result<Fetched, String> {
        if bundled {
            let text = crew_library::starter_text(slug)
                .ok_or("Only Forge, Sentinel and Scout come with Crew.")?;
            let file = crew_library::starter(slug)
                .ok_or("Only Forge, Sentinel and Scout come with Crew.")?;
            return Ok(Fetched {
                file,
                hash: sha256_hex(text.as_bytes()),
            });
        }
        let (commit, entry) = self.entry(Kind::Agent, slug)?;
        self.agent_at(&commit, &entry).map_err(String::from)
    }

    pub(crate) fn agent_at(
        &self,
        commit: &str,
        entry: &IndexEntry,
    ) -> Result<Fetched, LibraryError> {
        let files = self.fetch_verified(commit, entry)?;
        let file = parse(&entry.slug, &entry.name, &files[0].1)?;
        Ok(Fetched {
            file,
            hash: entry.hash.clone(),
        })
    }

    /// The library's text for an entry, only from what is already on disk.
    fn cached_instructions(&self, entry: &IndexEntry) -> Option<String> {
        let f = entry.files.first()?;
        let bytes = self.cache.file(&f.sha256, f.bytes)?;
        parse(&entry.slug, &entry.name, &bytes)
            .ok()
            .map(|a| a.instructions)
    }

    pub(crate) fn cached_agents(&self) -> Vec<IndexEntry> {
        self.cache
            .load()
            .map(|c| super::shown(c.index.items))
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.kind == Kind::Agent)
            .collect()
    }
}

pub(crate) fn spec_of(
    file: AgentFile,
    name: Option<String>,
    runtime: Runtime,
    model: String,
    permission_mode: PermissionMode,
) -> AgentSpec {
    AgentSpec {
        name: name.unwrap_or_else(|| crew_core::mention::mention_name(&file.name)),
        role: file.role,
        runtime,
        model,
        instructions: file.instructions,
        permission_mode,
        allowed_tools: Vec::new(),
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: DEFAULT_MAX_RUN_MINUTES,
        effort: None,
        compact_at: None,
    }
}

pub(crate) fn name_taken(e: StoreError) -> String {
    match e {
        StoreError::DuplicateAgentName(_) => LIBRARY_NAME_TAKEN.to_string(),
        e => e.to_string(),
    }
}

impl Service {
    fn name_is_free(&self, name: &str) -> Result<(), String> {
        let taken = self
            .db()
            .store
            .agents()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|(_, spec)| spec.name.trim().eq_ignore_ascii_case(name.trim()));
        if taken {
            return Err(LIBRARY_NAME_TAKEN.into());
        }
        Ok(())
    }

    pub(crate) fn add_library_agent(
        &self,
        lib: &Library,
        new: NewAgent,
    ) -> Result<AgentId, String> {
        let wanted = new
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(crew_core::mention::mention_name);
        if let Some(name) = &wanted {
            self.name_is_free(name)?;
        }
        let Fetched { file, hash } = lib.agent_file(&new.slug, new.bundled)?;
        if new.hash != hash {
            return Err(crew_proto::LIBRARY_CHANGED.into());
        }
        let spec = spec_of(file, wanted, new.runtime, new.model, new.permission_mode);
        self.name_is_free(&spec.name)?;
        let item = LibraryItem {
            slug: new.slug,
            hash,
            text: spec.instructions.clone(),
            added_at_ms: lib.now(),
            dismissed_hash: None,
        };
        let mut db = self.db();
        let id = db
            .store
            .in_transaction(|s| {
                let id = s.create_agent(&spec)?;
                s.library_item_set(id, &item)?;
                Ok(id)
            })
            .map_err(name_taken)?;
        self.agent_changed(&mut db, id)?;
        Ok(id)
    }

    /// Downloads, for agents with a newer version, the file the update screen will show, so
    /// listing updates needs no network.
    /// Every client then hears [`crew_proto::ServerMsg::LibraryUpdatesReady`].
    pub(crate) fn prefetch_updates(&self, lib: &Library) {
        self.download_updates(lib);
        let mut db = self.db();
        self.publish_global(&mut db, crew_proto::ServerMsg::LibraryUpdatesReady);
    }

    fn download_updates(&self, lib: &Library) {
        let Some(cached) = lib.cache.load() else {
            return;
        };
        let items = match self.db().store.library_items() {
            Ok(items) => items,
            Err(e) => return log(format!("couldn't read library items: {e}")),
        };
        for (_, item) in items {
            let entry = lib
                .cached_agents()
                .into_iter()
                .find(|e| e.slug == item.slug && e.hash != item.hash);
            if let Some(entry) = entry
                && let Err(e) = lib.fetch_verified(&cached.commit, &entry)
            {
                log(format!(
                    "couldn't download the update of {}: {e}",
                    entry.slug
                ));
            }
        }
    }

    pub(crate) fn library_updates(&self, lib: &Library) -> Result<Vec<LibraryUpdate>, String> {
        let entries = lib.cached_agents();
        let (items, agents) = {
            let db = self.db();
            (
                db.store.library_items().map_err(|e| e.to_string())?,
                db.store.agents().map_err(|e| e.to_string())?,
            )
        };
        let mut out = Vec::new();
        for (agent, item) in items {
            let Some((_, spec)) = agents.iter().find(|(id, _)| *id == agent) else {
                continue;
            };
            let Some(entry) = entries.iter().find(|e| e.slug == item.slug) else {
                continue;
            };
            if entry.hash == item.hash || item.dismissed_hash.as_deref() == Some(&entry.hash) {
                continue;
            }
            let Some(new_text) = lib.cached_instructions(entry) else {
                continue;
            };
            out.push(LibraryUpdate {
                agent,
                slug: item.slug.clone(),
                hash: entry.hash.clone(),
                name: spec.name.clone(),
                edited: spec.instructions != item.text,
                added_at_ms: item.added_at_ms,
                old_tokens: estimate_tokens(&item.text),
                new_tokens: estimate_tokens(&new_text),
                old_text: item.text,
                new_text,
                mine_text: spec.instructions.clone(),
            });
        }
        Ok(out)
    }

    pub(crate) fn apply_library_update(
        &self,
        lib: &Library,
        agent: AgentId,
        replace_edits: bool,
        shown: &str,
    ) -> Result<(), String> {
        let (item, spec) = {
            let db = self.db();
            let item = db
                .store
                .library_item(agent)
                .map_err(|e| e.to_string())?
                .ok_or("That agent didn't come from the library.")?;
            let stored = db.store.agent(agent).map_err(|e| e.to_string())?;
            if stored.deleted_at.is_some() {
                return Err("That agent was deleted.".into());
            }
            (item, stored.spec)
        };
        if spec.instructions != item.text && !replace_edits {
            return Err(LIBRARY_EDITS_WOULD_BE_REPLACED.into());
        }
        let (commit, entry) = lib.entry(Kind::Agent, &item.slug)?;
        if entry.hash != shown {
            return Err(LIBRARY_CHANGED.into());
        }
        let Fetched { file, hash } = lib.agent_at(&commit, &entry)?;
        let mut db = self.db();
        let now = db.store.agent(agent).map_err(|e| e.to_string())?;
        if now.spec.instructions != spec.instructions {
            return Err("The agent changed meanwhile. Try again.".into());
        }
        let updated = AgentSpec {
            instructions: file.instructions,
            ..now.spec
        };
        db.store
            .in_transaction(|s| {
                s.update_agent(agent, &updated)?;
                s.library_item_set(
                    agent,
                    &LibraryItem {
                        hash,
                        text: updated.instructions.clone(),
                        dismissed_hash: None,
                        ..item
                    },
                )
            })
            .map_err(|e| e.to_string())?;
        self.agent_changed(&mut db, agent)?;
        Ok(())
    }

    pub(crate) fn keep_library_version(
        &self,
        lib: &Library,
        agent: AgentId,
        shown: &str,
    ) -> Result<(), String> {
        let item = self
            .db()
            .store
            .library_item(agent)
            .map_err(|e| e.to_string())?
            .ok_or("That agent didn't come from the library.")?;
        let Some(entry) = lib
            .cached_agents()
            .into_iter()
            .find(|e| e.slug == item.slug)
        else {
            return Err(LIBRARY_CHANGED.into());
        };
        if entry.hash != shown {
            return Err(LIBRARY_CHANGED.into());
        }
        self.db()
            .store
            .library_dismiss(agent, shown)
            .map_err(|e| e.to_string())
    }
}
