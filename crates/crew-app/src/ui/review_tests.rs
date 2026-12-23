use std::path::{Path, PathBuf};

use crew_core::ids::ThreadId;
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::pr_tests::{Setup, git, setup};
use super::test_ui::{click, description_of, has, hover, label_of, type_text, wait_until};
use super::thread_tests::open_thread;
use super::workspace::Workspace;

/// Nick's pull request `number` on the fake GitHub; returns its head.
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
        .stderr(std::process::Stdio::null())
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

fn review_composer(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    s: &Setup,
) {
    super::test_ui::open_channel(cx, window, s.w.channel);
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.new_thread(window, cx));
    })
    .unwrap();
    wait_until(cx, "the switch", |cx| {
        has(cx, window, "new-thread-kind-review")
    });
    click(cx, window, "new-thread-kind-review");
    wait_until(cx, "the field", |cx| has(cx, window, "review-pr-field"));
}

fn card(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    label_of(cx, window, "review-pr-card")
}

fn can_start(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> bool {
    ws.read_with(cx, |ws, cx| ws.composer_can_start(cx))
}

#[gpui_kit::test]
fn review_pr_looks_the_pr_up_as_you_type(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = super::test_ui::open(cx, s.home.path());
    review_composer(cx, window, &ws, &s);
    assert_eq!(
        label_of(cx, window, "new-thread-start").as_deref(),
        Some("Start review")
    );
    assert!(!can_start(cx, &ws), "nothing named yet");
    assert!(!has(cx, window, "review-pr-card"));

    click(cx, window, "review-pr-field");
    super::test_ui::type_text(cx, window, "#99");
    wait_until(cx, "the refusal", |cx| {
        card(cx, window).as_deref() == Some("No pull request #99 in demo/demo.")
    });
    assert!(!can_start(cx, &ws));

    nick_pr(&s, 7, "sync.txt");
    super::test_ui::press(cx, window, "backspace backspace");
    super::test_ui::type_text(cx, window, "7");
    wait_until(cx, "the pull request", |cx| {
        card(cx, window).as_deref()
            == Some("#7 Fix the login · by nick · open · nick/fix-sync → main · 1 file +3 −1")
    });
    assert!(can_start(cx, &ws));
}

#[gpui_kit::test]
fn start_review_opens_the_review_thread(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = super::test_ui::open(cx, s.home.path());
    nick_pr(&s, 7, "sync.txt");
    review_composer(cx, window, &ws, &s);
    click(cx, window, "review-pr-field");
    super::test_ui::type_text(cx, window, "#7");
    wait_until(cx, "the pull request", |cx| {
        card(cx, window);
        can_start(cx, &ws)
    });
    click(cx, window, "new-thread-start");
    wait_until(cx, "the review thread", |cx| {
        has(cx, window, "thread-header-review")
    });
    let thread = ws.read_with(cx, |ws, _| ws.nav.thread).expect("opened");
    assert_eq!(
        ws.read_with(cx, |ws, _| ws
            .state()
            .thread(thread)
            .map(|t| t.title.clone())),
        Some("Review #7 · Fix the login".to_string())
    );
    let sha = checkout_head(cx, &ws, thread);
    let note = format!("Checked out #7 at {}, read-only.", &sha[..7]);
    assert!(super::test_ui::shows(cx, window, &note));
}

fn checkout_head(cx: &mut TestAppContext, ws: &Entity<Workspace>, thread: ThreadId) -> String {
    head(&checkout(cx, ws, thread))
}

#[gpui_kit::test]
fn a_gitlab_link_is_not_supported(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = super::test_ui::open(cx, s.home.path());
    review_composer(cx, window, &ws, &s);
    click(cx, window, "review-pr-field");
    super::test_ui::type_text(cx, window, "https://gitlab.com/a/b/-/merge_requests/4");
    wait_until(cx, "the refusal", |cx| {
        card(cx, window).as_deref() == Some("GitLab isn't supported yet.")
    });
    assert!(!can_start(cx, &ws));
    click(cx, window, "new-thread-kind-task");
    assert!(!has(cx, window, "review-pr-field"));
    assert_eq!(
        label_of(cx, window, "new-thread-start").as_deref(),
        Some("Start thread")
    );
}

#[gpui_kit::test]
fn a_review_offers_nothing_that_changes_the_authors_branch(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let head = nick_pr(&s, 7, "sync.txt");
    let json = format!(
        r#"{{"number":7,"title":"Fix the login","state":"OPEN","isDraft":true,
        "url":"https://github.com/demo/demo/pull/7","author":{{"login":"nick"}},
        "baseRefName":"main","headRefName":"nick/fix-sync","headRefOid":"{head}",
        "mergeable":"MERGEABLE","mergeStateStatus":"BEHIND"}}"#
    );
    std::fs::write(s.tmp.path().join("state/demo__view_7.json"), json).unwrap();
    start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-pr");
    wait_until(cx, "the details", |cx| has(cx, window, "pr-verdict"));
    assert!(has(cx, window, "pr-review"), "reviewing is what it's for");
    assert!(!has(cx, window, "pr-update-branch"));
    assert!(!has(cx, window, "pr-ready"));
}

#[gpui_kit::test]
fn leaving_the_new_thread_forgets_the_review(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = super::test_ui::open(cx, s.home.path());
    nick_pr(&s, 7, "sync.txt");
    review_composer(cx, window, &ws, &s);
    click(cx, window, "review-pr-field");
    super::test_ui::type_text(cx, window, "#7");
    wait_until(cx, "the pull request", |cx| {
        card(cx, window);
        can_start(cx, &ws)
    });

    click(cx, window, "composer-input");
    super::test_ui::press(cx, window, "escape");
    wait_until(cx, "the composer to close", |cx| {
        !ws.read_with(cx, |ws, _| ws.nav.drafting)
    });
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.new_thread(window, cx));
    })
    .unwrap();
    wait_until(cx, "the composer", |cx| {
        has(cx, window, "new-thread-kind-task")
    });
    assert!(!has(cx, window, "review-pr-field"));
    assert!(!has(cx, window, "review-pr-card"));
    assert_eq!(
        label_of(cx, window, "new-thread-start").as_deref(),
        Some("Start thread")
    );
    click(cx, window, "new-thread-kind-review");
    assert!(!has(cx, window, "review-pr-card"), "nothing found yet");
    assert!(!can_start(cx, &ws));
}

#[gpui_kit::test]
fn enter_while_looking_up_starts_once_it_is_found(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = super::test_ui::open(cx, s.home.path());
    nick_pr(&s, 7, "sync.txt");
    // GitHub answers slowly.
    std::fs::write(s.tmp.path().join("state/delay"), "0.6").unwrap();
    review_composer(cx, window, &ws, &s);
    click(cx, window, "review-pr-field");
    super::test_ui::type_text(cx, window, "#7");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    super::test_ui::press(cx, window, "enter");
    assert_eq!(
        label_of(cx, window, "new-thread-start").as_deref(),
        Some("Starting review…")
    );
    wait_until(cx, "the review thread", |cx| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        has(cx, window, "thread-header-review")
    });
}

#[gpui_kit::test]
fn starting_a_review_says_it_is_working(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = super::test_ui::open(cx, s.home.path());
    nick_pr(&s, 7, "sync.txt");
    review_composer(cx, window, &ws, &s);
    click(cx, window, "review-pr-field");
    super::test_ui::type_text(cx, window, "#7");
    wait_until(cx, "the pull request", |cx| {
        card(cx, window);
        can_start(cx, &ws)
    });
    std::fs::write(s.tmp.path().join("state/delay"), "0.6").unwrap();
    click(cx, window, "new-thread-start");
    assert_eq!(
        label_of(cx, window, "new-thread-start").as_deref(),
        Some("Starting review…")
    );
    assert!(!can_start(cx, &ws), "once is enough");
    wait_until(cx, "the review thread", |cx| {
        has(cx, window, "thread-header-review")
    });
}

#[gpui_kit::test]
fn reviews_show_before_the_checks(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    let head = nick_pr(&s, 7, "sync.txt");
    let json = format!(
        r#"{{"number":7,"title":"Fix the login","state":"OPEN","isDraft":false,
        "url":"https://github.com/demo/demo/pull/7","author":{{"login":"nick"}},
        "baseRefName":"main","headRefName":"nick/fix-sync","headRefOid":"{head}",
        "mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":"APPROVED",
        "latestReviews":[{{"author":{{"login":"alex"}},"state":"APPROVED","body":"","submittedAt":"2026-12-10T14:31:27Z"}}],
        "statusCheckRollup":[{{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS"}}]}}"#
    );
    std::fs::write(s.tmp.path().join("state/demo__view_7.json"), json).unwrap();
    start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-pr");
    wait_until(cx, "the review", |cx| {
        has(cx, window, ("pr-review", 0usize))
    });
    assert_eq!(
        label_of(cx, window, ("pr-review", 0usize)).as_deref(),
        Some("alex approved")
    );
    let top = |cx: &mut TestAppContext, id: gpui_kit::ElementId| {
        super::test_ui::bounds_of(cx, window, id).unwrap().origin.y
    };
    let review_y = top(cx, ("pr-review", 0usize).into());
    let checks_y = top(cx, "pr-checks-summary".into());
    assert!(review_y < checks_y, "who approved is seen first");
}

fn nick_threads(s: &Setup) {
    std::fs::write(
        s.tmp.path().join("state/graphql_reviewThreads.json"),
        r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
        {"id":"T1","isResolved":false,"isOutdated":false,"path":"sync.txt","line":1,"originalLine":1,"diffSide":"RIGHT",
         "comments":{"nodes":[
           {"id":"C1","author":{"login":"nick"},"body":"Is this flaky?","createdAt":"2026-12-10T14:31:27Z","url":"u1"},
           {"id":"C2","author":{"login":"ana"},"body":"Not anymore.","createdAt":"2026-12-10T14:32:27Z","url":"u2"}]}}
        ]}}}}}"#,
    )
    .unwrap();
}

#[gpui_kit::test]
fn the_changes_tab_lists_the_prs_files(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    nick_pr(&s, 7, "sync.txt");
    start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-changes");
    wait_until(cx, "the pull request's files", |cx| {
        label_of(cx, window, "changes-summary").as_deref() == Some("1 file in #7 · +1 −0")
    });
    assert_eq!(
        label_of(cx, window, ("change-file", 0usize)).as_deref(),
        Some("sync.txt")
    );
    assert_eq!(
        label_of(cx, window, "changes-review").as_deref(),
        Some("Review #7")
    );
}

#[gpui_kit::test]
fn review_pr_opens_its_diff(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    nick_pr(&s, 7, "sync.txt");
    start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-changes");
    wait_until(cx, "the files", |cx| {
        has(cx, window, ("change-file", 0usize))
    });
    click(cx, window, "changes-review");
    wait_until(cx, "the diff", |cx| {
        has(cx, window, ("review-file", 0usize))
    });
    assert_eq!(
        label_of(cx, window, ("review-file", 0usize)).as_deref(),
        Some("A sync.txt +1 −0")
    );
    for id in ["review-commit", "review-discard", "review-open-pr"] {
        assert!(!has(cx, window, id), "{id}");
    }
}

#[gpui_kit::test]
fn github_threads_show_under_their_lines(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    nick_pr(&s, 7, "sync.txt");
    nick_threads(&s);
    start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-changes");
    wait_until(cx, "the files", |cx| {
        has(cx, window, ("change-file", 0usize))
    });
    click(cx, window, "changes-review");
    wait_until(cx, "nick's thread", |cx| {
        has(cx, window, ("pr-thread", 0usize))
    });
    assert_eq!(
        label_of(cx, window, ("pr-thread", 0usize)).as_deref(),
        Some("nick · sync.txt:1 · 1 reply")
    );
    assert_eq!(
        label_of(cx, window, ("pr-thread-body", 0usize)).as_deref(),
        Some("Is this flaky?")
    );
    let pinned = ws.read_with(cx, |ws, _| ws.pinned_comments());
    assert_eq!(pinned.len(), 1, "{pinned:?}");
    assert_eq!(pinned[0].1, Some(1), "under its line");
}

#[gpui_kit::test]
fn the_pr_tab_lists_files_and_threads(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    nick_pr(&s, 7, "sync.txt");
    nick_threads(&s);
    start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-pr");
    wait_until(cx, "the files", |cx| has(cx, window, ("pr-file", 0usize)));
    assert_eq!(
        label_of(cx, window, ("pr-file", 0usize)).as_deref(),
        Some("sync.txt")
    );
    wait_until(cx, "the conversation", |cx| {
        has(cx, window, ("pr-conversation", 0usize))
    });
    assert_eq!(
        label_of(cx, window, ("pr-conversation", 0usize)).as_deref(),
        Some("nick · sync.txt:1 · Is this flaky?")
    );
    click(cx, window, ("pr-file", 0usize));
    wait_until(cx, "the diff", |cx| {
        has(cx, window, ("review-file", 0usize))
    });
}

pub(super) fn reviewing_7(
    cx: &mut TestAppContext,
    threads: bool,
) -> (Setup, AnyWindowHandle, Entity<Workspace>, ThreadId) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    nick_pr(&s, 7, "sync.txt");
    if threads {
        nick_threads(&s);
    }
    let thread = start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-changes");
    wait_until(cx, "the files", |cx| {
        has(cx, window, ("change-file", 0usize))
    });
    click(cx, window, "changes-review");
    wait_until(cx, "the diff", |cx| {
        has(cx, window, ("review-file", 0usize))
    });
    (s, window, ws, thread)
}

pub(super) fn line_row(cx: &mut TestAppContext, ws: &Entity<Workspace>, line: u32) -> usize {
    ws.read_with(cx, |ws, _| ws.review_line_row(line))
        .expect("the line is drawn")
}

fn draft_on(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    line: u32,
    text: &str,
) {
    let row = line_row(cx, ws, line);
    hover(cx, window, ("diff-row", row));
    click(cx, window, ("review-line-add", row));
    wait_until(cx, "the editor", |cx| has(cx, window, "draft-editor"));
    type_text(cx, window, text);
    click(cx, window, "draft-editor-save");
}

pub(super) fn drafts(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    thread: ThreadId,
) -> Vec<crew_core::store::ReviewDraft> {
    ws.read_with(cx, |ws, _| ws.state().drafts(thread).to_vec())
}

#[gpui_kit::test]
fn a_comment_is_drafted_on_a_line(cx: &mut TestAppContext) {
    let (_s, window, ws, thread) = reviewing_7(cx, false);
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| has(cx, window, ("draft", 0usize)));
    let all = drafts(cx, &ws, thread);
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].path.as_str(), all[0].line, all[0].body.as_str()),
        ("sync.txt", 1, "Why this?")
    );
    assert_eq!(
        label_of(cx, window, ("draft", 0usize)).as_deref(),
        Some("You · sync.txt:1 · draft")
    );
    let pinned = ws.read_with(cx, |ws, _| ws.pinned_comments());
    assert!(
        pinned
            .iter()
            .any(|p| p.1 == Some(1) && p.2 == "You · sync.txt:1 · draft"),
        "{pinned:?}"
    );
    assert!(!has(cx, window, "draft-editor"), "the editor closes");
}

#[gpui_kit::test]
fn drafts_are_approved_edited_and_dropped(cx: &mut TestAppContext) {
    let (_s, window, ws, thread) = reviewing_7(cx, false);
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| has(cx, window, ("draft", 0usize)));
    click(cx, window, ("draft-approve", 0usize));
    wait_until(cx, "approved", |cx| drafts(cx, &ws, thread)[0].approved);
    assert_eq!(
        label_of(cx, window, "review-send").as_deref(),
        Some("Send review · 1 approved")
    );
    click(cx, window, ("draft-edit", 0usize));
    wait_until(cx, "the editor", |cx| has(cx, window, "draft-editor"));
    type_text(cx, window, " Really?");
    click(cx, window, "draft-editor-save");
    wait_until(cx, "edited", |cx| {
        drafts(cx, &ws, thread)[0].body == "Why this? Really?"
    });
    assert!(!drafts(cx, &ws, thread)[0].approved);
    click(cx, window, ("draft-drop", 0usize));
    wait_until(cx, "dropped", |cx| drafts(cx, &ws, thread).is_empty());
    assert!(!has(cx, window, ("draft", 0usize)));
}

#[gpui_kit::test]
fn a_reply_is_drafted_on_a_github_thread(cx: &mut TestAppContext) {
    let (_s, window, ws, thread) = reviewing_7(cx, true);
    wait_until(cx, "nick's thread", |cx| {
        has(cx, window, ("pr-thread", 0usize))
    });
    click(cx, window, ("pr-thread-reply", 0usize));
    wait_until(cx, "the editor", |cx| has(cx, window, "draft-editor"));
    type_text(cx, window, "Yes, it was.");
    click(cx, window, "draft-editor-save");
    wait_until(cx, "the reply", |cx| drafts(cx, &ws, thread).len() == 1);
    assert_eq!(drafts(cx, &ws, thread)[0].reply_to.as_deref(), Some("T1"));
    wait_until(cx, "its card", |cx| has(cx, window, ("draft", 0usize)));
    assert_eq!(
        label_of(cx, window, ("draft", 0usize)).as_deref(),
        Some("You · reply to nick · draft")
    );
}

#[gpui_kit::test]
fn send_review_sends_what_was_approved(cx: &mut TestAppContext) {
    let (s, window, ws, thread) = reviewing_7(cx, false);
    click(cx, window, "review-send");
    assert!(
        !has(cx, window, "send-review-dialog"),
        "nothing approved yet"
    );
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| has(cx, window, ("draft", 0usize)));
    click(cx, window, ("draft-approve", 0usize));
    wait_until(cx, "approved", |cx| drafts(cx, &ws, thread)[0].approved);
    click(cx, window, "review-send");
    wait_until(cx, "the dialog", |cx| has(cx, window, "send-review-dialog"));
    click(cx, window, "dialog-confirm");
    wait_until(cx, "sent", |cx| drafts(cx, &ws, thread).is_empty());
    let calls = std::fs::read_to_string(s.tmp.path().join("state/calls")).unwrap_or_default();
    assert!(calls.contains("addPullRequestReview"), "{calls}");
    assert!(calls.contains("Why this?"), "{calls}");
    assert!(calls.contains("submitPullRequestReview"), "{calls}");
}

#[gpui_kit::test]
fn your_own_pr_offers_a_comment_only(cx: &mut TestAppContext) {
    let s = setup();
    std::fs::write(s.tmp.path().join("state/viewer"), "nick").unwrap();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    nick_pr(&s, 7, "sync.txt");
    start_review(cx, window, &ws, &s, 7);
    click(cx, window, "inspector-tab-changes");
    wait_until(cx, "the files", |cx| {
        has(cx, window, ("change-file", 0usize))
    });
    click(cx, window, "changes-review");
    wait_until(cx, "the verdict", |cx| {
        has(cx, window, ("review-verdict", 0usize))
    });
    wait_until(cx, "known to be yours", |cx| {
        has(cx, window, "review-own-pr")
    });
    assert!(!has(cx, window, ("review-verdict", 1usize)));
    assert!(!has(cx, window, ("review-verdict", 2usize)));
}

#[gpui_kit::test]
fn an_agents_draft_shows_on_its_line(cx: &mut TestAppContext) {
    let (s, window, ws, thread) = reviewing_7(cx, false);
    let agent = "Sentinel";
    let _: crew_core::ids::AgentId = s.w.ask(Request::CreateAgent {
        spec: super::thread_tests::agent(agent, "reviews"),
    });
    let _: crew_core::ids::MessageId = s.w.ask(Request::PostMessage {
        thread,
        body: format!("@{} review this", agent),
        skill: None,
        model_override: None,
        attachments: vec![],
    });
    let mut run = None;
    wait_until(cx, "a run", |cx| {
        run = ws.read_with(cx, |ws, _| {
            ws.state().thread_runs(thread).first().map(|r| r.id)
        });
        run.is_some()
    });
    let run = run.unwrap();
    let _: serde_json::Value = s.w.ask(Request::ReviewTool {
        run,
        tool: "draft_comment".into(),
        args: serde_json::json!({"path": "sync.txt", "line": 1, "body": "Flaky?"}),
    });
    wait_until(cx, "its card", |cx| has(cx, window, ("draft", 0usize)));
    let label = label_of(cx, window, ("draft", 0usize)).unwrap();
    assert!(label.ends_with(" · sync.txt:1 · draft"), "{label}");
    assert!(!label.starts_with("You"), "{label}");
}

#[gpui_kit::test]
fn the_ai_approval_switch(cx: &mut TestAppContext) {
    let (_s, window, ws, thread) = reviewing_7(cx, false);
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| has(cx, window, ("draft", 0usize)));
    super::review_drafts::DRIVEN.with(|d| d.set(true));
    click(cx, window, ("draft-approve", 0usize));
    super::review_drafts::DRIVEN.with(|d| d.set(false));
    wait_until(cx, "refused", |cx| {
        label_of(cx, window, "review-draft-error").as_deref()
            == Some("Only you can approve, in Crew.")
    });
    assert!(!drafts(cx, &ws, thread)[0].approved);
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_settings(super::settings::Page::General, window, cx)
        });
    })
    .unwrap();
    wait_until(cx, "the switch", |cx| {
        has(cx, window, "settings-ai-approval")
    });
    assert_eq!(
        description_of(cx, window, "settings-ai-approval").as_deref(),
        Some("off")
    );
    assert!(!has(cx, window, "settings-ai-approval-warning"));
    super::review_drafts::DRIVEN.with(|d| d.set(true));
    click(cx, window, "settings-ai-approval");
    super::review_drafts::DRIVEN.with(|d| d.set(false));
    for _ in 0..20 {
        cx.run_until_parked();
    }
    assert!(
        !ws.read_with(cx, |ws, _| ws.state().ai_approval),
        "AI control turned it on"
    );
    assert_eq!(
        label_of(cx, window, "settings-ai-approval-refused").as_deref(),
        Some("Only you can let AI approve, in Crew.")
    );
    click(cx, window, "settings-ai-approval");
    wait_until(cx, "on", |cx| {
        ws.read_with(cx, |ws, _| ws.state().ai_approval)
    });
    wait_until(cx, "the warning", |cx| {
        has(cx, window, "settings-ai-approval-warning")
    });
}

#[gpui_kit::test]
fn the_summary_box_follows_what_crewd_holds(cx: &mut TestAppContext) {
    let (s, window, ws, thread) = reviewing_7(cx, false);
    let summary = |cx: &mut TestAppContext| ws.read_with(cx, |ws, cx| ws.review_summary_text(cx));
    assert_eq!(summary(cx), "");
    let _: serde_json::Value = s.w.ask(Request::SetReviewVerdict {
        thread,
        verdict: crew_proto::ReviewVerdict::Comment,
        summary: "Looks close.".into(),
    });
    wait_until(cx, "the agent's summary", |cx| {
        summary(cx) == "Looks close."
    });
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| has(cx, window, ("draft", 0usize)));
    click(cx, window, ("draft-approve", 0usize));
    click(cx, window, "review-summary-approve");
    wait_until(cx, "approved", |cx| {
        label_of(cx, window, "review-send").as_deref() == Some("Send review · 2 approved")
    });
    click(cx, window, "review-send");
    wait_until(cx, "the dialog", |cx| has(cx, window, "send-review-dialog"));
    click(cx, window, "dialog-confirm");
    wait_until(cx, "sent and cleared", |cx| summary(cx).is_empty());
}

#[gpui_kit::test]
fn approve_takes_the_text_you_saw(cx: &mut TestAppContext) {
    let (s, window, ws, thread) = reviewing_7(cx, false);
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| has(cx, window, ("draft", 0usize)));
    let id = drafts(cx, &ws, thread)[0].id;
    // Changed in crewd after the window last drew it, before your click.
    let _: serde_json::Value = s.w.ask(Request::EditDraft {
        draft: id,
        body: "Something else entirely.".into(),
    });
    click(cx, window, ("draft-approve", 0usize));
    wait_until(cx, "the new text", |cx| {
        drafts(cx, &ws, thread)[0].body == "Something else entirely."
    });
    assert!(
        !drafts(cx, &ws, thread)[0].approved,
        "approved text you never saw"
    );
}

#[gpui_kit::test]
fn findings_are_sent_to_the_thread_that_opened_the_pr(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    super::pr_tests::open_pr_42(&s, cx, window, &ws);
    nick_pr(&s, 42, "sync.txt");
    let review = start_review(cx, window, &ws, &s, 42);
    click(cx, window, "inspector-tab-changes");
    wait_until(cx, "the files", |cx| {
        has(cx, window, ("change-file", 0usize))
    });
    click(cx, window, "changes-review");
    wait_until(cx, "the diff", |cx| {
        has(cx, window, ("review-file", 0usize))
    });
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| drafts(cx, &ws, review).len() == 1);

    assert_eq!(
        label_of(cx, window, "review-send-findings").as_deref(),
        Some("Send to Forge")
    );
    assert_eq!(
        label_of(cx, window, "review-send-findings-hint").as_deref(),
        Some("Posts this finding in “fix the login” and wakes Forge.")
    );
    click(cx, window, "review-send-findings");
    let author = s.w.thread;
    wait_until(cx, "the findings in the author thread", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(author)
                .iter()
                .any(|m| m.body.starts_with("@Forge findings from the review of #42"))
        })
    });
}

#[gpui_kit::test]
fn findings_of_someone_elses_pr_have_nowhere_to_go(cx: &mut TestAppContext) {
    let (_s, window, ws, thread) = reviewing_7(cx, false);
    draft_on(cx, window, &ws, 1, "Why this?");
    wait_until(cx, "the draft", |cx| drafts(cx, &ws, thread).len() == 1);
    assert!(!has(cx, window, "review-send-findings"));
    assert_eq!(
        label_of(cx, window, "review-send-findings-hint").as_deref(),
        Some("Only for PRs Crew opened from a thread.")
    );
}
