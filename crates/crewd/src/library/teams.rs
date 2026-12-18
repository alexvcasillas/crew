//! Team templates: the three that come with Crew, and library teams the user added.

use crew_core::ids::AgentId;
use crew_core::store::{LibraryItem, StoredTeam};
use crew_library::{Kind, STARTER_SLUGS, TeamFile, builtin_teams};
use crew_proto::{MemberChoice, TeamMember, TeamTemplateInfo};

use super::updates::{Fetched, name_taken, spec_of};
use super::{Library, LibraryError, plain_slug};
use crate::service::Service;

impl Library {
    /// The library's name and suggested CLI for an agent slug: the starter's, else the saved index's.
    fn agent_named(&self, slug: &str) -> Option<(String, Option<crew_library::SuggestedRuntime>)> {
        if let Some(starter) = crew_library::starter(slug) {
            return Some((starter.name, starter.runtime));
        }
        self.cached_agents()
            .into_iter()
            .find(|e| e.slug == slug)
            .map(|e| (e.name, e.runtime))
    }

    /// A team that comes with Crew needs no network.
    fn team(&self, slug: &str) -> Result<(TeamFile, bool), LibraryError> {
        if let Some(team) = builtin_teams().into_iter().find(|t| t.slug == slug) {
            return Ok((team, true));
        }
        let (commit, entry) = self.entry(Kind::Team, slug)?;
        let files = self.fetch_verified(&commit, &entry)?;
        let failed = || LibraryError::Download(entry.name.clone());
        let mut team: TeamFile = serde_json::from_slice(&files[0].1).map_err(|_| failed())?;
        if team.agents.is_empty() || !team.agents.iter().all(|a| plain_slug(a)) {
            return Err(failed());
        }
        team.slug = slug.to_string();
        Ok((team, false))
    }

    /// The copy the user previewed: a starter's bundled file when that is what they saw, so it
    /// needs no network, else the library's.
    fn member_file(&self, slug: &str, previewed: &str) -> Result<Fetched, String> {
        if STARTER_SLUGS.contains(&slug) {
            let bundled = self.agent_file(slug, true)?;
            if bundled.hash == previewed {
                return Ok(bundled);
            }
        }
        self.agent_file(slug, false)
    }
}

impl Service {
    pub(crate) fn team_templates(&self) -> Result<Vec<TeamTemplateInfo>, String> {
        let builtin = builtin_teams();
        let stored = self
            .db()
            .store
            .team_templates()
            .map_err(|e| e.to_string())?;
        let mut out: Vec<TeamTemplateInfo> = builtin
            .iter()
            .map(|t| TeamTemplateInfo {
                slug: t.slug.clone(),
                name: t.name.clone(),
                description: t.description.clone(),
                agents: t.agents.clone(),
                builtin: true,
            })
            .collect();
        out.extend(
            stored
                .into_iter()
                .filter(|t| !builtin.iter().any(|b| b.slug == t.slug))
                .map(|t| TeamTemplateInfo {
                    slug: t.slug,
                    name: t.name,
                    description: t.description,
                    agents: t.agents,
                    builtin: false,
                }),
        );
        Ok(out)
    }

    /// Provenance first for every member, then names, so a hand-made namesake never wins over
    /// the agent added from that slug.
    pub(crate) fn resolve_team(
        &self,
        lib: &Library,
        slugs: &[String],
    ) -> Result<Vec<TeamMember>, String> {
        let (items, agents) = {
            let db = self.db();
            (
                db.store.library_items().map_err(|e| e.to_string())?,
                db.store.agents().map_err(|e| e.to_string())?,
            )
        };
        let live = |id: &AgentId| agents.iter().any(|(a, _)| a == id);
        Ok(slugs
            .iter()
            .map(|slug| {
                let (name, runtime) = lib.agent_named(slug).unzip();
                let by_slug = items
                    .iter()
                    .find(|(id, item)| item.slug == *slug && live(id))
                    .map(|(id, _)| *id);
                let by_name = || {
                    let name = name.as_deref()?;
                    agents
                        .iter()
                        .find(|(_, spec)| {
                            let have = spec.name.trim();
                            have.eq_ignore_ascii_case(name)
                                || have
                                    .eq_ignore_ascii_case(&crew_core::mention::mention_name(name))
                        })
                        .map(|(id, _)| *id)
                };
                TeamMember {
                    slug: slug.clone(),
                    name: name.clone().unwrap_or_else(|| slug.clone()),
                    agent: by_slug.or_else(by_name),
                    runtime: runtime.flatten(),
                }
            })
            .collect())
    }

    pub(crate) fn add_library_team(
        &self,
        lib: &Library,
        slug: &str,
        choices: Vec<MemberChoice>,
    ) -> Result<Vec<AgentId>, String> {
        let (team, builtin) = lib.team(slug)?;
        let members = self.resolve_team(lib, &team.agents)?;
        let mut new = Vec::new();
        for m in members.iter().filter(|m| m.agent.is_none()) {
            let choice = choices
                .iter()
                .find(|c| c.slug == m.slug)
                .ok_or_else(|| format!("Choose how to add {}.", m.name))?
                .clone();
            let Fetched { file, hash } = lib.member_file(&m.slug, &choice.hash)?;
            if hash != choice.hash {
                return Err(crew_proto::LIBRARY_CHANGED.into());
            }
            let spec = spec_of(
                file,
                None,
                choice.runtime,
                choice.model,
                choice.permission_mode,
            );
            let item = LibraryItem {
                slug: m.slug.clone(),
                hash,
                text: spec.instructions.clone(),
                added_at_ms: lib.now(),
                dismissed_hash: None,
            };
            new.push((m.slug.clone(), spec, item));
        }
        let stored = StoredTeam {
            slug: team.slug.clone(),
            name: team.name.clone(),
            description: team.description.clone(),
            agents: team.agents.clone(),
        };
        let mut db = self.db();
        let added = db
            .store
            .in_transaction(|s| {
                let mut added = Vec::new();
                for (slug, spec, item) in &new {
                    let id = s.create_agent(spec)?;
                    s.library_item_set(id, item)?;
                    added.push((slug.clone(), id));
                }
                if !builtin {
                    s.team_template_put(&stored)?;
                }
                Ok(added)
            })
            .map_err(name_taken)?;
        for (_, id) in &added {
            self.agent_changed(&mut db, *id)?;
        }
        Ok(members
            .iter()
            .filter_map(|m| {
                m.agent.or_else(|| {
                    added
                        .iter()
                        .find(|(slug, _)| *slug == m.slug)
                        .map(|(_, id)| *id)
                })
            })
            .collect())
    }
}
