//! Commit messages and pull requests suggested by a cheap model, end to end with a real crewd.

use gpui_kit::TestAppContext;

use super::pr_tests::{SUGGESTED, SUGGESTED_PR, retype, setup, setup_suggesting};
use super::test_ui::{click, has, label_of, shows, type_text, wait_until};
use super::thread_tests::open_thread;

#[gpui_kit::test]
fn the_commit_box_shows_the_suggestion_not_the_reply(cx: &mut TestAppContext) {
    let s = setup_suggesting();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    wait_until(cx, "the suggestion", |cx| {
        ws.read_with(cx, |ws, cx| ws.review_message(cx)).as_deref() == Some(SUGGESTED)
    });
    assert!(shows(cx, window, "Commit message · suggested"));
}

#[gpui_kit::test]
fn what_you_type_is_never_replaced(cx: &mut TestAppContext) {
    let s = setup_suggesting();
    std::fs::write(s.tmp.path().join("hold"), "").unwrap();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    click(cx, window, "review-message");
    type_text(cx, window, "Mine");

    std::fs::write(s.tmp.path().join("go"), "").unwrap();
    let thread = s.w.thread;
    wait_until(cx, "the suggestion", |cx| {
        ws.read_with(cx, |ws, _| ws.has_commit_suggestion(thread))
    });
    assert_eq!(
        ws.read_with(cx, |ws, cx| ws.review_message(cx)).as_deref(),
        Some("Mine")
    );
    assert_eq!(
        label_of(cx, window, "review-message-caption").as_deref(),
        Some("Commit message")
    );
}

#[gpui_kit::test]
fn without_a_model_the_box_is_empty_under_the_threads_title(cx: &mut TestAppContext) {
    let s = setup();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    assert_eq!(
        ws.read_with(cx, |ws, cx| ws.review_message(cx)).as_deref(),
        Some(""),
        "never Forge's reply"
    );
    assert_eq!(
        ws.read_with(cx, |ws, cx| ws.review_placeholder(cx))
            .as_deref(),
        Some("fix the login")
    );
}

#[gpui_kit::test]
fn the_open_pr_dialog_shows_the_suggestion(cx: &mut TestAppContext) {
    let s = setup_suggesting();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    wait_until(cx, "Open PR", |cx| has(cx, window, "review-open-pr"));
    click(cx, window, "review-open-pr");
    wait_until(cx, "the dialog", |cx| has(cx, window, "open-pr-dialog"));
    let (title, body) = SUGGESTED_PR.split_once("\n\n").unwrap();
    wait_until(cx, "the suggested title", |cx| {
        label_of(cx, window, "open-pr-title").as_deref() == Some(title)
    });
    assert_eq!(label_of(cx, window, "open-pr-body").as_deref(), Some(body));

    click(cx, window, "dialog-confirm");
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "open-pr-dialog")
    });
    let created = std::fs::read_to_string(s.tmp.path().join("state/created")).unwrap();
    assert!(created.contains(&format!("title={title}\n")), "{created}");
    assert!(created.contains(&format!("body={body}\n")), "{created}");
}

#[gpui_kit::test]
fn what_you_type_in_the_pr_dialog_is_never_replaced(cx: &mut TestAppContext) {
    let s = setup_suggesting();
    let (hold, go) = (s.tmp.path().join("pr-hold"), s.tmp.path().join("pr-go"));
    let (title, body) = SUGGESTED_PR.split_once("\n\n").unwrap();
    std::fs::write(&hold, "").unwrap();
    let (window, ws) = open_thread(cx, s.home.path(), &s.w);
    s.work(cx, &ws);
    s.review(cx, window, &ws);
    wait_until(cx, "Open PR", |cx| has(cx, window, "review-open-pr"));
    let open = |cx: &mut TestAppContext| {
        click(cx, window, "review-open-pr");
        wait_until(cx, "the dialog", |cx| has(cx, window, "open-pr-dialog"));
    };

    // Your description stays; the title you left takes the suggestion.
    open(cx);
    click(cx, window, "open-pr-body");
    type_text(cx, window, "My words");
    std::fs::write(&go, "").unwrap();
    wait_until(cx, "the suggested title", |cx| {
        label_of(cx, window, "open-pr-title").as_deref() == Some(title)
    });
    assert_eq!(
        label_of(cx, window, "open-pr-body").as_deref(),
        Some("My words")
    );
    click(cx, window, "dialog-cancel");
    wait_until(cx, "the dialog to close", |cx| {
        !has(cx, window, "open-pr-dialog")
    });

    // Your title stays; the empty description takes the suggestion.
    std::fs::remove_file(&go).unwrap();
    open(cx);
    retype(cx, window, "open-pr-title", "Mine");
    std::fs::write(&go, "").unwrap();
    wait_until(cx, "the suggested description", |cx| {
        label_of(cx, window, "open-pr-body").as_deref() == Some(body)
    });
    assert_eq!(
        label_of(cx, window, "open-pr-title").as_deref(),
        Some("Mine")
    );
}
