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

pub(super) fn search(cx: &mut TestAppContext, l: &Lib, text: &str) {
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

pub(super) fn agent_named(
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

pub(super) fn enabled(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> bool {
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

fn set_runtimes(cx: &mut TestAppContext, l: &Lib, runtimes: Vec<crew_proto::RuntimeInfo>) {
    l.ws.update(cx, |ws, cx| {
        ws.runtimes = runtimes;
        ws.library_runtimes_changed(cx);
        cx.notify();
    });
}

#[gpui_kit::test]
fn add_waits_until_crewd_says_which_clis_are_installed(cx: &mut TestAppContext) {
    use super::library::preview::CHECKING;
    let l = settings_agents(cx, &["Forge"]);
    let known = l.ws.read_with(cx, |ws, _| ws.runtimes.clone());
    set_runtimes(cx, &l, Vec::new());
    open_library(cx, &l);
    select(cx, &l, "security-engineer");
    assert!(!enabled(cx, l.window, "library-add"));
    assert!(shows(cx, l.window, CHECKING));
    set_runtimes(cx, &l, known.clone());
    assert!(enabled(cx, l.window, "library-add"));
    assert!(!shows(cx, l.window, CHECKING));
    let gone: Vec<_> = known
        .into_iter()
        .map(|mut r| {
            if r.runtime == crew_core::agent::Runtime::ClaudeCode {
                r.installed = false;
            }
            r
        })
        .collect();
    set_runtimes(cx, &l, gone);
    assert!(!enabled(cx, l.window, "library-add"));
    assert_eq!(
        label_of(cx, l.window, "library-add-why").as_deref(),
        Some("Claude Code isn't installed anymore. Install it or pick another CLI.")
    );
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
        agent_named(cx, &l, "Security-Engineer").is_some()
    });
    let spec = agent_named(cx, &l, "Security-Engineer").unwrap();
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
    assert_eq!(proposed, "Forge-2");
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
    assert_eq!(
        label_of(cx, l.window, "library-add-error").as_deref(),
        Some("Use only letters, digits, - and _ in the name, so you can @mention it.")
    );
    assert_eq!(agent_count(cx, &l), 1);
    click(cx, l.window, "library-name");
    press(cx, l.window, "cmd-a");
    type_text(cx, l.window, "Forge-2");
    click(cx, l.window, "library-add");
    wait_until(cx, "the second Forge", |cx| {
        agent_named(cx, &l, "Forge-2").is_some()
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

pub(super) fn open_skill(cx: &mut TestAppContext, l: &Lib, slug: &str) {
    click(cx, l.window, "library-tab-skills");
    click(cx, l.window, format!("library-row-{slug}"));
    wait_until(cx, "the skill", |cx| {
        has(cx, l.window, "library-skill-install") || has(cx, l.window, "library-item-error")
    });
}

/// As if crewd had found `runtime` installed and signed in.
pub(super) fn pretend_installed(
    cx: &mut TestAppContext,
    l: &Lib,
    runtime: crew_core::agent::Runtime,
) {
    l.ws.update(cx, |ws, cx| {
        ws.runtimes.retain(|r| r.runtime != runtime);
        ws.runtimes.push(crew_proto::RuntimeInfo {
            installed: true,
            signed_in: Some(true),
            ..crew_proto::RuntimeInfo::missing(runtime)
        });
        cx.notify();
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
fn the_runs_code_tag_and_banner_follow_one_flag(cx: &mut TestAppContext) {
    let site = LibrarySite::new();
    site.edit("skills/pr-description/SKILL.md", |t| {
        format!("{t}\n```bash\ngit log --oneline\n```\n")
    });
    let index = site.root().join("index.json");
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index).unwrap()).unwrap();
    for item in json["items"].as_array_mut().unwrap() {
        if item["slug"] == "pr-description" {
            item["runs_code"] = false.into();
        }
    }
    std::fs::write(&index, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    let l = settings_agents_with(cx, &["Forge"], site);
    open_library(cx, &l);
    open_skill(cx, &l, "pr-description");
    assert!(has(cx, l.window, "library-warning"));
    assert!(
        has(cx, l.window, "library-runs-code"),
        "the tag says what the banner says"
    );
    click(cx, l.window, "library-crumb-skills");
    assert!(has(cx, l.window, "library-row-pr-description-runs"));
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
    pretend_installed(cx, &l, crew_core::agent::Runtime::Codex);
    open_skill(cx, &l, "release-notes");
    click(cx, l.window, "library-install-all");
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
fn gemini_installs_into_its_own_folder_and_each_option_shows_crewds_path(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    let root = l.site.dir.path();
    let claude = format!(
        "{} · {}",
        super::library::skill::tilde(
            &root
                .join("claude/skills/release-notes")
                .display()
                .to_string()
        ),
        super::library::skill::OTHERS_READ
    );
    wait_until(cx, "crewd's paths", |cx| {
        label_of(cx, l.window, "library-install-claude-sub").as_deref() == Some(claude.as_str())
    });
    assert_eq!(
        super::library::skill::OTHERS_READ,
        "Grok reads this folder too."
    );
    let gemini = super::library::skill::tilde(
        &root
            .join("gemini/skills/release-notes")
            .display()
            .to_string(),
    );
    assert_eq!(
        label_of(cx, l.window, "library-install-gemini-sub").as_deref(),
        Some(gemini.as_str())
    );
    click(cx, l.window, "library-install-gemini");
    assert_eq!(
        label_of(cx, l.window, "library-skill-install").as_deref(),
        Some("Install for Gemini")
    );
    click(cx, l.window, "library-skill-install");
    wait_until(cx, "the install", |cx| installed(cx, &l));
    assert!(root.join("gemini/skills/release-notes/SKILL.md").exists());
    assert!(!root.join("claude/skills/release-notes").exists());
    assert_eq!(
        label_of(cx, l.window, "library-skill-installed").as_deref(),
        Some("Installed for Gemini")
    );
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
    pretend_installed(cx, &l, crew_core::agent::Runtime::Codex);
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    click(cx, l.window, "library-install-all");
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
        agent_named(cx, &l, "Security-Engineer").is_some()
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

pub(super) fn new_channel(cx: &mut TestAppContext, l: &Lib) {
    let project = l.w.project;
    cx.update_window(l.window, |_, window, cx| {
        l.ws.update(cx, |ws, cx| ws.open_new_channel_dialog(project, window, cx));
    })
    .unwrap();
    wait_until(cx, "the templates", |cx| {
        has(cx, l.window, "template-ship-a-feature")
            && l.ws.read_with(cx, |ws, _| !ws.team_members.is_empty())
    });
}

fn create(cx: &mut TestAppContext, l: &Lib, name: &str) {
    let name = name.to_string();
    cx.update_window(l.window, |_, window, cx| {
        l.ws.update(cx, |ws, cx| {
            if let Some(super::dialogs::DialogKind::NewChannel { name: input, .. }) =
                ws.dialog.as_ref().map(|d| &d.kind)
            {
                input.update(cx, |input, cx| input.set_value(name, window, cx));
            }
        });
    })
    .unwrap();
    click(cx, l.window, "dialog-confirm");
}

fn channel_named(
    cx: &mut TestAppContext,
    l: &Lib,
    name: &str,
) -> Option<crew_core::ids::ChannelId> {
    let project = l.w.project;
    l.ws.read_with(cx, |ws, _| {
        ws.state()
            .channels(project)
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.id)
    })
}

fn channel_agents(l: &Lib, channel: crew_core::ids::ChannelId) -> Vec<crew_core::ids::AgentId> {
    l.w.ask(crew_proto::Request::ChannelAgents { channel })
}

fn made(cx: &mut TestAppContext, l: &Lib, name: &str) -> crew_core::ids::ChannelId {
    wait_until(cx, "the channel", |cx| channel_named(cx, l, name).is_some());
    channel_named(cx, l, name).unwrap()
}

#[gpui_kit::test]
fn the_new_channel_dialog_offers_the_built_in_templates(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    new_channel(cx, &l);
    assert_eq!(
        label_of(cx, l.window, "template-ship-a-feature").as_deref(),
        Some("Ship a feature (selected)")
    );
    assert!(has(cx, l.window, "template-explore-a-codebase"));
    assert!(has(cx, l.window, "template-security-pass"));
    assert_eq!(
        label_of(cx, l.window, "template-empty").as_deref(),
        Some(super::library::templates::EMPTY_TITLE)
    );
    assert_eq!(
        label_of(cx, l.window, "template-status").as_deref(),
        Some("Forge and Sentinel are already in your crew. Nothing new to add.")
    );
    assert!(has(cx, l.window, "template-more"));
}

#[gpui_kit::test]
fn a_template_with_all_members_present_creates_the_channel_with_them(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    new_channel(cx, &l);
    create(cx, &l, "payments");
    let channel = made(cx, &l, "payments");
    assert_eq!(channel_agents(&l, channel), [l.w.agents[0], l.w.agents[1]]);
}

#[gpui_kit::test]
fn a_template_with_a_missing_member_says_so_and_adds_it_on_confirm(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    new_channel(cx, &l);
    click(cx, l.window, "template-security-pass");
    assert_eq!(
        label_of(cx, l.window, "template-status").as_deref(),
        Some("Adds Security Engineer from the library")
    );
    assert_eq!(
        label_of(cx, l.window, "dialog-confirm").as_deref(),
        Some("Create channel and add Security Engineer")
    );
    create(cx, &l, "audit");
    let channel = made(cx, &l, "audit");
    assert_eq!(agent_count(cx, &l), 3);
    let agents = channel_agents(&l, channel);
    assert_eq!(agents.len(), 2);
    assert_eq!(
        agents[1], l.w.agents[1],
        "Sentinel second, as the team lists it"
    );
}

#[gpui_kit::test]
fn an_offline_library_blocks_only_templates_that_need_it(cx: &mut TestAppContext) {
    let site = LibrarySite::new();
    site.offline(true);
    let l = settings_agents_with(cx, &["Forge", "Sentinel"], site);
    new_channel(cx, &l);
    click(cx, l.window, "template-security-pass");
    create(cx, &l, "audit");
    wait_until(cx, "the error", |cx| {
        shows(cx, l.window, crew_proto::LIBRARY_UNREACHABLE)
    });
    assert!(channel_named(cx, &l, "audit").is_none());
    assert_eq!(agent_count(cx, &l), 2);
    click(cx, l.window, "template-ship-a-feature");
    click(cx, l.window, "dialog-confirm");
    let channel = made(cx, &l, "audit");
    assert_eq!(channel_agents(&l, channel).len(), 2);
}

#[gpui_kit::test]
fn a_deleted_member_is_dropped_quietly(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    let _: serde_json::Value = l.w.ask(crew_proto::Request::DeleteAgent {
        agent: l.w.agents[1],
    });
    wait_until(cx, "the delete", |cx| agent_count(cx, &l) == 1);
    new_channel(cx, &l);
    click(cx, l.window, "template-ship-a-feature");
    assert_eq!(
        label_of(cx, l.window, "template-status").as_deref(),
        Some("Adds Sentinel from the library")
    );
}

#[gpui_kit::test]
fn start_empty_creates_a_channel_with_no_agents(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    new_channel(cx, &l);
    click(cx, l.window, "template-empty");
    assert!(!has(cx, l.window, "template-status"));
    create(cx, &l, "scratch");
    let channel = made(cx, &l, "scratch");
    assert!(channel_agents(&l, channel).is_empty());
}

#[gpui_kit::test]
fn a_member_whose_cli_isnt_installed_is_left_out_and_said_so(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    let spec = crew_core::agent::AgentSpec {
        runtime: crew_core::agent::Runtime::Codex,
        model: String::new(),
        ..super::thread_tests::agent("Sentinel", "Reviewer")
    };
    let _: serde_json::Value = l.w.ask(crew_proto::Request::UpdateAgent {
        agent: l.w.agents[1],
        spec,
    });
    new_channel(cx, &l);
    let status = label_of(cx, l.window, "template-status").unwrap();
    assert!(
        status.contains(
            "Sentinel runs on Codex, which isn't installed, so it isn't added unless you move it."
        ),
        "{status}"
    );
    create(cx, &l, "solo");
    let channel = made(cx, &l, "solo");
    assert_eq!(channel_agents(&l, channel), [l.w.agents[0]]);
}

#[gpui_kit::test]
fn user_added_templates_appear_after_the_built_in_ones(cx: &mut TestAppContext) {
    let site = LibrarySite::new();
    std::fs::write(
        site.root().join("teams/review-pair.json"),
        r#"{"name": "Review pair", "description": "Two reviewers.", "agents": ["sentinel", "security-engineer"]}"#,
    )
    .unwrap();
    crew_library::write_index(&site.root()).unwrap();
    let l = settings_agents_with(cx, &["Forge", "Sentinel"], site);
    open_library(cx, &l);
    resolved(cx, &l, 2);
    open_team(cx, &l, "review-pair");
    click(cx, l.window, "library-team-add");
    wait_until(cx, "the team", |cx| {
        agent_named(cx, &l, "Security-Engineer").is_some()
    });
    new_channel(cx, &l);
    let order: Vec<String> = l.ws.read_with(cx, |ws, _| {
        ws.team_templates.iter().map(|t| t.slug.clone()).collect()
    });
    assert_eq!(order.last().map(String::as_str), Some("review-pair"));
    assert_eq!(order.len(), 4);
    assert!(has(cx, l.window, "template-review-pair"));
}

/// Adds Security Engineer from the library, optionally edits its instructions, then publishes a
/// newer library version of it and refreshes. Returns its id, with the library closed.
pub(super) fn updated_agent(
    cx: &mut TestAppContext,
    l: &Lib,
    edit: bool,
) -> crew_core::ids::AgentId {
    open_library(cx, l);
    select(cx, l, "security-engineer");
    click(cx, l.window, "library-permission-edit");
    click(cx, l.window, "library-add");
    wait_until(cx, "the agent", |cx| {
        agent_named(cx, l, "Security-Engineer").is_some()
    });
    let agent = l.ws.read_with(cx, |ws, _| {
        ws.state()
            .agents()
            .iter()
            .find(|a| a.spec.name == "Security-Engineer")
            .unwrap()
            .id
    });
    if edit {
        let mut spec = agent_named(cx, l, "Security-Engineer").unwrap();
        spec.instructions
            .push_str("\n- Also check our Terraform files.\n");
        let _: serde_json::Value = l.w.ask(crew_proto::Request::UpdateAgent { agent, spec });
    }
    l.site.edit("agents/security-engineer.md", |t| {
        format!("{t}- Also check the lockfile.\n")
    });
    click(cx, l.window, "library-refresh");
    wait_until(cx, "the update", |cx| {
        l.ws.read_with(cx, |ws, _| ws.library_update(agent).is_some())
    });
    click(cx, l.window, "library-back");
    click(cx, l.window, format!("settings-agent-{agent}"));
    wait_until(cx, "the notice", |cx| has(cx, l.window, "update-notice"));
    agent
}

#[gpui_kit::test]
fn an_agent_with_an_update_shows_a_dot_and_the_notice(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let agent = updated_agent(cx, &l, false);
    assert_eq!(
        label_of(cx, l.window, format!("update-dot-{agent}")).as_deref(),
        Some("Update available")
    );
    assert!(has(cx, l.window, "update-badge"));
    assert!(shows(cx, l.window, super::library::update::TITLE));
    assert!(shows(cx, l.window, super::library::update::STAYS));
    assert!(has(cx, l.window, "update-apply"));
    assert!(!has(cx, l.window, "update-apply-replace"));
    assert_eq!(
        label_of(cx, l.window, "update-help").as_deref(),
        Some(super::library::update::HELP)
    );
}

#[gpui_kit::test]
fn the_diff_shows_its_counts_and_sizes(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    updated_agent(cx, &l, false);
    assert_eq!(
        label_of(cx, l.window, "update-added-count").as_deref(),
        Some("+1")
    );
    assert_eq!(
        label_of(cx, l.window, "update-removed-count").as_deref(),
        Some("−0")
    );
    let sizes = label_of(cx, l.window, "update-sizes").unwrap();
    assert!(
        sizes.ends_with(" tokens") && sizes.contains(" → "),
        "{sizes}"
    );
    let rows = (1..400)
        .filter_map(|n| label_of(cx, l.window, format!("update-line-{n}")))
        .collect::<Vec<_>>();
    assert_eq!(
        rows.last().map(String::as_str),
        Some("+- Also check the lockfile.")
    );
}

#[gpui_kit::test]
fn update_replaces_the_instructions_and_keeps_the_rest(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let agent = updated_agent(cx, &l, false);
    let before = agent_named(cx, &l, "Security-Engineer").unwrap();
    click(cx, l.window, "update-apply");
    wait_until(cx, "the new text", |cx| {
        agent_named(cx, &l, "Security-Engineer")
            .is_some_and(|s| s.instructions.contains("Also check the lockfile."))
    });
    let after = agent_named(cx, &l, "Security-Engineer").unwrap();
    assert_eq!(
        (
            &after.name,
            &after.runtime,
            &after.model,
            &after.permission_mode
        ),
        (
            &before.name,
            &before.runtime,
            &before.model,
            &before.permission_mode
        )
    );
    wait_until(cx, "the notice to go", |cx| {
        !has(cx, l.window, "update-notice")
    });
    assert!(!has(cx, l.window, format!("update-dot-{agent}")));
}

fn form_text(
    cx: &mut TestAppContext,
    l: &Lib,
    f: impl Fn(&super::settings::agents::AgentForm, &gpui_kit::App) -> String,
) -> String {
    l.ws.read_with(cx, |ws, cx| {
        f(
            ws.settings.as_ref().unwrap().agents.form.as_ref().unwrap(),
            cx,
        )
    })
}

#[gpui_kit::test]
fn update_right_after_typing_keeps_the_typing_and_asks_to_replace(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let agent = updated_agent(cx, &l, false);
    click(cx, l.window, "agent-instructions");
    press(cx, l.window, "cmd-end");
    type_text(cx, l.window, "- Mine.");
    click(cx, l.window, "update-apply");
    wait_until(cx, "the typing saved", |cx| {
        agent_named(cx, &l, "Security-Engineer").is_some_and(|s| s.instructions.contains("- Mine."))
    });
    wait_until(cx, "the edited state", |cx| {
        has(cx, l.window, "update-apply-replace")
    });
    let spec = agent_named(cx, &l, "Security-Engineer").unwrap();
    assert!(!spec.instructions.contains("lockfile"), "nothing replaced");
    assert!(l.ws.read_with(cx, |ws, _| ws.library_update(agent).is_some()));
    assert!(
        form_text(cx, &l, |f, cx| f.instructions.read(cx).value().to_string()).contains("- Mine.")
    );
}

#[gpui_kit::test]
fn update_right_after_renaming_keeps_the_new_name(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    updated_agent(cx, &l, false);
    click(cx, l.window, "agent-name");
    press(cx, l.window, "cmd-a backspace");
    type_text(cx, l.window, "Sec");
    click(cx, l.window, "update-apply");
    wait_until(cx, "the new text", |cx| {
        agent_named(cx, &l, "Sec").is_some_and(|s| s.instructions.contains("lockfile"))
    });
    wait_until(cx, "the notice to go", |cx| {
        !has(cx, l.window, "update-notice")
    });
    assert_eq!(
        form_text(cx, &l, |f, cx| f.name.read(cx).value().to_string()),
        "Sec"
    );
    assert!(
        form_text(cx, &l, |f, cx| f.instructions.read(cx).value().to_string()).contains("lockfile")
    );
    cx.executor()
        .advance_clock(super::settings::agents::AUTOSAVE_PAUSE);
    cx.run_until_parked();
    let spec = agent_named(cx, &l, "Sec").unwrap();
    assert!(
        spec.instructions.contains("lockfile"),
        "no stale save undid it"
    );
}

#[gpui_kit::test]
fn redrawing_the_notice_reuses_its_diff(cx: &mut TestAppContext) {
    use super::library::update::DIFFS_MADE;
    let l = settings_agents(cx, &["Forge"]);
    updated_agent(cx, &l, true);
    let made = DIFFS_MADE.with(|n| n.get());
    for _ in 0..5 {
        l.ws.update(cx, |_, cx| cx.notify());
        assert!(has(cx, l.window, "update-notice"));
    }
    assert_eq!(DIFFS_MADE.with(|n| n.get()), made);
}

#[gpui_kit::test]
fn keep_mine_hides_the_notice_and_it_returns_after_another_library_change(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let agent = updated_agent(cx, &l, false);
    click(cx, l.window, "update-keep");
    wait_until(cx, "the notice to go", |cx| {
        cx.executor()
            .advance_clock(super::library::update::COLLAPSE);
        !has(cx, l.window, "update-notice")
    });
    let kept = agent_named(cx, &l, "Security-Engineer").unwrap();
    assert!(!kept.instructions.contains("lockfile"), "nothing changed");
    open_library(cx, &l);
    click(cx, l.window, "library-refresh");
    cx.run_until_parked();
    assert!(l.ws.read_with(cx, |ws, _| ws.library_update(agent).is_none()));
    l.site.edit("agents/security-engineer.md", |t| {
        format!("{t}- And the CI config.\n")
    });
    click(cx, l.window, "library-refresh");
    wait_until(cx, "the update again", |cx| {
        l.ws.read_with(cx, |ws, _| ws.library_update(agent).is_some())
    });
}

#[gpui_kit::test]
fn an_edited_agent_shows_both_texts_and_has_no_plain_update(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    updated_agent(cx, &l, true);
    assert_eq!(
        label_of(cx, l.window, "update-edited-note").as_deref(),
        Some(super::library::update::EDITED_BODY)
    );
    assert!(
        label_of(cx, l.window, "update-mine")
            .unwrap()
            .contains("Terraform")
    );
    assert!(has(cx, l.window, "update-theirs"));
    assert!(!has(cx, l.window, "update-apply"));
    assert!(has(cx, l.window, "update-apply-replace"));
}

#[gpui_kit::test]
fn replace_my_edits_replaces_them(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    updated_agent(cx, &l, true);
    click(cx, l.window, "update-apply-replace");
    wait_until(cx, "the library text", |cx| {
        agent_named(cx, &l, "Security-Engineer").is_some_and(|s| {
            s.instructions.contains("lockfile") && !s.instructions.contains("Terraform")
        })
    });
    wait_until(cx, "the notice to go", |cx| {
        !has(cx, l.window, "update-notice")
    });
}

#[gpui_kit::test]
fn an_agent_deleted_while_the_notice_is_open_closes_it_without_error(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let agent = updated_agent(cx, &l, false);
    let _: serde_json::Value = l.w.ask(crew_proto::Request::DeleteAgent { agent });
    wait_until(cx, "the notice to go", |cx| {
        !has(cx, l.window, "update-notice")
    });
    assert!(!has(cx, l.window, "update-error"));
}

#[gpui_kit::test]
fn an_agent_not_from_the_library_never_shows_a_notice(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let forge = l.w.agents[0];
    updated_agent(cx, &l, false);
    l.site
        .edit("agents/forge.md", |t| format!("{t}- One more rule.\n"));
    open_library(cx, &l);
    click(cx, l.window, "library-refresh");
    cx.run_until_parked();
    click(cx, l.window, "library-back");
    click(cx, l.window, format!("settings-agent-{forge}"));
    assert!(!has(cx, l.window, format!("update-dot-{forge}")));
    assert!(!has(cx, l.window, "update-notice"));
}

#[gpui_kit::test]
fn an_edit_made_elsewhere_turns_the_notice_to_its_edited_state(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    let agent = updated_agent(cx, &l, false);
    assert!(has(cx, l.window, "update-apply"));
    let mut spec = agent_named(cx, &l, "Security-Engineer").unwrap();
    spec.instructions.push_str("\n- Mine.\n");
    let _: serde_json::Value = l.w.ask(crew_proto::Request::UpdateAgent { agent, spec });
    wait_until(cx, "the edited state", |cx| {
        has(cx, l.window, "update-apply-replace")
    });
}

#[gpui_kit::test]
fn the_dialog_starts_from_a_template_only_when_its_whole_team_is_in_the_crew(
    cx: &mut TestAppContext,
) {
    let l = settings_agents(cx, &["Echo"]);
    new_channel(cx, &l);
    assert_eq!(
        label_of(cx, l.window, "dialog-confirm").as_deref(),
        Some("Create channel"),
        "nothing to download for a plain channel"
    );
    assert!(
        !label_of(cx, l.window, "template-ship-a-feature")
            .unwrap()
            .contains("(selected)")
    );
    let l = settings_agents(cx, &["Scout"]);
    new_channel(cx, &l);
    assert!(
        label_of(cx, l.window, "template-explore-a-codebase")
            .unwrap()
            .contains("(selected)")
    );
}

#[gpui_kit::test]
fn a_left_out_member_can_move_to_an_installed_cli_from_the_dialog(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    let spec = crew_core::agent::AgentSpec {
        runtime: crew_core::agent::Runtime::Codex,
        model: String::new(),
        ..super::thread_tests::agent("Sentinel", "Reviewer")
    };
    let _: serde_json::Value = l.w.ask(crew_proto::Request::UpdateAgent {
        agent: l.w.agents[1],
        spec,
    });
    new_channel(cx, &l);
    let switch = format!("template-switch-{}", l.w.agents[1]);
    assert_eq!(
        label_of(cx, l.window, switch.clone()).as_deref(),
        Some("Run Sentinel on Claude Code")
    );
    click(cx, l.window, switch);
    wait_until(cx, "Sentinel on Claude", |cx| {
        agent_named(cx, &l, "Sentinel")
            .is_some_and(|a| a.runtime == crew_core::agent::Runtime::ClaudeCode)
    });
    create(cx, &l, "pair");
    let channel = made(cx, &l, "pair");
    assert_eq!(channel_agents(&l, channel), [l.w.agents[0], l.w.agents[1]]);
}
