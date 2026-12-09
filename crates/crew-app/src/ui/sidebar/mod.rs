//! The sidebar, in one of two forms you switch between. Projects: a
//! filter bar, the projects grouped into Pinned, Active and Other
//! projects with their channels and terminal sessions, then the agents.
//! Threads: every project's threads in one list (see [`threads`]). Rows
//! sit in virtual lists, so many projects and threads stay smooth.

mod filter;
mod footer;
pub(crate) mod project_card;
mod project_popover;
mod projects;
mod summaries;
mod switcher;
mod thread_popover;
pub(crate) mod threads;

use std::collections::HashMap;
use std::path::Path;

use crew_core::ids::{ChannelId, ProjectId};
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::{dot, now_ms, status_word, with_font_probe};
use super::palette::{highlighted, match_range};

use super::workspace::Workspace;
use crate::model::ThreadStatus;
use crate::prefs::{SidebarMode, SidebarPrefs};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
pub(crate) use filter::bindings;
pub(crate) use filter::{Hit, filter_hits};
use projects::{ProjectInfo, ProjectLook, duplicate_hints, group_projects, sort_projects};

/// The pin before "Pinned", from the board.
const PIN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"><path d="M6 1.5h4l-.5 4.5 2.5 2.5H4L6.5 6z"/><path d="M8 8.5v6" stroke-linecap="round"/></svg>"#;

/// What a channel row shows on its right: a status, unread messages or
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelBadge {
    Status(ThreadStatus),
    Unread(usize),
    None,
}

impl ChannelBadge {
    pub fn label(&self) -> String {
        match self {
            Self::Status(status) => status_word(*status).0.to_string(),
            Self::Unread(n) => format!("{n} unread"),
            Self::None => String::new(),
        }
    }
}

/// A group heading in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Heading {
    Pinned,
    Active,
    /// Filter results: "Projects · {n}".
    Projects(usize),
    /// Filter results: "Channels · {n}".
    Channels(usize),
}

impl Heading {
    fn text(self) -> String {
        match self {
            Self::Pinned => "Pinned".into(),
            Self::Active => "Active".into(),
            Self::Projects(n) => format!("Projects · {n}"),
            Self::Channels(n) => format!("Channels · {n}"),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Active => "active",
            Self::Projects(_) => "projects",
            Self::Channels(_) => "channels",
        }
    }
}

/// One row of the sidebar's list.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Row {
    Heading(Heading),
    Project(ProjectLook),
    /// "Other projects · {n}", open or closed.
    Other {
        count: usize,
        open: bool,
    },
    /// A channel the filter found, with its result number.
    ChannelHit {
        channel: ChannelId,
        hit: usize,
    },
    NoMatches,
}

/// What the rows depend on: they are built again only when it changes.
#[derive(Debug, Clone, PartialEq)]
struct SidebarKey {
    revision: u64,
    channel: Option<ChannelId>,
    query: String,
    prefs: SidebarPrefs,
    other_open: bool,
    /// Projects go quiet as time passes.
    minute: i64,
}

/// What grouping needs to know about `project`.
fn project_info(
    project: &crew_core::store::StoredProject,
    facts: Option<&crate::model::ProjectFacts>,
) -> ProjectInfo {
    ProjectInfo {
        id: project.id,
        name: project.name.clone(),
        pinned: project.pinned_at.is_some(),
        live: facts.is_some_and(|f| f.status != ThreadStatus::Idle),
        activity: facts.and_then(|f| f.activity),
        created_at: project.created_at,
    }
}

/// The sidebar's own state, kept in memory except the filter menu's
/// choices, which live in the app prefs.
pub(super) struct Sidebar {
    pub(super) filter: Entity<InputState>,
    /// What the filter field holds.
    pub(super) query: String,
    /// The highlighted filter result.
    pub(super) selected: usize,
    pub(super) menu_open: bool,
    /// Where the press that closed the menu was, so the button under it
    /// doesn't open it again.
    pub(super) menu_closed_at: Option<Point<Pixels>>,
    pub(super) menu_focus: FocusHandle,
    pub(super) prefs: SidebarPrefs,
    /// Writing the prefs.
    prefs_task: Option<Task<()>>,
    /// Other projects are listed.
    pub(super) other_open: bool,
    pub(super) list: ListState,
    pub(super) rows: Vec<Row>,
    /// The filter results, in list order.
    pub(super) hits: Vec<Hit>,
    /// Hints for projects whose names clash.
    pub(super) hints: HashMap<ProjectId, String>,
    /// What each project's card shows, built with the rows.
    pub(super) cards: HashMap<ProjectId, project_card::ProjectCard>,
    /// Each project's badge, as the threads sidebar gives it.
    pub(super) badges: HashMap<ProjectId, threads::Badge>,
    /// The card whose popover shows, and its row.
    pub(super) hovered_project: Option<(ProjectId, usize)>,
    /// The pointer is on the project popover.
    pub(super) project_popover_hovered: bool,
    /// Closes the project popover a moment after the pointer leaves.
    pub(super) project_linger: Option<Task<()>>,
    /// crewd's light overview of each project hovered, for its popover.
    pub(super) peeks: HashMap<ProjectId, crew_proto::ProjectOverview>,
    /// Asking crewd for the hovered project's overview.
    pub(super) peek_task: Option<Task<()>>,
    /// What the rows were last built from.
    built: Option<SidebarKey>,
    /// The open channel the list last made visible.
    revealed: Option<ChannelId>,
    /// The list scrolls to the open channel once its rows are built.
    scroll_pending: bool,
    /// The form shown when last drawn.
    mode: Option<SidebarMode>,
    /// The pointer is on the switch: its tip shows.
    pub(super) switch_hovered: bool,
    /// The Threads form.
    pub(crate) threads: threads::ThreadsSidebar,
    /// The time grouping uses in place of now, as tests set it.
    #[cfg(test)]
    pub(super) now: Option<i64>,
    _filter_events: Subscription,
}

impl Sidebar {
    pub(super) fn new(crew_home: &Path, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter projects"));
        let events = cx.subscribe_in(&filter, window, Workspace::filter_changed);
        Self {
            filter,
            query: String::new(),
            selected: 0,
            menu_open: false,
            menu_closed_at: None,
            menu_focus: cx.focus_handle(),
            prefs: SidebarPrefs::load(crew_home),
            prefs_task: None,
            other_open: false,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            rows: Vec::new(),
            hits: Vec::new(),
            hints: HashMap::new(),
            cards: HashMap::new(),
            badges: HashMap::new(),
            hovered_project: None,
            project_popover_hovered: false,
            project_linger: None,
            peeks: HashMap::new(),
            peek_task: None,
            built: None,
            revealed: None,
            scroll_pending: false,
            mode: None,
            switch_hovered: false,
            threads: threads::ThreadsSidebar::new(window, cx),
            #[cfg(test)]
            now: None,
            _filter_events: events,
        }
    }
}

impl Workspace {
    /// Builds the rows of the form shown. Switching forms shows the open
    /// thread or channel in the new one.
    pub(super) fn refresh_sidebars(&mut self, cx: &mut Context<Self>) {
        let mode = threads::sidebar_mode(cx);
        if self.sidebar.mode.replace(mode) != Some(mode) {
            self.sidebar.menu_open = false;
            self.sidebar.threads.switcher.open = false;
            self.sidebar.threads.hovered = None;
            self.sidebar.revealed = None;
            self.sidebar.built = None;
            self.sidebar.threads.shown_again();
        }
        match mode {
            SidebarMode::Projects => self.refresh_sidebar(),
            SidebarMode::Threads => {
                self.refresh_threads_sidebar();
                self.sync_thread_summaries(cx);
            }
        }
    }

    /// Builds the list's rows from what is known, keeping the scroll
    /// position when they change.
    pub(super) fn refresh_sidebar(&mut self) {
        let now = self.sidebar_now();
        self.reveal_open_channel(now);
        let key = SidebarKey {
            revision: self.state().revision(),
            channel: self.nav.channel,
            query: self.sidebar.query.clone(),
            prefs: self.sidebar.prefs,
            other_open: self.sidebar.other_open,
            minute: now / 60_000,
        };
        if self.sidebar.built.as_ref() == Some(&key) {
            return;
        }
        let (rows, hits) = self.sidebar_rows(now);
        let state = self.state();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let named: Vec<(ProjectId, &str, &Path)> = state
            .projects()
            .into_iter()
            .map(|p| (p.id, p.name.as_str(), p.root.as_path()))
            .collect();
        let hints = duplicate_hints(&named, home.as_deref());
        let badges = threads::badges(
            &named
                .iter()
                .map(|(id, name, _)| (*id, *name))
                .collect::<Vec<_>>(),
        );
        let facts = state.thread_facts();
        let cards = named
            .iter()
            .filter_map(|(id, _, _)| {
                project_card::project_card(state, &facts, *id, home.as_deref()).map(|c| (*id, c))
            })
            .collect();
        let sidebar = &mut self.sidebar;
        sidebar.built = Some(key);
        sidebar.hints = hints;
        sidebar.cards = cards;
        sidebar.badges = badges;
        sidebar.hits = hits;
        if sidebar
            .hovered_project
            .is_some_and(|(p, _)| !sidebar.cards.contains_key(&p))
        {
            self.close_project_popover();
        }
        let sidebar = &mut self.sidebar;
        if sidebar.selected >= sidebar.hits.len() {
            sidebar.selected = 0;
        }
        if rows != sidebar.rows {
            let top = sidebar.list.logical_scroll_top();
            sidebar.list.reset(rows.len());
            sidebar.list.scroll_to(ListOffset {
                item_ix: top.item_ix.min(rows.len().saturating_sub(1)),
                offset_in_item: top.offset_in_item,
            });
            sidebar.rows = rows;
        }
        if std::mem::take(&mut self.sidebar.scroll_pending) {
            self.scroll_to_open_channel();
        }
    }

    /// Scrolls the list so the open channel's project shows.
    fn scroll_to_open_channel(&mut self) {
        let Some(channel) = self.nav.channel else {
            return;
        };
        let project = self.state().channel(channel).map(|c| c.project);
        let rows = &self.sidebar.rows;
        let row = rows
            .iter()
            .position(|r| matches!(r, Row::Project(look) if Some(look.project) == project));
        if let Some(row) = row {
            self.sidebar.list.scroll_to_reveal_item(row);
        }
    }

    /// Now, or the time a test set.
    fn sidebar_now(&self) -> i64 {
        #[cfg(test)]
        if let Some(now) = self.sidebar.now {
            return now;
        }
        now_ms()
    }

    /// A channel just opened shows in the list: Other projects opens if
    /// its project is there. Shown by Show or not, its
    /// project stays listed (see [`group_projects`]).
    fn reveal_open_channel(&mut self, now: i64) {
        if self.nav.channel == self.sidebar.revealed {
            return;
        }
        self.sidebar.revealed = self.nav.channel;
        self.sidebar.scroll_pending = self.nav.channel.is_some();
        let state = self.state();
        let Some(project) = self
            .nav
            .channel
            .and_then(|c| state.channel(c))
            .and_then(|c| state.project(c.project))
        else {
            return;
        };
        let id = project.id;
        let facts = state.project_facts().get(&id).copied();
        let info = project_info(project, facts.as_ref());
        let in_other = !info.pinned && !info.is_active(now);
        if in_other {
            self.sidebar.other_open = true;
        }
    }

    /// The rows to show, and the filter results among them.
    fn sidebar_rows(&self, now: i64) -> (Vec<Row>, Vec<Hit>) {
        let state = self.state();
        let facts = state.project_facts();
        let infos: Vec<ProjectInfo> = state
            .projects()
            .into_iter()
            .map(|p| project_info(p, facts.get(&p.id)))
            .collect();
        let prefs = self.sidebar.prefs;
        let mut rows = Vec::new();
        let query = self.sidebar.query.trim();
        if !query.is_empty() {
            let mut sorted = infos;
            sort_projects(&mut sorted, prefs.sort);
            let names: Vec<(ProjectId, &str)> =
                sorted.iter().map(|p| (p.id, p.name.as_str())).collect();
            let channels: Vec<(ChannelId, &str)> = sorted
                .iter()
                .flat_map(|p| state.channels(p.id))
                .map(|c| (c.id, c.name.as_str()))
                .collect();
            let (projects, channels) = filter_hits(query, &names, &channels);
            let mut hits = Vec::new();
            if projects.is_empty() && channels.is_empty() {
                rows.push(Row::NoMatches);
            }
            if !projects.is_empty() {
                rows.push(Row::Heading(Heading::Projects(projects.len())));
                for project in projects {
                    let hit = hits.len();
                    hits.push(Hit::Project(project));
                    self.push_project(&mut rows, project, Some(hit));
                }
            }
            if !channels.is_empty() {
                rows.push(Row::Heading(Heading::Channels(channels.len())));
                for channel in channels {
                    let hit = hits.len();
                    hits.push(Hit::Channel(channel));
                    rows.push(Row::ChannelHit { channel, hit });
                }
            }
            return (rows, hits);
        }
        let keep = self
            .nav
            .channel
            .and_then(|c| state.channel(c))
            .map(|c| c.project);
        let groups = group_projects(infos, prefs.show, prefs.sort, now, keep);
        if !groups.pinned.is_empty() {
            rows.push(Row::Heading(Heading::Pinned));
            for project in groups.pinned {
                self.push_project(&mut rows, project, None);
            }
        }
        if !groups.active.is_empty() {
            rows.push(Row::Heading(Heading::Active));
            for project in groups.active {
                self.push_project(&mut rows, project, None);
            }
        }
        if !groups.other.is_empty() {
            let open = self.sidebar.other_open;
            rows.push(Row::Other {
                count: groups.other.len(),
                open,
            });
            if open {
                for project in groups.other {
                    self.push_project(&mut rows, project, None);
                }
            }
        }
        (rows, Vec::new())
    }

    /// A project's card, the filter result it is if any.
    fn push_project(&self, rows: &mut Vec<Row>, project: ProjectId, hit: Option<usize>) {
        rows.push(Row::Project(ProjectLook { project, hit }));
    }

    /// The sidebar in the form chosen.
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        match threads::sidebar_mode(cx) {
            SidebarMode::Projects => self.render_projects_sidebar(cx).into_any_element(),
            SidebarMode::Threads => self.render_threads_sidebar(cx).into_any_element(),
        }
    }

    fn render_projects_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let filtering = !self.sidebar.query.trim().is_empty();
        div()
            .id("sidebar")
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(self.sidebar_width())
            .h_full()
            .border_r_1()
            .border_color(color("border-100"))
            .child(self.render_sidebar_bar(cx))
            .child(self.render_scheduled_row(cx))
            .child(
                div()
                    .id("sidebar-list")
                    .flex_1()
                    .min_h_0()
                    .when(self.sidebar.menu_open, |list| list.opacity(0.4))
                    .child(
                        list(
                            self.sidebar.list.clone(),
                            cx.processor(|this, ix, _, cx| this.render_sidebar_row(ix, cx)),
                        )
                        .size_full(),
                    )
                    .test_support(),
            )
            .when(filtering, |sidebar| sidebar.child(filter::render_hints()))
            .child(self.render_sidebar_footer(cx))
            .when(self.sidebar.menu_open, |sidebar| {
                sidebar.child(deferred(self.render_filter_menu(false, cx)).with_priority(1))
            })
            .when(self.sidebar.switch_hovered, |sidebar| {
                sidebar.child(filter::switch_tip("Show threads"))
            })
            .children(
                self.sidebar
                    .hovered_project
                    .filter(|_| !self.sidebar.menu_open)
                    .and_then(|(project, ix)| self.render_project_popover(project, ix, cx)),
            )
            .test_support()
    }

    fn render_sidebar_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.sidebar.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let el = match row {
            Row::Heading(heading) => render_heading(heading).into_any_element(),
            Row::Project(look) => self.render_project(look, ix, cx),
            Row::Other { count, open } => render_other(count, open, cx).into_any_element(),
            Row::ChannelHit { channel, hit } => self.render_channel_hit(channel, hit, cx),
            Row::NoMatches => div()
                .id("sidebar-no-matches")
                .px(ui_px(8.))
                .py(scale::row(6.))
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .aria_label("No projects or channels match.")
                .child("No projects or channels match.")
                .test_support()
                .into_any_element(),
        };
        div()
            .px(ui_px(8.))
            .pb(ui_px(1.))
            .child(el)
            .into_any_element()
    }

    fn render_channel_hit(
        &self,
        channel: ChannelId,
        hit: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state();
        let Some(stored) = state.channel(channel) else {
            return div().into_any_element();
        };
        let project = state
            .project(stored.project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let name = stored.name.clone();
        let range = match_range(&name, self.sidebar.query.trim());
        let selected = hit == self.sidebar.selected;
        let badge = self.channel_badge(channel);
        sidebar_row(format!("channel-hit-{channel}"))
            .gap(ui_px(8.))
            .when(selected, |row| row.bg(color("surface-300")))
            .text_color(color("text-secondary"))
            .aria_label(format!("#{name} in {project}"))
            .aria_selected(selected)
            .child(
                div()
                    .flex_none()
                    .font_family(code_family())
                    .text_size(scale::mono(13.))
                    .text_color(color("text-gutter"))
                    .child("#"),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(color("text-primary"))
                    .child(highlighted(&name, range)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .child(format!("in {project}")),
            )
            .child(render_badge(
                format!("channel-hit-status-{channel}"),
                &badge,
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_channel(channel, window, cx);
            }))
            .test_support()
            .into_any_element()
    }

    /// The badge of `channel`'s row: urgent states first, then unread
    /// messages. The open channel has none unread.
    pub(super) fn channel_badge(&self, channel: ChannelId) -> ChannelBadge {
        let state = self.state();
        match state.channel_status(channel) {
            ThreadStatus::Idle | ThreadStatus::Queued => {}
            status => return ChannelBadge::Status(status),
        }
        if self.nav.channel == Some(channel) {
            return ChannelBadge::None;
        }
        let since = self.nav.viewed.get(&channel).copied().unwrap_or(0);
        match state.unread(channel, since) {
            0 => ChannelBadge::None,
            n => ChannelBadge::Unread(n),
        }
    }

    /// Opens or closes Other projects.
    fn toggle_other(&mut self, cx: &mut Context<Self>) {
        self.sidebar.other_open = !self.sidebar.other_open;
        cx.notify();
    }

    /// Saves the filter menu's choices, off the UI thread, after any
    /// write still pending.
    pub(super) fn save_sidebar_prefs(&mut self, cx: &mut Context<Self>) {
        let prefs = self.sidebar.prefs;
        let home = self.conn.crew_home.clone();
        let pending = self.sidebar.prefs_task.take();
        self.sidebar.prefs_task = Some(cx.background_executor().spawn(async move {
            if let Some(pending) = pending {
                pending.await;
            }
            if let Err(e) = prefs.save(&home) {
                eprintln!("crew: couldn't save the sidebar choices: {e}");
            }
        }));
    }
}

/// "Pinned", "Active", "Projects · 3" or "Channels · 1".
fn render_heading(heading: Heading) -> impl IntoElement {
    let text = heading.text();
    div()
        .id(SharedString::from(format!(
            "sidebar-group-{}",
            heading.key()
        )))
        .flex()
        .items_center()
        .gap(ui_px(6.))
        .h(scale::row(24.))
        .mt(scale::row(6.))
        .px(ui_px(8.))
        .text_size(scale::text(12.))
        .font_weight(weight(FontWeight::MEDIUM))
        .text_color(color("text-tertiary"))
        .aria_label(text.clone())
        .when(heading == Heading::Pinned, |h| {
            h.child(
                Icon::default()
                    .data(PIN_SVG)
                    .size(ui_px(11.))
                    .text_color(color("text-tertiary")),
            )
        })
        .child(text)
        .test_support()
}

/// "Other projects · {n}", which opens and closes the rest.
fn render_other(count: usize, open: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    let text = format!("Other projects · {count}");
    sidebar_row("sidebar-other".into())
        .mt(scale::row(6.))
        .gap(ui_px(8.))
        .aria_label(text.clone())
        .aria_expanded(open)
        .child(
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(ui_px(12.))
            .text_color(color("text-tertiary")),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(scale::text(12.))
                .font_weight(weight(FontWeight::MEDIUM))
                .text_color(color("text-tertiary"))
                .child(text),
        )
        .on_click(cx.listener(|this, _, _, cx| this.toggle_other(cx)))
        .test_support()
}

/// A project's row as the appearance preview draws it: a chevron, open
/// or closed, and its name.
pub(super) fn project_row(id: String, name: String, open: bool) -> Stateful<Div> {
    sidebar_row(id)
        .gap(ui_px(8.))
        .text_color(color("text-primary"))
        .aria_label(name.clone())
        .child(
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(ui_px(12.))
            .text_color(color("text-secondary")),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(weight(FontWeight::MEDIUM))
                .child(name),
        )
}

/// A channel's row under its project: `#` and its name, brighter when
/// `strong` (open, or with unread messages). Tests read the name's text
/// size under `probe`.
pub(super) fn channel_row(
    id: String,
    name: String,
    strong: bool,
    selected: bool,
    probe: String,
) -> Stateful<Div> {
    sidebar_row(id)
        .pl(ui_px(28.))
        .gap(ui_px(8.))
        .when(selected, |row| row.bg(color("surface-300")))
        .text_color(color(if strong {
            "text-primary"
        } else {
            "text-secondary"
        }))
        .aria_label(format!("#{name}"))
        .aria_selected(selected)
        .child(
            div()
                .flex_none()
                .font_family(code_family())
                .text_size(scale::mono(13.))
                .text_color(color(if selected {
                    "text-secondary"
                } else {
                    "text-gutter"
                }))
                .child("#"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(strong, |name| name.font_weight(weight(FontWeight::MEDIUM)))
                .child(name)
                .map(|label| with_font_probe(label, || probe)),
        )
}

/// A 28 px sidebar row.
fn sidebar_row(id: String) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .h(scale::row(28.))
        .px(ui_px(8.))
        .rounded(ui_px(6.))
        .cursor_pointer()
        .whitespace_nowrap()
        .hover(|row| row.bg(color("surface-200")))
}

/// A dot for urgent states only: queued runs get none.
fn status_dot(status: ThreadStatus) -> Option<Div> {
    match status {
        ThreadStatus::Idle | ThreadStatus::Queued => None,
        status => Some(dot(status_word(status).1)),
    }
}

/// A status dot or an unread count, labelled for tests under `id`.
fn render_badge(id: String, badge: &ChannelBadge) -> impl IntoElement {
    let el = div()
        .id(SharedString::from(id))
        .flex_none()
        .aria_label(badge.label());
    match badge {
        ChannelBadge::Status(status) => el.when_some(status_dot(*status), |el, dot| el.child(dot)),
        ChannelBadge::Unread(n) => el
            .px(ui_px(6.))
            .rounded_full()
            .bg(color("surface-300"))
            .text_size(scale::text(11.))
            .font_weight(weight(FontWeight::MEDIUM))
            .text_color(color("text-primary"))
            .child(n.to_string()),
        ChannelBadge::None => el,
    }
    .test_support()
}
