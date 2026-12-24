//! Settings › Agents › Add from library: the list and preview of board 3, and the skill, team
//! and update screens.

mod browser;
pub mod preview;
pub mod skill;
pub mod teams;
pub mod templates;
pub mod update;

use std::collections::HashMap;

use crew_core::ids::AgentId;
use crew_library::{DIVISIONS, IndexEntry, Kind};
use crew_proto::{LibraryContents, LibraryIndexInfo, Request, TeamMember};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use super::workspace::Workspace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Agents,
    Skills,
    Teams,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Agents, Tab::Skills, Tab::Teams];

    pub fn kind(self) -> Kind {
        match self {
            Tab::Agents => Kind::Agent,
            Tab::Skills => Kind::Skill,
            Tab::Teams => Kind::Team,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Tab::Agents => "agents",
            Tab::Skills => "skills",
            Tab::Teams => "teams",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tab::Agents => "Agents",
            Tab::Skills => "Skills",
            Tab::Teams => "Teams",
        }
    }

    fn noun(self, n: usize) -> String {
        let one = match self {
            Tab::Agents => "agent",
            Tab::Skills => "skill",
            Tab::Teams => "team",
        };
        match n {
            1 => format!("1 {one}"),
            n => format!("{n} {one}s"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Load<T> {
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(t) => Some(t),
            _ => None,
        }
    }
}

pub struct LibraryState {
    pub tab: Tab,
    pub search: Entity<InputState>,
    /// The search text, kept so filtering needs no `App`.
    pub query: String,
    pub division: Option<String>,
    pub selected: Option<(Kind, String)>,
    pub index: Load<LibraryIndexInfo>,
    pub contents: HashMap<(Kind, String), Load<LibraryContents>>,
    /// Library agents already in the crew, by slug.
    pub added: HashMap<String, AgentId>,
    pub add: Option<preview::AddForm>,
    pub skill: Option<skill::SkillForm>,
    /// Skills installed while the library was open.
    pub installed: HashMap<String, Vec<crew_proto::InstalledSkill>>,
    /// Where a skill installs for each CLI, as crewd resolves it.
    pub skill_folders: Vec<crew_proto::SkillFolder>,
    pub team_state: teams::TeamState,
    /// The row the selection highlight slides from.
    pub select_from: Option<usize>,
    /// Agents added while the library is open, whose badge fades in.
    pub just_added: std::collections::HashSet<String>,
    /// The channel the library was opened from: agents added here join it.
    pub for_channel: Option<crew_core::ids::ChannelId>,
    index_task: Option<Task<()>>,
    item_tasks: HashMap<(Kind, String), Task<()>>,
    _searched: Subscription,
}

fn matches(entry: &IndexEntry, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty()
        || [
            Some(entry.name.as_str()),
            Some(entry.description.as_str()),
            entry.division.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|text| text.to_lowercase().contains(&q))
}

impl LibraryState {
    /// Whether a skill runs code: what crewd found in its files once read, else the index's mark.
    /// The tag and the banner both follow it.
    pub fn runs_code(&self, entry: &IndexEntry) -> bool {
        match self.contents.get(&(entry.kind, entry.slug.clone())) {
            Some(Load::Ready(c)) => c.entry.runs_code,
            _ => entry.runs_code,
        }
    }

    fn items(&self) -> &[IndexEntry] {
        self.index.ready().map_or(&[], |i| i.items.as_slice())
    }

    fn searched(&self, tab: Tab) -> impl Iterator<Item = &IndexEntry> {
        self.items()
            .iter()
            .filter(move |e| e.kind == tab.kind() && matches(e, &self.query))
    }

    /// The tab's items that match the search and the division, by name.
    pub fn visible_items(&self) -> Vec<&IndexEntry> {
        let mut items: Vec<&IndexEntry> = self
            .searched(self.tab)
            .filter(|e| {
                self.division
                    .as_deref()
                    .is_none_or(|d| e.division.as_deref() == Some(d))
            })
            .collect();
        items.sort_by_key(|e| e.name.to_lowercase());
        items
    }

    pub fn tab_counts(&self) -> [usize; 3] {
        Tab::ALL.map(|tab| self.searched(tab).count())
    }

    /// The tab's divisions, in the library's order, then any others by name.
    pub fn divisions(&self) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        for e in self.items().iter().filter(|e| e.kind == self.tab.kind()) {
            if let Some(d) = &e.division
                && !found.contains(d)
            {
                found.push(d.clone());
            }
        }
        found.sort_by_key(|d| {
            (
                DIVISIONS.iter().position(|k| k == d).unwrap_or(usize::MAX),
                d.clone(),
            )
        });
        found
    }

    pub fn entry(&self, kind: Kind, slug: &str) -> Option<&IndexEntry> {
        self.items()
            .iter()
            .find(|e| e.kind == kind && e.slug == slug)
    }

    /// The selected item's row in the list as shown.
    pub fn selected_row(&self) -> Option<usize> {
        let (kind, slug) = self.selected.as_ref()?;
        self.visible_items()
            .iter()
            .position(|e| e.kind == *kind && e.slug == *slug)
    }

    pub fn selected_entry(&self) -> Option<&IndexEntry> {
        let (kind, slug) = self.selected.as_ref()?;
        self.entry(*kind, slug)
    }

    pub fn footer(&self, now_ms: i64) -> Option<String> {
        let info = self.index.ready()?;
        let mut text = format!(
            "{} · updated {}",
            self.tab.noun(self.visible_items().len()),
            updated_ago(info.fetched_at_ms, now_ms)
        );
        if info.from_cache {
            text.push_str(" · from the saved copy");
        }
        Some(text)
    }
}

pub fn updated_ago(then: i64, now: i64) -> String {
    crate::ui::counting::ages(then, now);
    let mins = (now - then).max(0) / 60_000;
    match mins {
        0 => "just now".into(),
        1 => "a minute ago".into(),
        2..=59 => format!("{mins} minutes ago"),
        60..=119 => "an hour ago".into(),
        120..=1439 => format!("{} hours ago", mins / 60),
        1440..=2879 => "yesterday".into(),
        _ => format!("{} days ago", mins / 1440),
    }
}

/// Installed and signed in, as crewd last said. Nothing is, until crewd has said.
pub fn cli_ready(
    runtime: &crew_core::agent::Runtime,
    runtimes: &[crew_proto::RuntimeInfo],
) -> bool {
    !runtimes.is_empty() && crate::ui::settings::agents::runtime_usable(runtime, runtimes)
}

fn decode<T: serde::de::DeserializeOwned>(
    result: Result<serde_json::Value, String>,
) -> Result<T, String> {
    result.and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
}

impl Workspace {
    /// Text whose changed characters roll, or that shows at once under Reduce Motion.
    pub(crate) fn roll_text(
        &self,
        id: impl Into<SharedString>,
        cur: &str,
        cx: &App,
    ) -> Stateful<Div> {
        let id: SharedString = id.into();
        let prev = if cx.reduce_motion() {
            cur.to_string()
        } else {
            self.rolled
                .borrow_mut()
                .from(&id, cur, crate::ui::common::now_ms())
        };
        crate::ui::common::rolling_text(ElementId::Name(id), &prev, cur)
    }

    pub(crate) fn open_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main(cx, move |ws, window, cx| ws.open_library(window, cx)) {
            return;
        }
        if let Some(lib) = self.library.as_mut() {
            lib.for_channel = None;
        }
        if self.library.is_none() {
            let search = cx
                .new(|cx| InputState::new(window, cx).placeholder("Search agents, skills, teams"));
            let searched = cx.subscribe(&search, |this: &mut Workspace, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    if let Some(lib) = this.library.as_mut() {
                        lib.query = text;
                    }
                    cx.notify();
                }
            });
            self.library = Some(LibraryState {
                tab: Tab::Agents,
                search,
                query: String::new(),
                division: None,
                selected: None,
                index: Load::Idle,
                contents: HashMap::new(),
                added: HashMap::new(),
                add: None,
                skill: None,
                installed: HashMap::new(),
                skill_folders: Vec::new(),
                team_state: teams::TeamState::Idle,
                select_from: None,
                just_added: Default::default(),
                for_channel: None,
                index_task: None,
                item_tasks: HashMap::new(),
                _searched: searched,
            });
        }
        self.load_library(false, cx);
        let folders = self.client.request(Request::LibrarySkillFolders);
        cx.spawn(async move |this, cx| {
            let Ok(folders) = decode::<Vec<crew_proto::SkillFolder>>(folders.await) else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(lib) = this.library.as_mut() {
                    lib.skill_folders = folders;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Adds agents the library just added to the channel it was opened from. A channel with every
    /// agent has them already.
    pub(crate) fn join_library_channel(&mut self, agents: Vec<AgentId>, cx: &mut Context<Self>) {
        let Some(channel) = self.library.as_ref().and_then(|l| l.for_channel) else {
            return;
        };
        if agents.is_empty() || !self.state().channel(channel).is_some_and(|c| c.own_agents) {
            return;
        }
        let answer = self
            .client
            .request(Request::AddChannelAgents { channel, agents });
        cx.spawn(async move |this, cx| {
            if let Ok(all) = decode::<Vec<AgentId>>(answer.await) {
                this.update(cx, |this, cx| this.channel_agents_changed(channel, all, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub(crate) fn close_library(&mut self, cx: &mut Context<Self>) {
        self.library = None;
        cx.notify();
    }

    pub(crate) fn load_library(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        if !matches!(lib.index, Load::Ready(_)) {
            lib.index = Load::Loading;
        }
        let answer = self.client.request(Request::LibraryIndex { refresh });
        lib.index_task = Some(cx.spawn(async move |this, cx| {
            let result: Result<LibraryIndexInfo, String> = decode(answer.await);
            this.update(cx, |this, cx| this.library_loaded(result, cx))
                .ok();
        }));
        cx.notify();
    }

    fn library_loaded(&mut self, result: Result<LibraryIndexInfo, String>, cx: &mut Context<Self>) {
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        lib.index_task = None;
        lib.index = match result {
            Ok(info) => Load::Ready(info),
            Err(e) => match std::mem::replace(&mut lib.index, Load::Idle) {
                // A refresh that fails keeps what was shown.
                Load::Ready(info) => Load::Ready(LibraryIndexInfo {
                    from_cache: true,
                    ..info
                }),
                _ => Load::Failed(e),
            },
        };
        self.resolve_added(cx);
        self.load_library_updates(cx);
        cx.notify();
    }

    /// Which library agents the crew has: added from that slug, else one with its name.
    pub(crate) fn resolve_added(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.library.as_ref() else {
            return;
        };
        let agents: Vec<String> = lib
            .items()
            .iter()
            .filter(|e| e.kind == Kind::Agent)
            .map(|e| e.slug.clone())
            .collect();
        if agents.is_empty() {
            return;
        }
        let answer = self.client.request(Request::ResolveTeam { agents });
        cx.spawn(async move |this, cx| {
            let Ok(members) = decode::<Vec<TeamMember>>(answer.await) else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(lib) = this.library.as_mut() {
                    lib.added = members
                        .into_iter()
                        .filter_map(|m| Some((m.slug, m.agent?)))
                        .collect();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn library_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if let Some(lib) = self.library.as_mut()
            && lib.tab != tab
        {
            lib.tab = tab;
            lib.division = None;
            cx.notify();
        }
    }

    pub(crate) fn library_division(&mut self, division: Option<String>, cx: &mut Context<Self>) {
        if let Some(lib) = self.library.as_mut() {
            lib.division = division;
            cx.notify();
        }
    }

    pub(crate) fn clear_library_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(lib) = self.library.as_mut() {
            lib.query.clear();
            lib.search
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.notify();
        }
    }

    pub(crate) fn select_library_item(
        &mut self,
        kind: Kind,
        slug: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        lib.select_from = lib.selected_row();
        lib.selected = Some((kind, slug.clone()));
        lib.team_state = teams::TeamState::Idle;
        self.ensure_add_form(window, cx);
        self.ensure_skill_form();
        self.load_library_item(kind, slug, false, cx);
        cx.notify();
    }

    /// The teams the new channel dialog offers: Crew's own, then the ones added.
    pub(crate) fn load_team_templates(&mut self, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::TeamTemplates);
        cx.spawn(async move |this, cx| {
            let Ok(templates) = decode::<Vec<crew_proto::TeamTemplateInfo>>(answer.await) else {
                return;
            };
            this.update(cx, |this, cx| {
                this.team_templates = templates;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn deselect_library_item(&mut self, cx: &mut Context<Self>) {
        if let Some(lib) = self.library.as_mut() {
            lib.selected = None;
            cx.notify();
        }
    }

    pub(crate) fn load_library_item(
        &mut self,
        kind: Kind,
        slug: String,
        again: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        let key = (kind, slug.clone());
        let have = lib
            .contents
            .get(&key)
            .is_some_and(|l| matches!(l, Load::Ready(_) | Load::Loading));
        if have && !again {
            return;
        }
        lib.contents.insert(key.clone(), Load::Loading);
        let answer = self.client.request(Request::LibraryItem { kind, slug });
        let task_key = key.clone();
        lib.item_tasks.insert(
            task_key,
            cx.spawn(async move |this, cx| {
                let result: Result<LibraryContents, String> = decode(answer.await);
                this.update(cx, |this, cx| {
                    if let Some(lib) = this.library.as_mut() {
                        lib.item_tasks.remove(&key);
                        lib.contents.insert(
                            key,
                            match result {
                                Ok(c) => Load::Ready(c),
                                Err(e) => Load::Failed(e),
                            },
                        );
                    }
                    cx.notify();
                })
                .ok();
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::updated_ago;

    #[test]
    fn updated_reads_in_words() {
        let min = 60_000;
        assert_eq!(updated_ago(0, 30_000), "just now");
        assert_eq!(updated_ago(0, 5 * min), "5 minutes ago");
        assert_eq!(updated_ago(0, 2 * 60 * min), "2 hours ago");
        assert_eq!(updated_ago(0, 3 * 1440 * min), "3 days ago");
    }
}
