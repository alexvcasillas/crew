//! Board 1: the first launch adds Forge, Sentinel and Scout, with a real crewd on a temp home.

use std::path::Path;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::ids::AgentId;
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::first_launch::{CODEX_LOGIN_FIRST, NO_STARTERS_TITLE, STARTER_GAP, STARTERS_KEY};
use super::test_ui::{click, has, label_of, open_tall, shows, wait_to_show, wait_until};
use super::thread_tests::ask;
use super::workspace::Workspace;
use crate::client;
use crate::connection::ConnectionConfig;
use crate::test_support::{Daemon, fake_codex, short_home};

const TITLE: &str = "Your crew is getting ready";

/// Advances the app clock between checks, so the 120 ms gaps pass.
fn wait_for_card(cx: &mut TestAppContext, window: AnyWindowHandle, slug: &str, label: &str) {
    let id = format!("first-launch-card-{slug}");
    wait_until(cx, label, |cx| {
        cx.executor().advance_clock(STARTER_GAP);
        label_of(cx, window, id.clone()).as_deref() == Some(label)
    });
}

fn names(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Vec<String> {
    ws.read_with(cx, |ws, _| {
        ws.state()
            .agents()
            .iter()
            .map(|a| a.spec.name.clone())
            .collect()
    })
}

fn enabled(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .try_find(id.to_string())
            .is_some_and(|e| e.disabled() != Some(true))
    })
    .unwrap()
}

fn make_agent(home: &Path, name: &str, instructions: &str) {
    let (client, _events) = client::spawn(ConnectionConfig {
        crew_home: home.to_path_buf(),
    });
    let spec = AgentSpec {
        instructions: instructions.into(),
        ..super::thread_tests::agent(name, "Engineer")
    };
    let _: AgentId = ask(&client, Request::CreateAgent { spec });
}

#[gpui_kit::test]
fn first_launch_adds_the_three_starters_in_order(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, TITLE);
    assert!(has(cx, window, "first-launch-skip"));
    assert!(has(cx, window, "first-launch-library"));
    wait_for_card(cx, window, "forge", "Forge Added");
    assert!(!enabled(cx, window, "first-launch-add-project"));
    wait_for_card(cx, window, "scout", "Scout Added");
    assert_eq!(
        label_of(cx, window, "first-launch-card-sentinel").as_deref(),
        Some("Sentinel Added")
    );
    wait_until(cx, "the three agents", |cx| names(cx, &ws).len() == 3);
    assert_eq!(names(cx, &ws), ["Forge", "Sentinel", "Scout"]);
    let store = crew_core::store::Store::open(&home.path().join("crew.db")).unwrap();
    let slugs: Vec<String> = store
        .library_items()
        .unwrap()
        .into_iter()
        .map(|(_, item)| item.slug)
        .collect();
    assert_eq!(slugs, ["forge", "sentinel", "scout"]);
    let (client, _events) = client::spawn(ConnectionConfig {
        crew_home: home.path().to_path_buf(),
    });
    let updates: Vec<crew_proto::LibraryUpdate> = ask(&client, Request::LibraryUpdates);
    assert!(updates.is_empty());
    ws.read_with(cx, |ws, _| {
        for (agent, file) in ws.state().agents().iter().zip(crew_library::starters()) {
            assert_eq!(agent.spec.instructions, file.instructions);
        }
        assert_eq!(
            ws.state().agents()[2].spec.permission_mode,
            PermissionMode::ReadOnly
        );
    });
    assert!(enabled(cx, window, "first-launch-add-project"));
}

#[gpui_kit::test]
fn a_relaunch_does_not_duplicate_the_starters(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    {
        let (window, ws) = open_tall(cx, home.path());
        wait_to_show(cx, window, TITLE);
        wait_for_card(cx, window, "scout", "Scout Added");
        wait_until(cx, "the three agents", |cx| names(cx, &ws).len() == 3);
        wait_until(cx, "the first launch remembered", |_| {
            crate::prefs::read(home.path(), STARTERS_KEY) == Some(serde_json::json!("done"))
        });
    }
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, NO_STARTERS_TITLE);
    assert!(!has(cx, window, "first-launch-card-forge"));
    for _ in 0..5 {
        cx.executor().advance_clock(STARTER_GAP);
        cx.run_until_parked();
    }
    assert_eq!(names(cx, &ws).len(), 3);
}

#[gpui_kit::test]
fn an_interrupted_first_launch_adds_only_the_missing_starters(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    crate::prefs::write(home.path(), STARTERS_KEY, serde_json::json!("adding")).unwrap();
    make_agent(home.path(), "forge", "mine");
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, TITLE);
    wait_for_card(cx, window, "scout", "Scout Added");
    assert_eq!(
        label_of(cx, window, "first-launch-card-forge").as_deref(),
        Some("Forge Added")
    );
    wait_until(cx, "three agents", |cx| names(cx, &ws).len() == 3);
    ws.read_with(cx, |ws, _| {
        let agents = ws.state().agents();
        let forge = agents.iter().find(|a| a.spec.name == "forge").unwrap();
        assert_eq!(forge.spec.instructions, "mine");
        assert!(!agents.iter().any(|a| a.spec.name == "Forge"));
    });
}

#[gpui_kit::test]
fn a_deleted_starter_stays_gone_after_a_relaunch(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    {
        let (window, ws) = open_tall(cx, home.path());
        wait_to_show(cx, window, TITLE);
        wait_for_card(cx, window, "scout", "Scout Added");
        wait_until(cx, "the three agents", |cx| names(cx, &ws).len() == 3);
        wait_until(cx, "the first launch remembered", |_| {
            crate::prefs::read(home.path(), STARTERS_KEY) == Some(serde_json::json!("done"))
        });
        let sentinel = ws.read_with(cx, |ws, _| ws.state().agents()[1].id);
        let (client, _events) = client::spawn(ConnectionConfig {
            crew_home: home.path().to_path_buf(),
        });
        let _: serde_json::Value = ask(&client, Request::DeleteAgent { agent: sentinel });
        wait_until(cx, "Sentinel deleted", |cx| names(cx, &ws).len() == 2);
    }
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, NO_STARTERS_TITLE);
    for _ in 0..10 {
        cx.executor().advance_clock(STARTER_GAP);
        cx.run_until_parked();
    }
    assert_eq!(names(cx, &ws), ["Forge", "Scout"]);
    assert!(!has(cx, window, "first-launch-card-sentinel"));
}

#[gpui_kit::test]
fn a_user_with_agents_but_no_projects_gets_no_starters(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    make_agent(home.path(), "Reviewer", "");
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, NO_STARTERS_TITLE);
    assert!(!shows(cx, window, TITLE));
    for _ in 0..10 {
        cx.executor().advance_clock(STARTER_GAP);
        cx.run_until_parked();
    }
    assert_eq!(names(cx, &ws), ["Reviewer"]);
    assert!(enabled(cx, window, "first-launch-add-project"));
}

#[gpui_kit::test]
fn codex_only_gives_three_codex_agents_and_a_note_when_signed_out(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let run_dir = tmp.path().join("runs");
    std::fs::create_dir_all(&run_dir).unwrap();
    let home = short_home();
    let opts = crewd::ServeOptions {
        no_title_runs: true,
        claude_bin: Some("/nonexistent/claude".into()),
        codex_bin: Some(fake_codex(tmp.path(), &run_dir, 1)),
        ..Default::default()
    };
    let _daemon = Daemon::start_with_options(home.path().to_path_buf(), opts);
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, TITLE);
    wait_for_card(cx, window, "scout", "Scout Added");
    assert!(shows(cx, window, CODEX_LOGIN_FIRST));
    wait_until(cx, "three agents", |cx| names(cx, &ws).len() == 3);
    ws.read_with(cx, |ws, _| {
        for agent in ws.state().agents() {
            assert_eq!(agent.spec.runtime, Runtime::Codex, "{}", agent.spec.name);
        }
        assert_eq!(
            ws.state().agents()[2].spec.permission_mode,
            PermissionMode::ReadOnly
        );
    });
}

#[gpui_kit::test]
fn a_failed_create_shows_the_reason_and_a_retry(cx: &mut TestAppContext) {
    let home = short_home();
    let daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, TITLE);
    wait_until(cx, "Forge added", |cx| {
        label_of(cx, window, "first-launch-card-forge").as_deref() == Some("Forge Added")
    });
    drop(daemon);
    wait_for_card(cx, window, "sentinel", "Sentinel Failed");
    assert_eq!(
        label_of(cx, window, "first-launch-card-scout").as_deref(),
        Some("Scout Waiting")
    );
    assert!(has(cx, window, "first-launch-card-error-sentinel"));
    assert!(!enabled(cx, window, "first-launch-add-project"));

    let _daemon = Daemon::start(home.path().to_path_buf());
    wait_until(cx, "connected again", |cx| {
        ws.read_with(cx, |ws, _| {
            matches!(
                ws.state().connection(),
                Some(crate::model::ConnectionState::Connected)
            )
        })
    });
    click(cx, window, "first-launch-retry");
    wait_for_card(cx, window, "scout", "Scout Added");
    wait_until(cx, "three agents", |cx| names(cx, &ws).len() == 3);
    let mut all = names(cx, &ws);
    all.sort();
    assert_eq!(all, ["Forge", "Scout", "Sentinel"]);
}

#[gpui_kit::test]
fn skipping_while_adding_still_adds_all_three(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, TITLE);
    wait_until(cx, "Forge added", |cx| {
        label_of(cx, window, "first-launch-card-forge").as_deref() == Some("Forge Added")
    });
    click(cx, window, "first-launch-skip");
    ws.read_with(cx, |ws, _| assert!(ws.first_launch.is_none()));
    wait_until(cx, "the other two", |cx| {
        cx.executor().advance_clock(STARTER_GAP);
        names(cx, &ws).len() == 3
    });
    assert_eq!(names(cx, &ws), ["Forge", "Sentinel", "Scout"]);
}

#[gpui_kit::test]
fn the_library_link_opens_add_from_library(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, TITLE);
    click(cx, window, "first-launch-library");
    wait_until(cx, "the library", |cx| {
        ws.read_with(cx, |ws, _| ws.library.is_some())
    });
    assert!(has(cx, window, "library-list"));
}
