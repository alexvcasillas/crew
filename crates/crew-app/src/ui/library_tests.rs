//! Settings › Agents › Add from library, with a real crewd reading a copy of `library/`.

use std::sync::Arc;

use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

use super::test_ui::{click, has, label_of, open_sized_tall, press, shows, type_text, wait_until};
use super::thread_tests::{World, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, LibrarySite, fake_claude, short_home};

/// The temp dirs and crewd live as long as the test.
#[allow(dead_code)]
pub(super) struct Lib {
    pub tmp: tempfile::TempDir,
    pub home: tempfile::TempDir,
    pub site: Arc<LibrarySite>,
    pub daemon: Option<Daemon>,
    pub w: World,
    pub window: AnyWindowHandle,
    pub ws: Entity<Workspace>,
}

/// crewd on a copy of the library, a project with `names` as agents, and Settings › Agents open.
pub(super) fn settings_agents(cx: &mut TestAppContext, names: &[&str]) -> Lib {
    settings_agents_with(cx, names, LibrarySite::new())
}

pub(super) fn settings_agents_with(
    cx: &mut TestAppContext,
    names: &[&str],
    site: Arc<LibrarySite>,
) -> Lib {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let daemon = Daemon::start_with_library(
        home.path().to_path_buf(),
        fake_claude(tmp.path(), "exit 0"),
        &site,
    );
    let w = world(home.path(), &tmp.path().join("repo"), names);
    let (window, ws) = open_sized_tall(cx, home.path(), 1440., 1400.);
    let count = names.len();
    wait_until(cx, "the runtimes and agents", |cx| {
        ws.read_with(cx, |ws, _| {
            !ws.runtimes.is_empty() && ws.state().agents().len() == count
        })
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    Lib {
        tmp,
        home,
        site,
        daemon: Some(daemon),
        w,
        window,
        ws,
    }
}

/// Opens the library and waits for its list.
pub(super) fn open_library(cx: &mut TestAppContext, l: &Lib) {
    click(cx, l.window, "library-open");
    wait_until(cx, "the list", |cx| has(cx, l.window, "library-row-forge"));
}

pub(super) fn rows(cx: &mut TestAppContext, l: &Lib) -> Vec<String> {
    l.ws.read_with(cx, |ws, _| {
        ws.library
            .as_ref()
            .map(|lib| lib.visible_items().iter().map(|e| e.slug.clone()).collect())
            .unwrap_or_default()
    })
}

fn search(cx: &mut TestAppContext, l: &Lib, text: &str) {
    click(cx, l.window, "library-search");
    press(cx, l.window, "cmd-a");
    press(cx, l.window, "backspace");
    if !text.is_empty() {
        type_text(cx, l.window, text);
    }
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_button_opens_the_library_and_loads_the_index(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    assert_eq!(
        label_of(cx, l.window, "library-open").as_deref(),
        Some("Add from library")
    );
    open_library(cx, &l);
    assert!(shows(cx, l.window, "Add from library"));
    assert!(has(cx, l.window, "library-row-security-engineer"));
    click(cx, l.window, "library-back");
    assert!(!has(cx, l.window, "library-row-forge"));
    assert!(has(cx, l.window, "settings-agent-list"));
}

#[gpui_kit::test]
fn tabs_show_their_own_items_and_counts(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    assert_eq!(
        label_of(cx, l.window, "library-tab-agents").as_deref(),
        Some("Agents 20")
    );
    assert_eq!(
        label_of(cx, l.window, "library-tab-skills").as_deref(),
        Some("Skills 4")
    );
    assert_eq!(
        label_of(cx, l.window, "library-tab-teams").as_deref(),
        Some("Teams 3")
    );
    click(cx, l.window, "library-tab-skills");
    assert_eq!(rows(cx, &l).len(), 4);
    assert!(has(cx, l.window, "library-row-release-notes"));
    assert!(!has(cx, l.window, "library-row-forge"));
    click(cx, l.window, "library-tab-teams");
    assert!(has(cx, l.window, "library-row-security-pass"));
}

#[gpui_kit::test]
fn search_and_division_filter_narrow_the_list(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    search(cx, &l, "sec");
    let found = rows(cx, &l);
    assert!(
        found.contains(&"security-engineer".to_string()),
        "{found:?}"
    );
    assert!(found.contains(&"secrets-credential-engineer".to_string()));
    assert!(!found.contains(&"forge".to_string()));
    search(cx, &l, "");
    click(cx, l.window, "library-chip-testing");
    let testing = rows(cx, &l);
    assert!(!testing.is_empty());
    let divisions: Vec<Option<String>> = l.ws.read_with(cx, |ws, _| {
        ws.library
            .as_ref()
            .unwrap()
            .visible_items()
            .iter()
            .map(|e| e.division.clone())
            .collect()
    });
    assert!(divisions.iter().all(|d| d.as_deref() == Some("Testing")));
    click(cx, l.window, "library-chip-all");
    assert_eq!(rows(cx, &l).len(), 20);
}

#[gpui_kit::test]
fn search_ignores_case_and_matches_descriptions(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    search(cx, &l, "WCAG");
    assert_eq!(rows(cx, &l), ["accessibility-auditor"]);
}

#[gpui_kit::test]
fn a_search_with_no_match_says_so(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    search(cx, &l, "zzzz no such agent");
    assert!(shows(cx, l.window, "Nothing matches"));
    click(cx, l.window, "library-search-clear");
    assert_eq!(rows(cx, &l).len(), 20);
}

#[gpui_kit::test]
fn offline_with_no_cache_shows_cant_reach_the_library(cx: &mut TestAppContext) {
    let site = LibrarySite::new();
    site.offline(true);
    let l = settings_agents_with(cx, &["Forge"], site);
    click(cx, l.window, "library-open");
    wait_until(cx, "the offline state", |cx| {
        has(cx, l.window, "library-offline")
    });
    assert!(shows(cx, l.window, "Can't reach the library"));
    assert!(!has(cx, l.window, "library-row-forge"));
    l.site.offline(false);
    click(cx, l.window, "library-retry");
    wait_until(cx, "the list", |cx| has(cx, l.window, "library-row-forge"));
}

#[gpui_kit::test]
fn offline_with_a_cache_shows_the_list_and_says_so(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    let footer = label_of(cx, l.window, "library-footer").unwrap();
    assert!(footer.starts_with("20 agents · updated "), "{footer}");
    assert!(!footer.contains("saved copy"));
    l.site.offline(true);
    click(cx, l.window, "library-refresh");
    wait_until(cx, "the saved copy", |cx| {
        label_of(cx, l.window, "library-footer").is_some_and(|f| f.contains("from the saved copy"))
    });
    assert!(has(cx, l.window, "library-row-forge"));
}
