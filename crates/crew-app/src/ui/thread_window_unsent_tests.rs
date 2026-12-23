//! Nothing typed in a thread is lost when it changes windows, or its window closes.

use crew_core::event::RunStatus;
use crew_core::ids::{ApprovalId, RunId, ThreadId};
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, Window};
use serde_json::Value;

use super::inspector_tests::{hand_off, pending};
use super::pr_tests::Setup;
use super::review_tests::{drafts, line_row, reviewing_7};
use super::test_ui::{click, has, hover, press, type_text, wait_until};
use super::thread_tests::{agent, live_run};
use super::thread_window_tests::{Try, files, text, two_threads, two_threads_with_runs};
use super::workspace::Workspace;

type Shown = (AnyWindowHandle, Entity<Workspace>);

fn move_out(cx: &mut TestAppContext, (main, ws): &Shown, thread: ThreadId) -> Shown {
    act(cx, &(*main, ws.clone()), |ws, window, cx| {
        ws.open_in_window(thread, window, cx)
    });
    cx.run_until_parked();
    ws.read_with(cx, |ws, _| ws.windows.of(thread))
        .expect("the thread's window")
}

fn act(
    cx: &mut TestAppContext,
    (window, ws): &Shown,
    f: impl FnOnce(&mut Workspace, &mut Window, &mut gpui_kit::Context<Workspace>),
) {
    cx.update_window(*window, |_, window, cx| {
        ws.update(cx, |ws, cx| f(ws, window, cx));
    })
    .unwrap();
}

/// Before anything crewd answered is taken in.
fn close_at_once(cx: &mut TestAppContext, own: &Shown) {
    act(cx, own, |ws, window, cx| ws.close_window(window, cx));
}

fn close(cx: &mut TestAppContext, (window, _): &Shown) {
    press(cx, *window, "cmd-w");
    cx.run_until_parked();
}

fn error(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<String> {
    ws.read_with(cx, |ws, _| ws.last_error.as_ref().map(|e| e.to_string()))
}

/// Forge works, and "@Forge one" waits behind it.
fn queued(cx: &mut TestAppContext, t: &Try) -> RunId {
    t.w.post("@Forge wait");
    live_run(cx, &t.ws, t.w.thread);
    t.w.post("@Forge one");
    let mut found = None;
    wait_until(cx, "a queued run", |cx| {
        found = t.ws.read_with(cx, |ws, _| {
            let runs = ws.state().thread_runs(t.w.thread);
            runs.iter()
                .find(|r| r.status == RunStatus::Queued)
                .map(|r| r.id)
        });
        found.is_some_and(|run| has(cx, t.main, format!("queued-{run}")))
    });
    found.unwrap()
}

fn edit_queued(cx: &mut TestAppContext, (window, ws): &Shown, run: RunId, more: &str) {
    hover(cx, *window, format!("queued-{run}"));
    click(cx, *window, format!("queued-edit-{run}"));
    wait_until(cx, "the editor", |cx| {
        ws.read_with(cx, |ws, cx| ws.queued_edit_text(cx).is_some())
    });
    press(cx, *window, "cmd-down");
    type_text(cx, *window, more);
}

fn queued_text(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<String> {
    ws.read_with(cx, |ws, cx| ws.queued_edit_text(cx))
}

#[gpui_kit::test]
fn a_queued_message_being_edited_goes_along(cx: &mut TestAppContext) {
    let t = two_threads_with_runs(cx);
    let main = (t.main, t.ws.clone());
    let run = queued(cx, &t);
    edit_queued(cx, &main, run, " more");
    let own = t.move_out(cx, t.w.thread);
    assert_eq!(queued_text(cx, &own.1).as_deref(), Some("@Forge one more"));
    assert!(has(cx, own.0, "queued-editor"));

    type_text(cx, own.0, " still");
    close(cx, &own);
    t.go(cx, t.w.thread);
    assert_eq!(
        queued_text(cx, &t.ws).as_deref(),
        Some("@Forge one more still")
    );
}

#[gpui_kit::test]
fn an_edit_whose_run_started_meanwhile_is_in_the_message_box(cx: &mut TestAppContext) {
    let t = two_threads_with_runs(cx);
    let run = queued(cx, &t);
    let own = t.move_out(cx, t.w.thread);
    edit_queued(cx, &own, run, " more");
    close(cx, &own);
    let () = t.w.ask(Request::StopThread { thread: t.w.thread });
    wait_until(cx, "the run gone from the queue", |cx| {
        t.ws.read_with(cx, |ws, _| {
            ws.state()
                .run(run)
                .is_none_or(|r| r.status != RunStatus::Queued)
        })
    });
    t.go(cx, t.w.thread);
    assert_eq!(queued_text(cx, &t.ws), None);
    assert_eq!(text(cx, &t.ws), "@Forge one more");
}

#[gpui_kit::test]
fn an_edit_refused_after_its_window_closed_is_kept(cx: &mut TestAppContext) {
    let t = two_threads_with_runs(cx);
    let run = queued(cx, &t);
    let own = t.move_out(cx, t.w.thread);
    edit_queued(cx, &own, run, " more");
    // The window doesn't know yet.
    let () = t.w.ask(Request::StopThread { thread: t.w.thread });
    act(cx, &own, |ws, window, cx| ws.save_queued_edit(window, cx));
    close_at_once(cx, &own);
    wait_until(cx, "the refusal", |cx| error(cx, &t.ws).is_some());
    t.go(cx, t.w.thread);
    assert_eq!(text(cx, &t.ws), "@Forge one more");
}

#[gpui_kit::test]
fn a_message_taken_back_as_its_window_closed_is_kept(cx: &mut TestAppContext) {
    let t = two_threads_with_runs(cx);
    let run = queued(cx, &t);
    let own = t.move_out(cx, t.w.thread);
    act(cx, &own, |ws, window, cx| ws.take_back(run, window, cx));
    close_at_once(cx, &own);
    wait_until(cx, "it taken back", |cx| {
        t.ws.read_with(cx, |ws, _| ws.state().run(run).is_none())
    });
    t.go(cx, t.w.thread);
    wait_until(cx, "its text", |cx| text(cx, &t.ws) == "@Forge one");
}

#[gpui_kit::test]
fn a_file_checked_after_its_window_closed_joins_the_draft(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("plan.txt");
    std::fs::write(&file, "the plan").unwrap();
    let own = t.move_out(cx, t.w.thread);
    act(cx, &own, |ws, window, cx| {
        let incoming = vec![super::attach::Incoming::Path(file)];
        ws.attach_files(incoming, window, cx);
    });
    close_at_once(cx, &own);
    t.go(cx, t.w.thread);
    wait_until(cx, "the file", |cx| files(cx, &t.ws) == ["plan.txt"]);
}

#[gpui_kit::test]
fn a_failure_after_its_window_closed_is_told(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let other = t.move_out(cx, t.other);
    let own = t.move_out(cx, t.w.thread);
    let refused = Request::TakeBack { run: RunId::new() };
    act(cx, &own, |ws, window, cx| {
        ws.request(refused.clone(), window, cx)
    });
    close_at_once(cx, &own);
    wait_until(cx, "the error in the main window", |cx| {
        error(cx, &t.ws).is_some()
    });

    // The hidden main window would tell nobody.
    let own = t.move_out(cx, t.w.thread);
    close(cx, &(t.main, t.ws.clone()));
    act(cx, &own, |ws, window, cx| ws.request(refused, window, cx));
    close_at_once(cx, &own);
    wait_until(cx, "the error in the other window", |cx| {
        error(cx, &other.1).is_some()
    });
}

/// Forge asks to hand off to Scout.
fn handing_off(cx: &mut TestAppContext) -> (Try, ApprovalId) {
    let t = two_threads_with_runs(cx);
    t.w.ask::<Value>(Request::CreateAgent {
        spec: agent("Scout", "Scout things"),
    });
    t.w.post("@Forge go");
    let run = live_run(cx, &t.ws, t.w.thread);
    hand_off(&t.w, run, "Scout", "check the edit");
    let id = pending(cx, &t.ws, t.w.thread);
    (t, id)
}

fn edit_brief(cx: &mut TestAppContext, (window, _): &Shown, id: ApprovalId) {
    wait_until(cx, "the card", |cx| {
        has(cx, *window, format!("approval-edit-{id}"))
    });
    click(cx, *window, format!("approval-edit-{id}"));
    press(cx, *window, "cmd-a");
    type_text(cx, *window, "only the README");
}

fn brief(cx: &mut TestAppContext, ws: &Entity<Workspace>, id: ApprovalId) -> Option<String> {
    ws.read_with(cx, |ws, cx| ws.edited_brief(id, cx))
}

#[gpui_kit::test]
fn a_brief_being_edited_goes_along(cx: &mut TestAppContext) {
    let (t, id) = handing_off(cx);
    edit_brief(cx, &(t.main, t.ws.clone()), id);
    let own = t.move_out(cx, t.w.thread);
    assert_eq!(brief(cx, &own.1, id).as_deref(), Some("only the README"));
    assert!(has(cx, own.0, format!("approval-brief-editor-{id}")));

    type_text(cx, own.0, " please");
    close(cx, &own);
    t.go(cx, t.w.thread);
    assert_eq!(
        brief(cx, &t.ws, id).as_deref(),
        Some("only the README please")
    );
}

#[gpui_kit::test]
fn a_brief_answered_meanwhile_is_in_the_message_box(cx: &mut TestAppContext) {
    let (t, id) = handing_off(cx);
    let own = t.move_out(cx, t.w.thread);
    edit_brief(cx, &own, id);
    close(cx, &own);
    t.w.ask::<Value>(Request::Decide {
        approval: id,
        approve: false,
        brief: None,
    });
    wait_until(cx, "the answer", |cx| {
        t.ws.read_with(cx, |ws, _| {
            ws.state().pending_approvals(t.w.thread).is_empty()
        })
    });
    t.go(cx, t.w.thread);
    assert_eq!(text(cx, &t.ws), "only the README");
}

#[gpui_kit::test]
fn a_brief_refused_after_its_window_closed_is_kept(cx: &mut TestAppContext) {
    let (t, id) = handing_off(cx);
    let own = t.move_out(cx, t.w.thread);
    edit_brief(cx, &own, id);
    t.w.ask::<Value>(Request::Decide {
        approval: id,
        approve: false,
        brief: None,
    });
    act(cx, &own, |ws, window, cx| ws.approve_latest(window, cx));
    close_at_once(cx, &own);
    wait_until(cx, "the refusal", |cx| error(cx, &t.ws).is_some());
    t.go(cx, t.w.thread);
    assert_eq!(text(cx, &t.ws), "only the README");
}

fn comment_on(cx: &mut TestAppContext, (window, ws): &Shown, comment: &str) {
    let row = line_row(cx, ws, 1);
    hover(cx, *window, ("diff-row", row));
    click(cx, *window, ("review-line-add", row));
    wait_until(cx, "the editor", |cx| has(cx, *window, "draft-editor"));
    type_text(cx, *window, comment);
}

fn comment(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<String> {
    ws.read_with(cx, |ws, cx| {
        let review = ws.review.as_ref()?;
        review.spot.as_ref()?;
        Some(review.draft_input.read(cx).value().to_string())
    })
}

fn reviewing(cx: &mut TestAppContext) -> (Setup, Shown, ThreadId) {
    let (s, window, ws, thread) = reviewing_7(cx, false);
    (s, (window, ws), thread)
}

fn go(cx: &mut TestAppContext, main: &Shown, thread: ThreadId) {
    act(cx, main, |ws, window, cx| {
        ws.open_place(super::workspace::Place::Thread(thread), window, cx)
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_half_written_comment_goes_along(cx: &mut TestAppContext) {
    let (_s, main, thread) = reviewing(cx);
    comment_on(cx, &main, "Why");
    let own = move_out(cx, &main, thread);
    assert_eq!(comment(cx, &own.1).as_deref(), Some("Why"));
    wait_until(cx, "it on its line", |cx| has(cx, own.0, "draft-editor"));

    type_text(cx, own.0, " this?");
    close(cx, &own);
    go(cx, &main, thread);
    assert_eq!(comment(cx, &main.1).as_deref(), Some("Why this?"));
    wait_until(cx, "it on its line", |cx| has(cx, main.0, "draft-editor"));
    click(cx, main.0, "draft-editor-save");
    wait_until(cx, "the draft", |cx| {
        drafts(cx, &main.1, thread)
            .iter()
            .any(|d| (d.line, d.body.as_str()) == (1, "Why this?"))
    });
}

#[gpui_kit::test]
fn an_unsaved_summary_goes_along(cx: &mut TestAppContext) {
    let (_s, main, thread) = reviewing(cx);
    let own = move_out(cx, &main, thread);
    act(cx, &own, |ws, window, cx| {
        ws.open_review(thread, window, cx)
    });
    act(cx, &own, |ws, window, cx| {
        let input = ws.review.as_ref().unwrap().summary.clone();
        input.update(cx, |input, cx| input.set_value("Close, but", window, cx));
    });
    close(cx, &own);
    go(cx, &main, thread);
    let summary = main.1.read_with(cx, |ws, cx| ws.review_summary_text(cx));
    assert_eq!(summary, "Close, but");
}

/// You edit a draft an agent drops.
fn editing_a_dropped_draft(cx: &mut TestAppContext, s: &Setup, own: &Shown, thread: ThreadId) {
    act(cx, own, |ws, window, cx| ws.open_review(thread, window, cx));
    wait_until(cx, "the lines", |cx| {
        own.1.read_with(cx, |ws, _| ws.review_line_row(1).is_some())
    });
    comment_on(cx, own, "Why this?");
    click(cx, own.0, "draft-editor-save");
    wait_until(cx, "the draft", |cx| has(cx, own.0, ("draft", 0usize)));
    click(cx, own.0, ("draft-edit", 0usize));
    wait_until(cx, "the editor", |cx| has(cx, own.0, "draft-editor"));
    type_text(cx, own.0, " Really?");
    let draft = drafts(cx, &own.1, thread)[0].id;
    s.w.ask::<Value>(Request::DropDraft { draft });
}

#[gpui_kit::test]
fn a_draft_dropped_while_its_window_was_closed_is_a_new_comment(cx: &mut TestAppContext) {
    let (s, main, thread) = reviewing(cx);
    let own = move_out(cx, &main, thread);
    editing_a_dropped_draft(cx, &s, &own, thread);
    close(cx, &own);
    wait_until(cx, "it dropped", |cx| {
        drafts(cx, &main.1, thread).is_empty()
    });
    go(cx, &main, thread);
    assert_eq!(comment(cx, &main.1).as_deref(), Some("Why this? Really?"));
    wait_until(cx, "the editor", |cx| has(cx, main.0, "draft-editor"));
    click(cx, main.0, "draft-editor-save");
    wait_until(cx, "the draft", |cx| drafts(cx, &main.1, thread).len() == 1);
}

#[gpui_kit::test]
fn a_refused_comment_stays_in_its_editor(cx: &mut TestAppContext) {
    let (s, main, thread) = reviewing(cx);
    editing_a_dropped_draft(cx, &s, &main, thread);
    act(cx, &main, |ws, window, cx| ws.save_draft(window, cx));
    wait_until(cx, "the refusal", |cx| {
        main.1.read_with(cx, |ws, _| {
            ws.review.as_ref().is_some_and(|r| r.draft_error.is_some())
        })
    });
    assert_eq!(comment(cx, &main.1).as_deref(), Some("Why this? Really?"));
}

#[gpui_kit::test]
fn a_comment_refused_after_its_window_closed_is_in_the_message_box(cx: &mut TestAppContext) {
    let (s, main, thread) = reviewing(cx);
    let own = move_out(cx, &main, thread);
    editing_a_dropped_draft(cx, &s, &own, thread);
    act(cx, &own, |ws, window, cx| ws.save_draft(window, cx));
    close_at_once(cx, &own);
    wait_until(cx, "the refusal", |cx| error(cx, &main.1).is_some());
    go(cx, &main, thread);
    assert_eq!(text(cx, &main.1), "Why this? Really?");
}

#[gpui_kit::test]
fn a_window_with_an_open_dialog_stays(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    act(cx, &(window, own), |ws, window, cx| {
        ws.open_rename_dialog(t.w.thread, window, cx)
    });
    wait_until(cx, "the dialog", |cx| has(cx, window, "rename-title"));
    let closed = gpui_kit::VisualTestContext::from_window(window, cx).simulate_close();
    assert!(!closed, "what you typed there would be lost");
    assert!(t.window_of(cx, t.w.thread).is_some());

    // Nothing is left to rename.
    t.w.ask::<Value>(Request::RemoveProject {
        project: t.w.project,
    });
    wait_until(cx, "the window closed", |cx| {
        t.window_of(cx, t.w.thread).is_none()
    });
}
