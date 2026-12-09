//! End to end: a thread's pull request on its card, header and popover,
//! against a real crewd with a fake claude that edits files and a fake
//! `gh`.

use std::path::{Path, PathBuf};

use crew_core::agent::PermissionMode;
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ThreadId};
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext};

use super::diff_tests::repo_with_readme;
use super::inspector_tests::run_of;
use super::test_ui::{click, description_of, has, label_of, open, open_channel, wait_until};
use super::thread_tests::{World, agent, ask, world};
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
    let claude = fake_claude(
        tmp.path(),
        &format!(
            "printf 'hello\\nthere\\n' > README.md\ncat '{}'",
            fixture("edit_and_test.jsonl").display()
        ),
    );
    let gh = fake_gh(tmp.path());
    let home = short_home();
    let daemon = Daemon::start_with_gh(home.path().to_path_buf(), claude, gh);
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

    /// What the fake gh answers for `branch` from now on.
    pub(super) fn set_pr(&self, branch: &str, number: u64, state: &str, base: &str, sha: &str) {
        let dir = self.tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let key = format!("demo__{}", branch.replace('/', "_"));
        let json = format!(
            r#"[{{"number":{number},"url":"https://github.com/demo/demo/pull/{number}","state":"{state}","baseRefName":"{base}","title":"Fix the login","headRefOid":"{sha}"}}]"#
        );
        std::fs::write(dir.join(format!("{key}.json")), json).unwrap();
    }

    /// Has crewd look at every pull request now.
    pub(super) fn check(&self) {
        let _: serde_json::Value = self.w.ask(Request::CheckPrs);
    }
}

/// The window loses the user's attention, then gets it back.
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

    // Merged on GitHub: coming back to the window is enough to see it.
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
