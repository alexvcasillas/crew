//! Projects › Checks end to end, with a real crewd on a temp home. Commands
//! Crew runs find fake tools first on their PATH.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crew_core::checks::{Check, CheckRun, CheckRunKind, CheckState, Reading};
use crew_core::ids::{RunId, ThreadId};
use crew_proto::{ProjectChecks, Request};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

use super::test_ui::{
    click, has, label_of, open_tall, press, shows, type_text, wait_to_show, wait_until,
};
use super::thread_tests::{World, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, short_home};

const JEST_PACKAGE: &str = r#"{"scripts":{"test":"jest","build":"tsc -p .","dev":"vite"},"devDependencies":{"jest":"30.0.0","typescript":"5.0.0"}}"#;

struct Page {
    _tmp: tempfile::TempDir,
    _home: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    repo: PathBuf,
    bin: PathBuf,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A git repo holding `files`, crewd with `bin` first on the checks' PATH
/// (only `bin` when `bare`), and Projects › Checks open.
fn open(cx: &mut TestAppContext, files: &[(&str, &str)], bare: bool) -> Page {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (name, text) in files {
        std::fs::write(repo.join(name), text).unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let repo = repo.canonicalize().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let mut path = bin.clone().into_os_string();
    if !bare {
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
    }
    let home = short_home();
    let daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            claude_bin: Some(PathBuf::from("/nonexistent/claude")),
            check_path: Some(path),
            ..Default::default()
        },
    );
    let w = world(home.path(), &repo, &["Forge"]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the project", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(w.project).is_some())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-projects");
    click(cx, window, "project-tab-checks");
    wait_until(cx, "the checks", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.settings
                .as_ref()
                .and_then(|s| s.projects.form.as_ref())
                .is_some_and(|f| f.checks.loaded.is_some())
        })
    });
    Page {
        _tmp: tmp,
        _home: home,
        _daemon: daemon,
        w,
        repo,
        bin,
        window,
        ws,
    }
}

impl Page {
    fn loaded(&self) -> ProjectChecks {
        self.w.ask(Request::ProjectChecks {
            project: self.w.project,
        })
    }

    fn rescan(&self, cx: &mut TestAppContext) {
        let before = self.ws.read_with(cx, |ws, _| loaded_in(ws));
        click(cx, self.window, "checks-rescan");
        wait_until(cx, "a fresh look", |cx| {
            self.ws.read_with(cx, |ws, _| loaded_in(ws)) != before
        });
    }

    fn wait_saved(
        &self,
        cx: &mut TestAppContext,
        what: &str,
        done: impl Fn(&ProjectChecks) -> bool,
    ) {
        wait_until(cx, what, |_| done(&self.loaded()));
        // The page reads them back too.
        wait_until(cx, "the page caught up", |cx| {
            self.ws.read_with(cx, |ws, _| {
                ws.settings
                    .as_ref()
                    .and_then(|s| s.projects.form.as_ref())
                    .and_then(|f| f.checks.loaded.as_ref())
                    .is_some_and(&done)
            })
        });
    }

    /// A fake pnpm: `add` adds jest-junit and exits `add_exit`; `run` passes.
    fn fake_pnpm(&self, add_exit: i32) {
        script(
            &self.bin.join("pnpm"),
            &format!(
                r#"case "$1" in
  add)
    echo "Packages: +3"
    printf '{{"scripts":{{"test":"jest","build":"tsc -p .","dev":"vite"}},"devDependencies":{{"jest":"30.0.0","typescript":"5.0.0","jest-junit":"16.0.0"}}}}' > package.json
    echo "+ jest-junit 16.0.0"
    exit {add_exit} ;;
  run)
    echo "Tests:       3 passed, 3 total" ;;
esac"#
            ),
        );
    }
}

/// A stamp of what the page last read, to tell a reload happened.
fn loaded_in(ws: &Workspace) -> Option<String> {
    let loaded = ws
        .settings
        .as_ref()?
        .projects
        .form
        .as_ref()?
        .checks
        .loaded
        .as_ref()?;
    Some(serde_json::to_string(loaded).unwrap())
}

#[gpui_kit::test]
fn checks_page_lists_detected_checks_with_reading(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", JEST_PACKAGE), ("pnpm-lock.yaml", "")],
        false,
    );
    assert!(has(cx, p.window, "checks-table"));
    assert_eq!(
        label_of(cx, p.window, "check-row-tests").as_deref(),
        Some("Tests pnpm run test")
    );
    assert_eq!(
        label_of(cx, p.window, "check-reading-tests").as_deref(),
        Some("Text")
    );
    assert_eq!(
        label_of(cx, p.window, "check-reading-build").as_deref(),
        Some("Structured")
    );
    assert_eq!(
        label_of(cx, p.window, "check-last-tests").as_deref(),
        Some("Never run")
    );
    assert_eq!(
        label_of(cx, p.window, "check-on-tests").as_deref(),
        Some("On")
    );
    assert!(has(cx, p.window, "checks-legend-Basic"));
    assert_eq!(
        label_of(cx, p.window, "checks-week").as_deref(),
        Some("Checks this week 0")
    );

    click(cx, p.window, "check-on-build");
    p.wait_saved(cx, "Build turned off", |l| {
        l.stored && l.checks.iter().any(|c| c.id == "build" && !c.on)
    });
    assert_eq!(
        label_of(cx, p.window, "check-on-build").as_deref(),
        Some("Off")
    );
}

#[gpui_kit::test]
fn suggestion_row_opens_install_dialog_showing_exact_command(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", JEST_PACKAGE), ("pnpm-lock.yaml", "")],
        false,
    );
    assert_eq!(
        label_of(cx, p.window, "check-suggestion-tests:jest-junit").as_deref(),
        Some(
            "Install jest-junit to get exact test names and summaries about 40% smaller. It's a dev dependency, about 30 KB."
        )
    );
    click(cx, p.window, "check-install-tests:jest-junit");
    wait_to_show(
        cx,
        p.window,
        "Install jest-junit? demo · Tests · suggested by Crew",
    );
    assert_eq!(
        label_of(cx, p.window, "check-install-command").as_deref(),
        Some("Crew will run pnpm add -D jest-junit")
    );
    assert!(has(cx, p.window, "check-install-hand-off"));
}

#[gpui_kit::test]
fn install_dialog_states(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", JEST_PACKAGE), ("pnpm-lock.yaml", "")],
        false,
    );

    // Failed: nothing changes, and it can be tried again.
    p.fake_pnpm(1);
    click(cx, p.window, "check-install-tests:jest-junit");
    wait_to_show(
        cx,
        p.window,
        "Install jest-junit? demo · Tests · suggested by Crew",
    );
    click(cx, p.window, "dialog-confirm");
    wait_to_show(
        cx,
        p.window,
        "Couldn't install jest-junit pnpm exited with code 1 · nothing changed",
    );
    assert!(has(cx, p.window, "check-install-copy"));
    assert_eq!(
        std::fs::read_to_string(p.repo.join("package.json")).unwrap(),
        JEST_PACKAGE
    );

    // Done, with Undo.
    p.fake_pnpm(0);
    click(cx, p.window, "dialog-confirm");
    wait_to_show(
        cx,
        p.window,
        "Tests now read as Structured jest-junit 16.0.0 installed",
    );
    assert_eq!(
        label_of(cx, p.window, "check-install-changed").as_deref(),
        Some("Changed files package.json")
    );
    click(cx, p.window, "check-install-undo");
    wait_until(cx, "the install undone", |_| {
        std::fs::read_to_string(p.repo.join("package.json")).unwrap() == JEST_PACKAGE
    });
    wait_until(cx, "the dialog closed", |cx| {
        !has(cx, p.window, "check-install-done")
    });

    // Dismissed, with Undo.
    wait_until(cx, "the suggestion", |cx| {
        has(cx, p.window, "check-suggestion-tests:jest-junit")
    });
    click(cx, p.window, "check-dismiss-tests:jest-junit");
    wait_until(cx, "the dismissed note", |cx| {
        has(cx, p.window, "check-dismissed")
    });
    assert!(!has(cx, p.window, "check-suggestion-tests:jest-junit"));
    click(cx, p.window, "check-dismissed-undo");
    wait_until(cx, "the suggestion back", |cx| {
        has(cx, p.window, "check-suggestion-tests:jest-junit")
    });

    // Handed to an agent: a thread in the project's first channel.
    click(cx, p.window, "check-install-tests:jest-junit");
    wait_to_show(
        cx,
        p.window,
        "Install jest-junit? demo · Tests · suggested by Crew",
    );
    click(cx, p.window, "check-install-hand-off");
    wait_to_show(
        cx,
        p.window,
        "Hand it to an agent. Starts a thread in demo #general",
    );
    let brief =
        "Add jest-junit as a dev dependency, point the Tests check at its report, and open a PR.";
    assert_eq!(
        label_of(cx, p.window, "check-install-brief").as_deref(),
        Some(brief)
    );
    click(cx, p.window, "dialog-confirm");
    wait_until(cx, "the new thread", |cx| {
        p.ws.read_with(cx, |ws, _| {
            ws.state()
                .threads(p.w.channel)
                .iter()
                .any(|t| t.title == "Install jest-junit")
        })
    });
    let thread: ThreadId = p.ws.read_with(cx, |ws, _| {
        ws.state()
            .threads(p.w.channel)
            .iter()
            .find(|t| t.title == "Install jest-junit")
            .unwrap()
            .id
    });
    wait_until(cx, "the brief posted", |cx| {
        p.ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(thread)
                .iter()
                .any(|m| m.body == format!("@Forge {brief}"))
        })
    });
}

#[gpui_kit::test]
fn edit_dialog_saves_and_try_it_shows_agent_text(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", JEST_PACKAGE), ("pnpm-lock.yaml", "")],
        false,
    );
    p.fake_pnpm(0);
    click(cx, p.window, "check-edit-tests");
    wait_to_show(cx, p.window, "Edit check demo · Tests");
    assert_eq!(
        label_of(cx, p.window, "check-edit-call").as_deref(),
        Some("Agents call run_tests")
    );
    assert_eq!(
        label_of(cx, p.window, "check-edit-reading-note").as_deref(),
        Some(
            "jest has no built-in report Crew can read, so this check reads jest's text output. Crew adds nothing to the command."
        )
    );
    click(cx, p.window, "check-edit-try");
    wait_until(cx, "the try", |cx| has(cx, p.window, "check-edit-tried"));
    let tried = label_of(cx, p.window, "check-edit-tried").unwrap_or_default();
    assert!(
        tried.starts_with("Passed in 0s · agents would get 1 line instead of 1"),
        "{tried}"
    );
    assert!(tried.contains("Tests passed in 0s: 3 passed."), "{tried}");

    click(cx, p.window, "check-edit-limit-5");
    click(cx, p.window, "check-edit-name");
    press(cx, p.window, "cmd-a");
    type_text(cx, p.window, "Unit tests");
    click(cx, p.window, "dialog-confirm");
    p.wait_saved(cx, "the edit saved", |l| {
        l.checks
            .iter()
            .any(|c| c.id == "tests" && c.name == "Unit tests" && c.timeout_secs == 300)
    });
}

#[gpui_kit::test]
fn first_look_offers_found_checks_with_dev_server_off(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", JEST_PACKAGE), ("pnpm-lock.yaml", "")],
        false,
    );
    assert!(
        shows(
            cx,
            p.window,
            "Crew found 2 checks demo · when you add the project"
        ),
        "the first look"
    );
    assert_eq!(
        label_of(cx, p.window, "first-look-server-dev").as_deref(),
        Some("dev pnpm run dev Looks like a server that keeps running, so it's off")
    );
    click(cx, p.window, "checks-first-look-use");
    p.wait_saved(cx, "the found checks kept", |l| {
        l.stored && l.checks.len() == 2
    });
    assert!(!has(cx, p.window, "checks-first-look"));
}

#[gpui_kit::test]
fn manifest_change_notice_apply_all(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", JEST_PACKAGE), ("pnpm-lock.yaml", "")],
        false,
    );
    click(cx, p.window, "checks-first-look-use");
    p.wait_saved(cx, "the checks kept", |l| l.stored);
    std::fs::write(
        p.repo.join("package.json"),
        r#"{"scripts":{"test":"vitest run","test:e2e":"playwright test"},"devDependencies":{"vitest":"3.0.0","@playwright/test":"1.0.0"}}"#,
    )
    .unwrap();
    p.rescan(cx);
    assert!(
        shows(cx, p.window, "package.json changed demo"),
        "the notice"
    );
    assert_eq!(
        label_of(cx, p.window, "checks-change-0").as_deref(),
        Some(
            "test now runs vitest instead of jest. Tests will read as Structured with --reporter=junit."
        )
    );
    let labels: Vec<String> = (0..3)
        .filter_map(|i| label_of(cx, p.window, format!("checks-change-{i}")))
        .collect();
    assert!(
        labels.contains(&"New script test:e2e runs playwright. Add it as a check?".to_string()),
        "{labels:?}"
    );
    assert!(
        labels
            .contains(&"Script build was removed. The Build check can't run anymore.".to_string()),
        "{labels:?}"
    );
    click(cx, p.window, "checks-changes-apply");
    p.wait_saved(cx, "the changes applied", |l| {
        l.changes.is_empty()
            && l.checks.iter().any(|c| c.id == "e2e")
            && !l.checks.iter().any(|c| c.id == "build")
            && l.checks
                .iter()
                .any(|c| c.id == "tests" && c.reading == Reading::Structured)
    });
    assert!(!has(cx, p.window, "checks-changes"));
}

#[gpui_kit::test]
fn broken_check_offers_edit_and_remove(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", JEST_PACKAGE), ("pnpm-lock.yaml", "")],
        false,
    );
    let checks: Vec<Check> = p.loaded().checks;
    let mut typecheck = checks[0].clone();
    typecheck.id = "typecheck".into();
    typecheck.name = "Typecheck".into();
    let mut list = checks.clone();
    list.push(typecheck);
    let _: serde_json::Value = p.w.ask(Request::SetProjectChecks {
        project: p.w.project,
        checks: Some(list),
    });
    let store = crew_core::store::Store::open(&p._home.path().join("crew.db")).unwrap();
    store
        .add_check_run(&CheckRun {
            key: "typecheck-1".into(),
            run: RunId::new(),
            thread: p.w.thread,
            project: p.w.project,
            check_id: "typecheck".into(),
            name: "Typecheck".into(),
            tool: "run_check".into(),
            kind: CheckRunKind::Check,
            started_at_ms: crate::ui::common::now_ms() - 5 * 60_000,
            secs: 1,
            state: CheckState::Failed,
            cached: false,
            timed_out: false,
            reading: Reading::Basic,
            tokens_full: 10,
            tokens_summary: 30,
            log: None,
            summary: String::new(),
            failures: 0,
            total: 0,
            cant_start: Some("ERR_PNPM_NO_SCRIPT  Missing script: typecheck".into()),
            reminded: false,
        })
        .unwrap();
    p.rescan(cx);
    assert!(
        shows(
            cx,
            p.window,
            "Typecheck can't start demo · last tried by an agent 5m ago"
        ),
        "the broken card"
    );
    click(cx, p.window, "checks-broken-edit-typecheck");
    wait_to_show(cx, p.window, "Edit check demo · Typecheck");
    click(cx, p.window, "dialog-cancel");
    click(cx, p.window, "checks-broken-remove-typecheck");
    p.wait_saved(cx, "the check removed", |l| {
        !l.checks.iter().any(|c| c.id == "typecheck")
    });
    assert!(!has(cx, p.window, "checks-broken-typecheck"));
}

#[gpui_kit::test]
fn runner_missing_offers_copy_command(cx: &mut TestAppContext) {
    let tmp_bin = |p: &Page| p.bin.join("uv");
    let p = open(
        cx,
        &[(
            "pyproject.toml",
            "[project]\nname = \"api\"\n[dependency-groups]\ndev = [\"pytest\"]\n",
        )],
        true,
    );
    script(&tmp_bin(&p), "exit 0");
    p.rescan(cx);
    assert!(
        shows(
            cx,
            p.window,
            "A runner isn't installed demo · Tests: pytest"
        ),
        "the card"
    );
    assert_eq!(
        label_of(cx, p.window, "check-on-tests").as_deref(),
        Some("Off")
    );
    click(cx, p.window, "checks-missing-copy");
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("uv add --dev pytest"));
    assert!(has(cx, p.window, "checks-missing-install"));
    assert!(has(cx, p.window, "checks-missing-path"));
}
