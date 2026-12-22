use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crew_core::ids::{ChannelId, ProjectId};
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::test_ui::{
    assert_level, bounds_of, click, clock_moves_on, description_of, has, label_of, moves, open,
    press, rolled_on, shows, shows_within, type_text, wait_until,
};
use super::thread_tests::{World, world};
use super::workspace::Workspace;
use crate::prefs::{ShowProjects, SidebarPrefs, SortProjects};
use crate::test_support::{Daemon, short_home};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn add_project(w: &World, name: &str, root: &Path) -> ProjectId {
    std::fs::create_dir_all(root).unwrap();
    w.ask(Request::CreateProject {
        name: name.into(),
        root: root.to_string_lossy().into_owned(),
        main_branch: "main".into(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    })
}

fn add_channel(w: &World, project: ProjectId, name: &str) -> ChannelId {
    w.ask(Request::CreateChannel {
        project,
        name: name.into(),
        agents: Vec::new(),
        own_agents: false,
    })
}

fn add_thread(w: &World, channel: ChannelId) {
    let _: crew_core::ids::ThreadId = w.ask(Request::CreateThread {
        channel,
        title: "a thread".into(),
        first_line: false,
    });
}

fn project_row(project: ProjectId) -> String {
    format!("project-{project}")
}

fn wait_has(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) {
    wait_until(cx, &id.clone(), |cx| has(cx, window, id.clone()));
}

fn top(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) -> f32 {
    let bounds = bounds_of(cx, window, id.clone()).unwrap_or_else(|| panic!("no {id}"));
    f32::from(bounds.origin.y)
}

fn is_selected(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id).and_then(|e| e.selected()) == Some(true)
    })
    .unwrap()
}

fn right_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.right_click(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
    wait_until(cx, "the menu", |cx| has(cx, window, "popup-menu"));
}

/// Separators count.
fn menu_click(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within("popup-menu").click(ix, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn focus_filter(cx: &mut TestAppContext, window: AnyWindowHandle, ws: &Entity<Workspace>) {
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.sidebar
                .filter
                .update(cx, |input, cx| input.focus(window, cx));
        });
    })
    .unwrap();
    cx.run_until_parked();
}

fn set_now(cx: &mut TestAppContext, ws: &Entity<Workspace>, now: i64) {
    ws.update(cx, |ws, cx| {
        ws.sidebar.now = Some(now);
        cx.notify();
    });
    cx.run_until_parked();
}

fn shown_channel(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<ChannelId> {
    ws.read_with(cx, |ws, _| ws.nav.channel)
}

#[gpui_kit::test]
fn projects_group_into_pinned_active_and_projects(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let api = add_project(&w, "api", &tmp.path().join("api"));
    let api_general = add_channel(&w, api, "general");
    let (window, ws) = open(cx, home.path());
    // api has no threads: it isn't active, so it's under Projects, shown.
    wait_until(cx, "the Projects heading", |cx| {
        label_of(cx, window, "sidebar-group-others").as_deref() == Some("Projects")
    });
    assert_eq!(
        label_of(cx, window, "sidebar-group-active").as_deref(),
        Some("Active")
    );
    assert!(has(cx, window, project_row(w.project)));
    assert!(has(cx, window, project_row(api)), "nothing is folded away");
    assert!(!has(cx, window, "sidebar-other"));
    assert!(!has(cx, window, "sidebar-group-pinned"));
    let active = top(cx, window, "sidebar-group-active".into());
    let rest = top(cx, window, "sidebar-group-others".into());
    assert!(active < top(cx, window, project_row(w.project)));
    assert!(rest < top(cx, window, project_row(api)));
    assert!(top(cx, window, project_row(w.project)) < rest);

    right_click(cx, window, project_row(api));
    assert!(shows_within(cx, window, "popup-menu", "Pin to top"));
    menu_click(cx, window, 1);
    wait_has(cx, window, "sidebar-group-pinned".into());
    assert_eq!(
        label_of(cx, window, "sidebar-group-pinned").as_deref(),
        Some("Pinned")
    );
    let pinned = top(cx, window, "sidebar-group-pinned".into());
    let api_y = top(cx, window, project_row(api));
    let active = top(cx, window, "sidebar-group-active".into());
    let demo_y = top(cx, window, project_row(w.project));
    assert!(pinned < api_y && api_y < active && active < demo_y);
    assert!(
        !has(cx, window, "sidebar-group-others"),
        "nothing left over"
    );

    // A week later the unpinned project is quiet: under Projects, shown.
    let now = crate::ui::common::now_ms() + 8 * DAY_MS;
    set_now(cx, &ws, now);
    assert_eq!(
        label_of(cx, window, "sidebar-group-others").as_deref(),
        Some("Projects")
    );
    assert!(!has(cx, window, "sidebar-group-active"));
    assert!(has(cx, window, project_row(w.project)));
    assert!(has(cx, window, project_row(api)), "pinned stays");

    right_click(cx, window, project_row(api));
    assert!(shows_within(cx, window, "popup-menu", "Unpin"));
    menu_click(cx, window, 1);
    wait_until(cx, "the pin to go", |cx| {
        !has(cx, window, "sidebar-group-pinned")
    });
    assert!(has(cx, window, "sidebar-group-others"));
    assert!(has(cx, window, project_row(api)));
    assert!(has(cx, window, project_row(w.project)));
    assert!(!has(cx, window, "sidebar-other"));

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_place(super::workspace::Place::Channel(api_general), window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    wait_has(cx, window, project_row(api));
    assert!(is_selected(cx, window, project_row(api)));

    click(cx, window, "sidebar-filter-options");
    click(cx, window, "sidebar-show-pinned");
    press(cx, window, "escape");
    assert!(has(cx, window, project_row(api)));
    assert!(!has(cx, window, project_row(w.project)));
}

#[gpui_kit::test]
fn a_project_is_a_card_that_opens_its_overview(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open(cx, home.path());
    wait_has(cx, window, project_row(w.project));
    let p = w.project;
    assert_eq!(
        label_of(cx, window, format!("project-counts-{p}")).as_deref(),
        Some("1 channel · 1 thread")
    );
    let root = ws.read_with(cx, |ws, _| ws.state().project(p).unwrap().root.clone());
    let folder = super::sidebar::project_card::short_folder(&root, dirs_home().as_deref());
    assert_eq!(
        label_of(cx, window, format!("project-folder-{p}")).as_deref(),
        Some(folder.as_str())
    );
    assert!(
        !has(cx, window, format!("project-live-{p}")),
        "nothing live"
    );
    assert!(has(cx, window, format!("project-ago-{p}")));
    assert!(!has(cx, window, format!("channel-{}", w.channel)));
    assert!(!has(cx, window, format!("project-chevron-{p}")));
    click(cx, window, "sidebar-new-thread");
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.nav.channel, Some(w.channel));
        assert!(ws.nav.drafting);
    });

    let bugs = add_channel(&w, p, "bugs");
    wait_until(cx, "two channels", |cx| {
        label_of(cx, window, format!("project-counts-{p}")).as_deref()
            == Some("2 channels · 1 thread")
    });
    assert!(!has(cx, window, format!("channel-{bugs}")));

    // A click opens the overview, even with one channel; its channels
    // are there.
    click(cx, window, project_row(p));
    wait_has(cx, window, format!("overview-channel-{bugs}"));
    assert!(is_selected(cx, window, project_row(p)));
    click(cx, window, format!("overview-channel-{bugs}"));
    wait_until(cx, "#bugs", |cx| {
        shown_channel(cx, &ws) == Some(bugs) && has(cx, window, "channel-view")
    });
    assert!(
        is_selected(cx, window, project_row(p)),
        "its channel is open"
    );
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_place(super::workspace::Place::Thread(w.thread), window, cx)
        });
    })
    .unwrap();
    wait_until(cx, "the thread", |cx| {
        ws.read_with(cx, |ws, _| ws.open_thread_id() == Some(w.thread))
    });
    assert!(is_selected(cx, window, project_row(p)));
}

#[gpui_kit::test]
fn a_card_shows_live_counts(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = crate::test_support::fake_claude(tmp.path(), "exec sleep 60");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, _ws) = open(cx, home.path());
    let p = w.project;
    wait_has(cx, window, project_row(p));
    w.post("@Forge look at the tests");
    wait_until(cx, "the working count", |cx| {
        label_of(cx, window, format!("project-live-{p}")).as_deref() == Some("1 working")
    });
    assert!(!has(cx, window, format!("project-ago-{p}")), "live wins");
    assert!(
        description_of(cx, window, project_row(p)).is_some_and(|d| d.starts_with("1 working · ")),
        "its description leads with what is live"
    );
}

fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(std::path::PathBuf::from)
}

#[gpui_kit::test]
fn the_filter_finds_projects_and_channels_and_keys_move_through_them(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let supa = add_project(&w, "supa-app", &tmp.path().join("supa"));
    let supa_general = add_channel(&w, supa, "general");
    add_thread(&w, supa_general);
    let api = add_project(&w, "api", &tmp.path().join("api"));
    let api_general = add_channel(&w, api, "general");
    add_thread(&w, api_general);
    let support = add_channel(&w, api, "support");
    let (window, ws) = open(cx, home.path());
    wait_has(cx, window, project_row(api));
    assert!(!has(cx, window, format!("agent-{}", w.agents[0])));
    assert!(!has(cx, window, "sidebar-agents"));
    assert_eq!(
        label_of(cx, window, "sidebar-switch").as_deref(),
        Some("Show threads")
    );
    assert_eq!(description_of(cx, window, "sidebar-switch"), None);

    focus_filter(cx, window, &ws);
    type_text(cx, window, "SUP");
    wait_until(cx, "the results", |cx| {
        label_of(cx, window, "sidebar-group-projects").as_deref() == Some("Projects · 1")
    });
    assert_eq!(
        label_of(cx, window, "sidebar-group-channels").as_deref(),
        Some("Channels · 1")
    );
    assert_eq!(
        description_of(cx, window, format!("project-name-{supa}")).as_deref(),
        Some("Matches “sup”")
    );
    assert_eq!(
        label_of(cx, window, format!("channel-hit-{support}")).as_deref(),
        Some("#support in api")
    );
    assert!(!has(cx, window, project_row(w.project)), "no match");
    assert!(shows(cx, window, "↓ results, ↵ open, esc clear"));
    assert!(has(cx, window, "sidebar-filter-clear"));
    assert!(
        is_selected(cx, window, project_row(supa)),
        "the first result"
    );

    press(cx, window, "down");
    assert!(is_selected(cx, window, format!("channel-hit-{support}")));
    assert!(!is_selected(cx, window, project_row(supa)));
    press(cx, window, "up");
    assert!(is_selected(cx, window, project_row(supa)));
    press(cx, window, "enter");
    wait_has(cx, window, format!("overview-channel-{supa_general}"));
    assert_eq!(shown_channel(cx, &ws), None, "a project opens its overview");
    press(cx, window, "down enter");
    wait_until(cx, "#support", |cx| shown_channel(cx, &ws) == Some(support));

    press(cx, window, "escape");
    wait_has(cx, window, "sidebar-group-active".into());
    assert!(!has(cx, window, "sidebar-group-projects"));
    assert!(has(cx, window, project_row(w.project)));
    assert!(!shows(cx, window, "↓ results, ↵ open, esc clear"));

    type_text(cx, window, "nothing like it");
    wait_has(cx, window, "sidebar-no-matches".into());
    click(cx, window, "sidebar-filter-clear");
    wait_has(cx, window, project_row(w.project));
}

#[gpui_kit::test]
fn the_filter_menu_choices_apply_and_are_kept(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let alpha = add_project(&w, "alpha", &tmp.path().join("alpha"));
    let alpha_general = add_channel(&w, alpha, "general");
    add_thread(&w, alpha_general);
    let (window, _ws) = open(cx, home.path());
    wait_has(cx, window, project_row(alpha));
    assert!(top(cx, window, project_row(alpha)) < top(cx, window, project_row(w.project)));

    click(cx, window, "sidebar-filter-options");
    assert!(has(cx, window, "sidebar-filter-menu"));
    for label in [
        "All projects",
        "Active only",
        "Pinned only",
        "Recent activity",
        "Name",
    ] {
        assert!(
            shows_within(cx, window, "sidebar-filter-menu", label),
            "{label}"
        );
    }
    assert!(is_selected(cx, window, "sidebar-show-all".into()));
    assert!(is_selected(cx, window, "sidebar-sort-recent".into()));

    click(cx, window, "sidebar-sort-name");
    assert!(is_selected(cx, window, "sidebar-sort-name".into()));
    assert!(top(cx, window, project_row(alpha)) < top(cx, window, project_row(w.project)));
    // "demo" before "zeta" by name, though zeta is newer.
    let _: serde_json::Value = w.ask(Request::RenameProject {
        project: alpha,
        name: "zeta".into(),
    });
    wait_until(cx, "the rename", |cx| {
        label_of(cx, window, project_row(alpha)).as_deref() == Some("zeta")
    });
    assert!(top(cx, window, project_row(w.project)) < top(cx, window, project_row(alpha)));

    click(cx, window, "sidebar-show-pinned");
    assert!(!has(cx, window, project_row(w.project)));
    assert!(!has(cx, window, "sidebar-group-active"));

    press(cx, window, "escape");
    assert!(!has(cx, window, "sidebar-filter-menu"));

    let want = SidebarPrefs {
        show: ShowProjects::Pinned,
        sort: SortProjects::Name,
    };
    wait_until(cx, "the prefs to be saved", |_| {
        SidebarPrefs::load(home.path()) == want
    });
    let (window2, ws2) = open(cx, home.path());
    wait_until(cx, "the second window", |cx| {
        ws2.read_with(cx, |ws, _| ws.state().project(alpha).is_some())
    });
    assert_eq!(ws2.read_with(cx, |ws, _| ws.sidebar.prefs), want);
    assert!(!has(cx, window2, project_row(alpha)));

    click(cx, window, "sidebar-filter-options");
    assert!(has(cx, window, "sidebar-filter-menu"));
    click(cx, window, "sidebar-filter-options");
    assert!(!has(cx, window, "sidebar-filter-menu"));
    click(cx, window, "sidebar-filter-options");
    click(cx, window, "status-bar");
    assert!(!has(cx, window, "sidebar-filter-menu"));
    press(cx, window, "cmd-k");
    wait_until(cx, "the palette", |cx| has(cx, window, "palette"));
}

#[gpui_kit::test]
fn clashing_project_names_get_a_path_hint(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("a").join("demo"), &[]);
    let twin = add_project(&w, "demo", &tmp.path().join("b").join("demo"));
    let other = add_project(&w, "web", &tmp.path().join("web"));
    for project in [twin, other] {
        add_thread(&w, add_channel(&w, project, "general"));
    }
    let (window, _ws) = open(cx, home.path());
    wait_has(cx, window, project_row(twin));
    wait_has(cx, window, project_row(other));
    // The temp folder's path is long: only the end that differs stays.
    assert_eq!(
        label_of(cx, window, format!("project-hint-{}", w.project)).as_deref(),
        Some("· …/a")
    );
    assert_eq!(
        label_of(cx, window, format!("project-hint-{twin}")).as_deref(),
        Some("· …/b")
    );
    assert!(!has(cx, window, format!("project-hint-{other}")));
}

fn record_opens(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Arc<Mutex<Vec<Vec<OsString>>>> {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let seen = opened.clone();
    ws.update(cx, |ws, _| {
        ws.opener = Arc::new(move |args| {
            seen.lock().unwrap().push(args);
            Ok(())
        });
    });
    opened
}

#[gpui_kit::test]
fn the_project_menu_reveals_opens_copies_renames_and_removes(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let root = tmp.path().join("repo");
    let w = world(home.path(), &root, &[]);
    let (window, ws) = open(cx, home.path());
    wait_has(cx, window, project_row(w.project));
    let opened = record_opens(cx, &ws);

    right_click(cx, window, project_row(w.project));
    for label in [
        "Project overview",
        "Pin to top",
        "New thread in #general",
        "New channel…",
        "Reveal in Finder",
        "Open in terminal",
        "Copy path",
        "Setup files…",
        "Rename…",
        "Remove project…",
    ] {
        assert!(shows_within(cx, window, "popup-menu", label), "{label}");
    }
    menu_click(cx, window, 5);
    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 6);
    let root_arg: OsString = root.clone().into_os_string();
    wait_until(cx, "the launches", |_| opened.lock().unwrap().len() == 2);
    assert_eq!(
        *opened.lock().unwrap(),
        vec![
            vec![OsString::from("-R"), root_arg.clone()],
            vec!["-a".into(), "Terminal".into(), root_arg],
        ]
    );

    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 7);
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()),
        Some(root.to_string_lossy().into_owned())
    );

    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 0);
    wait_until(cx, "the overview", |cx| has(cx, window, "overview-page"));
    assert_eq!(ws.read_with(cx, |ws, _| ws.page_project()), Some(w.project));

    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 2);
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.nav.channel, Some(w.channel));
        assert!(ws.nav.drafting);
    });

    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 8);
    wait_until(cx, "the setup files", |cx| {
        has(cx, window, "overview-setup")
    });
    assert!(ws.read_with(cx, |ws, _| ws.settings.is_none()));

    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 10);
    wait_until(cx, "the rename dialog", |cx| {
        shows(cx, window, "Rename project")
    });
    press(cx, window, "cmd-a backspace");
    press(cx, window, "enter");
    wait_until(cx, "the error", |cx| {
        label_of(cx, window, "dialog-error").as_deref() == Some("Give the project a name.")
    });
    type_text(cx, window, "Demo app");
    press(cx, window, "enter");
    wait_until(cx, "the new name", |cx| {
        label_of(cx, window, project_row(w.project)).as_deref() == Some("Demo app")
    });
    assert!(ws.read_with(cx, |ws, _| ws.dialog.is_none()));

    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 11);
    wait_until(cx, "the remove dialog", |cx| {
        shows(cx, window, "Remove Demo app from Crew?")
    });
    assert_eq!(
        label_of(cx, window, "remove-project-body").as_deref(),
        Some("Removes it from Crew. Your folder, branches and worktrees stay on disk.")
    );
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the project to go", |cx| {
        !has(cx, window, project_row(w.project))
    });
    assert!(root.exists(), "nothing is deleted");
}

#[gpui_kit::test]
fn new_channel_checks_the_name_then_creates_and_opens_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open(cx, home.path());
    wait_has(cx, window, project_row(w.project));

    right_click(cx, window, project_row(w.project));
    menu_click(cx, window, 3);
    wait_until(cx, "the dialog", |cx| {
        shows(cx, window, "New channel in demo")
    });
    assert!(shows(
        cx,
        window,
        "Lowercase, no spaces. Agents see the channel name in their brief."
    ));
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Create channel")
    );
    type_text(cx, window, "general");
    press(cx, window, "enter");
    wait_until(cx, "the clash", |cx| {
        label_of(cx, window, "dialog-error").as_deref() == Some("#general already exists in demo.")
    });
    press(cx, window, "cmd-a backspace");
    type_text(cx, window, "Design Docs");
    press(cx, window, "enter");
    wait_until(cx, "the rule", |cx| {
        label_of(cx, window, "dialog-error").as_deref()
            == Some("Use lowercase letters, numbers and dashes.")
    });
    press(cx, window, "cmd-a backspace");
    type_text(cx, window, "design");
    press(cx, window, "tab");
    type_text(cx, window, "Mocks and reviews");
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the new channel to open", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.nav
                .channel
                .and_then(|c| ws.state().channel(c))
                .is_some_and(|c| c.name == "design" && c.description == "Mocks and reviews")
                && ws.dialog.is_none()
        })
    });
    assert!(shown_channel(cx, &ws).is_some());
    wait_has(cx, window, "channel-view".into());
    assert!(is_selected(cx, window, project_row(w.project)));
}

#[gpui_kit::test]
fn projects_sidebar_has_the_footer(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = crate::test_support::fake_claude(tmp.path(), "exec sleep 60");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open(cx, home.path());
    wait_has(cx, window, project_row(w.project));

    assert!(has(cx, window, "sidebar-footer-settings"));
    assert!(has(cx, window, "sidebar-footer-agents"));
    assert_eq!(
        label_of(cx, window, "sidebar-footer-running").as_deref(),
        Some("Running now, 0 running")
    );

    // The count follows runs; the old running bar is gone.
    w.post("@Forge look around");
    wait_until(cx, "the run", |cx| {
        label_of(cx, window, "sidebar-footer-running").as_deref() == Some("Running now, 1 running")
    });
    assert!(!has(cx, window, "sidebar-running"));
    assert!(!has(cx, window, "sidebar-stop-all"));

    // Filtering: the hints sit above the footer, which stays.
    focus_filter(cx, window, &ws);
    type_text(cx, window, "x");
    wait_has(cx, window, "sidebar-filter-hints".into());
    assert!(has(cx, window, "sidebar-footer-settings"));
    assert!(
        top(cx, window, "sidebar-filter-hints".into())
            < top(cx, window, "sidebar-footer-settings".into())
    );

    click(cx, window, "sidebar-footer-agents");
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.settings.as_ref().map(|s| s.page)),
        Some(super::settings::Page::Agents)
    );
}

fn hover(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.hover(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn hovering_a_card_shows_its_popover(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = crate::test_support::fake_claude(tmp.path(), "exit 0");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, _ws) = open(cx, home.path());
    let p = w.project;
    w.post("@Forge say hi");
    wait_has(cx, window, project_row(p));
    hover(cx, window, project_row(p));
    wait_has(cx, window, "project-popover".into());
    assert_eq!(
        label_of(cx, window, "project-popover").as_deref(),
        Some("demo")
    );
    assert_eq!(
        label_of(cx, window, "project-popover-folder"),
        label_of(cx, window, format!("project-folder-{p}"))
    );
    assert!(
        label_of(cx, window, "project-popover-threads").is_some_and(|l| l.starts_with('1')),
        "one thread"
    );
    assert!(has(cx, window, "project-popover-new-thread"));
    assert!(has(cx, window, "project-popover-terminal"));
    wait_until(cx, "the agents from crewd", |cx| {
        label_of(cx, window, "project-popover-agents").is_some_and(|l| l.starts_with("Forge"))
    });

    click(cx, window, "project-popover-open");
    wait_has(cx, window, format!("overview-channel-{}", w.channel));
    assert!(!has(cx, window, "project-popover"));
}

#[gpui_kit::test]
fn an_empty_project_has_no_new_thread_in_its_popover(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let empty = add_project(&w, "empty", &tmp.path().join("empty"));
    let (window, _ws) = open(cx, home.path());
    wait_has(cx, window, project_row(empty));
    hover(cx, window, project_row(empty));
    wait_has(cx, window, "project-popover".into());
    assert!(!has(cx, window, "project-popover-new-thread"));
    assert_eq!(
        label_of(cx, window, "project-popover-threads").as_deref(),
        Some("None yet")
    );
    assert_eq!(
        label_of(cx, window, "project-popover-status").as_deref(),
        Some("No threads yet")
    );
}

#[gpui_kit::test]
fn a_stale_peek_does_not_show_for_another_project(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let other = add_project(&w, "other", &tmp.path().join("other"));
    let (window, ws) = open(cx, home.path());
    wait_has(cx, window, project_row(other));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.hover(project_row(w.project), cx);
        window.render_frame(cx);
        window.hover(project_row(other), cx);
    })
    .unwrap();
    wait_until(cx, "both answers", |cx| {
        ws.read_with(cx, |ws, _| ws.sidebar_peeking().is_none())
    });
    assert_eq!(
        label_of(cx, window, "project-popover").as_deref(),
        Some("other")
    );
    ws.read_with(cx, |ws, _| {
        assert!(!ws.has_peek(w.project), "the answer for demo came too late")
    });
}

#[gpui_kit::test]
fn the_popover_closes_again_after_one_of_its_buttons_is_clicked(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, _ws) = open(cx, home.path());
    let card = project_row(w.project);
    wait_has(cx, window, card.clone());
    hover(cx, window, card.clone());
    wait_has(cx, window, "project-popover".into());
    // The pointer goes into the popover and clicks: it goes away under it.
    hover(cx, window, "project-popover-open".into());
    click(cx, window, "project-popover-open");
    assert!(!has(cx, window, "project-popover"));

    hover(cx, window, card);
    wait_has(cx, window, "project-popover".into());
    hover(cx, window, "sidebar-scheduled".into());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    assert!(
        !has(cx, window, "project-popover"),
        "leaving the card closes it"
    );
}

#[gpui_kit::test]
fn a_working_card_spins_and_its_popover_ticks(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = crate::test_support::fake_claude(tmp.path(), "exec sleep 60");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open(cx, home.path());
    let p = w.project;
    wait_has(cx, window, project_row(p));
    w.post("@Forge look at the tests");
    wait_until(cx, "the working count", |cx| {
        label_of(cx, window, format!("project-live-{p}")).as_deref() == Some("1 working")
    });
    assert!(
        moves(cx, window, &format!("project-spinner-{p}")),
        "the working mark turns"
    );
    assert_eq!(
        label_of(cx, window, format!("project-working-count-{p}")).as_deref(),
        Some("1")
    );

    hover(cx, window, project_row(p));
    wait_until(cx, "the working popover", |cx| {
        label_of(cx, window, "project-popover-status").is_some_and(|s| s.starts_with("Working"))
    });
    assert!(
        clock_moves_on(cx, &ws, 60_000) > 0,
        "the clock redraws the card"
    );
    let status = label_of(cx, window, "project-popover-status").unwrap();
    assert!(status.contains(" · 1m "), "a minute later: {status}");
    let (from, to) =
        rolled_on(cx, window, &ws, "project-popover-elapsed", 1000).expect("the time rolls");
    assert!(to.starts_with("1m "), "{to}");
    assert_ne!(from, to);
    assert_level(
        cx,
        window,
        "project-popover-elapsed",
        ("project-popover-word", 3usize),
    );
}

#[gpui_kit::test]
fn a_long_branch_keeps_the_runtime_mark_inside_the_card(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = crate::test_support::fake_claude(tmp.path(), "exit 0");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let root = tmp.path().join("oss");
    std::fs::create_dir_all(&root).unwrap();
    let p: ProjectId = w.ask(Request::CreateProject {
        name: "oss".into(),
        root: root.to_string_lossy().into_owned(),
        main_branch: "fix/ci-publish-workflow-formatting-and-a-much-longer-tail".into(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    });
    let channel = add_channel(&w, p, "general");
    let thread: crew_core::ids::ThreadId = w.ask(Request::CreateThread {
        channel,
        title: "a thread".into(),
        first_line: false,
    });
    let _: crew_core::ids::MessageId = w.ask(Request::PostMessage {
        thread,
        body: "@Forge say hi".into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    });
    let (window, _ws) = open(cx, home.path());
    let mark = || {
        move |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .within(project_row(p))
                    .try_find("provider-claude")
                    .map(|e| e.bounds())
            })
            .unwrap()
        }
    };
    wait_until(cx, "the runtime mark", |cx| mark()(cx).is_some());
    let card = bounds_of(cx, window, project_row(p)).unwrap();
    let icon = mark()(cx).unwrap();
    assert!(
        icon.right() <= card.right() && icon.left() >= card.left(),
        "the mark {icon:?} sits inside the card {card:?}"
    );
    let branch = bounds_of(cx, window, format!("project-branch-{p}")).unwrap();
    assert!(
        branch.right() <= icon.left(),
        "the branch is cut before the mark"
    );
}

/// Asserts the status line `status` wraps like text: its time `elapsed`
/// sits on the last line, right after the last of the `word` items.
fn assert_flows(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    status: &'static str,
    word: &'static str,
    elapsed: &'static str,
) {
    let line = bounds_of(cx, window, status).unwrap();
    let time = bounds_of(cx, window, elapsed).unwrap();
    assert!(
        line.size.height > time.size.height * 1.5,
        "five names wrap: {line:?}"
    );
    assert!(
        (line.bottom() - time.bottom()).as_f32().abs() < 0.5,
        "the time sits on the last line: {time:?} in {line:?}"
    );
    let words = (0..)
        .map_while(|i| bounds_of(cx, window, (word, i as usize)))
        .collect::<Vec<_>>();
    let last = words.last().expect("the words");
    let gap = (time.left() - last.right()).as_f32();
    assert!(
        (last.top() - time.top()).as_f32().abs() < 0.5 && (0. ..8.).contains(&gap),
        "the time follows the last name: {time:?} after {last:?}"
    );
}

#[gpui_kit::test]
fn five_working_names_wrap_with_the_time_after_the_last(cx: &mut TestAppContext) {
    let names = [
        "Andromeda",
        "Bellatrix",
        "Cassiopeia",
        "Delphinus",
        "Eridanus",
    ];
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = crate::test_support::fake_claude(tmp.path(), "exec sleep 60");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &names);
    let (window, ws) = open(cx, home.path());
    let p = w.project;
    wait_has(cx, window, project_row(p));
    w.post("@Andromeda look at the tests");
    let run = super::thread_tests::live_run(cx, &ws, w.thread);
    wait_until(cx, "a working thread", |cx| {
        label_of(cx, window, format!("project-live-{p}")).as_deref() == Some("1 working")
    });
    // A thread runs one agent at a time; the other four join it here.
    let first = ws.read_with(cx, |ws, _| ws.state().run(run).unwrap().clone());
    let others = w.agents[1..]
        .iter()
        .map(|&agent| {
            super::scheduled_tests::run_msg(&crew_core::store::StoredRun {
                id: crew_core::ids::RunId::new(),
                agent,
                ..first.clone()
            })
        })
        .collect();
    super::scheduled_tests::send(cx, &ws, others);

    hover(cx, window, project_row(p));
    wait_until(cx, "every name in the popover", |cx| {
        label_of(cx, window, "project-popover-status")
            .is_some_and(|s| names.iter().all(|n| s.contains(n)))
    });
    assert_flows(
        cx,
        window,
        "project-popover-status",
        "project-popover-word",
        "project-popover-elapsed",
    );

    click(cx, window, "sidebar-switch");
    let row = format!("thread-row-{}", w.thread);
    wait_has(cx, window, row.clone());
    hover(cx, window, row);
    wait_until(cx, "every name in the thread popover", |cx| {
        label_of(cx, window, "thread-popover-status")
            .is_some_and(|s| names.iter().all(|n| s.contains(n)))
    });
    assert_flows(
        cx,
        window,
        "thread-popover-status",
        "thread-popover-word",
        "thread-popover-elapsed",
    );
}
