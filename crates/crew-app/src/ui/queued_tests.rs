use crew_core::event::RunStatus;
use crew_core::ids::{MessageId, RunId};
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

use super::test_ui::{
    click, description_of, has, hover, label_of, press, type_text, wait_to_show, wait_until,
};
use super::thread_tests::{World, go_to, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, short_home};

/// Forge works on "@Forge wait" while "@Forge one" and "@Forge two" wait behind it.
struct Queue {
    _tmp: tempfile::TempDir,
    _home: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
    asks: Vec<MessageId>,
}

impl Queue {
    fn start(cx: &mut TestAppContext) -> Queue {
        let tmp = tempfile::tempdir().unwrap();
        let claude = fake_claude(tmp.path(), "exec sleep 60");
        let home = short_home();
        let daemon = Daemon::start_with(home.path().to_path_buf(), claude);
        let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
        let (window, ws) = open_thread(cx, home.path(), &w);
        let asks: Vec<MessageId> = ["@Forge wait", "@Forge one", "@Forge two"]
            .iter()
            .map(|body| {
                w.ask(Request::PostMessage {
                    thread: w.thread,
                    body: (*body).into(),
                    skill: None,
                    model_override: None,
                    attachments: vec![],
                })
            })
            .collect();
        let q = Queue {
            _tmp: tmp,
            _home: home,
            _daemon: daemon,
            w,
            window,
            ws,
            asks,
        };
        wait_until(cx, "Forge working with two queued", |cx| {
            q.status(cx, 0) == Some(RunStatus::Working)
                && q.status(cx, 2) == Some(RunStatus::Queued)
                && q.run(cx, 2)
                    .is_some_and(|run| has(cx, q.window, format!("queued-{run}")))
        });
        q
    }

    fn run(&self, cx: &mut TestAppContext, ask: usize) -> Option<RunId> {
        let message = self.asks[ask];
        self.ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(self.w.thread)
                .iter()
                .find(|r| r.message == Some(message))
                .map(|r| r.id)
        })
    }

    fn status(&self, cx: &mut TestAppContext, ask: usize) -> Option<RunStatus> {
        let run = self.run(cx, ask)?;
        self.ws
            .read_with(cx, |ws, _| ws.state().run(run).map(|r| r.status.clone()))
    }

    fn body(&self, cx: &mut TestAppContext, ask: usize) -> Option<(String, bool)> {
        let message = self.asks[ask];
        self.ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(self.w.thread)
                .iter()
                .find(|m| m.id == message)
                .map(|m| (m.body.clone(), m.edited))
        })
    }

    fn composer_text(&self, cx: &mut TestAppContext) -> String {
        self.ws
            .read_with(cx, |ws, cx| ws.composer.read(cx).text(cx))
    }

    fn stop(&self) {
        let () = self.w.ask(Request::StopThread {
            thread: self.w.thread,
        });
    }
}

#[gpui_kit::test]
fn hovering_a_queued_line_shows_its_actions_and_steer_now_only_on_the_next(
    cx: &mut TestAppContext,
) {
    let q = Queue::start(cx);
    let (next, second) = (q.run(cx, 1).unwrap(), q.run(cx, 2).unwrap());
    assert!(!has(cx, q.window, format!("queued-edit-{next}")));
    assert!(!has(cx, q.window, format!("run-stop-{next}")), "no Stop");

    hover(cx, q.window, format!("queued-{next}"));
    for action in ["edit", "take-back", "steer"] {
        assert!(
            has(cx, q.window, format!("queued-{action}-{next}")),
            "{action}"
        );
    }
    let steer = format!("queued-steer-{next}");
    assert_eq!(
        label_of(cx, q.window, steer.clone()).as_deref(),
        Some("Steer now")
    );
    assert_eq!(
        description_of(cx, q.window, steer.clone()).as_deref(),
        Some("Stop Forge's current run and start this now")
    );

    hover(cx, q.window, format!("queued-{second}"));
    assert!(has(cx, q.window, format!("queued-edit-{second}")));
    assert!(has(cx, q.window, format!("queued-take-back-{second}")));
    assert!(!has(cx, q.window, format!("queued-steer-{second}")));

    hover(cx, q.window, format!("queued-{next}"));
    click(cx, q.window, steer);
    wait_to_show(
        cx,
        q.window,
        "Stopped to take your new message. Its changes so far are kept.",
    );
    wait_until(cx, "the steered run working", |cx| {
        q.status(cx, 1) == Some(RunStatus::Working)
    });
    q.stop();
}

#[gpui_kit::test]
fn editing_a_queued_message_saves_it_and_marks_it_edited(cx: &mut TestAppContext) {
    let q = Queue::start(cx);
    let run = q.run(cx, 1).unwrap();
    hover(cx, q.window, format!("queued-{run}"));
    click(cx, q.window, format!("queued-edit-{run}"));
    assert!(has(cx, q.window, "queued-editor"));
    assert_eq!(
        q.ws.read_with(cx, |ws, cx| ws.queued_edit_text(cx)),
        Some("@Forge one".to_string()),
        "prefilled"
    );

    type_text(cx, q.window, ", but smaller");
    press(cx, q.window, "cmd-enter");
    wait_until(cx, "the edit saved", |cx| {
        q.body(cx, 1) == Some(("@Forge one, but smaller".to_string(), true))
    });
    assert!(!has(cx, q.window, "queued-editor"));
    let time = label_of(cx, q.window, format!("message-time-{}", q.asks[1])).unwrap();
    assert!(time.ends_with("· edited"), "{time}");

    hover(cx, q.window, format!("queued-{run}"));
    click(cx, q.window, format!("queued-edit-{run}"));
    type_text(cx, q.window, " again");
    press(cx, q.window, "escape");
    assert!(!has(cx, q.window, "queued-editor"), "Esc cancels");
    assert_eq!(
        q.body(cx, 1),
        Some(("@Forge one, but smaller".to_string(), true))
    );
    q.stop();
}

#[gpui_kit::test]
fn taking_back_a_queued_message_puts_it_in_the_message_box(cx: &mut TestAppContext) {
    let q = Queue::start(cx);
    let run = q.run(cx, 1).unwrap();
    hover(cx, q.window, format!("queued-{run}"));
    click(cx, q.window, format!("queued-take-back-{run}"));
    wait_until(cx, "the text back in the box", |cx| {
        q.composer_text(cx) == "@Forge one"
    });
    wait_until(cx, "the message gone", |cx| q.body(cx, 1).is_none());
    assert!(q.run(cx, 1).is_none(), "its run went with it");
    assert!(!has(cx, q.window, format!("queued-{run}")));
    q.stop();
}

#[gpui_kit::test]
fn option_up_in_an_empty_box_edits_the_latest_queued_message(cx: &mut TestAppContext) {
    let q = Queue::start(cx);
    click(cx, q.window, "composer-input");
    press(cx, q.window, "alt-up");
    assert!(has(cx, q.window, "queued-editor"));
    assert_eq!(
        q.ws.read_with(cx, |ws, cx| ws.queued_edit_text(cx)),
        Some("@Forge two".to_string())
    );
    press(cx, q.window, "escape");

    click(cx, q.window, "composer-input");
    type_text(cx, q.window, "draft");
    press(cx, q.window, "alt-up");
    assert!(
        !has(cx, q.window, "queued-editor"),
        "only from an empty box"
    );
    q.stop();
}

impl Queue {
    fn open_editor(&self, cx: &mut TestAppContext, ask: usize) {
        let run = self.run(cx, ask).unwrap();
        hover(cx, self.window, format!("queued-{run}"));
        click(cx, self.window, format!("queued-edit-{run}"));
        assert!(has(cx, self.window, "queued-editor"));
    }

    fn last_error(&self, cx: &mut TestAppContext) -> Option<String> {
        self.ws
            .read_with(cx, |ws, _| ws.last_error.as_ref().map(|e| e.to_string()))
    }
}

#[gpui_kit::test]
fn a_refused_edit_stays_in_its_editor(cx: &mut TestAppContext) {
    let q = Queue::start(cx);
    q.open_editor(cx, 1);
    press(cx, q.window, "cmd-a");
    type_text(cx, q.window, "@Nobody one");
    press(cx, q.window, "cmd-enter");
    wait_until(cx, "the refusal", |cx| {
        q.last_error(cx).as_deref() == Some("Take it back to change who it's for.")
    });
    assert!(has(cx, q.window, "queued-editor"));
    assert_eq!(
        q.ws.read_with(cx, |ws, cx| ws.queued_edit_text(cx)),
        Some("@Nobody one".to_string())
    );
    assert_eq!(q.body(cx, 1), Some(("@Forge one".to_string(), false)));
    q.stop();
}

#[gpui_kit::test]
fn an_edit_too_late_goes_to_the_message_box(cx: &mut TestAppContext) {
    let q = Queue::start(cx);
    q.open_editor(cx, 1);
    type_text(cx, q.window, " more");
    let working = q.run(cx, 0).unwrap();
    let () = q.w.ask(Request::StopRun { run: working });
    wait_until(cx, "the next run started", |cx| {
        q.status(cx, 1) == Some(RunStatus::Working)
    });
    press(cx, q.window, "cmd-enter");
    wait_until(cx, "the text in the message box", |cx| {
        q.composer_text(cx) == "@Forge one more"
    });
    assert!(!has(cx, q.window, "queued-editor"));
    assert_eq!(
        q.last_error(cx).as_deref(),
        Some("Forge already started on this.")
    );
    q.stop();
}

#[gpui_kit::test]
fn leaving_the_thread_closes_its_editor(cx: &mut TestAppContext) {
    let q = Queue::start(cx);
    let other: crew_core::ids::ThreadId = q.w.ask(Request::CreateThread {
        channel: q.w.channel,
        title: "another thing".into(),
        first_line: false,
    });
    q.open_editor(cx, 1);
    type_text(cx, q.window, " more");
    go_to(cx, q.window, &q.ws, q.w.channel, other);
    assert!(
        q.ws.read_with(cx, |ws, cx| ws.queued_edit_text(cx))
            .is_none()
    );
    press(cx, q.window, "cmd-enter");
    go_to(cx, q.window, &q.ws, q.w.channel, q.w.thread);
    assert!(!has(cx, q.window, "queued-editor"));
    assert_eq!(q.body(cx, 1), Some(("@Forge one".to_string(), false)));
    q.stop();
}
