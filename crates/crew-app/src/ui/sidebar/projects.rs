//! The projects part of the sidebar: how projects are grouped and
//! ordered, the hint that tells same-named projects apart, a project's
//! row and its menu.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Component, Path};

use crew_core::ids::ProjectId;
use crew_proto::Request;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::common::{now_ms, provider_icon, with_font_probe};
use super::super::palette::highlighted;
use super::super::workspace::{Place, Workspace};
use super::sidebar_row;
use crate::prefs::{ShowProjects, SortProjects};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

/// A project with activity this recent counts as active.
pub(crate) const ACTIVE_WITHIN_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// What grouping needs to know about a project.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProjectInfo {
    pub(crate) id: ProjectId,
    pub(crate) name: String,
    pub(crate) pinned: bool,
    /// A run works or waits for a slot, or something needs you.
    pub(crate) live: bool,
    /// When something last happened in one of its threads, in Unix ms.
    pub(crate) activity: Option<i64>,
    /// When it was added, for ordering projects without activity.
    pub(crate) created_at: i64,
}

impl ProjectInfo {
    /// Live, or a thread did something in the last 7 days.
    pub(crate) fn is_active(&self, now: i64) -> bool {
        self.live || self.activity.is_some_and(|at| now - at <= ACTIVE_WITHIN_MS)
    }
}

/// The sidebar's project groups, each in the chosen order.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Groups {
    pub(crate) pinned: Vec<ProjectId>,
    pub(crate) active: Vec<ProjectId>,
    pub(crate) other: Vec<ProjectId>,
}

/// Puts each project in Pinned, Active (live, or thread activity in
/// the last 7 days) or the rest, ordered by `sort`, and keeps only what
/// `show` asks for, except `keep` (the open channel's project), which
/// always stays so the selection shows.
pub(crate) fn group_projects(
    mut projects: Vec<ProjectInfo>,
    show: ShowProjects,
    sort: SortProjects,
    now: i64,
    keep: Option<ProjectId>,
) -> Groups {
    sort_projects(&mut projects, sort);
    let mut groups = Groups::default();
    for p in projects {
        let active = p.is_active(now);
        let shown = keep == Some(p.id)
            || match show {
                ShowProjects::All => true,
                ShowProjects::Active => p.pinned || active,
                ShowProjects::Pinned => p.pinned,
            };
        if !shown {
            continue;
        }
        if p.pinned {
            groups.pinned.push(p.id);
        } else if active {
            groups.active.push(p.id);
        } else {
            groups.other.push(p.id);
        }
    }
    groups
}

/// Most recent activity first, or by name; ties by name.
pub(crate) fn sort_projects(projects: &mut [ProjectInfo], sort: SortProjects) {
    let name = |p: &ProjectInfo| (p.name.to_lowercase(), p.id.0);
    match sort {
        SortProjects::Recent => {
            let at = |p: &ProjectInfo| p.activity.unwrap_or(p.created_at);
            projects.sort_by(|a, b| at(b).cmp(&at(a)).then(name(a).cmp(&name(b))));
        }
        SortProjects::Name => projects.sort_by_key(name),
    }
}

/// Whole paths up to this many characters show whole.
const HINT_SHORT: usize = 24;

/// For projects whose names clash (ignoring case), the end of the folder
/// each one sits in that tells them apart, with `~` for `home` and other
/// paths as they are: "~/code/a", "…/e2e3/shop". Short paths show whole;
/// longer ones keep only the shortest end that differs, "…/" marking the
/// cut. Projects in the same
/// folder use their own path. Names that don't clash get no hint.
pub(crate) fn duplicate_hints(
    projects: &[(ProjectId, &str, &Path)],
    home: Option<&Path>,
) -> HashMap<ProjectId, String> {
    let mut by_name: HashMap<String, Vec<(ProjectId, &Path)>> = HashMap::new();
    for (id, name, root) in projects {
        by_name
            .entry(name.to_lowercase())
            .or_default()
            .push((*id, root));
    }
    let mut hints = HashMap::new();
    for clash in by_name.into_values().filter(|c| c.len() > 1) {
        let parents: Vec<&Path> = clash
            .iter()
            .map(|(_, root)| root.parent().unwrap_or(root))
            .collect();
        let shared = parents.windows(2).all(|w| w[0] == w[1]);
        let parts: Vec<(Vec<OsString>, bool)> = clash
            .iter()
            .zip(&parents)
            .map(|((_, root), parent)| path_parts(if shared { root } else { parent }, home))
            .collect();
        let longest = parts.iter().map(|(p, _)| p.len()).max().unwrap_or(0);
        let shortest = (1..=longest)
            .find(|k| distinct(&hint_texts(&parts, *k)))
            .unwrap_or(longest);
        // Short whole paths show whole, as the board's "~/code/a".
        let whole = hint_texts(&parts, longest)
            .iter()
            .all(|t| t.chars().count() <= HINT_SHORT);
        let keep = if whole { longest } else { shortest };
        for ((id, _), hint) in clash.iter().zip(hint_texts(&parts, keep)) {
            hints.insert(*id, hint);
        }
    }
    hints
}

/// The last `keep` folders of each path, "…/" marking a cut.
fn hint_texts(parts: &[(Vec<OsString>, bool)], keep: usize) -> Vec<String> {
    parts
        .iter()
        .map(|(p, absolute)| {
            let from = p.len().saturating_sub(keep);
            let joined = p[from..]
                .iter()
                .map(|s| s.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if from > 0 {
                format!("…/{joined}")
            } else if *absolute {
                format!("/{joined}")
            } else {
                joined
            }
        })
        .collect()
}

fn distinct(texts: &[String]) -> bool {
    let mut seen: Vec<&String> = texts.iter().collect();
    seen.sort();
    seen.dedup();
    seen.len() == texts.len()
}

/// `root`'s folder names, with the home folder as one `~`, and whether
/// the path starts at `/`.
fn path_parts(root: &Path, home: Option<&Path>) -> (Vec<OsString>, bool) {
    if let Some(rest) = home.and_then(|h| root.strip_prefix(h).ok()) {
        let mut parts = vec![OsString::from("~")];
        parts.extend(names(rest));
        return (parts, false);
    }
    (names(root), root.has_root())
}

fn names(path: &Path) -> Vec<OsString> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_os_string()),
            _ => None,
        })
        .collect()
}

/// How a project row is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ProjectLook {
    pub(crate) project: ProjectId,
    /// The filter result it is, if the filter is on.
    pub(crate) hit: Option<usize>,
}

impl Workspace {
    /// "Scheduled" above Pinned: a green count of jobs that found
    /// something you haven't read, or an amber one of jobs waiting on
    /// you, which wins. It opens the Scheduled page.
    pub(super) fn render_scheduled_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (found, waiting) = self.scheduled_counts();
        let jobs = |n: usize| if n == 1 { "job" } else { "jobs" };
        let count = if waiting > 0 {
            Some((
                waiting,
                format!("{waiting} {} waiting on you", jobs(waiting)),
                "warning-subtle",
                "warning",
            ))
        } else if found > 0 {
            Some((
                found,
                format!("{found} {} found something", jobs(found)),
                "success-subtle",
                "success",
            ))
        } else {
            None
        };
        let selected = self.scheduled.is_some();
        div().px(ui_px(8.)).pb(ui_px(4.)).child(
            sidebar_row("sidebar-scheduled".into())
                .gap(ui_px(8.))
                .when(selected, |row| row.bg(color("surface-300")))
                .text_color(color("text-primary"))
                .aria_label("Scheduled")
                .aria_selected(selected)
                .child(
                    Icon::default()
                        .data(super::super::scheduled_view::CLOCK_SVG)
                        .size(ui_px(13.)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(count.is_some() || selected, |name| {
                            name.font_weight(weight(FontWeight::MEDIUM))
                        })
                        .child("Scheduled"),
                )
                .child(match count {
                    Some((n, label, bg, token)) => {
                        super::super::scheduled_view::count_pill(n.to_string(), bg, token)
                            .id("sidebar-scheduled-count")
                            .aria_label(label)
                            .test_support()
                            .into_any_element()
                    }
                    None => div()
                        .id("sidebar-scheduled-count")
                        .flex_none()
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .aria_label("Nothing new")
                        .child("Nothing new")
                        .test_support()
                        .into_any_element(),
                })
                .on_click(cx.listener(|this, _, window, cx| this.show_scheduled(window, cx)))
                .test_support(),
        )
    }

    /// The project the open page, channel, thread or terminal session
    /// belongs to.
    pub(super) fn open_project(&self) -> Option<ProjectId> {
        let state = self.state();
        if self.page.is_some() {
            return self.page_project();
        }
        if let Some(session) = self.terminal.as_ref() {
            return state.terminal_session(&session.session).map(|s| s.project);
        }
        self.nav
            .channel
            .and_then(|c| state.channel(c))
            .map(|c| c.project)
    }

    /// A project's card, built like a thread row: its badge, folder and
    /// what is live; its name; its branch, counts and runtimes. It opens
    /// the project's overview.
    pub(super) fn render_project(
        &self,
        look: ProjectLook,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state();
        let (Some(project), Some(card)) = (
            state.project(look.project),
            self.sidebar.cards.get(&look.project),
        ) else {
            return div().into_any_element();
        };
        let id = look.project;
        let name = project.name.clone();
        let query = self.sidebar.query.trim().to_string();
        let range = super::super::palette::match_range(&name, &query);
        let matched = range.clone().map(|r| format!("Matches “{}”", &name[r]));
        let hint = self.sidebar.hints.get(&id).cloned();
        let selected = self.open_project() == Some(id)
            || look.hit.is_some_and(|hit| hit == self.sidebar.selected);
        let live = live_words(card.needs_you, card.working);
        // Messages you haven't seen, the open channel's left out.
        let unread: usize = state
            .channels(id)
            .into_iter()
            .filter(|c| self.nav.channel != Some(c.id))
            .map(|c| {
                let since = self.nav.viewed.get(&c.id).copied().unwrap_or(0);
                state.unread(c.id, since)
            })
            .sum();
        let ago = (live.is_none())
            .then_some(card.last)
            .flatten()
            .map(|last| super::super::common::ago(last, now_ms()));
        let counts = card_counts(card.channels, card.threads, card.terminals);
        let status = live.clone().unwrap_or_else(|| match unread {
            0 => "idle".into(),
            n => format!("{n} unread"),
        });
        let description = format!("{status} · {} · {counts}", card.folder);
        let small = |el: Div| {
            el.flex()
                .items_center()
                .gap(ui_px(6.))
                .min_w_0()
                .text_size(scale::text(11.))
                .line_height(scale::line(16.))
                .text_color(color("text-tertiary"))
                .whitespace_nowrap()
        };
        let this = cx.entity().downgrade();
        let pinned = project.pinned_at.is_some();
        let first = state.channels(id).first().map(|c| c.name.clone());
        div()
            .id(SharedString::from(format!("project-{id}")))
            .flex()
            .flex_col()
            .gap(scale::row(2.))
            .px(ui_px(10.))
            .py(scale::row(8.))
            .rounded(ui_px(6.))
            .cursor_pointer()
            .when(selected, |row| row.bg(color("surface-300")))
            .when(!selected, |row| {
                row.hover(|row| row.bg(color("surface-100")))
            })
            .aria_label(name.clone())
            .aria_description(description)
            .aria_selected(selected)
            .child(
                small(div())
                    .children(
                        self.sidebar
                            .badges
                            .get(&id)
                            .map(super::threads::project_badge),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("project-folder-{id}")))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .font_family(code_family())
                            .text_size(scale::mono(11.))
                            .aria_label(card.folder.clone())
                            .child(card.folder.clone())
                            .test_support(),
                    )
                    .children(live.clone().map(|live| {
                        div()
                            .id(SharedString::from(format!("project-live-{id}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(ui_px(6.))
                            .aria_label(live)
                            .when(card.needs_you > 0, |el| {
                                el.child(live_count(
                                    super::threads::ALERT_SVG,
                                    "warning",
                                    card.needs_you,
                                ))
                            })
                            .when(card.working > 0, |el| {
                                el.child(live_count(
                                    super::threads::ARC_SVG,
                                    "accent-blue",
                                    card.working,
                                ))
                            })
                            .test_support()
                    }))
                    .when(live.is_none() && unread > 0, |line| {
                        line.child(
                            div()
                                .id(SharedString::from(format!("project-unread-{id}")))
                                .flex_none()
                                .px(ui_px(6.))
                                .rounded_full()
                                .bg(color("surface-300"))
                                .font_weight(weight(FontWeight::MEDIUM))
                                .text_color(color("text-primary"))
                                .aria_label(format!("{unread} unread"))
                                .child(unread.to_string())
                                .test_support(),
                        )
                    })
                    .children(ago.map(|ago| {
                        div()
                            .id(SharedString::from(format!("project-ago-{id}")))
                            .flex_none()
                            .aria_label(ago.clone())
                            .child(ago)
                            .test_support()
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(6.))
                    .min_w_0()
                    .child(
                        div()
                            .id(SharedString::from(format!("project-name-{id}")))
                            .min_w_0()
                            .truncate()
                            .when(hint.is_none(), |name| name.flex_1())
                            .text_size(scale::text(13.))
                            .line_height(scale::line(18.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .text_color(color("text-primary"))
                            .when_some(matched, |name, matched| name.aria_description(matched))
                            .child(highlighted(&name, range))
                            .map(|label| with_font_probe(label, || format!("project-label-{id}")))
                            .test_support(),
                    )
                    .children(hint.map(|hint| {
                        // Cut at the start if it must be: the end tells them apart.
                        div()
                            .id(SharedString::from(format!("project-hint-{id}")))
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .gap(ui_px(4.))
                            .font_family(code_family())
                            .text_size(scale::mono(11.))
                            .text_color(color("text-tertiary"))
                            .aria_label(format!("· {hint}"))
                            .child(div().flex_none().child("·"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis_start()
                                    .child(hint),
                            )
                            .test_support()
                    })),
            )
            .child(
                small(div())
                    .children(card.branch.clone().map(|b| {
                        div()
                            .id(SharedString::from(format!("project-branch-{id}")))
                            .flex_none()
                            .font_family(code_family())
                            .text_size(scale::mono(11.))
                            .aria_label(b.clone())
                            .child(b)
                            .test_support()
                    }))
                    .when(card.branch.is_some(), |l| l.child("·"))
                    .child(
                        div()
                            .id(SharedString::from(format!("project-counts-{id}")))
                            .min_w_0()
                            .truncate()
                            .aria_label(counts.clone())
                            .child(counts)
                            .test_support(),
                    )
                    .child(div().flex_1())
                    .children(card.runtimes.iter().map(|r| provider_icon(r, 12.))),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.preload_overview(id, cx);
                }
                this.project_card_hovered(id, ix, *hovered, cx);
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.close_project_popover();
                this.open_place(Place::Project(id), window, cx);
            }))
            .test_support()
            .context_menu(move |menu, _, _| project_menu(menu, this.clone(), id, pinned, &first))
            .into_any_element()
    }

    /// Pins the project to the top of the sidebar, or unpins it.
    pub(super) fn pin_project(
        &mut self,
        project: ProjectId,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request(Request::PinProject { project, pinned }, window, cx);
    }

    /// Starts a new thread in the project's first channel.
    pub(super) fn new_thread_in_project(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(channel) = self.state().channels(project).first().map(|c| c.id) else {
            return;
        };
        self.leave_pages(cx);
        self.select_channel(channel, window, cx);
        self.new_thread(window, cx);
    }

    /// Runs `open` with `args` off the UI thread, showing `failed` if it
    /// doesn't work.
    pub(crate) fn run_open(
        &mut self,
        args: Vec<OsString>,
        failed: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opener = self.opener.clone();
        let opened = cx.background_executor().spawn(async move { opener(args) });
        self.spawn_request(window, cx, async move |_, _| {
            opened.await.map_err(|e| {
                eprintln!("crew: open failed: {e}");
                (failed, None)
            })
        });
    }

    pub(crate) fn reveal_project(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.state().project(project).map(|p| p.root.clone()) else {
            return;
        };
        let args = vec!["-R".into(), root.into_os_string()];
        let failed = "Finder couldn't show the folder. Check that it still exists.".to_string();
        self.run_open(args, failed, window, cx);
    }

    pub(super) fn open_project_in_terminal(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.state().project(project).map(|p| p.root.clone()) else {
            return;
        };
        let args = vec!["-a".into(), "Terminal".into(), root.into_os_string()];
        let failed = "Terminal didn't open. Check that the folder still exists.".to_string();
        self.run_open(args, failed, window, cx);
    }

    /// The project's overview, at its setup files.
    fn open_setup_files(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_project_page(project, true, window, cx);
    }
}

/// A menu row with its shortcut on the right, labelled for tests.
fn menu_row(label: String, keys: Option<&'static str>, danger: bool) -> PopupMenuItem {
    PopupMenuItem::element(move |_, _| {
        div()
            .id(SharedString::from(format!("menu-{label}")))
            .flex()
            .items_center()
            .w_full()
            .gap(ui_px(8.))
            .aria_label(label.clone())
            .when(danger, |row| row.text_color(color("danger")))
            .child(div().flex_1().child(label.clone()))
            .children(keys.map(|keys| {
                div()
                    .font_family(code_family())
                    .text_size(scale::mono(11.))
                    .text_color(color("text-tertiary"))
                    .child(keys)
            }))
            .test_support()
    })
}

/// The project's right-click menu, as the board has it.
fn project_menu(
    menu: PopupMenu,
    this: WeakEntity<Workspace>,
    project: ProjectId,
    pinned: bool,
    first: &Option<String>,
) -> PopupMenu {
    let act = |f: fn(&mut Workspace, ProjectId, &mut Window, &mut Context<Workspace>)| {
        let this = this.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| f(this, project, window, cx))
                .ok();
        }
    };
    let mut menu = menu
        .item(
            PopupMenuItem::new("Project overview").on_click(act(|this, p, window, cx| {
                this.open_place(Place::Project(p), window, cx)
            })),
        )
        .item(if pinned {
            PopupMenuItem::new("Unpin").on_click(act(|this, p, window, cx| {
                this.pin_project(p, false, window, cx)
            }))
        } else {
            PopupMenuItem::new("Pin to top").on_click(act(|this, p, window, cx| {
                this.pin_project(p, true, window, cx)
            }))
        });
    if let Some(first) = first {
        menu = menu.item(
            menu_row(format!("New thread in #{first}"), Some("⌘N"), false).on_click(act(
                |this, p, window, cx| this.new_thread_in_project(p, window, cx),
            )),
        );
    }
    menu.item(
        PopupMenuItem::new("New channel…").on_click(act(|this, p, window, cx| {
            this.open_new_channel_dialog(p, window, cx)
        })),
    )
    .separator()
    .item(
        PopupMenuItem::new("Reveal in Finder").on_click(act(|this, p, window, cx| {
            this.reveal_project(p, window, cx)
        })),
    )
    .item(
        PopupMenuItem::new("Open in terminal").on_click(act(|this, p, window, cx| {
            this.open_project_in_terminal(p, window, cx)
        })),
    )
    .item(
        PopupMenuItem::new("Copy path").on_click(act(|this, p, _, cx| {
            if let Some(root) = this.state().project(p).map(|p| p.root.clone()) {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    root.to_string_lossy().into_owned(),
                ));
            }
        })),
    )
    .item(
        PopupMenuItem::new("Setup files…").on_click(act(|this, p, window, cx| {
            this.open_setup_files(p, window, cx)
        })),
    )
    .separator()
    .item(
        PopupMenuItem::new("Rename…").on_click(act(|this, p, window, cx| {
            this.open_rename_project_dialog(p, window, cx)
        })),
    )
    .item(
        menu_row("Remove project…".into(), None, true).on_click(act(|this, p, window, cx| {
            this.open_remove_project_dialog(p, window, cx)
        })),
    )
}

/// "1 needs you, 2 working", or `None` with nothing live.
pub(crate) fn live_words(needs_you: usize, working: usize) -> Option<String> {
    let mut words = Vec::new();
    if needs_you > 0 {
        words.push(format!("{needs_you} needs you"));
    }
    if working > 0 {
        words.push(format!("{working} working"));
    }
    (!words.is_empty()).then(|| words.join(", "))
}

/// "2 channels · 1 thread", then " · 1 in terminal" with sessions.
pub(crate) fn card_counts(channels: usize, threads: usize, terminals: usize) -> String {
    let n = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut text = format!(
        "{} · {}",
        n(channels, "channel", "channels"),
        n(threads, "thread", "threads")
    );
    if terminals > 0 {
        text.push_str(&format!(" · {terminals} in terminal"));
    }
    text
}

/// A status icon and its count, in its colour.
fn live_count(svg: &'static [u8], token: &str, n: usize) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(ui_px(3.))
        .text_color(color(token))
        .child(Icon::default().data(svg).size(ui_px(11.)))
        .child(n.to_string())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crew_core::ids::ProjectId;

    use super::{ACTIVE_WITHIN_MS, Groups, ProjectInfo, duplicate_hints, group_projects};
    use crate::prefs::{ShowProjects, SortProjects};

    const NOW: i64 = 100 * ACTIVE_WITHIN_MS;
    const DAY: i64 = 24 * 60 * 60 * 1000;

    fn info(name: &str, pinned: bool, live: bool, days_ago: Option<i64>) -> ProjectInfo {
        ProjectInfo {
            id: ProjectId::new(),
            name: name.into(),
            pinned,
            live,
            activity: days_ago.map(|d| NOW - d * DAY),
            created_at: NOW - 60 * DAY,
        }
    }

    #[test]
    fn groups_pinned_then_active_then_the_rest() {
        let pinned = info("curl-runner", true, false, Some(30));
        let live = info("api", false, true, Some(30));
        let recent = info("web", false, false, Some(2));
        let week = info("docs", false, false, Some(7));
        let old = info("legacy", false, false, Some(8));
        let all = vec![
            old.clone(),
            recent.clone(),
            live.clone(),
            pinned.clone(),
            week.clone(),
        ];
        let group = |show, sort, keep| group_projects(all.clone(), show, sort, NOW, keep);
        assert_eq!(
            group(ShowProjects::All, SortProjects::Recent, None),
            Groups {
                pinned: vec![pinned.id],
                active: vec![recent.id, week.id, live.id],
                other: vec![old.id],
            }
        );
        let by_name = group(ShowProjects::All, SortProjects::Name, None);
        assert_eq!(by_name.active, vec![live.id, week.id, recent.id]);

        let active = group(ShowProjects::Active, SortProjects::Name, None);
        assert_eq!(active.pinned, vec![pinned.id]);
        assert_eq!(active.active.len(), 3);
        assert!(active.other.is_empty());

        let only_pinned = group(ShowProjects::Pinned, SortProjects::Name, None);
        assert_eq!(only_pinned.pinned, vec![pinned.id]);
        assert!(only_pinned.active.is_empty() && only_pinned.other.is_empty());

        // The open channel's project stays, in its own group.
        let kept = group(ShowProjects::Pinned, SortProjects::Name, Some(old.id));
        assert_eq!(kept.other, vec![old.id]);
        assert!(kept.active.is_empty());
    }

    #[test]
    fn a_project_without_threads_is_never_active() {
        let quiet = ProjectInfo {
            created_at: NOW,
            ..info("new", false, false, None)
        };
        let busy = info("busy", false, false, Some(1));
        let groups = group_projects(
            vec![quiet.clone(), busy.clone()],
            ShowProjects::All,
            SortProjects::Recent,
            NOW,
            None,
        );
        assert_eq!(groups.active, vec![busy.id]);
        assert_eq!(groups.other, vec![quiet.id]);
        // Live always counts.
        let live = info("live", false, true, None);
        let groups = group_projects(
            vec![live.clone()],
            ShowProjects::All,
            SortProjects::Recent,
            NOW,
            None,
        );
        assert_eq!(groups.active, vec![live.id]);
    }

    #[test]
    fn names_sort_ignoring_case() {
        let a = info("Zeta", false, false, Some(1));
        let b = info("alpha", false, false, Some(1));
        let groups = group_projects(
            vec![a.clone(), b.clone()],
            ShowProjects::All,
            SortProjects::Name,
            NOW,
            None,
        );
        assert_eq!(groups.active, vec![b.id, a.id]);
    }

    fn hints(projects: &[(&str, &str)], home: Option<&str>) -> Vec<Option<String>> {
        let ids: Vec<ProjectId> = projects.iter().map(|_| ProjectId::new()).collect();
        let list: Vec<(ProjectId, &str, &Path)> = projects
            .iter()
            .zip(&ids)
            .map(|((name, root), id)| (*id, *name, Path::new(*root)))
            .collect();
        let got = duplicate_hints(&list, home.map(Path::new));
        ids.iter().map(|id| got.get(id).cloned()).collect()
    }

    #[test]
    fn only_clashing_names_get_their_folder_with_a_tilde_for_home() {
        assert_eq!(
            hints(
                &[
                    ("demo", "/Users/me/code/a/demo"),
                    ("demo", "/Users/me/code/b/demo"),
                    ("web", "/Users/me/code/web"),
                ],
                Some("/Users/me"),
            ),
            [Some("~/code/a".into()), Some("~/code/b".into()), None]
        );
        // Names clash ignoring case; outside home the path is whole.
        assert_eq!(
            hints(
                &[("Demo", "/work/one/demo"), ("demo", "/work/two/demo")],
                None
            ),
            [Some("/work/one".into()), Some("/work/two".into())]
        );
        assert_eq!(
            hints(
                &[("demo", "/Users/me/demo"), ("demo", "/opt/code/demo")],
                Some("/Users/me"),
            ),
            [Some("~".into()), Some("/opt/code".into())]
        );
        // Two projects in one folder show their own paths.
        assert_eq!(
            hints(
                &[("demo", "/Users/me/code/a"), ("demo", "/Users/me/code/b")],
                Some("/Users/me"),
            ),
            [Some("~/code/a".into()), Some("~/code/b".into())]
        );
    }

    #[test]
    fn long_paths_keep_the_end_that_tells_them_apart() {
        let long = "/private/tmp/claude-501/-Users-someone-code-apps-desktop/0f1e2d3c";
        let roots: Vec<String> = ["e2e1", "e2e2", "e2e3"]
            .iter()
            .map(|e| format!("{long}/{e}/shop/demo"))
            .collect();
        let list: Vec<(&str, &str)> = roots.iter().map(|r| ("demo", r.as_str())).collect();
        // Outside home the path stays as it is: no tilde.
        assert_eq!(
            hints(&list, Some("/Users/me")),
            [
                Some("…/e2e1/shop".into()),
                Some("…/e2e2/shop".into()),
                Some("…/e2e3/shop".into())
            ]
        );
        assert_eq!(
            hints(
                &[
                    ("demo", "/Users/me/work/clients/acme/src/a/demo"),
                    ("demo", "/Users/me/work/clients/acme/src/b/demo"),
                ],
                Some("/Users/me"),
            ),
            [Some("…/a".into()), Some("…/b".into())]
        );
        // Short enough to show whole.
        assert_eq!(
            hints(
                &[
                    ("demo", "/Users/me/x/one/two/three/demo"),
                    ("demo", "/Users/me/y/one/two/three/demo"),
                ],
                Some("/Users/me"),
            ),
            [
                Some("~/x/one/two/three".into()),
                Some("~/y/one/two/three".into())
            ]
        );
        assert_eq!(
            hints(
                &[
                    ("demo", "/private/tmp/a/demo"),
                    ("demo", "/private/tmp/b/demo")
                ],
                Some("/Users/me"),
            ),
            [Some("/private/tmp/a".into()), Some("/private/tmp/b".into())]
        );
    }
}
