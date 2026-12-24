use std::path::{Path, PathBuf};

use crew_core::agent::PermissionMode;
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ThreadId};
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext};

use super::diff_tests::repo_with_readme;
use super::inspector_tests::run_of;
use super::test_ui::{
    changes_within, click, description_of, has, label_of, open, open_channel, press, shows,
    type_text, wait_until,
};
use super::thread_tests::{World, agent, ask, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, fake_gh, fixture, short_home};

/// crewd with a fake `gh`, and a repo `demo` with an `origin`. Forge
/// edits a file there when asked.
pub(super) struct Setup {
    pub(super) tmp: tempfile::TempDir,
    pub(super) home: tempfile::TempDir,
    _daemon: Daemon,
    pub(super) w: World,
    pub(super) forge: AgentId,
}

pub(super) fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

pub(super) fn setup() -> Setup {
    setup_with(true)
}

pub(super) fn setup_with(gh: bool) -> Setup {
    setup_full(gh, false)
}

/// The commit message, title and description a cheap-model run answers. In [`Setup::tmp`], the commit message
/// waits for `go` while `hold` is there; the PR for `pr-go` while `pr-hold` is.
pub(super) const SUGGESTED: &str = "feat(app): keep the email on login\n\nThe form dropped it.";
pub(super) const SUGGESTED_PR: &str =
    "fix(app): keep the email on login\n\nThe form dropped it on submit.";

pub(super) fn setup_suggesting() -> Setup {
    setup_full(true, true)
}

fn setup_full(gh: bool, suggest: bool) -> Setup {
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
    let answer = |text: &str| {
        serde_json::json!({"type": "result", "is_error": false, "result": text}).to_string()
    };
    let d = tmp.path().display();
    let cheap = match suggest {
        false => String::new(),
        true => format!(
            "case \"$*\" in\n\
             *'Write a git commit message'*)\n\
               if [ -f '{d}/hold' ]; then while [ ! -f '{d}/go' ]; do sleep 0.02; done; fi\n\
               printf '%s\\n' '{}'; exit 0;;\n\
             *'Write the title and description of a pull request'*)\n\
               if [ -f '{d}/pr-hold' ]; then while [ ! -f '{d}/pr-go' ]; do sleep 0.02; done; fi\n\
               printf '%s\\n' '{}'; exit 0;;\n\
             *'Write a short title'*) exit 1;;\n\
             esac\n",
            answer(SUGGESTED),
            answer(SUGGESTED_PR),
        ),
    };
    let claude = fake_claude(
        tmp.path(),
        &format!(
            "{cheap}while [ -f '{d}/run-hold' ]; do sleep 0.02; done\n\
             printf 'hello\\nthere\\n' > README.md\ncat '{}'",
            fixture("edit_and_test.jsonl").display()
        ),
    );
    let gh = if gh {
        fake_gh(tmp.path())
    } else {
        PathBuf::from("/nonexistent/gh")
    };
    let home = short_home();
    let daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: !suggest,
            claude_bin: Some(claude),
            gh_bin: Some(gh),
            ..Default::default()
        },
    );
    let w = world(home.path(), &root, &[]);
    let forge: AgentId = ask(
        &w.client,
        Request::CreateAgent {
            spec: crew_core::agent::AgentSpec {
                permission_mode: PermissionMode::EditFiles,
                ..agent("Forge", "Builds")
            },
        },
    );
    Setup {
        tmp,
        home,
        _daemon: daemon,
        w,
        forge,
    }
}

impl Setup {
    /// Forge edits a file in the thread's worktree; returns its branch.
    pub(super) fn work(&self, cx: &mut TestAppContext, ws: &Entity<Workspace>) -> String {
        self.w.post("@Forge fix it");
        run_of(cx, ws, self.w.thread, self.forge, RunStatus::Done);
        let thread = self.w.thread;
        let mut branch = None;
        wait_until(cx, "the thread's worktree", |cx| {
            branch = ws.read_with(cx, |ws, _| {
                let wt = ws.state().thread(thread)?.worktree.as_ref()?;
                Some((wt.path.clone(), wt.branch.clone()))
            });
            branch.is_some()
        });
        branch.unwrap().1
    }

    pub(super) fn worktree(&self, cx: &mut TestAppContext, ws: &Entity<Workspace>) -> PathBuf {
        let thread = self.w.thread;
        ws.read_with(cx, |ws, _| {
            let wt = ws.state().thread(thread)?.worktree.as_ref()?;
            Some(wt.path.clone())
        })
        .expect("the thread's worktree")
    }

    /// Commits what Forge did and pushes the branch; returns its head.
    pub(super) fn push(&self, cx: &mut TestAppContext, ws: &Entity<Workspace>) -> String {
        let dir = self.worktree(cx, ws);
        let branch = git(&dir, &["branch", "--show-current"]);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "fix the login"]);
        git(&dir, &["push", "-q", "-u", "origin", &branch]);
        git(&dir, &["rev-parse", "HEAD"])
    }

    pub(super) fn set_pr(&self, branch: &str, number: u64, state: &str, base: &str, sha: &str) {
        let dir = self.tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let key = format!("demo__{}", branch.replace('/', "_"));
        let json = format!(
            r#"[{{"number":{number},"url":"https://github.com/demo/demo/pull/{number}","state":"{state}","baseRefName":"{base}","title":"Fix the login","headRefOid":"{sha}"}}]"#
        );
        std::fs::write(dir.join(format!("{key}.json")), json).unwrap();
    }

    pub(super) fn review(
        &self,
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        ws: &Entity<Workspace>,
    ) {
        let run = run_of(cx, ws, self.w.thread, self.forge, RunStatus::Done).id;
        wait_until(cx, "the thread's changes", |cx| {
            ws.read_with(cx, |ws, _| ws.thread_change_count() == Some(1))
        });
        click(cx, window, format!("review-{run}"));
        wait_until(cx, "the review", |cx| shows(cx, window, "Forge's changes"));
    }

    pub(super) fn check(&self) {
        let _: serde_json::Value = self.w.ask(Request::CheckPrs);
    }
}

pub(super) fn reactivate(cx: &mut TestAppContext, window: AnyWindowHandle, ws: &Entity<Workspace>) {
    // As if the last look was long ago.
    ws.update(cx, |ws, _| ws.forget_pr_check());
    VisualTestContext::from_window(window, cx).deactivate_window();
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
}

pub(super) fn card_pr(thread: ThreadId) -> String {
    format!("thread-pr-{thread}")
}

#[gpui_kit::test]
fn a_thread_shows_its_pr(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open(cx, s.home.path());
    open_channel(cx, window, s.w.channel);
    let branch = s.work(cx, &ws);
    let head = s.push(cx, &ws);
    s.set_pr(&branch, 42, "OPEN", "development", &head);
    s.check();

    let chip = card_pr(s.w.thread);
    wait_until(cx, "the card's PR", |cx| has(cx, window, chip.clone()));
    assert_eq!(
        label_of(cx, window, chip.clone()).as_deref(),
        Some("#42 → development")
    );
    assert_eq!(
        description_of(cx, window, chip.clone()).as_deref(),
        Some("open")
    );

    click(cx, window, format!("thread-{}", s.w.thread));
    wait_until(cx, "the thread", |cx| has(cx, window, "thread-view"));
    assert_eq!(
        label_of(cx, window, "thread-header-pr").as_deref(),
        Some("#42 → development")
    );
    assert_eq!(
        description_of(cx, window, "thread-header-pr").as_deref(),
        Some("open")
    );

    s.set_pr(&branch, 42, "MERGED", "development", &head);
    reactivate(cx, window, &ws);
    wait_until(cx, "the merge", |cx| {
        description_of(cx, window, "thread-header-pr").as_deref() == Some("merged")
    });
}

#[gpui_kit::test]
fn no_pr_no_chip(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open(cx, s.home.path());
    open_channel(cx, window, s.w.channel);
    s.work(cx, &ws);
    s.check();
    let card = format!("thread-{}", s.w.thread);
    wait_until(cx, "the card", |cx| has(cx, window, card.clone()));
    assert!(!has(cx, window, card_pr(s.w.thread)));
    click(cx, window, card);
    wait_until(cx, "the thread", |cx| has(cx, window, "thread-view"));
    assert!(!has(cx, window, "thread-header-pr"));
}

#[gpui_kit::test]
fn the_popover_names_the_pr(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open(cx, s.home.path());
    open_channel(cx, window, s.w.channel);
    let branch = s.work(cx, &ws);
    let head = s.push(cx, &ws);
    s.set_pr(&branch, 42, "OPEN", "development", &head);
    s.check();
    wait_until(cx, "the card's PR", |cx| {
        has(cx, window, card_pr(s.w.thread))
    });

    click(cx, window, "sidebar-switch");
    let row = format!("thread-row-{}", s.w.thread);
    wait_until(cx, "the thread's row", |cx| has(cx, window, row.clone()));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.hover(row.clone(), cx);
    })
    .unwrap();
    wait_until(cx, "the popover", |cx| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        has(cx, window, "thread-popover")
    });
    assert_eq!(
        label_of(cx, window, "thread-popover-pr").as_deref(),
        Some("#42 → development")
    );
    assert_eq!(
        description_of(cx, window, "thread-popover-pr").as_deref(),
        Some("open")
    );
}

pub(super) fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str, text: &str) {
    click(cx, window, id.to_string());
    press(cx, window, "cmd-a backspace");
    type_text(cx, window, text);
}

#[gpui_kit::test]
fn open_pr_from_review(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    wait_until(cx, "Open PR", |cx| has(cx, window, "review-open-pr"));
    assert!(!has(cx, window, "review-pr-hint"));

    click(cx, window, "review-open-pr");
    wait_until(cx, "the dialog", |cx| has(cx, window, "open-pr-dialog"));
    assert_eq!(
        label_of(cx, window, "open-pr-title").as_deref(),
        Some("fix the login")
    );
    assert_eq!(
        label_of(cx, window, "open-pr-base").as_deref(),
        Some("main")
    );
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Open PR")
    );

    // An empty target is caught before crewd is asked.
    retype(cx, window, "open-pr-base", " ");
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the error", |cx| {
        label_of(cx, window, "dialog-error").as_deref() == Some("Name the branch to merge into.")
    });

    retype(cx, window, "open-pr-base", "development");
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "open-pr-dialog")
    });
    wait_until(cx, "Open PR to go", |cx| !has(cx, window, "review-open-pr"));
    let thread = s.w.thread;
    let prs = ws.read_with(cx, |ws, _| ws.state().thread_prs(thread).to_vec());
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0].title, "fix the login");

    click(cx, window, "review-back");
    wait_until(cx, "the thread", |cx| has(cx, window, "thread-header-pr"));
    assert_eq!(
        label_of(cx, window, "thread-header-pr").as_deref(),
        Some("#1 → development")
    );
}

#[gpui_kit::test]
fn open_pr_shows_what_failed(cx: &mut TestAppContext) {
    let s = setup();
    std::fs::write(s.tmp.path().join("state/fail"), "boom\n").unwrap();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    wait_until(cx, "Open PR", |cx| has(cx, window, "review-open-pr"));
    click(cx, window, "review-open-pr");
    wait_until(cx, "the dialog", |cx| has(cx, window, "open-pr-dialog"));
    click(cx, window, "dialog-confirm");
    wait_until(cx, "what failed", |cx| {
        label_of(cx, window, "dialog-error").is_some_and(|e| e.contains("boom"))
    });
    assert!(has(cx, window, "open-pr-dialog"), "the dialog stays");
    assert!(has(cx, window, "review-open-pr"));
}

#[gpui_kit::test]
fn without_gh_there_is_a_hint(cx: &mut TestAppContext) {
    let s = setup_with(false);
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    wait_until(cx, "the hint", |cx| has(cx, window, "review-pr-hint"));
    assert_eq!(
        label_of(cx, window, "review-pr-hint").as_deref(),
        Some("Install GitHub's gh to open PRs here")
    );
    assert!(!has(cx, window, "review-open-pr"));
}

const REMOVED: &str = "PR #42 merged into development · worktree and branch removed";

/// Forge's work is pushed and its pull request #42 into `development` is
/// seen open. Returns the branch, its head and the worktree's folder.
pub(super) fn open_pr_42(
    s: &Setup,
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
) -> (String, String, PathBuf) {
    let branch = s.work(cx, ws);
    let head = s.push(cx, ws);
    s.set_pr(&branch, 42, "OPEN", "development", &head);
    s.check();
    wait_until(cx, "the PR", |cx| has(cx, window, "thread-header-pr"));
    (branch, head, s.worktree(cx, ws))
}

fn cleaned_up(cx: &mut TestAppContext) -> (Setup, AnyWindowHandle, Entity<Workspace>) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let (branch, head, dir) = open_pr_42(&s, cx, window, &ws);
    s.set_pr(&branch, 42, "MERGED", "development", &head);
    reactivate(cx, window, &ws);
    wait_until(cx, "the cleanup", |cx| {
        !dir.exists() && shows(cx, window, REMOVED)
    });
    (s, window, ws)
}

#[gpui_kit::test]
fn a_merged_pr_cleans_up_and_settles(cx: &mut TestAppContext) {
    let (s, window, _ws) = cleaned_up(cx);
    assert!(!has(cx, window, "thread-clean-up"));
    assert_eq!(
        description_of(cx, window, "thread-header-pr").as_deref(),
        Some("merged")
    );
    click(cx, window, "sidebar-switch");
    wait_until(cx, "the thread in Settled", |cx| {
        label_of(cx, window, "threads-settled").as_deref() == Some("Settled · 1")
    });
    // Kept for the next launch, so it isn't settled a second time.
    let thread = s.w.thread;
    wait_until(cx, "the cleanup saved", |_| {
        crate::seen::Seen::load(s.home.path())
            .cleaned
            .contains_key(&thread)
    });
}

#[gpui_kit::test]
fn unsettling_after_a_cleanup_sticks(cx: &mut TestAppContext) {
    let (s, window, ws) = cleaned_up(cx);
    click(cx, window, "sidebar-switch");
    wait_until(cx, "the thread in Settled", |cx| {
        has(cx, window, "threads-settled")
    });
    let thread = s.w.thread;
    ws.update(cx, |ws, cx| ws.settle_thread(thread, false, cx));
    wait_until(cx, "the thread back", |cx| {
        !has(cx, window, "threads-settled")
    });

    // Something else changes: the cleanup isn't settled again.
    let _: serde_json::Value = s.w.ask(Request::RenameThread {
        thread,
        title: "fix the login again".into(),
    });
    wait_until(cx, "the new title", |cx| {
        label_of(cx, window, "thread-title").as_deref() == Some("fix the login again")
    });
    s.check();
    cx.run_until_parked();
    assert!(!has(cx, window, "threads-settled"));

    // Nor at the next launch.
    wait_until(cx, "what you settled saved", |_| {
        let seen = crate::seen::Seen::load(s.home.path());
        seen.cleaned.contains_key(&thread) && !seen.settled.contains_key(&thread)
    });
    let (window2, _ws2) = open(cx, s.home.path());
    wait_until(cx, "the second window", |cx| {
        has(cx, window2, "sidebar-switch")
    });
    if !has(cx, window2, "threads-search") {
        click(cx, window2, "sidebar-switch");
    }
    let row = format!("thread-row-{thread}");
    wait_until(cx, "the thread's row", |cx| has(cx, window2, row.clone()));
    assert!(!has(cx, window2, "threads-settled"));
}

fn turn_auto_cleanup_off(cx: &mut TestAppContext, s: &Setup) {
    let (window, ws) = open(cx, s.home.path());
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_settings(super::settings::Page::General, window, cx)
        });
    })
    .unwrap();
    wait_until(cx, "the setting", |cx| {
        has(cx, window, "settings-pr-auto-cleanup")
    });
    assert_eq!(
        label_of(cx, window, "settings-pr-auto-cleanup").as_deref(),
        Some("Clean up a thread when its PR is merged")
    );
    assert_eq!(
        description_of(cx, window, "settings-pr-auto-cleanup").as_deref(),
        Some("on")
    );
    click(cx, window, "settings-pr-auto-cleanup");
    wait_until(cx, "the setting off", |cx| {
        description_of(cx, window, "settings-pr-auto-cleanup").as_deref() == Some("off")
    });
}

#[gpui_kit::test]
fn clean_up_by_hand_asks_before_losing_work(cx: &mut TestAppContext) {
    let s = setup();
    turn_auto_cleanup_off(cx, &s);
    // A window opened afterwards has it from crewd.
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    wait_until(cx, "crewd's setting", |cx| {
        ws.read_with(cx, |ws, _| !ws.state().pr_settings().auto_cleanup)
    });
    let (branch, head, dir) = open_pr_42(&s, cx, window, &ws);
    std::fs::write(dir.join("notes.txt"), "mine\n").unwrap();
    s.set_pr(&branch, 42, "MERGED", "development", &head);
    reactivate(cx, window, &ws);

    wait_until(cx, "Clean up", |cx| has(cx, window, "thread-clean-up"));
    assert!(dir.exists(), "nothing by itself");
    assert!(!has(cx, window, "thread-clean-up-reason"));
    click(cx, window, "thread-clean-up");
    wait_until(cx, "the question", |cx| has(cx, window, "clean-up-dialog"));
    assert_eq!(
        label_of(cx, window, "clean-up-dialog").as_deref(),
        Some("Clean up anyway? This removes 1 uncommitted file. It can't be recovered.")
    );
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Remove anyway")
    );
    assert!(dir.exists());
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the worktree to go", |cx| {
        !dir.exists() && !has(cx, window, "thread-clean-up") && !has(cx, window, "clean-up-dialog")
    });
    assert!(shows(cx, window, REMOVED));
}

#[gpui_kit::test]
fn a_skipped_cleanup_says_why(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let (branch, head, dir) = open_pr_42(&s, cx, window, &ws);
    std::fs::write(dir.join("notes.txt"), "mine\n").unwrap();
    s.set_pr(&branch, 42, "MERGED", "development", &head);
    reactivate(cx, window, &ws);
    wait_until(cx, "why", |cx| has(cx, window, "thread-clean-up-reason"));
    assert_eq!(
        label_of(cx, window, "thread-clean-up-reason").as_deref(),
        Some("1 uncommitted file")
    );
    assert!(has(cx, window, "thread-clean-up"));
    assert!(dir.exists());

    let (window2, _ws2) = open(cx, s.home.path());
    open_channel(cx, window2, s.w.channel);
    let card = format!("thread-{}", s.w.thread);
    wait_until(cx, "the card", |cx| has(cx, window2, card.clone()));
    let button = format!("thread-clean-up-{}", s.w.thread);
    wait_until(cx, "the card's Clean up", |cx| {
        cx.update_window(window2, |_, window, cx| {
            use gpui_kit::test::TestWindowExt as _;
            window.render_frame(cx);
            window.hover(card.clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();
        has(cx, window2, button.clone())
    });
    click(cx, window2, button);
    wait_until(cx, "the question", |cx| has(cx, window2, "clean-up-dialog"));
    assert!(dir.exists());
}

#[gpui_kit::test]
fn open_pr_says_it_is_working(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    wait_until(cx, "Open PR", |cx| has(cx, window, "review-open-pr"));
    click(cx, window, "review-open-pr");
    wait_until(cx, "the dialog", |cx| has(cx, window, "open-pr-dialog"));
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Open PR")
    );

    // GitHub takes its time: the button says so until it answers.
    let state = s.tmp.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("delay"), "0.5").unwrap();
    click(cx, window, "dialog-confirm");
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Opening PR…")
    );
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "open-pr-dialog")
    });
}

fn set_view(s: &Setup, checks: &str, reviews: &str) {
    set_view_as(s, "alex", false, "CLEAN", checks, reviews);
}

/// [`set_view`], with who opened it, whether it is a draft and what
/// GitHub says of merging it.
fn set_view_as(
    s: &Setup,
    author: &str,
    draft: bool,
    merge_state: &str,
    checks: &str,
    reviews: &str,
) {
    let json = format!(
        r#"{{"number":42,"title":"Fix the login","state":"OPEN","isDraft":{draft},
        "url":"https://github.com/demo/demo/pull/42","author":{{"login":"{author}"}},
        "baseRefName":"development","headRefName":"crew/fix-the-login","headRefOid":"abc123",
        "body":"Why\n\nThe login failed.","additions":10,"deletions":4,"changedFiles":3,
        "commits":[{{"oid":"a1","messageHeadline":"fix login"}},{{"oid":"b2","messageHeadline":"add a test"}}],
        "mergeable":"MERGEABLE","mergeStateStatus":"{merge_state}","reviewDecision":"",
        "labels":[{{"name":"bug"}}],
        "comments":[{{"author":{{"login":"mara"}},"body":"Looks close.","createdAt":"2026-12-10T10:30:00Z","url":"https://github.com/demo/demo/pull/42#c1"}}],
        "statusCheckRollup":[{checks}],"latestReviews":[{reviews}]}}"#
    );
    let dir = s.tmp.path().join("state");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("demo__view_42.json"), json).unwrap();
}

const PASSED: &str = r#"{"__typename":"CheckRun","name":"clippy","status":"COMPLETED","conclusion":"SUCCESS","workflowName":"CI","startedAt":"2026-12-10T10:00:00Z","completedAt":"2026-12-10T10:02:03Z","detailsUrl":"https://github.com/demo/demo/runs/1"}"#;
const FAILED: &str = r#"{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE","workflowName":"CI","startedAt":"2026-12-10T10:00:00Z","completedAt":"2026-12-10T10:04:12Z","detailsUrl":"https://github.com/demo/demo/actions/runs/2/job/9"}"#;
const ASKED: &str = r#"{"author":{"login":"mara"},"state":"CHANGES_REQUESTED","body":"The retry still polls.\nSee prs.rs.","submittedAt":"2026-12-10T10:40:00Z"}"#;

#[gpui_kit::test]
fn the_pr_tab_tells_what_github_knows(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let label = |cx: &mut TestAppContext, id: &'static str| label_of(cx, window, id);

    click(cx, window, "inspector-tab-pr");
    assert_eq!(label(cx, "pr-none").as_deref(), Some("No pull request yet"));

    set_view(&s, &format!("{PASSED},{FAILED}"), ASKED);
    open_pr_42(&s, cx, window, &ws);
    wait_until(cx, "the details", |cx| has(cx, window, "pr-verdict"));
    assert_eq!(label(cx, "pr-title").as_deref(), Some("Fix the login"));
    assert_eq!(
        label(cx, "pr-verdict").as_deref(),
        Some("Can't merge yet · 1 check failing, changes requested")
    );
    assert_eq!(
        label(cx, "pr-branches").as_deref(),
        Some("crew/fix-the-login → development")
    );
    let meta = label(cx, "pr-meta").unwrap();
    assert!(meta.starts_with("#42 · open · alex opened "), "{meta}");
    assert_eq!(
        label(cx, "pr-checks-summary").as_deref(),
        Some("1 passed · 1 failed")
    );
    assert_eq!(
        label_of(cx, window, ("pr-check", 0usize)).as_deref(),
        Some("clippy passed 2m 3s")
    );
    assert_eq!(
        label_of(cx, window, ("pr-check", 1usize)).as_deref(),
        Some("test failed 4m 12s")
    );
    assert_eq!(
        label_of(cx, window, ("pr-review", 0usize)).as_deref(),
        Some("mara requested changes: The retry still polls.")
    );
    assert_eq!(
        label(cx, "pr-changes").as_deref(),
        Some("2 commits · 3 files · +10 −4")
    );
    assert_eq!(label(cx, "pr-labels").as_deref(), Some("bug"));
    assert_eq!(
        label_of(cx, window, ("pr-comment", 0usize)).as_deref(),
        Some("mara: Looks close.")
    );
    assert!(has(cx, window, "pr-description"));
    assert!(has(cx, window, "pr-open-github"));
    assert!(!has(cx, window, "pr-error"));

    set_view(&s, PASSED, "");
    click(cx, window, "pr-refresh");
    wait_until(cx, "the new verdict", |cx| {
        label(cx, "pr-verdict").as_deref() == Some("Ready to merge")
    });
    assert!(!has(cx, window, ("pr-review", 0usize)));

    // GitHub out of reach: what was known stays, with why.
    std::fs::remove_file(s.tmp.path().join("state/demo__view_42.json")).unwrap();
    click(cx, window, "pr-refresh");
    wait_until(cx, "the error", |cx| has(cx, window, "pr-error"));
    assert_eq!(label(cx, "pr-verdict").as_deref(), Some("Ready to merge"));
}

#[gpui_kit::test]
fn coming_back_after_a_sleep_times_the_next_change_again(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    wait_until(cx, "a text that ages", |cx| {
        ws.read_with(cx, |ws, _| !ws.ticker_stopped())
    });
    assert!(ws.update(cx, |ws, _| ws.stop_ticker()));
    VisualTestContext::from_window(window, cx).deactivate_window();
    cx.run_until_parked();
    assert!(ws.read_with(cx, |ws, _| ws.ticker_stopped()));
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    assert!(ws.read_with(cx, |ws, _| !ws.ticker_stopped()));
}

#[gpui_kit::test]
fn a_running_checks_time_moves_on_with_no_agent_working(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let started = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    set_view(
        &s,
        &format!(
            r#"{{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS","conclusion":"","workflowName":"CI","startedAt":"{started}","completedAt":"0001-01-01T00:00:00Z","detailsUrl":"https://github.com/demo/demo/runs/1"}}"#
        ),
        "",
    );
    open_pr_42(&s, cx, window, &ws);
    let thread = s.w.thread;
    let shows = |cx: &mut TestAppContext, window: AnyWindowHandle, ws: &Entity<Workspace>| {
        click(cx, window, "inspector-tab-pr");
        wait_until(cx, "the check", |cx| {
            label_of(cx, window, ("pr-check", 0usize)).is_some_and(|l| l.contains("running"))
        });
        ws.read_with(cx, |ws, _| {
            assert!(ws.state().working_runs().is_empty());
            // The blinking caret draws the window too, so the times alone don't show it.
            assert!(ws.ticks());
        });
        for second in 0..5 {
            assert!(
                changes_within(cx, window, ("pr-check", 0usize), 1_000),
                "second {second}"
            );
        }
    };
    shows(cx, window, &ws);

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.open_in_window(thread, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let (own, own_ws) = ws.read_with(cx, |ws, _| ws.windows.of(thread)).unwrap();
    click(cx, own, "toggle-activity");
    shows(cx, own, &own_ws);
}

fn acted(s: &Setup) -> Vec<String> {
    const DOES: [&str; 6] = [
        "pr merge",
        "pr review",
        "pr comment",
        "pr ready",
        "pr update-branch",
        "run rerun",
    ];
    std::fs::read_to_string(s.tmp.path().join("state/calls"))
        .unwrap_or_default()
        .lines()
        .filter(|c| DOES.iter().any(|p| c.starts_with(p)))
        .map(str::to_string)
        .collect()
}

#[gpui_kit::test]
fn the_pr_tab_merges_and_comments_on_your_own_pr(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    // The fake gh is signed in as alex, who opened this one.
    set_view(&s, PASSED, "");
    open_pr_42(&s, cx, window, &ws);
    click(cx, window, "inspector-tab-pr");
    wait_until(cx, "the details", |cx| has(cx, window, "pr-verdict"));
    for absent in ["pr-update-branch", "pr-ready", "pr-rerun"] {
        assert!(!has(cx, window, absent), "{absent}");
    }

    click(cx, window, "pr-merge");
    wait_until(cx, "the dialog", |cx| has(cx, window, "merge-pr-dialog"));
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Squash and merge")
    );
    click(cx, window, "merge-method-rebase");
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Rebase and merge")
    );
    assert!(acted(&s).is_empty(), "nothing before you say so");
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "merge-pr-dialog")
    });
    assert_eq!(
        acted(&s),
        ["pr merge 42 --rebase --match-head-commit abc123"]
    );

    click(cx, window, "pr-review");
    wait_until(cx, "the dialog", |cx| has(cx, window, "review-pr-dialog"));
    assert!(!has(cx, window, "review-verdict-approve"));
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the error", |cx| {
        label_of(cx, window, "dialog-error").as_deref() == Some("Write a comment first.")
    });
    click(cx, window, "review-pr-body");
    type_text(cx, window, "Looks good");
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "review-pr-dialog")
    });
    assert_eq!(
        acted(&s).last().map(String::as_str),
        Some("pr review 42 --comment --body Looks good")
    );
}

#[gpui_kit::test]
fn the_pr_tab_offers_what_the_pull_request_needs(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    // Someone else's draft, behind its base, with a failed check.
    set_view_as(
        &s,
        "mara",
        true,
        "BEHIND",
        &format!("{PASSED},{FAILED}"),
        "",
    );
    open_pr_42(&s, cx, window, &ws);
    click(cx, window, "inspector-tab-pr");
    wait_until(cx, "the details", |cx| has(cx, window, "pr-verdict"));

    click(cx, window, "pr-update-branch");
    wait_until(cx, "the update", |_| acted(&s) == ["pr update-branch 42"]);
    click(cx, window, "pr-ready");
    wait_until(cx, "ready", |_| acted(&s).len() == 2);
    click(cx, window, "pr-rerun");
    wait_until(cx, "the re-run", |_| acted(&s).len() == 3);
    assert_eq!(acted(&s)[1..], ["pr ready 42", "run rerun 2 --failed"]);

    // Not ready: merging is left to GitHub unless you say otherwise.
    click(cx, window, "pr-merge");
    wait_until(cx, "the dialog", |cx| has(cx, window, "merge-pr-dialog"));
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Merge when ready")
    );
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "merge-pr-dialog")
    });
    assert_eq!(
        acted(&s).last().map(String::as_str),
        Some("pr merge 42 --squash --auto --match-head-commit abc123")
    );

    // Someone else's can be approved.
    click(cx, window, "pr-review");
    wait_until(cx, "the dialog", |cx| has(cx, window, "review-pr-dialog"));
    click(cx, window, "review-verdict-approve");
    assert_eq!(
        label_of(cx, window, "dialog-confirm").as_deref(),
        Some("Approve")
    );
    click(cx, window, "dialog-confirm");
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "review-pr-dialog")
    });
    assert_eq!(
        acted(&s).last().map(String::as_str),
        Some("pr review 42 --approve")
    );
}

#[gpui_kit::test]
fn ai_control_is_off_until_you_turn_it_on(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open(cx, s.home.path());
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_settings(super::settings::Page::General, window, cx)
        });
    })
    .unwrap();
    wait_until(cx, "the setting", |cx| has(cx, window, "settings-control"));
    assert_eq!(
        label_of(cx, window, "settings-control").as_deref(),
        Some("Let AI tools control Crew through MCP")
    );
    assert_eq!(
        description_of(cx, window, "settings-control").as_deref(),
        Some("off")
    );
    assert!(!has(cx, window, "settings-control-command"));

    click(cx, window, "settings-control");
    wait_until(cx, "it on", |cx| {
        description_of(cx, window, "settings-control").as_deref() == Some("on")
    });
    assert!(ws.read_with(cx, |ws, _| ws.state().control()));
    let command = label_of(cx, window, "settings-control-command").unwrap();
    assert!(
        command.starts_with("claude mcp add crew -- \""),
        "{command}"
    );
    assert!(command.ends_with("crew-mcp\" --control"), "{command}");

    click(cx, window, "settings-control");
    wait_until(cx, "it off", |cx| {
        !has(cx, window, "settings-control-command")
    });
}

fn drive(
    cx: &mut TestAppContext,
    socket: &Path,
    commands: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    use std::io::{BufRead as _, Write as _};
    let (socket, commands) = (socket.to_path_buf(), commands.to_vec());
    let client = std::thread::spawn(move || {
        let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
        let mut out = stream.try_clone().unwrap();
        let mut lines = std::io::BufReader::new(stream).lines();
        commands
            .iter()
            .map(|cmd| {
                writeln!(out, "{cmd}").unwrap();
                serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap()
            })
            .collect::<Vec<serde_json::Value>>()
    });
    // The window answers on its own thread, which is this one.
    while !client.is_finished() {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    client.join().unwrap()
}

#[gpui_kit::test]
fn the_window_is_seen_and_driven_through_its_socket(cx: &mut TestAppContext) {
    use serde_json::json;
    let s = setup();
    let (window, _ws) = open(cx, s.home.path());
    let socket = s.home.path().join("app-ui.sock");
    cx.run_until_parked();
    assert!(!socket.exists(), "closed until AI control is on");

    let _: serde_json::Value = s.w.ask(Request::SetControl { on: true });
    wait_until(cx, "the socket", |_| socket.exists());

    let seen = drive(
        cx,
        &socket,
        &[json!({"do": "snapshot", "contains": "title-"})],
    );
    let elements = seen[0]["ok"]["elements"].as_array().expect("elements");
    let settings = elements
        .iter()
        .find(|e| e["id"] == "title-settings")
        .unwrap_or_else(|| panic!("{seen:?}"));
    assert_eq!(settings["label"], "Settings");
    assert!(settings["w"].as_f64().unwrap() > 0.);

    assert!(!has(cx, window, "settings-nav-general"));
    let done = drive(
        cx,
        &socket,
        &[json!({"do": "click", "id": "title-settings"})],
    );
    assert_eq!(done[0], json!({"ok": null}));
    wait_until(cx, "Settings", |cx| has(cx, window, "settings-nav-general"));

    let done = drive(
        cx,
        &socket,
        &[
            json!({"do": "press", "keys": "escape"}),
            json!({"do": "press", "keys": "cmd-k"}),
            json!({"do": "type", "text": "zoom"}),
            json!({"do": "snapshot", "contains": "palette-row"}),
        ],
    );
    let rows = done[3]["ok"]["elements"].as_array().expect("rows");
    assert!(rows.iter().any(|r| r["label"] == "Reset zoom"), "{rows:?}");

    let done = drive(
        cx,
        &socket,
        &[
            json!({"do": "click", "id": "no-such-thing"}),
            json!({"do": "click"}),
            json!({"do": "dance"}),
        ],
    );
    assert_eq!(done[0]["error"], "Nothing on screen has id no-such-thing.");
    assert!(
        done[1]["error"]
            .as_str()
            .unwrap()
            .contains("by id or by label")
    );
    assert!(done[2]["error"].as_str().unwrap().contains("No command"));

    let _: serde_json::Value = s.w.ask(Request::SetControl { on: false });
    wait_until(cx, "the socket to go", |_| !socket.exists());
}

#[gpui_kit::test]
fn auto_fix_is_switched_in_the_pr_tab(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    set_view(&s, PASSED, "");
    open_pr_42(&s, cx, window, &ws);
    click(cx, window, "inspector-tab-pr");
    wait_until(cx, "the switch", |cx| has(cx, window, "pr-auto-fix"));
    assert_eq!(
        label_of(cx, window, "pr-auto-fix").as_deref(),
        Some("Auto-fix")
    );
    assert_eq!(
        description_of(cx, window, "pr-auto-fix").as_deref(),
        Some("off")
    );
    click(cx, window, "pr-auto-fix");
    let thread = s.w.thread;
    wait_until(cx, "on", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_prs(thread)
                .iter()
                .any(|pr| pr.watch.auto_fix)
        })
    });
    wait_until(cx, "drawn on", |cx| {
        description_of(cx, window, "pr-auto-fix").as_deref() == Some("on")
    });
}

#[gpui_kit::test]
fn auto_fix_wakes_the_agent_with_a_message_from_crew(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    set_view(&s, PASSED, "");
    open_pr_42(&s, cx, window, &ws);
    let _: serde_json::Value = s.w.ask(Request::SetAutoFix {
        thread: s.w.thread,
        repo: String::new(),
        on: true,
    });
    set_view(&s, FAILED, "");
    s.check();
    let thread = s.w.thread;
    let woke = |cx: &mut TestAppContext| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(thread)
                .iter()
                .find(|m| m.body.starts_with("@Forge checks failed on #42"))
                .map(|m| m.id)
        })
    };
    wait_until(cx, "the wake-up", |cx| woke(cx).is_some());
    let id = woke(cx).unwrap();
    wait_until(cx, "drawn as Crew's message", |cx| {
        label_of(cx, window, format!("message-tag-{id}")).as_deref() == Some("automatic")
    });
}
