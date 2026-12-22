//! End to end, with a real crewd on a temp home; the folder picker answers a fixed path.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use crew_core::agent::{PermissionMode, Runtime};
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ProjectId};
use crew_core::policy::HandoffPolicy;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Task, TestAppContext};

use super::first_launch::STARTER_GAP;
use super::palette::DEBOUNCE as PALETTE_DEBOUNCE;
use super::palette::catalog::Item;
use super::settings::agents::{AUTOSAVE_PAUSE, COMING_RUNTIMES, CREDENTIALS, INSTALL_CLAUDE};
use super::settings::{JUMP_HIGHLIGHT, Page};
use super::test_ui::{
    bounds_of, click, click_quickly, description_of, has, label_of, notifications, open_sized_tall,
    open_tall, press, saved, shows, type_text, wait_saved, wait_to_show, wait_until,
};
use super::thread_tests::{live_run, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, fixture, recording_proxy, short_home};
use crew_proto::Request;

fn git_repo(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success();
    assert!(ok, "git init");
    dir.canonicalize().unwrap()
}

fn picks(cx: &mut TestAppContext, ws: &Entity<Workspace>, dir: &Path) {
    let dir = dir.to_path_buf();
    ws.update(cx, |ws, _| {
        ws.set_folder_picker(Rc::new(move |_| Task::ready(Some(dir.clone()))));
    });
}

fn page(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<Page> {
    ws.read_with(cx, |ws, _| ws.settings.as_ref().map(|s| s.page))
}

fn composer_focused(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
) -> bool {
    cx.update_window(window, |_, window, cx| {
        ws.read(cx).composer.read(cx).focused(window, cx)
    })
    .unwrap()
}

fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, field: &str, text: &str) {
    click(cx, window, field.to_string());
    press(cx, window, "cmd-a backspace");
    type_text(cx, window, text);
}

#[gpui_kit::test]
fn first_launch_creates_project_agent_and_lands_in_general(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exit 0");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let repo = git_repo(&tmp.path().join("demo"));

    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, "Your crew is getting ready");
    assert!(has(cx, window, "first-launch-skip"));
    wait_until(cx, "the three starters", |cx| {
        cx.executor().advance_clock(STARTER_GAP);
        label_of(cx, window, "first-launch-card-scout").as_deref() == Some("Scout Added")
    });
    let runtimes = label_of(cx, window, "status-runtimes").unwrap_or_default();
    assert!(
        runtimes.starts_with("Claude Code "),
        "the status bar: {runtimes}"
    );

    picks(cx, &ws, &plain);
    click(cx, window, "first-launch-add-project");
    wait_to_show(cx, window, "Plain folder, no git");
    picks(cx, &ws, &repo);
    click(cx, window, "add-project-change");
    wait_to_show(cx, window, "Git repo on main");
    ws.read_with(cx, |ws, _| assert!(ws.state().projects().is_empty()));
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the new thread in #general", |cx| {
        ws.read_with(cx, |ws, _| {
            let general = ws
                .nav
                .channel
                .and_then(|c| ws.state().channel(c))
                .is_some_and(|c| c.name == "general");
            general && ws.nav.drafting && ws.first_launch.is_none()
        })
    });
    ws.read_with(cx, |ws, _| {
        let projects = ws.state().projects();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "demo");
        assert_eq!(projects[0].root, repo);
        assert_eq!(projects[0].main_branch, "main");
        let agents = ws.state().agents();
        let names: Vec<&str> = agents.iter().map(|a| a.spec.name.as_str()).collect();
        assert_eq!(names, ["Forge", "Sentinel", "Scout"]);
        let spec = &agents[0].spec;
        assert_eq!(spec.role, "Engineer");
        assert_eq!(spec.model, "sonnet");
        assert_eq!(spec.runtime, Runtime::ClaudeCode);
        assert_eq!(spec.permission_mode, PermissionMode::EditFiles);
        assert_eq!(ws.state().channels(projects[0].id).len(), 1);
    });
    assert!(!has(cx, window, "first-launch"));
    assert!(
        shows(cx, window, "No threads yet"),
        "the empty channel's composer"
    );
    assert!(composer_focused(cx, window, &ws));
}

#[gpui_kit::test]
fn skipping_the_first_launch_opens_projects(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, "Your crew is getting ready");
    click(cx, window, "first-launch-skip");
    assert_eq!(page(cx, &ws), Some(Page::Projects));
    ws.read_with(cx, |ws, _| assert!(ws.first_launch.is_none()));
    press(cx, window, "cmd-1");
    assert_eq!(page(cx, &ws), None);
    assert!(
        !shows(cx, window, "Your crew is getting ready"),
        "it stays skipped"
    );
    assert!(shows(cx, window, "Nothing selected"));
}

#[gpui_kit::test]
fn editing_an_agent_changes_its_next_run(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let args = tmp.path().join("args.txt");
    let claude = fake_claude(
        tmp.path(),
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\ncat '{}'",
            args.display(),
            fixture("read_file.jsonl").display()
        ),
    );
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open_sized_tall(cx, home.path(), 1440., 2600.);
    wait_until(cx, "the agent", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agent(forge).is_some())
    });

    press(cx, window, "cmd-,");
    assert_eq!(page(cx, &ws), Some(Page::General));
    assert_eq!(
        label_of(cx, window, "settings-title").as_deref(),
        Some("Settings")
    );
    click(cx, window, "settings-nav-agents");
    assert_eq!(
        label_of(cx, window, "agent-form-title").as_deref(),
        Some("Forge")
    );
    assert!(shows(cx, window, CREDENTIALS));
    assert!(
        shows(cx, window, "Read only (plan)"),
        "the permission it has"
    );

    click(cx, window, "agent-model-opus");
    assert!(shows(cx, window, "Opus (selected)"));
    click(cx, window, "agent-instructions");
    type_text(cx, window, "Keep answers short.");
    click(cx, window, "agent-tools");
    type_text(cx, window, "Bash(cargo test:*), Bash(git diff:*)");
    assert_eq!(
        label_of(cx, window, "agent-max-minutes-value").as_deref(),
        Some("No limit"),
        "no limit by default"
    );
    // The pick saves at once, with the text typed before it.
    pick_limit(cx, window, "1 h");
    wait_until(cx, "the changes saved", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().agent(forge).unwrap().spec.max_run_minutes == 60
        })
    });
    wait_saved(cx, &ws);
    ws.read_with(cx, |ws, _| {
        let spec = &ws.state().agent(forge).unwrap().spec;
        assert_eq!(spec.model, "opus");
        assert_eq!(spec.instructions, "Keep answers short.");
        assert_eq!(
            spec.allowed_tools,
            ["Bash(cargo test:*)", "Bash(git diff:*)"]
        );
        assert_eq!(spec.max_run_minutes, 60);
        assert_eq!(spec.permission_mode, PermissionMode::ReadOnly, "kept");
    });
    click(cx, window, "agent-role");
    type_text(cx, window, " lead");
    assert!(!saved(cx, &ws), "an edit since");

    w.post("@Forge look at the login");
    wait_until(cx, "the run's arguments", |_| {
        std::fs::read_to_string(&args).is_ok_and(|a| a.contains("--"))
    });
    let lines: Vec<String> = std::fs::read_to_string(&args)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let after = |flag: &str| {
        let i = lines
            .iter()
            .position(|l| l == flag)
            .unwrap_or_else(|| panic!("{flag} in {lines:?}"));
        lines[i + 1].clone()
    };
    assert_eq!(after("--model"), "opus");
    // The instructions follow crewd's Crew block in the same argument.
    assert!(after("--append-system-prompt").starts_with("You are Forge, "));
    let logged = std::fs::read_to_string(&args).unwrap();
    assert!(
        logged.contains("\n\nKeep answers short.\n--allowedTools\n"),
        "{logged}"
    );
    assert!(after("--allowedTools").contains("Bash(cargo test:*)"));

    press(cx, window, "escape");
    assert_eq!(page(cx, &ws), None, "Esc leaves settings");
}

#[gpui_kit::test]
fn coming_soon_runtimes_are_disabled(cx: &mut TestAppContext) {
    // No claude at all: crewd finds it isn't installed. A project, so no first launch.
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let _w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the runtimes", |cx| {
        ws.read_with(cx, |ws, _| !ws.runtimes.is_empty())
    });
    assert!(
        !shows(cx, window, "Claude Code installed"),
        "the status bar leaves it out"
    );

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    assert_eq!(page(cx, &ws), Some(Page::Agents));
    assert_eq!(
        label_of(cx, window, "agent-form-title").as_deref(),
        Some("New agent")
    );
    assert!(shows(cx, window, "Claude Code Not installed (selected)"));
    assert!(shows(cx, window, INSTALL_CLAUDE));
    assert!(
        !shows(cx, window, "Grok Coming soon"),
        "Grok agents run now"
    );
    assert!(
        !shows(cx, window, "Gemini Coming soon"),
        "Gemini agents run now"
    );
    for (key, name) in COMING_RUNTIMES {
        let id = format!("runtime-{key}");
        assert!(has(cx, window, id.clone()), "{name}");
        assert!(shows(cx, window, &format!("{name} Coming soon")));
        click(cx, window, id);
        assert!(shows(cx, window, &format!("{name} Coming soon")), "still");
    }

    click(cx, window, "agent-name");
    type_text(cx, window, "Scout");
    click(cx, window, "agent-save");
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    ws.read_with(cx, |ws, _| {
        assert!(ws.state().agents().is_empty(), "Save is off without claude");
    });
}

#[gpui_kit::test]
fn agent_form_checks_names_and_duplicates(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), fake_claude(tmp.path(), "exit 0"));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = super::test_ui::open_sized_tall(cx, home.path(), 1440., 2600.);
    wait_until(cx, "the agent", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agent(w.agents[0]).is_some())
    });
    wait_until(cx, "the runtimes", |cx| {
        ws.read_with(cx, |ws, _| !ws.runtimes.is_empty())
    });

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_settings(Page::Agents, window, cx);
            ws.new_agent(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(page(cx, &ws), Some(Page::Agents));
    type_text(cx, window, "Scout bot");
    click(cx, window, "agent-save");
    let error = label_of(cx, window, "agent-error").unwrap();
    assert!(error.contains("letters, digits"), "{error}");

    retype(cx, window, "agent-name", "forge");
    click(cx, window, "agent-save");
    assert_eq!(
        label_of(cx, window, "agent-error").as_deref(),
        Some("You already have an agent called forge. Pick another name.")
    );

    retype(cx, window, "agent-name", "Scout");
    retype(cx, window, "agent-role", "Reviewer");
    click(cx, window, "agent-model-haiku");
    click(cx, window, "agent-policy-budget");
    click(cx, window, "agent-save");
    wait_until(cx, "Scout", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agents().len() == 2)
    });
    assert!(!has(cx, window, "agent-error"));
    let scout = ws.read_with(cx, |ws, _| {
        let a = ws
            .state()
            .agents()
            .into_iter()
            .find(|a| a.spec.name == "Scout")
            .unwrap();
        assert_eq!(a.spec.role, "Reviewer");
        assert_eq!(a.spec.model, "haiku");
        assert_eq!(a.spec.handoff_policy, Some(HandoffPolicy::Budget));
        a.id
    });
    wait_until(cx, "the form to edit Scout", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.settings
                .as_ref()
                .unwrap()
                .agents
                .form
                .as_ref()
                .unwrap()
                .editing
                == Some(scout)
        })
    });

    click(cx, window, "agent-duplicate");
    assert_eq!(
        label_of(cx, window, "agent-form-title").as_deref(),
        Some("Scout-copy")
    );
    click(cx, window, "agent-save");
    wait_until(cx, "the copy", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().agents().iter().any(|a| {
                a.spec.name == "Scout-copy" && a.spec.model == "haiku" && a.spec.role == "Reviewer"
            })
        })
    });

    click(cx, window, format!("settings-agent-{scout}"));
    click(cx, window, "agent-delete");
    assert!(has(cx, window, "delete-agent-ask"));
    click(cx, window, "delete-agent-confirm");
    wait_until(cx, "Scout deleted", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().agents().iter().all(|a| a.id != scout)
        })
    });
}

#[gpui_kit::test]
fn deleting_a_busy_agent_shows_crewds_reason(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exec sleep 60");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = super::test_ui::open_sized_tall(cx, home.path(), 1440., 2600.);
    w.post("@Forge go");
    let run = live_run(cx, &ws, w.thread);
    wait_until(cx, "the run to work", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .run(run)
                .is_some_and(|r| r.status == RunStatus::Working)
        })
    });

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    click(cx, window, "agent-delete");
    click(cx, window, "delete-agent-confirm");
    wait_until(cx, "the refusal", |cx| notifications(cx, window) > 0);
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.last_error.as_deref(), Some("Stop Forge's runs first."));
        assert_eq!(ws.state().agents().len(), 1);
    });
    press(cx, window, "cmd-shift-.");
}

fn wait_project_saved(cx: &mut TestAppContext, ws: &Entity<Workspace>) {
    wait_until(cx, "the project saved", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.project_saves.idle()
                && ws
                    .settings
                    .as_ref()
                    .and_then(|s| s.projects.form.as_ref())
                    .is_some_and(|f| f.saved && !f.saving && f.error.is_none())
        })
    });
}

fn setup_of(cx: &mut TestAppContext, ws: &Entity<Workspace>, project: ProjectId) -> Option<String> {
    ws.read_with(cx, |ws, _| {
        ws.state().project(project).unwrap().setup_command.clone()
    })
}

#[gpui_kit::test]
fn a_project_saves_typing_after_a_pause_and_before_you_leave(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let other_root = git_repo(&tmp.path().join("other"));
    let other: ProjectId = w.ask(Request::CreateProject {
        name: "other".into(),
        root: other_root.to_string_lossy().into_owned(),
        main_branch: "main".into(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    });
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "both projects", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(other).is_some())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    click(cx, window, format!("settings-project-{}", w.project));

    // Not while typing; after the pause.
    click(cx, window, "project-setup");
    type_text(cx, window, "npm ci");
    cx.run_until_parked();
    assert_eq!(setup_of(cx, &ws, w.project), None, "not while typing");
    cx.executor().advance_clock(AUTOSAVE_PAUSE);
    wait_until(cx, "the setup", |cx| {
        setup_of(cx, &ws, w.project).as_deref() == Some("npm ci")
    });

    // Switching projects saves what you typed first, and coming back
    // shows it.
    type_text(cx, window, " --quiet");
    click(cx, window, format!("settings-project-{other}"));
    click(cx, window, format!("settings-project-{}", w.project));
    let shown = ws.read_with(cx, |ws, cx| {
        let form = ws
            .settings
            .as_ref()
            .unwrap()
            .projects
            .form
            .as_ref()
            .unwrap();
        form.setup.read(cx).value().to_string()
    });
    assert_eq!(shown, "npm ci --quiet");
    wait_until(cx, "the switch saved", |cx| {
        setup_of(cx, &ws, w.project).as_deref() == Some("npm ci --quiet")
    });

    click(cx, window, format!("settings-project-{other}"));
    click(cx, window, "project-setup");
    type_text(cx, window, "make");
    click(cx, window, "settings-back");
    wait_until(cx, "the other setup", |cx| {
        setup_of(cx, &ws, other).as_deref() == Some("make")
    });
}

#[gpui_kit::test]
fn a_reopened_project_shows_a_change_made_elsewhere(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(w.project).is_some())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    click(cx, window, "project-setup");
    type_text(cx, window, "npm ci");
    cx.executor().advance_clock(AUTOSAVE_PAUSE);
    wait_project_saved(cx, &ws);
    wait_until(cx, "the setup", |cx| {
        setup_of(cx, &ws, w.project).as_deref() == Some("npm ci")
    });
    click(cx, window, "settings-back");

    let _: serde_json::Value = w.ask(Request::UpdateProject {
        project: w.project,
        setup_command: Some("make".into()),
        copy_files: vec![],
    });
    wait_until(cx, "the change", |cx| {
        setup_of(cx, &ws, w.project).as_deref() == Some("make")
    });

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    let shown = ws.read_with(cx, |ws, cx| {
        let form = ws
            .settings
            .as_ref()
            .unwrap()
            .projects
            .form
            .as_ref()
            .unwrap();
        form.setup.read(cx).value().to_string()
    });
    assert_eq!(shown, "make");
}

#[gpui_kit::test]
fn build_folders_start_from_what_crew_detects_and_save_edits(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("target")).unwrap();
    std::fs::create_dir_all(repo.join(".build")).unwrap();
    std::fs::write(repo.join("Cargo.toml"), "").unwrap();
    std::fs::write(repo.join("Package.swift"), "").unwrap();
    std::fs::write(repo.join(".gitignore"), "target/\n.build/\n").unwrap();
    let init = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&repo)
        .status();
    assert!(init.unwrap().success());
    let w = world(home.path(), &repo, &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(w.project).is_some())
    });

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    let shown = |cx: &mut TestAppContext| {
        ws.read_with(cx, |ws, cx| {
            let form = ws.settings.as_ref()?.projects.form.as_ref()?;
            Some(form.build_folders.as_ref()?.read(cx).value().to_string())
        })
    };
    wait_until(cx, "the detected folders", |cx| shown(cx).is_some());
    assert_eq!(shown(cx).as_deref(), Some(".build\ntarget"));

    click(cx, window, "project-build-folders");
    press(cx, window, "cmd-a");
    type_text(cx, window, "target");
    cx.executor().advance_clock(AUTOSAVE_PAUSE);
    wait_until(cx, "the list saved", |_| {
        let found: crew_proto::BuildFolders = w.ask(Request::BuildFolders { project: w.project });
        found.chosen == Some(vec!["target".to_string()])
    });
}

#[gpui_kit::test]
fn project_setup_command_is_saved(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(w.project).is_some())
    });

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    assert_eq!(
        label_of(cx, window, "project-form-title").as_deref(),
        Some("demo")
    );
    click(cx, window, "project-setup");
    type_text(cx, window, "npm ci");
    click(cx, window, "project-copy-files");
    type_text(cx, window, ".env");
    press(cx, window, "enter");
    type_text(cx, window, "config/local.toml");
    assert!(!has(cx, window, "project-save"), "no save button");
    // Both save after a pause in typing.
    cx.executor().advance_clock(AUTOSAVE_PAUSE);
    wait_until(cx, "the setup saved", |cx| {
        ws.read_with(cx, |ws, _| {
            let p = ws.state().project(w.project).unwrap();
            p.setup_command.as_deref() == Some("npm ci")
                && p.copy_files == [".env", "config/local.toml"]
        })
    });
    // crewd's answer and its project update arrive apart.
    wait_project_saved(cx, &ws);

    click(cx, window, "project-new-channel");
    type_text(cx, window, "#bugs");
    click(cx, window, "project-add-channel");
    wait_until(cx, "#bugs", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .channels(w.project)
                .iter()
                .any(|c| c.name == "bugs")
        })
    });
    // Quick clicks, without waiting for crewd, build on each other.
    let up = format!("channel-budget-up-{}", w.channel);
    click_quickly(
        cx,
        window,
        &[
            format!("channel-policy-{}-budget", w.channel).into(),
            up.clone().into(),
            up.into(),
        ],
    );
    assert_eq!(
        label_of(cx, window, format!("channel-budget-{}", w.channel)).as_deref(),
        Some("5")
    );
    wait_until(cx, "#general's handoffs", |cx| {
        ws.read_with(cx, |ws, _| {
            let c = ws.state().channel(w.channel).unwrap();
            c.handoff_policy == Some(HandoffPolicy::Budget) && c.handoff_budget == Some(5)
        })
    });
}

#[gpui_kit::test]
fn settings_open_from_the_title_bar_and_list_shortcuts(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let crewd_home = short_home();
    let _daemon = Daemon::start(crewd_home.path().to_path_buf());
    let w = world(crewd_home.path(), &tmp.path().join("repo"), &[]);
    let home = short_home();
    let seen = recording_proxy(
        &home.path().join("crewd.sock"),
        crewd_home.path().join("crewd.sock"),
    );
    let asks = || {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|r| matches!(r, Request::RuntimeConnections))
            .count()
    };
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(w.project).is_some())
    });
    click(cx, window, "title-settings");
    assert_eq!(page(cx, &ws), Some(Page::General));
    click(cx, window, "settings-nav-shortcuts");
    assert!(shows(cx, window, "Stop all runs ⌘⇧."));
    assert!(shows(cx, window, "Settings ⌘,"));
    click(cx, window, "settings-nav-runtimes");
    wait_to_show(cx, window, "Claude Code Not installed");
    // No codex in this test's crewd; Codex is no longer "Coming soon".
    assert!(shows(cx, window, "Codex Not installed"));
    assert!(!shows(cx, window, "Codex Coming soon"));
    wait_until(cx, "the first ask to end", |cx| {
        ws.read_with(cx, |ws, _| !ws.runtimes_checking)
    });
    let before = asks();
    assert_eq!(before, 1, "asked when the page opened");
    click(cx, window, "runtimes-refresh");
    wait_until(cx, "a second ask", |_| asks() == before + 1);
    wait_until(cx, "its answer", |cx| {
        ws.read_with(cx, |ws, _| !ws.runtimes_checking)
    });
    assert!(shows(cx, window, "Claude Code Not installed"));
    click(cx, window, "settings-back");
    assert_eq!(page(cx, &ws), None);
}

/// A picker that waits until the test answers, counting its opens.
struct SlowPicker {
    opened: Rc<std::cell::Cell<usize>>,
    answer: Rc<std::cell::RefCell<Option<futures::channel::oneshot::Sender<PathBuf>>>>,
}

fn slow_picker(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> SlowPicker {
    let opened = Rc::new(std::cell::Cell::new(0));
    let answer = Rc::new(std::cell::RefCell::new(None));
    let (o, a) = (opened.clone(), answer.clone());
    ws.update(cx, |ws, _| {
        ws.set_folder_picker(Rc::new(move |cx: &mut gpui_kit::App| {
            o.set(o.get() + 1);
            let (tx, rx) = futures::channel::oneshot::channel();
            *a.borrow_mut() = Some(tx);
            cx.spawn(async move |_| rx.await.ok())
        }));
    });
    SlowPicker { opened, answer }
}

#[gpui_kit::test]
fn choosing_a_folder_twice_adds_one_project(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let repo = git_repo(&tmp.path().join("demo"));
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, "Your crew is getting ready");
    let picker = slow_picker(cx, &ws);

    wait_until(cx, "the starters", |cx| {
        cx.executor().advance_clock(STARTER_GAP);
        label_of(cx, window, "first-launch-card-scout").as_deref() == Some("Scout Added")
    });
    click(cx, window, "first-launch-add-project");
    click(cx, window, "add-project-choose");
    assert_eq!(picker.opened.get(), 1, "one picker at a time");
    picker
        .answer
        .borrow_mut()
        .take()
        .unwrap()
        .send(repo.clone())
        .unwrap();
    wait_to_show(cx, window, "Git repo on main");
    click_quickly(
        cx,
        window,
        &["dialog-confirm".into(), "dialog-confirm".into()],
    );
    wait_until(cx, "the first launch ends", |cx| {
        ws.read_with(cx, |ws, _| ws.first_launch.is_none())
    });
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    ws.read_with(cx, |ws, _| assert_eq!(ws.state().projects().len(), 1));

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.open_add_project(window, cx))
    })
    .unwrap();
    let picker = slow_picker(cx, &ws);
    click(cx, window, "add-project-choose");
    assert_eq!(picker.opened.get(), 1);
    drop(picker.answer.borrow_mut().take());
    wait_until(cx, "the picker to close", |cx| {
        ws.read_with(cx, |ws, _| ws.folder_task.is_none())
    });
    assert!(shows(cx, window, "Choose a folder"));
}

#[gpui_kit::test]
fn a_late_save_lands_only_on_its_own_form(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), fake_claude(tmp.path(), "exit 0"));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the runtimes", |cx| {
        ws.read_with(cx, |ws, _| {
            !ws.runtimes.is_empty() && ws.state().agent(forge).is_some()
        })
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    click(cx, window, "settings-new-agent");
    type_text(cx, window, "Scout");
    // Save the new agent, then switch to Forge before crewd answers.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.save_agent(window, cx);
            ws.edit_agent(forge, window, cx);
        })
    })
    .unwrap();
    wait_until(cx, "Scout", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agents().len() == 2)
    });
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    ws.read_with(cx, |ws, _| {
        let form = ws.settings.as_ref().unwrap().agents.form.as_ref().unwrap();
        assert_eq!(form.editing, Some(forge), "Scout's save isn't Forge's");
        assert!(!form.saving);
    });
}

#[gpui_kit::test]
fn duplicate_copies_what_you_typed_and_permission_changes(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), fake_claude(tmp.path(), "exit 0"));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open_sized_tall(cx, home.path(), 1440., 2600.);
    wait_until(cx, "the runtimes", |cx| {
        ws.read_with(cx, |ws, _| {
            !ws.runtimes.is_empty() && ws.state().agent(forge).is_some()
        })
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    assert!(shows(cx, window, "Read only (plan)"));

    click(cx, window, "agent-permission");
    assert!(
        shows(cx, window, "Edit files, ask before commands"),
        "the menu"
    );
    cx.update_window(window, |_, window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(cx);
        window.within("popup-menu").click(0usize, cx);
    })
    .unwrap();
    cx.run_until_parked();
    ws.read_with(cx, |ws, _| {
        let form = ws.settings.as_ref().unwrap().agents.form.as_ref().unwrap();
        assert_eq!(form.permission, PermissionMode::EditFiles);
    });

    pick_limit(cx, window, "30 min");
    click(cx, window, "agent-duplicate");
    assert_eq!(
        label_of(cx, window, "agent-form-title").as_deref(),
        Some("Forge-copy")
    );
    ws.read_with(cx, |ws, cx| {
        let form = ws.settings.as_ref().unwrap().agents.form.as_ref().unwrap();
        assert_eq!(form.editing, None);
        assert_eq!(form.max_minutes, 30);
        assert_eq!(form.permission, PermissionMode::EditFiles);
        assert_eq!(form.role.read(cx).value().as_ref(), "Forge things");
    });
}

#[gpui_kit::test]
fn slow_runtimes_fill_in_later(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let claude = tmp.path().join("claude-slow.sh");
    std::fs::write(
        &claude,
        "#!/bin/sh\nsleep 4\ncase \"$1\" in\n  --version) echo '9.9.9 (Claude Code)';;\nesac\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = short_home();
    // crewd answers with what it found after 100 ms; each CLI call takes 4 s.
    let _daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            claude_bin: Some(claude),
            runtimes_wait: Some(std::time::Duration::from_millis(100)),
            ..Default::default()
        },
    );
    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, "Your crew is getting ready");
    let started = std::time::Instant::now();
    wait_to_show(cx, window, "Claude Code installed");
    assert!(
        started.elapsed() < std::time::Duration::from_millis(3500),
        "found before the CLI answered: {:?}",
        started.elapsed()
    );
    wait_to_show(cx, window, "Claude Code signed in");
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.runtimes[0].version.as_deref(), Some("9.9.9"));
    });
}

fn pick_limit(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) {
    use super::settings::agents::{RUN_LIMITS, run_limit_label};
    let ix = RUN_LIMITS
        .iter()
        .position(|m| run_limit_label(*m) == label)
        .unwrap();
    click(cx, window, "agent-max-minutes");
    assert!(shows(cx, window, "4 h"), "the menu");
    cx.update_window(window, |_, window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(cx);
        window.within("popup-menu").click(ix, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        label_of(cx, window, "agent-max-minutes-value").as_deref(),
        Some(label)
    );
}

#[test]
fn run_limits_read_short() {
    use super::settings::agents::run_limit_label;
    assert_eq!(run_limit_label(0), "No limit");
    assert_eq!(run_limit_label(30), "30 min");
    assert_eq!(run_limit_label(60), "1 h");
    assert_eq!(run_limit_label(240), "4 h");
    assert_eq!(run_limit_label(45), "45 min");
}

/// A second app on crewd, which follows its limits.
struct LimitsWatch {
    _client: crate::client::ClientHandle,
    events: futures::channel::mpsc::UnboundedReceiver<crate::client::ClientEvent>,
    latest: Option<crew_proto::Limits>,
}

impl LimitsWatch {
    fn new(home: &Path) -> Self {
        let (client, events) = crate::client::spawn(crate::connection::ConnectionConfig {
            crew_home: home.to_path_buf(),
        });
        Self {
            _client: client,
            events,
            latest: None,
        }
    }

    /// The limits crewd last told this app, taking in what has arrived.
    /// Never blocks, so `wait_until` bounds how long a test waits.
    fn latest(&mut self) -> Option<crew_proto::Limits> {
        use crate::client::ClientEvent;
        use crew_proto::ServerMsg;
        while let Ok(event) = self.events.try_recv() {
            match event {
                ClientEvent::Msg(ServerMsg::Snapshot { limits, .. })
                | ClientEvent::Msg(ServerMsg::LimitsChanged { limits }) => {
                    self.latest = Some(limits);
                }
                _ => {}
            }
        }
        self.latest
    }
}

fn pick_menu(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str, ix: usize) {
    click(cx, window, id.to_string());
    assert!(has(cx, window, "popup-menu"), "the {id} menu");
    cx.update_window(window, |_, window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(cx);
        window.within("popup-menu").click(ix, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn handoffs_and_limits_save_each_change(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let mut other = LimitsWatch::new(home.path());
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(w.project).is_some())
    });
    click(cx, window, "title-settings");
    click(cx, window, "settings-nav-limits");
    assert_eq!(page(cx, &ws), Some(Page::Limits));

    for label in [
        "Agents working at once",
        "New runs",
        "Bringing in other agents",
        "Handoffs per thread",
    ] {
        assert!(shows(cx, window, label), "{label}");
    }
    assert_eq!(
        label_of(cx, window, "limits-max-runs-value").as_deref(),
        Some("2")
    );
    assert!(shows(cx, window, "Running (selected)"));
    assert!(shows(cx, window, "Ask first (selected)"));
    assert_eq!(
        label_of(cx, window, "limits-budget-value").as_deref(),
        Some("3")
    );

    click(cx, window, "limits-budget");
    assert!(!has(cx, window, "popup-menu"), "no budget menu");

    pick_menu(cx, window, "limits-max-runs", 1);
    assert_eq!(
        label_of(cx, window, "limits-max-runs-value").as_deref(),
        Some("2")
    );
    wait_until(cx, "crewd to keep 2", |_| {
        other.latest().is_some_and(|l| l.max_runs == 2)
    });

    // A pause from another app while the menu is open stays when you
    // pick from it.
    click(cx, window, "limits-max-runs");
    assert!(has(cx, window, "popup-menu"));
    let paused = crew_proto::Limits {
        max_runs: 2,
        paused: true,
        ..Default::default()
    };
    let _: serde_json::Value = w.ask(Request::SetLimits { limits: paused });
    wait_until(cx, "the other pause", |cx| {
        ws.read_with(cx, |ws, _| ws.state().limits().paused)
    });
    cx.update_window(window, |_, window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(cx);
        window.within("popup-menu").click(2usize, cx);
    })
    .unwrap();
    cx.run_until_parked();
    wait_until(cx, "crewd to keep 3 and the pause", |_| {
        other.latest().is_some_and(|l| l.max_runs == 3 && l.paused)
    });
    let _: serde_json::Value = w.ask(Request::SetLimits {
        limits: crew_proto::Limits {
            max_runs: 2,
            ..Default::default()
        },
    });
    wait_until(cx, "the unpause", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().limits().paused)
    });

    click(cx, window, "limits-runs-paused");
    assert!(shows(cx, window, "Paused (selected)"));
    wait_until(cx, "crewd to pause", |_| {
        other.latest().is_some_and(|l| l.paused)
    });

    click(cx, window, "limits-policy-budget");
    assert!(shows(cx, window, "Run with budget (selected)"));
    pick_menu(cx, window, "limits-budget", 3);
    assert_eq!(
        label_of(cx, window, "limits-budget-value").as_deref(),
        Some("5")
    );
    wait_until(cx, "crewd to keep the budget", |_| {
        other
            .latest()
            .is_some_and(|l| l.handoff_policy == HandoffPolicy::Budget && l.handoff_budget == 5)
    });
    wait_until(cx, "the app to hear back", |cx| {
        ws.read_with(cx, |ws, _| ws.state().limits().handoff_budget == 5)
    });
    assert!(!has(cx, window, "limits-error"));

    drop(daemon);
    wait_until(cx, "the lost connection", |cx| {
        ws.read_with(cx, |ws, _| !ws.connected())
    });
    let notes = notifications(cx, window);
    click(cx, window, "limits-runs-running");
    wait_until(cx, "the error", |cx| has(cx, window, "limits-error"));
    assert!(shows(cx, window, "Paused (selected)"));
    assert_eq!(notifications(cx, window), notes, "shown on the page only");
}

fn palette_search(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str, label: &str) {
    press(cx, window, "cmd-k");
    wait_until(cx, "the palette", |cx| has(cx, window, "palette"));
    type_text(cx, window, query);
    cx.executor()
        .advance_clock(PALETTE_DEBOUNCE + Duration::from_millis(30));
    wait_until(cx, label, |cx| palette_row(cx, window, label).is_some());
}

fn palette_row(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) -> Option<usize> {
    (0..60usize)
        .map_while(|i| label_of(cx, window, ("palette-row", i)))
        .position(|l| l == label)
}

fn jump(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str, label: &str) {
    palette_search(cx, window, query, label);
    let at = palette_row(cx, window, label).unwrap();
    for _ in 0..at {
        press(cx, window, "down");
    }
    press(cx, window, "enter");
}

fn highlighted(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<&'static str> {
    ws.read_with(cx, |ws, _| {
        ws.settings
            .as_ref()
            .and_then(|s| s.highlight)
            .map(|(f, _)| f)
    })
}

fn agent_form_of(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<AgentId> {
    ws.read_with(cx, |ws, _| {
        ws.settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .and_then(|f| f.editing)
    })
}

#[gpui_kit::test]
fn jumping_selects_the_agent_and_highlights_the_field(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let scout = w.agents[1];
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the agents", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agent(scout).is_some())
    });

    jump(
        cx,
        window,
        "what it can do",
        "Agents › Scout › What it can do",
    );
    assert_eq!(page(cx, &ws), Some(Page::Agents));
    assert_eq!(agent_form_of(cx, &ws), Some(scout), "Scout's form is open");
    assert_eq!(highlighted(cx, &ws), Some("field-agent-permission"));
    assert!(has(cx, window, "field-agent-permission"));

    cx.executor().advance_clock(JUMP_HIGHLIGHT);
    cx.run_until_parked();
    assert_eq!(highlighted(cx, &ws), None, "faded out");
}

#[gpui_kit::test]
fn jumping_flushes_typing_first(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the agents", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agent(scout).is_some())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    click(cx, window, format!("settings-agent-{forge}"));
    retype(cx, window, "agent-role", "Builds things");
    let role = |cx: &mut TestAppContext| {
        ws.read_with(cx, |ws, _| {
            ws.state().agent(forge).unwrap().spec.role.clone()
        })
    };
    assert_eq!(role(cx), "Forge things", "not while typing");

    // Straight from the form, so nothing blurs the field first.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_setting("field-agent-model", Some(Item::Agent(scout)), window, cx);
        });
    })
    .unwrap();
    assert_eq!(agent_form_of(cx, &ws), Some(scout));
    wait_until(cx, "Forge's role", |cx| role(cx) == "Builds things");
}

#[gpui_kit::test]
fn jumping_scrolls_to_a_field_below_the_fold(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    for name in ["bugs", "docs", "release"] {
        let _: crew_core::ids::ChannelId = w.ask(Request::CreateChannel {
            project: w.project,
            name: name.into(),
            agents: Vec::new(),
            own_agents: false,
        });
    }
    let (window, ws) = open_sized_tall(cx, home.path(), 1440., 420.);
    wait_until(cx, "the channels", |cx| {
        ws.read_with(cx, |ws, _| ws.state().channels(w.project).len() == 4)
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    let form = bounds_of(cx, window, "project-form").unwrap();
    let files = bounds_of(cx, window, "field-project-files").unwrap();
    assert!(files.bottom() > form.bottom(), "starts below the fold");

    jump(
        cx,
        window,
        "files to copy",
        "Projects › demo › Files to copy",
    );
    cx.run_until_parked();
    let form = bounds_of(cx, window, "project-form").unwrap();
    let files = bounds_of(cx, window, "field-project-files").unwrap();
    assert!(
        files.top() >= form.top() && files.bottom() <= form.bottom(),
        "{files:?} shows in {form:?}"
    );
}

#[gpui_kit::test]
fn jumping_focuses_the_control(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let _w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().projects().is_empty())
    });

    jump(
        cx,
        window,
        "setup command",
        "Projects › demo › Setup command",
    );
    type_text(cx, window, "make");
    let setup = ws.read_with(cx, |ws, cx| {
        let form = ws.settings.as_ref()?.projects.form.as_ref()?;
        Some(form.setup.read(cx).value().to_string())
    });
    assert_eq!(setup.as_deref(), Some("make"));
}

#[gpui_kit::test]
fn jumping_to_a_gone_item_opens_its_page_only(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let _w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().projects().is_empty())
    });

    let jump_to = |cx: &mut TestAppContext, field: &'static str, item: Option<Item>| {
        cx.update_window(window, |_, window, cx| {
            ws.update(cx, |ws, cx| ws.open_setting(field, item, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    };
    jump_to(
        cx,
        "field-project-setup",
        Some(Item::Project(ProjectId::new())),
    );
    assert_eq!(page(cx, &ws), Some(Page::Projects));
    assert_eq!(highlighted(cx, &ws), None);
    jump_to(cx, "field-agent-model", None);
    assert_eq!(page(cx, &ws), Some(Page::Agents));
    assert_eq!(highlighted(cx, &ws), None);
}

#[gpui_kit::test]
fn picking_another_agent_drops_the_highlight(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the agents", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agent(scout).is_some())
    });

    jump(
        cx,
        window,
        "what it can do",
        "Agents › Scout › What it can do",
    );
    assert_eq!(highlighted(cx, &ws), Some("field-agent-permission"));
    click(cx, window, format!("settings-agent-{forge}"));
    assert_eq!(agent_form_of(cx, &ws), Some(forge));
    assert_eq!(
        highlighted(cx, &ws),
        None,
        "Forge's row isn't the one jumped to"
    );
}

#[gpui_kit::test]
fn jumping_to_model_keeps_the_picked_model(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the agent", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agent(forge).is_some())
    });

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_setting("field-agent-model", Some(Item::Agent(forge)), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let other_focused = cx
        .update_window(window, |_, window, cx| {
            let ws = ws.read(cx);
            let form = ws.settings.as_ref()?.agents.form.as_ref()?;
            Some(
                gpui_kit::Focusable::focus_handle(form.other_model.read(cx), cx).is_focused(window),
            )
        })
        .unwrap();
    assert_eq!(other_focused, Some(false), "Other model isn't focused");
}

#[gpui_kit::test]
fn the_disk_page_frees_build_folders_and_deletes_leftovers(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let folders = home.path().join("worktrees/demo");
    let spike = folders.join("old-spike");
    std::fs::create_dir_all(spike.join("target")).unwrap();
    std::fs::write(spike.join("target/big"), vec![7u8; 1 << 20]).unwrap();
    std::fs::write(spike.join("notes.txt"), "keep me").unwrap();
    std::fs::write(spike.join(".gitignore"), "target/\n").unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&spike)
        .status();
    assert!(git.unwrap().success());
    let scratch = folders.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("a.txt"), "a").unwrap();
    // Leftovers changed in the last minute may still be in the making.
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for dir in [&spike, &scratch] {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            std::fs::File::open(&path)
                .unwrap()
                .set_modified(then)
                .unwrap();
        }
        std::fs::File::open(dir)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }

    let (window, ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, "Your crew is getting ready");
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-disk");
    assert_eq!(page(cx, &ws), Some(Page::Disk));
    wait_until(cx, "the folders measured", |cx| {
        has(cx, window, "disk-row-demo/old-spike")
    });
    let summary = label_of(cx, window, "disk-summary").unwrap();
    assert!(summary.starts_with("2 folders · "), "{summary}");
    let row = label_of(cx, window, "disk-row-demo/old-spike").unwrap();
    assert!(row.starts_with("old-spike, demo, Leftover, 1."), "{row}");
    assert!(row.ends_with("in build folders"), "{row}");
    assert!(
        !has(cx, window, "disk-free-demo/scratch"),
        "nothing to free"
    );

    click(cx, window, "disk-free-demo/old-spike");
    wait_until(cx, "the build folder freed", |cx| {
        !spike.join("target").exists() && !has(cx, window, "disk-free-demo/old-spike")
    });
    assert!(spike.join("notes.txt").is_file());

    click(cx, window, "disk-delete-demo/scratch");
    wait_until(cx, "the dialog", |cx| {
        has(cx, window, "delete-folder-dialog")
    });
    assert_eq!(
        label_of(cx, window, "delete-folder-dialog").as_deref(),
        Some(
            "Delete scratch? No thread owns this folder. Everything in it is deleted, and it can't be recovered."
        )
    );
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the leftover gone", |cx| {
        !scratch.exists() && !has(cx, window, "disk-row-demo/scratch")
    });
    assert!(spike.is_dir(), "only the one asked for");
}

#[gpui_kit::test]
fn the_disk_page_lists_and_deletes_a_scratch_folder(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let scratch = home.path().join("tmp/0123456789ab");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("shot.png"), vec![1u8; 4096]).unwrap();

    let (window, _ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, "Your crew is getting ready");
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-disk");
    wait_until(cx, "the scratch folder listed", |cx| {
        has(cx, window, "disk-row-tmp/0123456789ab")
    });
    click(cx, window, "disk-delete-tmp/0123456789ab");
    wait_until(cx, "the dialog", |cx| {
        has(cx, window, "delete-folder-dialog")
    });
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the scratch folder gone", |cx| {
        !scratch.exists() && !has(cx, window, "disk-row-tmp/0123456789ab")
    });
}

fn live_limits_saved(home: &Path) -> Option<bool> {
    crew_core::store::Store::open(&home.join(crewd::server::DB_NAME))
        .ok()?
        .live_limits()
        .ok()
}

#[gpui_kit::test]
fn live_plan_limits_switch_is_on_and_turns_off(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "crewd's limits view", |cx| {
        ws.read_with(cx, |ws, _| ws.state().usage_limits().is_some())
    });
    click(cx, window, "title-settings");
    click(cx, window, "settings-nav-general");
    assert_eq!(page(cx, &ws), Some(Page::General));
    assert_eq!(
        label_of(cx, window, "settings-live-limits").as_deref(),
        Some("Live plan limits")
    );
    let state = |cx: &mut TestAppContext| description_of(cx, window, "settings-live-limits");
    assert_eq!(state(cx).as_deref(), Some("on"));

    click(cx, window, "settings-live-limits");
    assert_eq!(state(cx).as_deref(), Some("off"));
    wait_until(cx, "crewd to say off", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().usage_limits().is_some_and(|v| !v.live)
        })
    });
    assert_eq!(live_limits_saved(home.path()), Some(false));

    click(cx, window, "settings-live-limits");
    assert_eq!(state(cx).as_deref(), Some("on"));
    wait_until(cx, "crewd to say on", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().usage_limits().is_some_and(|v| v.live)
        })
    });
    assert_eq!(live_limits_saved(home.path()), Some(true));
}

#[gpui_kit::test]
fn agent_priority_starts_lower_and_saves_the_choice(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_tall(cx, home.path());
    click(cx, window, "title-settings");
    click(cx, window, "settings-nav-general");
    assert_eq!(
        label_of(cx, window, "general-priority-lower").as_deref(),
        Some("Lower (selected)")
    );
    assert!(shows(
        cx,
        window,
        "Yields to your apps, and Cargo builds leave some cores free for them."
    ));

    click(cx, window, "general-priority-background");
    assert_eq!(
        label_of(cx, window, "general-priority-background").as_deref(),
        Some("Background (selected)")
    );
    assert!(shows(
        cx,
        window,
        "Efficiency cores only: quiet fans, but builds take far longer."
    ));
    wait_until(cx, "crewd to save it", |cx| {
        let _ = cx;
        crew_core::store::Store::open(&home.path().join(crewd::server::DB_NAME))
            .ok()
            .and_then(|s| s.agent_priority().ok())
            == Some(crew_core::store::AgentPriority::Background)
    });
    wait_until(cx, "crewd to tell the app", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().agent_priority() == crew_core::store::AgentPriority::Background
        })
    });
}

const WIDE: f32 = 2400.;
/// Well past the old caps of 760 and 860 px.
const GROWN: f32 = 1300.;

fn open_wide_settings(cx: &mut TestAppContext, home: &Path, nav: &'static str) -> AnyWindowHandle {
    let (window, ws) = open_sized_tall(cx, home, WIDE, 900.);
    wait_until(cx, "the world", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().projects().is_empty())
    });
    press(cx, window, "cmd-,");
    click(cx, window, nav);
    window
}

fn assert_grown(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    let b = bounds_of(cx, window, id).unwrap();
    assert!(
        f32::from(b.size.width) > GROWN,
        "{id} fills the width: {b:?}"
    );
}

fn assert_right_edges_meet(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    inner: &'static str,
    outer: &'static str,
) {
    let a = bounds_of(cx, window, inner).unwrap();
    let b = bounds_of(cx, window, outer).unwrap();
    assert!(
        (f32::from(a.right()) - f32::from(b.right())).abs() < 1.,
        "{inner} sits at the right edge of {outer}: {a:?} {b:?}"
    );
}

/// The second half keeps the temp folders and crewd alive until the test ends.
fn wide_page(
    cx: &mut TestAppContext,
    nav: &'static str,
) -> (AnyWindowHandle, Box<dyn std::any::Any>) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let daemon = Daemon::start(home.path().to_path_buf());
    world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let window = open_wide_settings(cx, home.path(), nav);
    (window, Box::new((daemon, home, tmp)))
}

#[gpui_kit::test]
fn the_themes_page_fills_a_wide_window(cx: &mut TestAppContext) {
    let (window, _keep) = wide_page(cx, "settings-nav-themes");
    assert_grown(cx, window, "themes-preview-pane");
}

#[gpui_kit::test]
fn the_disk_list_fills_a_wide_window(cx: &mut TestAppContext) {
    let (window, _keep) = wide_page(cx, "settings-nav-disk");
    assert_grown(cx, window, "field-disk-folders");
    assert_right_edges_meet(cx, window, "disk-refresh", "field-disk-folders");
}

#[gpui_kit::test]
fn the_skills_list_fills_a_wide_window(cx: &mut TestAppContext) {
    let (window, _keep) = wide_page(cx, "settings-nav-skills");
    assert_grown(cx, window, "skills-list");
    assert_grown(cx, window, "skills-intro");
    assert_right_edges_meet(cx, window, "skills-search", "skills-list");
    assert_right_edges_meet(cx, window, "skills-rescan", "skills-list");
}

#[gpui_kit::test]
fn the_runtimes_list_fills_a_wide_window(cx: &mut TestAppContext) {
    let (window, _keep) = wide_page(cx, "settings-nav-runtimes");
    assert_grown(cx, window, "runtimes-list");
    assert_right_edges_meet(cx, window, "runtimes-refresh", "runtimes-list");
}

#[gpui_kit::test]
fn the_agent_form_fills_a_wide_window(cx: &mut TestAppContext) {
    let (window, _keep) = wide_page(cx, "settings-nav-agents");
    assert_grown(cx, window, "field-agent-name");
}

#[gpui_kit::test]
fn the_project_form_fills_a_wide_window(cx: &mut TestAppContext) {
    let (window, _keep) = wide_page(cx, "settings-nav-projects");
    assert_grown(cx, window, "field-project-files");
}

const NARROW: f32 = 900.;

#[gpui_kit::test]
fn a_narrow_agent_form_gives_the_runtime_cards_room(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_sized_tall(cx, home.path(), NARROW, 900.);
    wait_until(cx, "the agent", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().agents().is_empty())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    let form = bounds_of(cx, window, "agent-form").unwrap();
    let card = bounds_of(cx, window, "runtime-claude").unwrap();
    assert!(
        f32::from(card.size.width) > 250.,
        "the card isn't squeezed: {card:?} in {form:?}"
    );
    assert!(card.right() <= form.right(), "{card:?} stays in {form:?}");
}

#[gpui_kit::test]
fn a_narrow_project_form_keeps_the_channel_row_inside(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_sized_tall(cx, home.path(), NARROW, 900.);
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().projects().is_empty())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    let field = bounds_of(cx, window, "field-project-channels").unwrap();
    for id in [
        format!("channel-policy-{}-per-agent", w.channel),
        format!("channel-budget-{}", w.channel),
    ] {
        let b = bounds_of(cx, window, id.clone()).unwrap();
        assert!(
            f32::from(b.right()) <= f32::from(field.right()) + 0.5,
            "{id} stays inside the row: {b:?} in {field:?}"
        );
    }
}

/// At 1224 px the Appearance form beside its preview is at its narrowest:
/// its fields still sit beside their labels, as on main.
#[gpui_kit::test]
fn appearance_fields_stay_beside_their_labels_next_to_the_preview(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_sized_tall(cx, home.path(), 1224., 900.);
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().projects().is_empty())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-appearance");
    let field = bounds_of(cx, window, "field-appearance-ui-size").unwrap();
    let option = bounds_of(cx, window, "appearance-ui-size-13").unwrap();
    assert!(
        f32::from(option.left()) >= f32::from(field.left()) + 200.,
        "the sizes sit beside the label: {option:?} in {field:?}"
    );
}

/// Columns of settings keep their width caps; stretched, labels and
/// controls drift apart.
#[gpui_kit::test]
fn form_pages_keep_their_width_on_a_wide_window(cx: &mut TestAppContext) {
    let (window, _keep) = wide_page(cx, "settings-nav-general");
    for (nav, row, cap) in [
        ("settings-nav-general", "field-general-pull-requests", 720.),
        ("settings-nav-appearance", "field-appearance-zoom", 720.),
        ("settings-nav-limits", "field-limits-max-runs", 760.),
        ("settings-nav-shortcuts", "shortcut-Quit", 560.),
    ] {
        click(cx, window, nav);
        let b = bounds_of(cx, window, row).unwrap();
        assert!(
            f32::from(b.size.width) <= cap,
            "{row} keeps its {cap} px cap: {b:?}"
        );
    }
}
