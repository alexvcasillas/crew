//! Review threads: a thread started to review someone's pull request.

use std::path::{Path, PathBuf};

use crew_core::ids::ThreadId;
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::pr_tests::{Setup, git, setup};
use super::test_ui::{click, description_of, has, label_of, wait_until};
use super::thread_tests::open_thread;
use super::workspace::Workspace;

/// Nick's pull request `number` on the fake GitHub: a commit pushed to
/// `refs/pull/<number>/head` of origin, and what `gh pr view` says of
/// it. Returns its head.
pub(super) fn nick_pr(s: &Setup, number: u64, file: &str) -> String {
    let origin = s.tmp.path().join("origin.git");
    let clone = s.tmp.path().join(format!("nick-{number}-{file}"));
    git(
        s.tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let pull = format!("refs/pull/{number}/head");
    // On top of what the pull request had, if it had anything.
    let fetched = std::process::Command::new("git")
        .arg("-C")
        .arg(&clone)
        .args(["fetch", "-q", "origin", &pull])
        .status()
        .unwrap();
    if fetched.success() {
        git(&clone, &["checkout", "-q", "FETCH_HEAD"]);
    }
    std::fs::write(clone.join(file), "nick's change\n").unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "fix sync"]);
    git(
        &clone,
        &["push", "-q", "-f", "origin", &format!("HEAD:{pull}")],
    );
    let head = git(&clone, &["rev-parse", "HEAD"]);
    let json = format!(
        r#"{{"number":{number},"title":"Fix the login","state":"OPEN","isDraft":false,
        "url":"https://github.com/demo/demo/pull/{number}","author":{{"login":"nick"}},
        "baseRefName":"main","headRefName":"nick/fix-sync","headRefOid":"{head}",
        "additions":3,"deletions":1,"changedFiles":1,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN"}}"#
    );
    std::fs::write(
        s.tmp.path().join(format!("state/demo__view_{number}.json")),
        json,
    )
    .unwrap();
    head
}

/// Starts a review of pull request `number` in the world's channel and
/// opens it in the window.
pub(super) fn start_review(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    s: &Setup,
    number: u64,
) -> ThreadId {
    let thread: ThreadId = s.w.ask(Request::StartReview {
        channel: s.w.channel,
        pr: format!("#{number}"),
        message: String::new(),
    });
    wait_until(cx, "the review thread", |cx| {
        ws.read_with(cx, |ws, _| ws.state().thread_review(thread).is_some())
    });
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.open_thread(thread, window, cx));
    })
    .unwrap();
    thread
}

/// The folder a review thread's checkout is in.
pub(super) fn checkout(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    thread: ThreadId,
) -> PathBuf {
    ws.read_with(cx, |ws, _| {
        ws.state().thread_review(thread).map(|r| r.path.clone())
    })
    .expect("the review")
}

fn head(dir: &Path) -> String {
    git(dir, &["rev-parse", "HEAD"])
}

#[gpui_kit::test]
fn a_review_thread_shows_what_it_reviews(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let sha = nick_pr(&s, 7, "sync.txt");
    start_review(cx, window, &ws, &s, 7);

    wait_until(cx, "the chip", |cx| has(cx, window, "thread-header-review"));
    assert_eq!(
        label_of(cx, window, "thread-header-review").as_deref(),
        Some("#7 ← nick/fix-sync")
    );
    assert_eq!(
        description_of(cx, window, "thread-header-review").as_deref(),
        Some("reviewing")
    );
    assert!(!has(cx, window, "thread-header-pr"), "not the thread's own");
    assert!(!has(cx, window, "thread-clean-up"));

    click(cx, window, "inspector-tab-pr");
    wait_until(cx, "the details", |cx| has(cx, window, "pr-verdict"));
    assert_eq!(
        label_of(cx, window, "pr-review-checkout").as_deref(),
        Some(format!("Reviewing · read-only checkout at {}", &sha[..7]).as_str())
    );
    assert_eq!(
        label_of(cx, window, "pr-title").as_deref(),
        Some("Fix the login")
    );
    assert!(!has(cx, window, "pr-review-update"), "nothing newer yet");
}

#[gpui_kit::test]
fn update_to_latest_moves_the_checkout(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let first = nick_pr(&s, 7, "sync.txt");
    let thread = start_review(cx, window, &ws, &s, 7);
    let dir = checkout(cx, &ws, thread);
    assert_eq!(head(&dir), first);
    click(cx, window, "inspector-tab-pr");

    let newer = nick_pr(&s, 7, "retry.txt");
    let _: serde_json::Value = s.w.ask(Request::CheckPrs);
    wait_until(cx, "Update to latest", |cx| {
        has(cx, window, "pr-review-update")
    });
    assert_eq!(
        label_of(cx, window, "pr-review-update").as_deref(),
        Some("Update to latest")
    );
    assert_eq!(
        label_of(cx, window, "pr-review-new").as_deref(),
        Some("1 new commit")
    );
    assert_eq!(head(&dir), first, "not by itself");

    click(cx, window, "pr-review-update");
    wait_until(cx, "the checkout to move", |cx| {
        !has(cx, window, "pr-review-update") && head(&dir) == newer
    });
    assert!(dir.join("retry.txt").exists());
}
