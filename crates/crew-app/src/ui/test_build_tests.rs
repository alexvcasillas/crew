use std::path::PathBuf;

use crew_proto::{Request, TestBuildState};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::dialogs::{COMMAND_NOTE, build_label};
use super::diff_tests::repo_with_readme;
use super::palette::DEBOUNCE;
use super::pr_tests::git;
use super::test_build::NOTHING_BUILT;
use super::test_ui::{
    changes_within, click, description_of, has, label_of, open, press, renders, shows,
    shows_within, type_text, wait_until,
};
use super::thread_tests::{World, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, fake_gh, short_home};

struct Setup {
    tmp: tempfile::TempDir,
    home: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    other: PathBuf,
}

/// crewd with a fake `gh`, and a repo `demo` whose `origin` takes pull requests from a clone.
fn setup() -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("demo");
    repo_with_readme(&root);
    git(
        tmp.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    let origin = tmp.path().join("origin.git");
    git(
        &root,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&root, &["push", "-q", "-u", "origin", "main"]);
    git(
        tmp.path(),
        &["clone", "-q", origin.to_str().unwrap(), "other"],
    );
    let home = short_home();
    let daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            claude_bin: Some(fake_claude(tmp.path(), "exit 0")),
            gh_bin: Some(fake_gh(tmp.path())),
            ..Default::default()
        },
    );
    let w = world(home.path(), &root, &["Forge"]);
    let other = tmp.path().join("other");
    Setup {
        tmp,
        home,
        _daemon: daemon,
        w,
        other,
    }
}

impl Setup {
    /// Opens pull request `number` off main, writing `file`.
    fn open_pr(&self, number: u64, file: &str, content: &str) {
        let o = &self.other;
        git(o, &["checkout", "-q", "--detach", "origin/main"]);
        std::fs::write(o.join(file), content).unwrap();
        git(o, &["add", "-A"]);
        git(o, &["commit", "-q", "-m", &format!("pr {number}")]);
        git(
            o,
            &[
                "push",
                "-q",
                "origin",
                &format!("HEAD:refs/pull/{number}/head"),
            ],
        );
    }

    /// What `gh pr list` answers.
    fn list(&self, json: &str) {
        std::fs::write(self.tmp.path().join("state/demo__.json"), json).unwrap();
    }

    /// A program left open in the build's folder, as a terminal opened there would be.
    fn open_program_in_folder(&self) {
        let started = std::process::Command::new("sh")
            .args(["-c", "sleep 600 > /dev/null 2>&1 &"])
            .current_dir(self.folder())
            .status()
            .unwrap();
        assert!(started.success());
    }

    fn folder(&self) -> PathBuf {
        self.home.path().join("test-builds/demo")
    }
}

fn open_dialog(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    s: &Setup,
) {
    let project = s.w.project;
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_project_page(project, false, window, cx)
        });
    })
    .unwrap();
    wait_until(cx, "the project page", |cx| {
        has(cx, window, "overview-try-prs")
    });
    click(cx, window, "overview-try-prs");
    wait_until(cx, "the open PRs", |cx| {
        ws.read_with(cx, |ws, _| ws.try_prs().is_some_and(|f| f.prs.is_some()))
    });
}

fn order(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Vec<(u64, bool)> {
    ws.read_with(cx, |ws, _| {
        ws.try_prs()
            .and_then(|f| f.prs.as_ref())
            .map(|prs| prs.iter().map(|(pr, on)| (pr.number, *on)).collect())
            .unwrap_or_default()
    })
}

fn build_state(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    s: &Setup,
) -> Option<TestBuildState> {
    let project = s.w.project;
    ws.read_with(cx, |ws, _| ws.state().test_build(project).map(|b| b.state))
}

fn wait_label(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str, want: &str) {
    wait_until(cx, want, |cx| {
        label_of(cx, window, id.to_string()).as_deref() == Some(want)
    });
}

#[gpui_kit::test]
fn the_dialog_leaves_drafts_and_failed_checks_out_and_keeps_the_command(cx: &mut TestAppContext) {
    let s = setup();
    s.open_pr(46, "x.txt", "x\n");
    s.list(
        r#"[{"number":46,"title":"Add x","statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}],"reviewDecision":"APPROVED"},
            {"number":47,"title":"Half done","isDraft":true},
            {"number":48,"title":"Breaks CI","statusCheckRollup":[{"status":"COMPLETED","conclusion":"FAILURE"}]},
            {"number":49,"title":"Outside help","isCrossRepository":true}]"#,
    );
    let _: serde_json::Value = s.w.ask(Request::StartTestBuild {
        project: s.w.project,
        prs: vec![46],
        command: "echo built".into(),
    });
    let (window, ws) = open(cx, s.home.path());

    open_dialog(cx, window, &ws, &s);

    assert_eq!(
        order(cx, &ws),
        [(46, true), (47, false), (48, false), (49, false)]
    );
    assert_eq!(
        label_of(cx, window, "try-pr-49").as_deref(),
        Some("#49 Outside help · From a fork")
    );
    assert_eq!(
        description_of(cx, window, "try-pr-fork-49").as_deref(),
        Some(super::dialogs::FORK_NOTE)
    );
    assert_eq!(
        label_of(cx, window, "try-pr-46").as_deref(),
        Some("#46 Add x · CI passed · Approved")
    );
    assert_eq!(
        label_of(cx, window, "try-pr-47").as_deref(),
        Some("#47 Half done · Draft")
    );
    assert_eq!(
        label_of(cx, window, "try-prs-command").as_deref(),
        Some("echo built")
    );
    assert!(shows(cx, window, COMMAND_NOTE));
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some(build_label(1).as_str())
    );

    click(cx, window, "try-pr-check-48");
    click(cx, window, "try-pr-up-48");
    assert_eq!(
        order(cx, &ws),
        [(46, true), (48, true), (47, false), (49, false)]
    );
    wait_label(cx, window, "dialog-confirm", "Build 2 PRs");

    click(cx, window, "try-pr-check-46");
    click(cx, window, "try-pr-check-48");
    wait_label(cx, window, "dialog-confirm", "Build 0 PRs");
    click(cx, window, "dialog-confirm");
    cx.run_until_parked();
    assert!(
        ws.read_with(cx, |ws, _| ws.try_prs().is_some()),
        "nothing picked: the dialog stays"
    );
}

#[gpui_kit::test]
fn a_build_shows_its_steps_and_output_and_stops(cx: &mut TestAppContext) {
    let s = setup();
    s.open_pr(46, "x.txt", "x\n");
    s.open_pr(47, "y.txt", "y\n");
    s.list(r#"[{"number":46,"title":"Add x"},{"number":47,"title":"Add y"}]"#);
    let main = git(&s.other, &["rev-parse", "origin/main"]);
    let (window, ws) = open(cx, s.home.path());
    open_dialog(cx, window, &ws, &s);
    let command = "echo built; sleep 600";
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            let input = ws.try_prs().unwrap().command.clone();
            input.update(cx, |i, cx| i.set_value(command, window, cx));
        });
    })
    .unwrap();
    wait_label(cx, window, "dialog-confirm", "Build 2 PRs");

    click(cx, window, "dialog-confirm");

    wait_label(cx, window, "test-build-title", "2 PRs on main · #46 · #47");
    wait_until(cx, "the output", |cx| {
        label_of(cx, window, "test-build-output").as_deref() == Some("built")
    });
    let step = |cx: &mut TestAppContext, i: usize| {
        let label = label_of(cx, window, format!("test-step-{i}")).unwrap_or_default();
        label
            .rsplit_once(' ')
            .map(|(head, _)| head.to_string())
            .unwrap_or(label)
    };
    assert_eq!(step(cx, 0), format!("✓ Checked out main at {}", &main[..7]));
    assert_eq!(step(cx, 1), "✓ Merged #46 (Add x)");
    assert_eq!(step(cx, 2), "✓ Merged #47 (Add y)");
    assert_eq!(step(cx, 3), format!("… Running `{command}`"));
    assert!(
        label_of(cx, window, "status-test-build")
            .is_some_and(|l| l.starts_with("Test build running · #46 #47 · ")),
        "the status bar says it runs"
    );
    assert!(s.folder().join("y.txt").exists());

    click(cx, window, "test-build-stop");

    wait_label(
        cx,
        window,
        "test-build-state",
        "Stopped. The folder is gone.",
    );
    assert!(!s.folder().exists());
    assert!(!has(cx, window, "status-test-build"));
    assert_eq!(build_state(cx, &ws, &s), Some(TestBuildState::Stopped));
}

#[gpui_kit::test]
fn a_clash_offers_to_ask_forge_or_try_without(cx: &mut TestAppContext) {
    let s = setup();
    s.open_pr(46, "README.md", "ours\n");
    s.open_pr(47, "README.md", "theirs\n");
    s.list(r#"[{"number":46,"title":"Ours"},{"number":47,"title":"Theirs"}]"#);
    let (window, ws) = open(cx, s.home.path());
    let _: serde_json::Value = s.w.ask(Request::StartTestBuild {
        project: s.w.project,
        prs: vec![46, 47],
        command: "echo built".into(),
    });
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();

    wait_label(
        cx,
        window,
        "test-build-clash",
        "Couldn't merge #47: it clashes with #46",
    );
    assert_eq!(
        label_of(cx, window, "test-build-clash-files").as_deref(),
        Some("README.md")
    );
    assert!(shows(cx, window, NOTHING_BUILT));
    assert!(shows(cx, window, "Ask Forge to rebase #47 on #46"));
    assert!(!s.folder().exists());

    click(cx, window, "test-build-rebase");
    let mut asked = None;
    wait_until(cx, "Forge asked in a new thread", |cx| {
        asked = ws.read_with(cx, |ws, _| {
            let thread = ws.nav.thread?;
            let state = ws.state();
            let title = state.thread(thread)?.title.clone();
            let said = state.messages(thread).first()?.body.clone();
            Some((title, said))
        });
        asked.is_some()
    });
    let (title, said) = asked.unwrap();
    assert_eq!(title, "Rebase #47");
    assert!(
        said.starts_with("@Forge please rebase #47 on #46"),
        "{said}"
    );

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();
    wait_until(cx, "the clash again", |cx| {
        has(cx, window, "test-build-without")
    });
    click(cx, window, "test-build-without");

    wait_label(cx, window, "test-build-title", "1 PR on main · #46");
    wait_until(cx, "the build to pass", |cx| {
        build_state(cx, &ws, &s) == Some(TestBuildState::Passed)
    });
    assert!(s.folder().join("README.md").exists());
}

fn palette_try_prs(cx: &mut TestAppContext, window: AnyWindowHandle) {
    press(cx, window, "cmd-k");
    wait_until(cx, "the palette", |cx| has(cx, window, "palette"));
    type_text(cx, window, "Try PRs");
    cx.executor()
        .advance_clock(DEBOUNCE + std::time::Duration::from_millis(30));
    wait_until(cx, "the command", |cx| {
        shows_within(cx, window, "palette", "Try PRs together…")
    });
    press(cx, window, "enter");
}

#[gpui_kit::test]
fn the_palette_opens_the_dialog_for_the_only_project(cx: &mut TestAppContext) {
    let s = setup();
    s.list(r#"[{"number":46,"title":"Add x"}]"#);
    let (window, ws) = open(cx, s.home.path());
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();

    palette_try_prs(cx, window);

    wait_until(cx, "the dialog", |cx| {
        ws.read_with(cx, |ws, _| ws.try_prs().is_some_and(|f| f.prs.is_some()))
    });
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.try_prs().and_then(|f| f.project)),
        Some(s.w.project)
    );
    assert_eq!(order(cx, &ws), [(46, true)]);
}

#[gpui_kit::test]
fn with_several_projects_the_dialog_asks_which(cx: &mut TestAppContext) {
    let s = setup();
    s.list(r#"[{"number":46,"title":"Add x"}]"#);
    let second = s.tmp.path().join("second");
    repo_with_readme(&second);
    let other: crew_core::ids::ProjectId = s.w.ask(Request::CreateProject {
        name: "second".into(),
        root: second.to_string_lossy().into_owned(),
        main_branch: "main".into(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    });
    let (window, ws) = open(cx, s.home.path());
    wait_until(cx, "both projects", |cx| {
        ws.read_with(cx, |ws, _| ws.state().project(other).is_some())
    });
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();

    palette_try_prs(cx, window);

    wait_until(cx, "the question", |cx| has(cx, window, "try-prs-which"));
    assert!(order(cx, &ws).is_empty());
    click(cx, window, format!("try-prs-project-{}", s.w.project));
    wait_until(cx, "the open PRs", |cx| order(cx, &ws) == [(46, true)]);
}

#[gpui_kit::test]
fn running_now_counts_a_test_build(cx: &mut TestAppContext) {
    let s = setup();
    s.open_pr(46, "x.txt", "x\n");
    let (window, ws) = open(cx, s.home.path());
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();
    wait_label(cx, window, "running-summary", "Nothing is running.");

    let _: serde_json::Value = s.w.ask(Request::StartTestBuild {
        project: s.w.project,
        prs: vec![46],
        command: "sleep 600".into(),
    });

    wait_label(cx, window, "running-summary", "1 test build running.");
    wait_label(cx, window, "title-running", "1 test build running");
    let _: serde_json::Value = s.w.ask(Request::StopTestBuild {
        project: s.w.project,
    });
    wait_label(cx, window, "running-summary", "Nothing is running.");
    wait_label(cx, window, "title-running", "Nothing running");
}

#[gpui_kit::test]
fn the_disk_page_deletes_a_finished_test_build(cx: &mut TestAppContext) {
    let s = setup();
    s.open_pr(46, "x.txt", "x\n");
    let (window, ws) = open(cx, s.home.path());
    let _: serde_json::Value = s.w.ask(Request::StartTestBuild {
        project: s.w.project,
        prs: vec![46],
        command: "echo ok".into(),
    });
    wait_until(cx, "the build to pass", |cx| {
        build_state(cx, &ws, &s) == Some(TestBuildState::Passed)
    });

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-disk");
    wait_until(cx, "the folders measured", |cx| {
        has(cx, window, "disk-row-test-builds/demo")
    });
    let row = label_of(cx, window, "disk-row-test-builds/demo").unwrap();
    assert!(row.starts_with("Test build · #46, demo, Active, "), "{row}");
    s.open_program_in_folder();
    click(cx, window, "disk-delete-test-builds/demo");
    wait_until(cx, "the dialog", |cx| {
        has(cx, window, "delete-folder-dialog")
    });
    click(cx, window, "dialog-confirm");

    wait_until(cx, "the test build gone", |cx| {
        !s.folder().exists() && build_state(cx, &ws, &s).is_none()
    });
    wait_until(cx, "the notice", |cx| {
        ws.read_with(cx, |ws, _| ws.last_notice.clone()).as_deref() == Some(CLOSED_ONE)
    });
}

const CLOSED_ONE: &str = "Closed 1 program that was still open in the folder.";

#[gpui_kit::test]
fn removing_a_passed_build_says_it_closed_programs_open_in_its_folder(cx: &mut TestAppContext) {
    let s = setup();
    s.open_pr(46, "x.txt", "x\n");
    let (window, ws) = open(cx, s.home.path());
    let _: serde_json::Value = s.w.ask(Request::StartTestBuild {
        project: s.w.project,
        prs: vec![46],
        command: "echo ok".into(),
    });
    wait_until(cx, "the build to pass", |cx| {
        build_state(cx, &ws, &s) == Some(TestBuildState::Passed)
    });
    s.open_program_in_folder();
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();
    wait_label(cx, window, "test-build-stop", "Remove");

    click(cx, window, "test-build-stop");

    wait_until(cx, "the notice", |cx| {
        ws.read_with(cx, |ws, _| ws.last_notice.clone()).as_deref() == Some(CLOSED_ONE)
    });
    assert!(!s.folder().exists());
}

#[gpui_kit::test]
fn a_running_builds_times_move_on_with_no_agent_working(cx: &mut TestAppContext) {
    use super::common::test_motion::PHASES;
    let s = setup();
    s.open_pr(46, "x.txt", "x\n");
    let (window, ws) = open(cx, s.home.path());
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();
    let _: serde_json::Value = s.w.ask(Request::StartTestBuild {
        project: s.w.project,
        prs: vec![46],
        command: "echo built; sleep 600".into(),
    });
    wait_until(cx, "the output", |cx| {
        label_of(cx, window, "test-build-output").as_deref() == Some("built")
    });

    let tenths = |cx: &mut TestAppContext| {
        PHASES.with(|p| p.borrow_mut().clear());
        std::thread::sleep(std::time::Duration::from_millis(150));
        cx.update_window(window, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        PHASES.with(|p| p.borrow().get("test-step-time-2").copied())
    };
    let _ = label_of(cx, window, "test-builds");
    let before = tenths(cx).expect("the step's time is drawn with the spinners");
    let drawn = renders(&ws);
    assert!(tenths(cx).is_some_and(|t| t > before), "tenths move");
    assert_eq!(renders(&ws), drawn, "without drawing the window");
    cx.update(|cx| cx.set_reduce_motion(true));
    let _ = label_of(cx, window, "test-builds");
    assert_eq!(tenths(cx), None, "still, with reduce motion");
    cx.update(|cx| cx.set_reduce_motion(false));

    assert!(changes_within(cx, window, "test-step-2", 1_000), "a second");
    assert!(
        changes_within(cx, window, "test-step-2", 60_000),
        "a minute"
    );
    assert!(changes_within(cx, window, "test-step-2", 1_000), "and on");
    assert!(changes_within(cx, window, "status-test-build", 60_000));

    let _: serde_json::Value = s.w.ask(Request::StopTestBuild {
        project: s.w.project,
    });
    wait_until(cx, "it to stop", |cx| !has(cx, window, "status-test-build"));
}
