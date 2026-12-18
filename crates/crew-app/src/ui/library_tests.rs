//! Settings › Agents › Add from library, with a real crewd reading a copy of `library/`.

use std::sync::Arc;

use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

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
    let (window, ws) = open_sized_tall(cx, home.path(), 1440., 2400.);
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

pub(super) fn select(cx: &mut TestAppContext, l: &Lib, slug: &str) {
    click(cx, l.window, format!("library-row-{slug}"));
    wait_until(cx, "the preview", |cx| {
        has(cx, l.window, "library-instructions") || has(cx, l.window, "library-item-error")
    });
}

fn agent_named(
    cx: &mut TestAppContext,
    l: &Lib,
    name: &str,
) -> Option<crew_core::agent::AgentSpec> {
    l.ws.read_with(cx, |ws, _| {
        ws.state()
            .agents()
            .iter()
            .find(|a| a.spec.name == name)
            .map(|a| a.spec.clone())
    })
}

fn agent_count(cx: &mut TestAppContext, l: &Lib) -> usize {
    l.ws.read_with(cx, |ws, _| ws.state().agents().len())
}

fn enabled(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> bool {
    use gpui_kit::test::TestWindowExt as _;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .try_find(id.to_string())
            .is_some_and(|e| e.disabled() != Some(true))
    })
    .unwrap()
}

#[gpui_kit::test]
fn selecting_a_row_shows_its_full_contents(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    select(cx, &l, "security-engineer");
    assert_eq!(
        label_of(cx, l.window, "library-cost").as_deref(),
        Some("Adds about 1.6k tokens to every run")
    );
    assert_eq!(
        label_of(cx, l.window, "library-source").as_deref(),
        Some("Based on agency-agents (MIT)")
    );
    let text = label_of(cx, l.window, "library-instructions").unwrap();
    assert!(text.starts_with("# Security Engineer"), "{text}");
    assert!(!text.contains("based_on:"), "no front matter");
    assert!(shows(cx, l.window, super::library::preview::NOTE));
}

#[gpui_kit::test]
fn read_all_expands_the_instructions(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    select(cx, &l, "security-engineer");
    let total = label_of(cx, l.window, "library-instructions")
        .unwrap()
        .lines()
        .count();
    assert!(total > 24);
    assert!(shows(cx, l.window, &format!("Read all {total} lines")));
    click(cx, l.window, "library-read-all");
    assert!(!has(cx, l.window, "library-read-all"));
}

#[gpui_kit::test]
fn adding_creates_the_agent_with_the_chosen_settings(cx: &mut TestAppContext) {
    use crew_core::agent::{PermissionMode, Runtime};
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    select(cx, &l, "security-engineer");
    assert!(
        has(cx, l.window, "library-runtime-claude"),
        "the editor's runtime picker"
    );
    assert!(has(cx, l.window, "library-runtime-grok"));
    click(cx, l.window, "library-model-sonnet");
    click(cx, l.window, "library-permission-edit");
    click(cx, l.window, "library-add");
    wait_until(cx, "the agent", |cx| {
        agent_named(cx, &l, "Security Engineer").is_some()
    });
    let spec = agent_named(cx, &l, "Security Engineer").unwrap();
    assert_eq!(spec.runtime, Runtime::ClaudeCode);
    assert_eq!(spec.model, "sonnet");
    assert_eq!(spec.permission_mode, PermissionMode::EditFiles);
    assert!(spec.instructions.starts_with("# Security Engineer"));
    wait_until(cx, "the badge", |cx| {
        has(cx, l.window, "library-row-security-engineer-added")
    });
    assert_eq!(
        label_of(cx, l.window, "library-add").as_deref(),
        Some("Added")
    );
}

#[gpui_kit::test]
fn adding_with_a_taken_name_asks_for_another_and_adds_nothing(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    select(cx, &l, "forge");
    assert_eq!(
        label_of(cx, l.window, "library-name-note").as_deref(),
        Some(super::library::preview::NAME_TAKEN)
    );
    let proposed = l.ws.read_with(cx, |ws, cx| {
        ws.library
            .as_ref()
            .unwrap()
            .add
            .as_ref()
            .unwrap()
            .name
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(proposed, "Forge 2");
    click(cx, l.window, "library-name");
    press(cx, l.window, "cmd-a");
    type_text(cx, l.window, "forge");
    click(cx, l.window, "library-add");
    wait_until(cx, "the refusal", |cx| {
        has(cx, l.window, "library-add-error")
    });
    assert_eq!(
        label_of(cx, l.window, "library-add-error").as_deref(),
        Some(super::library::preview::NAME_TAKEN)
    );
    assert_eq!(agent_count(cx, &l), 1);
    click(cx, l.window, "library-name");
    press(cx, l.window, "cmd-a");
    type_text(cx, l.window, "Forge 2");
    click(cx, l.window, "library-add");
    wait_until(cx, "the second Forge", |cx| {
        agent_named(cx, &l, "Forge 2").is_some()
    });
}

#[gpui_kit::test]
fn a_failed_download_shows_the_reason_and_adds_nothing(cx: &mut TestAppContext) {
    let site = LibrarySite::new();
    site.missing("agents/security-engineer.md");
    let l = settings_agents_with(cx, &["Forge"], site);
    open_library(cx, &l);
    select(cx, &l, "security-engineer");
    let said = "Couldn't download Security Engineer, try again.";
    assert_eq!(
        label_of(cx, l.window, "library-item-error").as_deref(),
        Some(said)
    );
    click(cx, l.window, "library-add");
    wait_until(cx, "the error", |cx| has(cx, l.window, "library-add-error"));
    assert_eq!(
        label_of(cx, l.window, "library-add-error").as_deref(),
        Some(said)
    );
    assert_eq!(agent_count(cx, &l), 1);
    assert!(enabled(cx, l.window, "library-add"));
}

fn open_skill(cx: &mut TestAppContext, l: &Lib, slug: &str) {
    click(cx, l.window, "library-tab-skills");
    click(cx, l.window, format!("library-row-{slug}"));
    wait_until(cx, "the skill", |cx| {
        has(cx, l.window, "library-skill-install") || has(cx, l.window, "library-item-error")
    });
}

fn installed(cx: &mut TestAppContext, l: &Lib) -> bool {
    has(cx, l.window, "library-skill-installed") || has(cx, l.window, "library-skill-error")
}

#[gpui_kit::test]
fn a_skill_with_scripts_shows_every_script_and_the_warning(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    assert!(has(cx, l.window, "library-tab-skills"));
    click(cx, l.window, "library-tab-skills");
    assert!(has(cx, l.window, "library-row-release-notes-runs"));
    open_skill(cx, &l, "release-notes");
    let sh = label_of(cx, l.window, "library-viewer-scripts/collect-commits.sh").unwrap();
    assert!(sh.starts_with("#!/usr/bin/env bash"), "{sh}");
    let py = label_of(cx, l.window, "library-viewer-scripts/format-notes.py").unwrap();
    assert!(py.starts_with("#!/usr/bin/env python3"), "{py}");
    let warning = label_of(cx, l.window, "library-warning").unwrap();
    assert!(warning.starts_with(super::library::skill::WARNING));
    assert!(warning.contains("It has 2 scripts"), "{warning}");
    assert!(has(cx, l.window, "library-runs-code"));
    click(cx, l.window, "library-crumb-skills");
    click(cx, l.window, "library-row-bug-report");
    wait_until(cx, "bug-report", |cx| {
        has(cx, l.window, "library-viewer-SKILL.md")
    });
    assert!(!has(cx, l.window, "library-warning"));
    assert!(!has(cx, l.window, "library-runs-code"));
}

#[gpui_kit::test]
fn install_is_not_possible_until_scripts_have_been_shown(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    click(cx, l.window, "library-tab-skills");
    click(cx, l.window, "library-row-release-notes");
    // The install button only comes with the files, every script among them.
    wait_until(cx, "the button", |cx| {
        has(cx, l.window, "library-skill-install")
    });
    assert!(has(
        cx,
        l.window,
        "library-viewer-scripts/collect-commits.sh"
    ));
    assert!(has(cx, l.window, "library-viewer-scripts/format-notes.py"));
    assert!(enabled(cx, l.window, "library-skill-install"));
    assert!(!shows(cx, l.window, "Skip"));
}

#[gpui_kit::test]
fn installing_writes_into_the_chosen_roots(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    click(cx, l.window, "library-install-both");
    assert_eq!(
        label_of(cx, l.window, "library-skill-install").as_deref(),
        Some("Install for both")
    );
    click(cx, l.window, "library-skill-install");
    wait_until(cx, "the install", |cx| installed(cx, &l));
    let root = l.site.dir.path();
    for cli in ["claude", "codex"] {
        let dir = root.join(cli).join("skills/release-notes");
        assert!(dir.join(".crew-library").exists(), "{cli}");
        assert!(dir.join("scripts/collect-commits.sh").exists(), "{cli}");
    }
    assert_eq!(
        label_of(cx, l.window, "library-skill-installed").as_deref(),
        Some("Installed for Claude Code and Codex")
    );
    assert!(has(
        cx,
        l.window,
        "library-file-scripts/format-notes.py-written"
    ));
}

#[gpui_kit::test]
fn choosing_claude_only_installs_one(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    click(cx, l.window, "library-install-claude");
    click(cx, l.window, "library-skill-install");
    wait_until(cx, "the install", |cx| installed(cx, &l));
    let root = l.site.dir.path();
    assert!(root.join("claude/skills/release-notes/SKILL.md").exists());
    assert!(!root.join("codex/skills/release-notes").exists());
}

#[gpui_kit::test]
fn an_existing_skill_offers_another_name(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let mine = l.site.dir.path().join("claude/skills/release-notes");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("SKILL.md"), "my own").unwrap();
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    click(cx, l.window, "library-install-claude");
    click(cx, l.window, "library-skill-install");
    wait_until(cx, "the refusal", |cx| {
        has(cx, l.window, "library-skill-error")
    });
    assert_eq!(
        label_of(cx, l.window, "library-skill-error").as_deref(),
        Some(crew_proto::LIBRARY_SKILL_EXISTS)
    );
    assert!(has(cx, l.window, "library-skill-name"));
    click(cx, l.window, "library-skill-install");
    wait_until(cx, "the install", |cx| {
        has(cx, l.window, "library-skill-installed")
    });
    let other = l.site.dir.path().join("claude/skills/release-notes-2");
    assert!(other.join(".crew-library").exists());
    assert_eq!(
        std::fs::read_to_string(mine.join("SKILL.md")).unwrap(),
        "my own"
    );
    assert!(!mine.join(".crew-library").exists());
}

#[gpui_kit::test]
fn a_failed_install_shows_the_reason_and_installs_nothing(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let root = l.site.dir.path();
    std::fs::create_dir_all(root.join("codex")).unwrap();
    std::fs::write(root.join("codex/skills"), "").unwrap();
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    click(cx, l.window, "library-install-both");
    click(cx, l.window, "library-skill-install");
    wait_until(cx, "the failure", |cx| {
        has(cx, l.window, "library-skill-error")
    });
    assert!(!root.join("claude/skills/release-notes").exists());
    assert!(enabled(cx, l.window, "library-skill-install"));
}

#[gpui_kit::test]
fn the_installed_row_shows_installed_for_the_chosen_clis(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    click(cx, l.window, "library-install-claude");
    click(cx, l.window, "library-skill-install");
    wait_until(cx, "the install", |cx| installed(cx, &l));
    click(cx, l.window, "library-crumb-skills");
    assert_eq!(
        label_of(cx, l.window, "library-row-release-notes-installed").as_deref(),
        Some("Installed for Claude Code")
    );
}

fn open_team(cx: &mut TestAppContext, l: &Lib, slug: &str) {
    click(cx, l.window, "library-tab-teams");
    click(cx, l.window, format!("library-row-{slug}"));
    wait_until(cx, "the team", |cx| has(cx, l.window, "library-team-add"));
}

/// Waits for which library agents the crew has.
fn resolved(cx: &mut TestAppContext, l: &Lib, n: usize) {
    wait_until(cx, "the crew's library agents", |cx| {
        l.ws.read_with(cx, |ws, _| {
            ws.library.as_ref().is_some_and(|lib| lib.added.len() >= n)
        })
    });
}

#[gpui_kit::test]
fn the_teams_tab_lists_the_three_teams(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    click(cx, l.window, "library-tab-teams");
    assert_eq!(
        rows(cx, &l),
        ["explore-a-codebase", "security-pass", "ship-a-feature"]
    );
}

#[gpui_kit::test]
fn a_team_preview_lists_members_and_what_it_will_add(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    open_library(cx, &l);
    resolved(cx, &l, 2);
    open_team(cx, &l, "security-pass");
    assert!(has(cx, l.window, "library-team-member-security-engineer"));
    assert!(has(cx, l.window, "library-team-member-sentinel-in"));
    assert_eq!(
        label_of(cx, l.window, "library-team-status").as_deref(),
        Some("Adds Security Engineer from the library")
    );
    assert_eq!(
        label_of(cx, l.window, "library-team-add").as_deref(),
        Some("Add team and 1 agent")
    );
    click(cx, l.window, "library-row-ship-a-feature");
    assert!(
        label_of(cx, l.window, "library-team-status")
            .unwrap()
            .contains("Nothing new to add")
    );
    assert_eq!(
        label_of(cx, l.window, "library-team-add").as_deref(),
        Some("Added")
    );
}

#[gpui_kit::test]
fn adding_a_team_adds_missing_agents_and_remembers_the_template(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    open_library(cx, &l);
    resolved(cx, &l, 2);
    open_team(cx, &l, "security-pass");
    click(cx, l.window, "library-team-add");
    wait_until(cx, "Security Engineer", |cx| {
        agent_named(cx, &l, "Security Engineer").is_some()
    });
    assert_eq!(agent_count(cx, &l), 3);
    wait_until(cx, "the badge", |cx| {
        has(cx, l.window, "library-row-security-pass-added")
    });
    let templates: Vec<crew_proto::TeamTemplateInfo> = l.w.ask(crew_proto::Request::TeamTemplates);
    assert_eq!(templates.len(), 3, "a built-in team isn't added twice");
    assert!(templates.iter().all(|t| t.builtin));
}

#[gpui_kit::test]
fn a_missing_member_that_cannot_be_downloaded_adds_nothing(cx: &mut TestAppContext) {
    let site = LibrarySite::new();
    site.missing("agents/security-engineer.md");
    let l = settings_agents_with(cx, &["Forge"], site);
    open_library(cx, &l);
    resolved(cx, &l, 1);
    open_team(cx, &l, "security-pass");
    assert_eq!(
        label_of(cx, l.window, "library-team-add").as_deref(),
        Some("Add team and 2 agents")
    );
    click(cx, l.window, "library-team-add");
    wait_until(cx, "the error", |cx| {
        has(cx, l.window, "library-team-error")
    });
    assert_eq!(
        label_of(cx, l.window, "library-team-error").as_deref(),
        Some("Couldn't download Security Engineer, try again.")
    );
    assert_eq!(agent_count(cx, &l), 1, "all or nothing: no Sentinel either");
}
