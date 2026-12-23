//! Projects › Checks end to end, with a real crewd on a temp home. Commands
//! Crew runs find fake tools first on their PATH.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crew_core::checks::{Check, CheckRun, CheckRunKind, CheckState, Reading};
use crew_core::ids::{RunId, ThreadId};
use crew_proto::{ProjectChecks, Request};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::test_ui::{
    bounds_of, click, has, label_of, open_tall, press, shows, type_text, wait_to_show, wait_until,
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

/// crewd runs pnpm, then the check once: real processes, slower on a busy machine.
fn install_answered(cx: &mut TestAppContext, p: &Page) {
    super::test_ui::wait_within(cx, "the install's answer", Duration::from_secs(90), |cx| {
        !has(cx, p.window, "check-install-running")
    });
    if let Some(error) = label_of(cx, p.window, "dialog-error") {
        panic!("the install failed: {error}");
    }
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
    install_answered(cx, &p);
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
    install_answered(cx, &p);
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
            command: String::new(),
            filter: None,
            log_lines: 0,
            warnings: 0,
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
            "[project]\nname = \"api\"\n[dependency-groups]\ndev = [\"pytest\"]\n[tool.uv]\n",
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

/// A thread whose one run is done, with crewd's checks finding `bin` first.
struct ThreadPage {
    _tmp: tempfile::TempDir,
    _home: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
    run: RunId,
    dir: PathBuf,
}

const SAID: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I fixed session.ts and ran the auth tests."}]},"session_id":"s"}"#;

fn thread_page(cx: &mut TestAppContext, pnpm_run: &str) -> ThreadPage {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("package.json"), JEST_PACKAGE).unwrap();
    std::fs::write(repo.join("pnpm-lock.yaml"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let repo = repo.canonicalize().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin.join("pnpm"), pnpm_run);
    let mut path = bin.clone().into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let claude = crate::test_support::fake_claude(
        tmp.path(),
        &[
            r#"printf '{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}\n'"#.to_string(),
            format!("printf '%s\\n' '{SAID}'"),
            r#"printf '{"type":"result","subtype":"success","is_error":false,"result":"I fixed session.ts and ran the auth tests.","duration_ms":1,"num_turns":1,"permission_denials":[],"session_id":"s"}\n'"#.to_string(),
        ]
        .join("\n"),
    );
    let home = short_home();
    let daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            claude_bin: Some(claude),
            check_path: Some(path),
            ..Default::default()
        },
    );
    let w = world(home.path(), &repo, &["Forge"]);
    let (window, ws) = super::thread_tests::open_thread(cx, home.path(), &w);
    w.post("@Forge fix it");
    let mut run = None;
    wait_until(cx, "the run to finish", |cx| {
        run = ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .into_iter()
                .find(|r| r.status == crew_core::event::RunStatus::Done)
                .map(|r| r.id)
        });
        run.is_some()
    });
    click(cx, window, "inspector-tab-activity");
    ThreadPage {
        dir: tmp.path().to_path_buf(),
        _tmp: tmp,
        _home: home,
        _daemon: daemon,
        w,
        window,
        ws,
        run: run.unwrap(),
    }
}

impl ThreadPage {
    /// As crewd would publish it: the inspector syncs after each message.
    fn send(&self, cx: &mut TestAppContext, seq: u64, check: CheckRun) {
        let msg = crew_proto::ServerMsg::Event {
            thread: self.w.thread,
            run: self.run,
            seq: 10_000 + seq,
            event: crew_core::event::Event::Check {
                check: Box::new(check),
            },
        };
        let ws = self.ws.clone();
        cx.update_window(self.window, |_, window, cx| {
            ws.update(cx, |ws, cx| {
                ws.change_state(cx, |s| s.apply(msg));
                ws.sync_inspector(window, cx);
                cx.notify();
            })
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn check(&self, name: &str, state: CheckState) -> CheckRun {
        CheckRun {
            key: format!("{}-1", name.to_lowercase()),
            run: self.run,
            thread: self.w.thread,
            project: self.w.project,
            check_id: name.to_lowercase(),
            name: name.into(),
            tool: "run_tests".into(),
            kind: CheckRunKind::Check,
            started_at_ms: crate::ui::common::now_ms(),
            secs: 41,
            state,
            cached: false,
            timed_out: false,
            reading: Reading::Structured,
            tokens_full: 20_000,
            tokens_summary: 120,
            log: None,
            summary: String::new(),
            failures: 0,
            total: 0,
            cant_start: None,
            reminded: false,
            command: String::new(),
            filter: None,
            log_lines: 0,
            warnings: 0,
        }
    }

    /// The Activity row index of the check row with key `key`.
    fn row_of(&self, cx: &mut TestAppContext, key: &str) -> usize {
        let mut ix = None;
        wait_until(cx, &format!("the {key} row"), |cx| {
            ix = self.ws.read_with(cx, |ws, _| {
                ws.inspector.rows.iter().position(|r| {
                    matches!(r, super::activity::ActivityRow::Check { check, .. } if check.key == key)
                })
            });
            ix.is_some()
        });
        ix.unwrap()
    }
}

#[gpui_kit::test]
fn activity_shows_running_with_stop(cx: &mut TestAppContext) {
    let p = thread_page(cx, "touch started\nsleep 30");
    let client = p.w.client.clone();
    let run = p.run;
    let answer = std::thread::spawn(move || {
        super::thread_tests::ask::<String>(
            &client,
            Request::RunCheck {
                run,
                tool: "run_tests".into(),
                name: None,
                filter: Some("auth".into()),
                package: None,
            },
        )
    });
    let mut ix = None;
    wait_until(cx, "the running check", |cx| {
        ix = p.ws.read_with(cx, |ws, _| {
            ws.inspector.rows.iter().position(|r| {
                matches!(r, super::activity::ActivityRow::Check { check, .. } if check.state == CheckState::Running)
            })
        });
        ix.is_some()
    });
    let ix = ix.unwrap();
    assert_eq!(
        label_of(cx, p.window, ("check-title", ix)).as_deref(),
        Some("Running tests")
    );
    let sub = label_of(cx, p.window, ("check-sub", ix)).unwrap();
    assert!(sub.starts_with("auth · 0:"), "{sub}");
    let command = label_of(cx, p.window, ("check-command", ix)).unwrap();
    assert!(
        command.starts_with("pnpm run test") && command.contains("auth"),
        "{command}"
    );

    click(cx, p.window, ("check-stop", ix));
    let text = answer.join().unwrap();
    assert!(text.starts_with("Tests stopped"), "{text}");
    wait_until(cx, "the stopped row", |cx| {
        label_of(cx, p.window, ("check-title", ix)).as_deref() == Some("Tests stopped")
    });
    assert!(!has(cx, p.window, ("check-stop", ix)));
}

#[gpui_kit::test]
fn activity_failed_expands_summary_and_opens_log(cx: &mut TestAppContext) {
    let p = thread_page(cx, "exit 0");
    let launches = super::diff_tests::fake_editors(cx, p.window, &p.ws, &[], false);
    let log = p.dir.join("test-1.log");
    std::fs::write(&log, "x\n").unwrap();
    let mut failed = p.check("Tests", CheckState::Failed);
    failed.failures = 2;
    failed.total = 314;
    failed.log_lines = 4812;
    failed.log = Some(log.display().to_string());
    failed.summary = [
        "Tests failed in 41s: 312 passed, 2 failed.",
        "FAIL session.test.ts › refreshes an expired token",
        "Expected 200, received 401 · session.test.ts:88",
        "FAIL login.test.ts › rejects a wrong password",
        "TypeError: reading 'id' · login.ts:42",
        "Full log: .crew-scratch/checks/test-1.log (4,812 lines)",
    ]
    .join("\n");
    p.send(cx, 1, failed);
    let ix = p.row_of(cx, "tests-1");
    assert_eq!(
        label_of(cx, p.window, ("check-title", ix)).as_deref(),
        Some("Tests failed")
    );
    assert_eq!(
        label_of(cx, p.window, ("check-sub", ix)).as_deref(),
        Some("41s · 2 of 314")
    );
    assert!(!has(cx, p.window, ("check-summary", ix)), "closed at first");

    click(cx, p.window, ("check-head", ix));
    let summary = label_of(cx, p.window, ("check-summary", ix)).unwrap();
    assert!(summary.starts_with("FAIL session.test.ts"), "{summary}");
    assert_eq!(summary.lines().count(), 4);
    assert_eq!(
        label_of(cx, p.window, ("check-counts", ix)).as_deref(),
        Some("4,812 lines · agent got 6")
    );
    click(cx, p.window, ("check-open-log", ix));
    let opened = super::diff_tests::wait_for_launches(cx, &launches, 1);
    assert_eq!(opened[0], vec![log.display().to_string()]);
}

#[gpui_kit::test]
fn activity_cached_and_stopped_and_basic_entries(cx: &mut TestAppContext) {
    let p = thread_page(cx, "exit 0");
    let now = crate::ui::common::now_ms();
    let mut lint = p.check("Lint", CheckState::Passed);
    lint.started_at_ms = now - 180_000;
    p.send(cx, 1, lint.clone());
    let mut cached = lint.clone();
    cached.key = "lint-2".into();
    cached.cached = true;
    cached.started_at_ms = now;
    p.send(cx, 2, cached);
    let mut build = p.check("Build", CheckState::Passed);
    build.secs = 72;
    build.warnings = 14;
    p.send(cx, 3, build);
    let mut stopped = p.check("Tests", CheckState::Stopped);
    stopped.timed_out = true;
    stopped.secs = 600;
    p.send(cx, 4, stopped);
    let mut basic = p.check("E2E tests", CheckState::Passed);
    basic.key = "e2e-1".into();
    basic.reading = Reading::Basic;
    basic.secs = 243;
    p.send(cx, 5, basic);
    let mut shell = p.check("Tests", CheckState::Passed);
    shell.key = "shell-t1".into();
    shell.kind = CheckRunKind::Shell;
    shell.command = "pnpm test".into();
    shell.tokens_full = 18_000;
    shell.reminded = true;
    p.send(cx, 6, shell);

    let title = |cx: &mut TestAppContext, key: &str| {
        let ix = p.row_of(cx, key);
        (
            label_of(cx, p.window, ("check-title", ix)).unwrap(),
            label_of(cx, p.window, ("check-sub", ix)).unwrap(),
            label_of(cx, p.window, ("check-note", ix)),
        )
    };
    assert_eq!(
        title(cx, "lint-2"),
        (
            "Lint: same as 3 min ago".into(),
            "nothing changed, not run again".into(),
            None
        )
    );
    assert_eq!(
        title(cx, "build-1"),
        ("Build passed".into(), "1m 12s · 14 warnings".into(), None)
    );
    assert_eq!(
        title(cx, "tests-1"),
        (
            "Tests stopped after 10 min".into(),
            "the agent was told".into(),
            Some("Last lines and the log are kept. Change the limit in Projects › Checks.".into())
        )
    );
    assert_eq!(
        title(cx, "e2e-1"),
        (
            "E2E tests read as Basic".into(),
            "4m 3s · passed".into(),
            Some("Crew didn't recognise the output, so the agent got error lines and the last 40 lines.".into())
        )
    );
    assert_eq!(
        title(cx, "shell-t1"),
        (
            "Ran pnpm test in its shell".into(),
            "full output, ~18k tokens".into(),
            Some("Crew reminded the agent to use run_tests next time.".into())
        )
    );
}

#[gpui_kit::test]
fn message_chips_show_check_results(cx: &mut TestAppContext) {
    let p = thread_page(cx, "exit 0");
    let mut tests = p.check("Tests", CheckState::Running);
    p.send(cx, 1, tests.clone());
    tests.state = CheckState::Failed;
    tests.failures = 2;
    p.send(cx, 2, tests.clone());
    let mut build = p.check("Build", CheckState::Passed);
    build.key = "build-1".into();
    p.send(cx, 3, build);
    let mut lint = p.check("Lint", CheckState::Passed);
    lint.key = "lint-1".into();
    lint.cached = true;
    p.send(cx, 4, lint);
    let mut shell = p.check("Tests", CheckState::Passed);
    shell.key = "shell-x".into();
    shell.kind = CheckRunKind::Shell;
    p.send(cx, 5, shell);

    let chip = |cx: &mut TestAppContext, i: usize| {
        label_of(cx, p.window, format!("check-chip-{}-{i}", p.run))
    };
    wait_until(cx, "the chips", |cx| chip(cx, 0).is_some());
    assert_eq!(
        chip(cx, 0).as_deref(),
        Some("Tests: 2 failed, show in Activity")
    );
    assert_eq!(
        chip(cx, 1).as_deref(),
        Some("Build passed, show in Activity")
    );
    assert_eq!(
        chip(cx, 2).as_deref(),
        Some("Lint passed, show in Activity")
    );
    assert_eq!(chip(cx, 3), None, "a shell run gets no chip");

    for i in 0..60 {
        let mut other = p.check("Build", CheckState::Passed);
        other.key = format!("build-{}", i + 2);
        p.send(cx, 6 + i, other);
    }
    tests.key = "tests-2".into();
    tests.state = CheckState::Passed;
    tests.failures = 0;
    p.send(cx, 70, tests);
    wait_until(cx, "the later pass", |cx| {
        chip(cx, 0).as_deref() == Some("Tests passed, show in Activity")
    });
    assert_eq!(chip(cx, 3), None, "still one tag per check");

    let shown = |cx: &mut TestAppContext, key: &str| {
        let ix = p.row_of(cx, key);
        has(cx, p.window, ("check-title", ix))
    };
    p.ws.update(cx, |ws, cx| {
        ws.inspector_open = Some(false);
        ws.inspector.list.scroll_to(gpui_kit::ListOffset::default());
        cx.notify();
    });
    wait_until(cx, "Activity shut", |cx| {
        !has(cx, p.window, "inspector-tab-activity")
    });
    click(cx, p.window, format!("check-chip-{}-0", p.run));
    wait_until(cx, "the tests' row", |cx| shown(cx, "tests-2"));

    p.ws.update(cx, |ws, cx| {
        ws.inspector.list.scroll_to(gpui_kit::ListOffset::default());
        cx.notify();
    });
    wait_until(cx, "the top", |cx| !shown(cx, "tests-2"));
    press(cx, p.window, "enter");
    wait_until(cx, "the row again", |cx| shown(cx, "tests-2"));
}

fn open_agent(
    cx: &mut TestAppContext,
    runtime: crew_core::agent::Runtime,
) -> (
    World,
    AnyWindowHandle,
    crew_core::ids::AgentId,
    tempfile::TempDir,
    Daemon,
    tempfile::TempDir,
) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            claude_bin: Some(crate::test_support::fake_claude(tmp.path(), "exit 0")),
            ..Default::default()
        },
    );
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let agent: crew_core::ids::AgentId = w.ask(Request::CreateAgent {
        spec: crew_core::agent::AgentSpec {
            runtime,
            ..super::thread_tests::agent("Engineer", "Builds")
        },
    });
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the agent", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agent(agent).is_some())
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    click(cx, window, format!("settings-agent-{agent}"));
    wait_until(cx, "the checks section", |cx| {
        has(cx, window, "agent-checks-on")
    });
    (w, window, agent, tmp, daemon, home)
}

fn agent_checks(w: &World, agent: crew_core::ids::AgentId) -> crew_core::checks::AgentChecks {
    w.ask(Request::AgentChecks { agent })
}

#[gpui_kit::test]
fn agent_editor_checks_toggle_and_shell_choice(cx: &mut TestAppContext) {
    use crew_core::checks::ShellChecks;
    let (w, window, agent, _tmp, _daemon, _home) =
        open_agent(cx, crew_core::agent::Runtime::ClaudeCode);
    assert!(shows(cx, window, "Let this agent use the project's checks"));
    assert_eq!(
        label_of(cx, window, "agent-shell-remind").as_deref(),
        Some("Remind it to use the check (selected)")
    );
    assert!(!has(cx, window, "agent-shell-codex"));
    click(cx, window, "agent-checks-on");
    wait_until(cx, "checks off", |_| !agent_checks(&w, agent).on);
    click(cx, window, "agent-shell-block");
    wait_until(cx, "block saved", |_| {
        agent_checks(&w, agent).shell == ShellChecks::Block
    });
    assert_eq!(
        label_of(cx, window, "agent-shell-block").as_deref(),
        Some("Block it (selected)")
    );
    assert_eq!(
        label_of(cx, window, "agent-shell-help").as_deref(),
        Some(
            "A reminder costs nothing if the agent listens. Block refuses each check's command and its short form, like pnpm run test and pnpm test. Other commands still run."
        )
    );

    let (_w, window, _agent, _tmp2, _daemon2, _home2) =
        open_agent(cx, crew_core::agent::Runtime::Codex);
    assert!(shows(
        cx,
        window,
        "Codex can't block shell commands, so Crew reminds instead."
    ));
}

#[gpui_kit::test]
fn agent_editor_screenshot_size(cx: &mut TestAppContext) {
    let (w, window, agent, _tmp, _daemon, _home) =
        open_agent(cx, crew_core::agent::Runtime::ClaudeCode);
    assert_eq!(
        label_of(cx, window, "agent-shot-1280").as_deref(),
        Some("1280 px (selected)")
    );
    assert_eq!(
        label_of(cx, window, "agent-shot-after").as_deref(),
        Some("After 1280×800 JPEG · 180 KB ~1,370 tokens · cropped: often under 500")
    );
    assert!(shows(
        cx,
        window,
        super::settings::agent_checks::UPLOADS_KEPT
    ));
    click(cx, window, "agent-shot-0");
    wait_until(cx, "full size saved", |_| {
        agent_checks(&w, agent).screenshot_px == 0
    });
    click(cx, window, "agent-shot-crop");
    wait_until(cx, "crop off", |_| !agent_checks(&w, agent).crop);
    click(cx, window, "agent-shot-jpeg");
    wait_until(cx, "png", |_| !agent_checks(&w, agent).jpeg);
    wait_until(cx, "the after line", |cx| {
        label_of(cx, window, "agent-shot-after").as_deref()
            == Some("After 2880×1800 PNG · 2.1 MB ~2,050 tokens")
    });
}

#[gpui_kit::test]
fn a_basic_check_keeps_its_badge_small_and_its_note_lined_up(cx: &mut TestAppContext) {
    let p = open(
        cx,
        &[("package.json", r#"{"scripts":{"build":"node build.js"}}"#)],
        false,
    );
    assert_eq!(
        label_of(cx, p.window, "check-reading-build").as_deref(),
        Some("Basic")
    );
    let badge = bounds_of(cx, p.window, "check-reading-build").unwrap();
    assert!(badge.size.width.as_f32() < 60., "{:?}", badge.size.width);
    let row = bounds_of(cx, p.window, "check-row-build").unwrap();
    let note = bounds_of(cx, p.window, "check-basic-build").unwrap();
    assert!(
        (note.left() - row.left()).as_f32().abs() < 0.5,
        "{note:?} {row:?}"
    );
}
