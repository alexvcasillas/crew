//! A new project's "Who's in #general?" and an empty channel's way to the library.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;

use crew_core::ids::{AgentId, ChannelId, ProjectId};
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Task, TestAppContext};

use super::dialogs::{EVERYONE, WHO, WHO_HINT};
use super::test_ui::{click, has, label_of, open_channel, open_tall, press, shows, wait_until};
use super::thread_tests::{World, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, LibrarySite, fake_claude, short_home};

#[allow(dead_code)]
struct App {
    tmp: tempfile::TempDir,
    home: tempfile::TempDir,
    daemon: Daemon,
    w: World,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
}

fn app(cx: &mut TestAppContext, names: &[&str], site: Arc<LibrarySite>) -> App {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let daemon = Daemon::start_with_library(
        home.path().to_path_buf(),
        fake_claude(tmp.path(), "exit 0"),
        &site,
    );
    let w = world(home.path(), &tmp.path().join("demo"), names);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the runtimes and agents", |cx| {
        ws.read_with(cx, |ws, _| {
            !ws.runtimes.is_empty() && ws.state().agents().len() == names.len()
        })
    });
    App {
        tmp,
        home,
        daemon,
        w,
        window,
        ws,
    }
}

fn git_repo(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let ok = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    dir.canonicalize().unwrap()
}

/// Opens Add project on a new repo and waits for the library's answer.
fn pick_repo(cx: &mut TestAppContext, a: &App) -> PathBuf {
    let api = git_repo(&a.tmp.path().join("api"));
    let path = api.clone();
    a.ws.update(cx, |ws, _| {
        ws.set_folder_picker(Rc::new(move |_| Task::ready(Some(path.clone()))));
    });
    click(cx, a.window, "sidebar-projects-add");
    click(cx, a.window, "add-project-choose");
    wait_until(cx, "the folder and the library", |cx| {
        has(cx, a.window, "general-team")
            && a.ws.read_with(cx, |ws, _| {
                matches!(
                    ws.dialog.as_ref().map(|d| &d.kind),
                    Some(super::dialogs::DialogKind::AddProject(add)) if add.library.is_some()
                )
            })
    });
    api
}

fn general_of(cx: &mut TestAppContext, a: &App, root: &Path) -> ChannelId {
    let mut found = None;
    wait_until(cx, "#general of the new project", |cx| {
        found = a.ws.read_with(cx, |ws, _| {
            let state = ws.state();
            let project = state.projects().into_iter().find(|p| p.root == root)?;
            state
                .channels(project.id)
                .iter()
                .find(|c| c.name == "general")
                .map(|c| c.id)
        });
        found.is_some() && a.ws.read_with(cx, |ws, _| ws.dialog.is_none())
    });
    found.unwrap()
}

fn agents_in(a: &App, channel: ChannelId) -> Vec<AgentId> {
    a.w.ask(Request::ChannelAgents { channel })
}

fn members(cx: &mut TestAppContext, a: &App, channel: ChannelId) -> Vec<AgentId> {
    a.ws.read_with(cx, |ws, _| ws.state().channel_members(channel))
}

fn own_agents(cx: &mut TestAppContext, a: &App, channel: ChannelId) -> bool {
    a.ws.read_with(cx, |ws, _| {
        ws.state().channel(channel).is_some_and(|c| c.own_agents)
    })
}

fn agent_count(cx: &mut TestAppContext, a: &App) -> usize {
    a.ws.read_with(cx, |ws, _| ws.state().agents().len())
}

fn projects(cx: &mut TestAppContext, a: &App) -> Vec<ProjectId> {
    a.ws.read_with(cx, |ws, _| {
        ws.state().projects().into_iter().map(|p| p.id).collect()
    })
}

#[gpui_kit::test]
fn enter_adds_the_project_with_everyone_in_general(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let api = pick_repo(cx, &a);
    assert_eq!(
        label_of(cx, a.window, "add-project-heading").as_deref(),
        Some("Add api")
    );
    assert_eq!(
        label_of(cx, a.window, "add-project-where").as_deref(),
        Some(format!("{} · main", super::title_bar::home_relative(&api)).as_str())
    );
    assert!(shows(cx, a.window, WHO));
    assert!(shows(cx, a.window, WHO_HINT));
    assert_eq!(
        label_of(cx, a.window, "general-everyone").as_deref(),
        Some(format!("{EVERYONE} (selected)").as_str())
    );
    assert!(has(cx, a.window, "template-security-pass"));
    assert!(has(cx, a.window, "general-empty"));
    assert!(has(cx, a.window, "general-more"));
    press(cx, a.window, "enter");
    let general = general_of(cx, &a, &api);
    assert!(
        !own_agents(cx, &a, general),
        "everyone, as #general always was"
    );
    assert_eq!(members(cx, &a, general), a.w.agents);
}

#[gpui_kit::test]
fn picking_a_team_adds_its_missing_member_with_the_project(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let api = pick_repo(cx, &a);
    click(cx, a.window, "template-security-pass");
    assert_eq!(
        label_of(cx, a.window, "template-status").as_deref(),
        Some("Adds Security Engineer from the library")
    );
    assert_eq!(
        label_of(cx, a.window, "dialog-confirm").as_deref(),
        Some("Add project")
    );
    click(cx, a.window, "dialog-confirm");
    let general = general_of(cx, &a, &api);
    assert_eq!(agent_count(cx, &a), 3);
    let agents = agents_in(&a, general);
    assert_eq!(agents.len(), 2);
    assert_eq!(agents[1], a.w.agents[1], "Sentinel, as the team lists it");
}

#[gpui_kit::test]
fn cancel_adds_nothing(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    pick_repo(cx, &a);
    let before = projects(cx, &a);
    click(cx, a.window, "template-security-pass");
    click(cx, a.window, "dialog-cancel");
    wait_until(cx, "the dialog to close", |cx| {
        a.ws.read_with(cx, |ws, _| ws.dialog.is_none())
    });
    cx.run_until_parked();
    assert_eq!(projects(cx, &a), before);
    assert_eq!(agent_count(cx, &a), 2);
}

#[gpui_kit::test]
fn offline_offers_everyone_and_start_empty_and_still_adds(cx: &mut TestAppContext) {
    let site = LibrarySite::new();
    site.offline(true);
    let a = app(cx, &["Forge", "Sentinel"], site);
    let api = pick_repo(cx, &a);
    assert!(has(cx, a.window, "general-everyone"));
    assert!(has(cx, a.window, "general-empty"));
    assert!(!has(cx, a.window, "template-ship-a-feature"));
    assert!(!has(cx, a.window, "template-security-pass"));
    assert!(!has(cx, a.window, "general-more"));
    click(cx, a.window, "general-empty");
    assert_eq!(
        label_of(cx, a.window, "general-empty").as_deref(),
        Some("Start empty (selected)")
    );
    click(cx, a.window, "dialog-confirm");
    let general = general_of(cx, &a, &api);
    assert!(own_agents(cx, &a, general));
    assert!(members(cx, &a, general).is_empty());
}

#[gpui_kit::test]
fn an_empty_channel_names_its_team_and_adds_another(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let ship: ChannelId = a.w.ask(Request::CreateChannel {
        project: a.w.project,
        name: "ship".into(),
        agents: a.w.agents.clone(),
        own_agents: true,
    });
    open_channel(cx, a.window, ship);
    wait_until(cx, "the team name", |cx| {
        label_of(cx, a.window, "bring-in-label").as_deref()
            == Some("In this channel · Ship a feature")
    });
    assert!(has(cx, a.window, "bring-in-settings"));
    assert!(shows(cx, a.window, super::channel_view::NEED_SOMEONE));
    assert!(has(cx, a.window, "need-someone-browse"));
    assert!(
        !has(cx, a.window, "add-team-ship-a-feature"),
        "the channel has that team"
    );

    let solo: ChannelId = a.w.ask(Request::CreateChannel {
        project: a.w.project,
        name: "solo".into(),
        agents: vec![a.w.agents[0]],
        own_agents: true,
    });
    open_channel(cx, a.window, solo);
    wait_until(cx, "the chips", |cx| {
        has(cx, a.window, "add-team-security-pass")
    });
    assert_eq!(
        label_of(cx, a.window, "bring-in-label").as_deref(),
        Some("In this channel")
    );
    assert!(!has(cx, a.window, format!("bring-in-{}", a.w.agents[1])));
    click(cx, a.window, "add-team-security-pass");
    wait_until(cx, "the team in the channel", |cx| {
        has(cx, a.window, format!("bring-in-{}", a.w.agents[1]))
    });
    assert_eq!(agent_count(cx, &a), 3);
    let agents = agents_in(&a, solo);
    assert_eq!(agents.len(), 3);
    assert_eq!(&agents[..1], &a.w.agents[..1], "Forge stays first");
    wait_until(cx, "the chip to go", |cx| {
        !has(cx, a.window, "add-team-security-pass")
    });
}

#[gpui_kit::test]
fn an_old_empty_channel_lists_everyone_and_a_start_empty_one_lists_no_one(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    // Sent the way clients did before `own_agents`.
    let old: ChannelId = a.w.ask(
        serde_json::from_value(serde_json::json!({
            "type": "create_channel", "project": a.w.project, "name": "old",
        }))
        .unwrap(),
    );
    open_channel(cx, a.window, old);
    wait_until(cx, "every agent", |cx| {
        a.w.agents
            .iter()
            .all(|id| has(cx, a.window, format!("bring-in-{id}")))
    });
    assert_eq!(
        label_of(cx, a.window, "bring-in-label").as_deref(),
        Some("In this channel")
    );

    let project = a.w.project;
    cx.update_window(a.window, |_, window, cx| {
        a.ws.update(cx, |ws, cx| ws.open_new_channel_dialog(project, window, cx));
    })
    .unwrap();
    wait_until(cx, "the templates", |cx| {
        has(cx, a.window, "template-empty")
    });
    click(cx, a.window, "template-empty");
    super::test_ui::type_text(cx, a.window, "scratch");
    click(cx, a.window, "dialog-confirm");
    let mut scratch = None;
    wait_until(cx, "#scratch open", |cx| {
        scratch = a.ws.read_with(cx, |ws, _| {
            ws.nav
                .channel
                .filter(|c| ws.state().channel(*c).is_some_and(|c| c.name == "scratch"))
        });
        scratch.is_some() && has(cx, a.window, "need-someone")
    });
    let scratch = scratch.unwrap();
    assert!(own_agents(cx, &a, scratch));
    assert!(members(cx, &a, scratch).is_empty());
    assert!(!has(cx, a.window, "bring-in"));
    assert!(!has(cx, a.window, format!("bring-in-{}", a.w.agents[0])));
}

#[gpui_kit::test]
fn an_agent_added_from_the_channels_library_joins_that_channel(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let solo: ChannelId = a.w.ask(Request::CreateChannel {
        project: a.w.project,
        name: "solo".into(),
        agents: vec![a.w.agents[0]],
        own_agents: true,
    });
    open_channel(cx, a.window, solo);
    click(cx, a.window, "need-someone-browse");
    wait_until(cx, "the library", |cx| {
        has(cx, a.window, "library-row-security-engineer")
    });
    click(cx, a.window, "library-row-security-engineer");
    wait_until(cx, "the preview", |cx| has(cx, a.window, "library-add"));
    click(cx, a.window, "library-add");
    wait_until(cx, "the agent", |cx| agent_count(cx, &a) == 3);
    wait_until(cx, "the agent in #solo", |cx| {
        members(cx, &a, solo).len() == 2
    });
    assert_eq!(agents_in(&a, solo).len(), 2);
    assert_eq!(agents_in(&a, solo)[0], a.w.agents[0]);
}

#[gpui_kit::test]
fn browsing_for_more_teams_keeps_the_picked_folder(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let api = pick_repo(cx, &a);
    click(cx, a.window, "add-project-name");
    press(cx, a.window, "cmd-a backspace");
    super::test_ui::type_text(cx, a.window, "Api2");
    click(cx, a.window, "add-project-mode-in-place");
    click(cx, a.window, "general-more");
    wait_until(cx, "the library's teams", |cx| {
        has(cx, a.window, "library-row-security-pass")
    });
    click(cx, a.window, "library-back");
    click(cx, a.window, "settings-back");
    wait_until(cx, "the dialog again", |cx| {
        label_of(cx, a.window, "add-project-heading").as_deref() == Some("Add Api2")
    });
    assert!(shows(cx, a.window, "In the folder itself (selected)"));
    click(cx, a.window, "dialog-confirm");
    general_of(cx, &a, &api);
    let project = a.ws.read_with(cx, |ws, _| {
        ws.state()
            .projects()
            .into_iter()
            .find(|p| p.root == api)
            .cloned()
            .unwrap()
    });
    assert_eq!(project.name, "Api2");
    assert_eq!(
        project.work_mode,
        crew_core::project_kind::WorkMode::InPlace
    );
}

#[gpui_kit::test]
fn a_team_whose_only_missing_member_cant_run_offers_no_chip(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let spec = crew_core::agent::AgentSpec {
        runtime: crew_core::agent::Runtime::Codex,
        model: String::new(),
        ..super::thread_tests::agent("Sentinel", "Reviewer")
    };
    let _: serde_json::Value = a.w.ask(Request::UpdateAgent {
        agent: a.w.agents[1],
        spec,
    });
    let solo: ChannelId = a.w.ask(Request::CreateChannel {
        project: a.w.project,
        name: "solo".into(),
        agents: vec![a.w.agents[0]],
        own_agents: true,
    });
    open_channel(cx, a.window, solo);
    wait_until(cx, "the chips", |cx| {
        has(cx, a.window, "add-team-security-pass")
    });
    assert!(
        !has(cx, a.window, "add-team-ship-a-feature"),
        "Forge is in, and Sentinel can't run"
    );
}

#[gpui_kit::test]
fn a_project_that_fails_to_add_leaves_no_new_agents(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let api = pick_repo(cx, &a);
    click(cx, a.window, "template-security-pass");
    std::fs::remove_dir_all(&api).unwrap();
    click(cx, a.window, "dialog-confirm");
    wait_until(cx, "the error", |cx| has(cx, a.window, "dialog-error"));
    wait_until(cx, "the new agent gone", |cx| agent_count(cx, &a) == 2);
    assert!(projects(cx, &a).len() == 1, "no project either");
}

#[gpui_kit::test]
fn an_archived_channel_offers_no_teams_and_takes_no_agents(cx: &mut TestAppContext) {
    let a = app(cx, &["Forge", "Sentinel"], LibrarySite::new());
    let solo: ChannelId = a.w.ask(Request::CreateChannel {
        project: a.w.project,
        name: "solo".into(),
        agents: vec![a.w.agents[0]],
        own_agents: true,
    });
    open_channel(cx, a.window, solo);
    wait_until(cx, "the chips", |cx| {
        has(cx, a.window, "add-team-security-pass")
    });
    let _: serde_json::Value = a.w.ask(Request::ArchiveChannel {
        channel: solo,
        stop_runs: false,
    });
    wait_until(cx, "the channel archived", |cx| {
        a.ws.read_with(cx, |ws, _| {
            ws.state()
                .channel(solo)
                .is_some_and(|c| c.archived_at.is_some())
        })
    });
    assert!(!has(cx, a.window, "need-someone"));
    assert!(!has(cx, a.window, "add-team-security-pass"));
    assert!(a.ws.read_with(cx, |ws, _| ws.teams_to_add(solo).is_empty()));
    let refused = futures::executor::block_on(a.w.client.request(Request::AddChannelAgents {
        channel: solo,
        agents: vec![a.w.agents[1]],
    }));
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(agents_in(&a, solo), [a.w.agents[0]]);
}
