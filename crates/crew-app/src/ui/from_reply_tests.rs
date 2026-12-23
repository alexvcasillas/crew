use crew_core::event::RunStatus;
use crew_core::ids::{MessageId, ThreadId};
use crew_core::store::{Author, OriginFiles, StoredThread};
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Role, TestAppContext};

use super::dialog_tests::editing_world;
use super::from_reply::{NEW_THREAD, files_line};
use super::test_ui::{
    click, description_of, has, hover, label_of, press, shows_within, type_text, wait_until,
};
use super::thread_tests::{World, open_thread};
use super::workspace::{Place, Workspace};
use crate::test_support::{Daemon, fixture, short_home};

struct Try {
    _home: tempfile::TempDir,
    _tmp: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
    replies: Vec<MessageId>,
}

/// A thread with two runs, each adding a line to `notes.txt`.
fn two_replies(cx: &mut TestAppContext) -> Try {
    let home = short_home();
    let tmp = tempfile::tempdir().unwrap();
    let (daemon, w, _) = editing_world(
        home.path(),
        tmp.path(),
        &format!(
            "printf 'run\\n' >> notes.txt\ncat '{}'",
            fixture("edit_and_test.jsonl").display()
        ),
    );
    let (window, ws) = open_thread(cx, home.path(), &w);
    for n in 1..=2 {
        w.post(&format!("@Forge {n}"));
        wait_until(cx, "the run", |cx| done(cx, &ws, w.thread) == n);
    }
    let replies = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .filter(|m| matches!(m.author, Author::Agent(_)))
            .map(|m| m.id)
            .collect()
    });
    Try {
        _home: home,
        _tmp: tmp,
        _daemon: daemon,
        w,
        window,
        ws,
        replies,
    }
}

fn done(cx: &mut TestAppContext, ws: &Entity<Workspace>, thread: ThreadId) -> usize {
    ws.read_with(cx, |ws, _| {
        let runs = ws.state().thread_runs(thread);
        let replies = ws
            .state()
            .messages(thread)
            .iter()
            .filter(|m| matches!(m.author, Author::Agent(_)))
            .count();
        runs.iter()
            .filter(|r| r.status == RunStatus::Done)
            .count()
            .min(replies)
    })
}

impl Try {
    fn draft(&self, cx: &mut TestAppContext, reply: MessageId) {
        hover(cx, self.window, format!("message-{reply}"));
        click(cx, self.window, format!("message-new-thread-{reply}"));
        wait_until(cx, "the draft", |cx| {
            has(cx, self.window, "reply-draft") && has(cx, self.window, "earlier-toggle")
        });
    }

    fn go(&self, cx: &mut TestAppContext, thread: ThreadId) {
        cx.update_window(self.window, |_, window, cx| {
            self.ws.update(cx, |ws, cx| {
                ws.open_place(Place::Thread(thread), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        self.ws
            .read_with(cx, |ws, cx| ws.composer.read(cx).text(cx))
    }

    fn started(&self, cx: &mut TestAppContext) -> Vec<StoredThread> {
        self.ws.read_with(cx, |ws, _| {
            ws.state()
                .all_threads()
                .filter(|t| t.origin.is_some())
                .cloned()
                .collect()
        })
    }

    fn send(&self, cx: &mut TestAppContext, text: &str) -> StoredThread {
        let before = self.started(cx).len();
        click(cx, self.window, "composer-input");
        type_text(cx, self.window, text);
        click(cx, self.window, "composer-send");
        wait_until(cx, "the new thread", |cx| {
            self.started(cx).len() > before
                && self.ws.read_with(cx, |ws, _| ws.open_thread_id().is_some())
        });
        let id = self.ws.read_with(cx, |ws, _| ws.open_thread_id()).unwrap();
        self.started(cx).into_iter().find(|t| t.id == id).unwrap()
    }
}

#[gpui_kit::test]
fn the_button_opens_a_draft_and_makes_nothing(cx: &mut TestAppContext) {
    let t = two_replies(cx);
    t.draft(cx, t.replies[0]);
    assert!(t.started(cx).is_empty());
    assert!(has(cx, t.window, "reply-draft-title"));
    assert_eq!(
        label_of(cx, t.window, "origin-card").as_deref(),
        Some(
            format!(
                "From fix the login, up to Forge's reply at {}",
                t.ws.read_with(cx, |ws, _| super::common::clock(
                    ws.state()
                        .messages(t.w.thread)
                        .iter()
                        .find(|m| m.id == t.replies[0])
                        .unwrap()
                        .created_at
                ))
            )
            .as_str()
        )
    );
    wait_until(cx, "the files", |cx| {
        label_of(cx, t.window, "origin-files").as_deref()
            == Some("Files as they were then · 1 changed")
    });
    assert_eq!(
        label_of(cx, t.window, "composer-hint").as_deref(),
        Some("Starts in a new worktree")
    );
    click(cx, t.window, "reply-draft-discard");
    assert!(!has(cx, t.window, "reply-draft"));
    t.ws.read_with(cx, |ws, _| {
        assert_eq!(ws.open_thread_id(), Some(t.w.thread), "back where it began")
    });
}

#[gpui_kit::test]
fn the_button_works_from_the_keyboard(cx: &mut TestAppContext) {
    let t = two_replies(cx);
    let id = format!("message-new-thread-{}", t.replies[1]);
    assert_eq!(
        label_of(cx, t.window, id.clone()).as_deref(),
        Some(NEW_THREAD)
    );
    let mut reached = false;
    for _ in 0..80 {
        press(cx, t.window, "tab");
        reached = cx
            .update_window(t.window, |_, window, cx| {
                window.render_frame(cx);
                let button = window.find(id.clone());
                assert_eq!(button.role(), Some(Role::Button));
                button.focused() == Some(true)
            })
            .unwrap();
        if reached {
            break;
        }
    }
    assert!(reached, "Tab gets to the button");
    press(cx, t.window, "enter");
    assert!(has(cx, t.window, "reply-draft"));
}

#[gpui_kit::test]
fn sending_the_draft_starts_the_thread(cx: &mut TestAppContext) {
    let t = two_replies(cx);
    t.draft(cx, t.replies[0]);
    let made = t.send(cx, "Try it another way");
    assert_eq!(made.title, "Try it another way");
    let origin = made.origin.clone().unwrap();
    assert_eq!(origin.message, t.replies[0]);
    assert!(has(cx, t.window, "origin-card"));
    wait_until(cx, "the first run", |cx| done(cx, &t.ws, made.id) == 1);
    let path = t.ws.read_with(cx, |ws, _| {
        ws.state()
            .thread(made.id)
            .unwrap()
            .worktree
            .clone()
            .unwrap()
            .path
    });
    assert_eq!(
        std::fs::read_to_string(path.join("notes.txt")).unwrap(),
        "run\nrun\n",
        "one line from then, one from this run"
    );
    assert_eq!(t.text(cx), "");

    t.go(cx, t.w.thread);
    let line = format!("message-started-{}", t.replies[0]);
    assert!(shows_within(cx, t.window, line, "Try it another way"));
    assert!(!has(
        cx,
        t.window,
        format!("message-started-{}", t.replies[1])
    ));
    click(cx, t.window, format!("started-{}", made.id));
    t.ws.read_with(cx, |ws, _| assert_eq!(ws.open_thread_id(), Some(made.id)));
    click(cx, t.window, "origin-thread");
    t.ws.read_with(cx, |ws, _| {
        assert_eq!(ws.open_thread_id(), Some(t.w.thread))
    });
}

#[gpui_kit::test]
fn the_card_shows_and_hides_the_earlier_messages(cx: &mut TestAppContext) {
    let t = two_replies(cx);
    t.draft(cx, t.replies[0]);
    let body = format!("message-body-{}", t.replies[0]);
    let later = format!("message-body-{}", t.replies[1]);
    let toggle = |cx: &mut TestAppContext| label_of(cx, t.window, "earlier-toggle");
    assert_eq!(toggle(cx).as_deref(), Some("Show 2 messages"));
    assert!(!has(cx, t.window, body.clone()));
    click(cx, t.window, "earlier-toggle");
    assert_eq!(toggle(cx).as_deref(), Some("Hide"));
    assert!(has(cx, t.window, body.clone()));
    assert!(!has(cx, t.window, later.clone()), "only up to the reply");
    click(cx, t.window, "earlier-toggle");
    assert!(!has(cx, t.window, body.clone()));

    t.send(cx, "go");
    wait_until(cx, "the count", |cx| {
        toggle(cx).as_deref() == Some("Show 2 messages")
    });
    click(cx, t.window, "earlier-toggle");
    assert!(has(cx, t.window, body));
    assert!(!has(cx, t.window, later));
}

#[gpui_kit::test]
fn a_draft_you_leave_stays_in_the_sidebar_until_discarded(cx: &mut TestAppContext) {
    let t = two_replies(cx);
    click(cx, t.window, "sidebar-switch");
    t.draft(cx, t.replies[0]);
    assert_eq!(
        description_of(cx, t.window, "thread-row-draft").as_deref(),
        Some("Not sent yet")
    );
    t.go(cx, t.w.thread);
    assert!(
        !has(cx, t.window, "thread-row-draft"),
        "nothing was written"
    );

    t.draft(cx, t.replies[0]);
    type_text(cx, t.window, "half a thought");
    t.go(cx, t.w.thread);
    assert_eq!(t.text(cx), "");
    click(cx, t.window, "thread-row-draft");
    assert!(has(cx, t.window, "reply-draft"));
    assert_eq!(t.text(cx), "half a thought");
    click(cx, t.window, "reply-draft-discard");
    assert!(!has(cx, t.window, "thread-row-draft"));
    t.draft(cx, t.replies[0]);
    assert_eq!(t.text(cx), "", "discarded for good");
}

#[gpui_kit::test]
fn a_draft_crewd_refuses_keeps_its_text(cx: &mut TestAppContext) {
    let t = two_replies(cx);
    t.draft(cx, t.replies[0]);
    t.ws.update(cx, |ws, cx| {
        let mut draft = ws.reply_draft.unwrap();
        draft.message = MessageId::new();
        ws.reply_draft = Some(draft);
        cx.notify();
    });
    type_text(cx, t.window, "keep me");
    click(cx, t.window, "composer-send");
    wait_until(cx, "the text back", |cx| t.text(cx) == "keep me");
    assert!(has(cx, t.window, "reply-draft"));
    assert!(t.started(cx).is_empty());
}

#[gpui_kit::test]
fn an_archived_original_says_so(cx: &mut TestAppContext) {
    let t = two_replies(cx);
    t.draft(cx, t.replies[1]);
    t.send(cx, "go");
    let _: serde_json::Value = t.w.ask(Request::ArchiveThread {
        thread: t.w.thread,
        archived: true,
    });
    wait_until(cx, "the note", |cx| {
        label_of(cx, t.window, "origin-card")
            .is_some_and(|l| l.starts_with("From fix the login (archived), up to Forge's reply"))
    });
}

#[test]
fn the_files_line_says_where_they_come_from() {
    let then = |changed, gone: &[&str]| OriginFiles::Then {
        changed,
        gone: gone.iter().map(|g| g.to_string()).collect(),
    };
    let line = |files: &OriginFiles| files_line(files, "main");
    assert_eq!(
        line(&then(2, &[])),
        ("Files as they were then · 2 changed".into(), false)
    );
    assert_eq!(
        line(&then(0, &[])),
        ("Files as they were then".into(), false)
    );
    assert_eq!(
        line(&then(2, &["api", "web"])),
        (
            "Files as they were then · 2 changed. The ones in api and web are from `main`.".into(),
            true
        )
    );
    assert_eq!(
        line(&OriginFiles::Main { lost: true }),
        (
            "Files from `main`. The ones from then are gone.".into(),
            true
        )
    );
    assert_eq!(
        line(&OriginFiles::Main { lost: false }),
        ("Files from `main`".into(), false)
    );
    assert_eq!(
        line(&OriginFiles::Shared),
        (
            "Files as they are now, shared with the other thread".into(),
            true
        )
    );
}
