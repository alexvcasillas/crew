use crew_core::ids::ThreadId;
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::test_ui::{click, has, shows, type_text, wait_until};
use super::thread_tests::{World, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, short_home};

struct Try {
    _home: tempfile::TempDir,
    _tmp: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    other: ThreadId,
    main: AnyWindowHandle,
    ws: Entity<Workspace>,
}

/// Two threads in a channel, the first open in the main window.
fn two_threads(cx: &mut TestAppContext) -> Try {
    let home = short_home();
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), tmp.path(), &["Forge"]);
    let other = w.ask(Request::CreateThread {
        channel: w.channel,
        title: "The other one".into(),
        first_line: false,
    });
    let (main, ws) = open_thread(cx, home.path(), &w);
    Try {
        _home: home,
        _tmp: tmp,
        _daemon: daemon,
        w,
        other,
        main,
        ws,
    }
}

impl Try {
    fn move_out(
        &self,
        cx: &mut TestAppContext,
        thread: ThreadId,
    ) -> (AnyWindowHandle, Entity<Workspace>) {
        cx.update_window(self.main, |_, window, cx| {
            self.ws
                .update(cx, |ws, cx| ws.open_in_window(thread, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        self.window_of(cx, thread).expect("the thread's window")
    }

    fn window_of(
        &self,
        cx: &mut TestAppContext,
        thread: ThreadId,
    ) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        self.ws.read_with(cx, |ws, _| ws.windows.of(thread))
    }
}

#[gpui_kit::test]
fn a_thread_moves_to_its_own_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    assert_eq!(cx.windows().len(), 2);
    wait_until(cx, "the thread", |cx| has(cx, window, "thread-messages"));
    assert!(has(cx, window, "composer-input"));
    for gone in ["sidebar", "title-search", "status-bar", "thread-own-window"] {
        assert!(!has(cx, window, gone), "{gone}");
    }
    assert!(!has(cx, window, "inspector"), "closed at first");
    click(cx, window, "toggle-activity");
    assert!(has(cx, window, "inspector"));

    // One copy of the state, and the main window shows the channel.
    let shared = own.read_with(cx, |own, cx| {
        std::ptr::eq(own.state(), t.ws.read(cx).state())
    });
    assert!(shared);
    assert_eq!(t.ws.read_with(cx, |ws, _| ws.open_thread_id()), None);
    assert!(has(cx, t.main, "channel-view"));
}

#[gpui_kit::test]
fn a_thread_has_one_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (first, _) = t.move_out(cx, t.w.thread);
    let (again, _) = t.move_out(cx, t.w.thread);
    assert_eq!(first, again);
    t.move_out(cx, t.other);
    assert_eq!(cx.windows().len(), 3);
}

#[gpui_kit::test]
fn a_message_shows_in_the_threads_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    click(cx, window, "composer-input");
    type_text(cx, window, "hello from its window");
    click(cx, window, "composer-send");
    wait_until(cx, "the message", |cx| {
        own.read_with(cx, |own, _| {
            own.state()
                .messages(t.w.thread)
                .iter()
                .any(|m| m.body == "hello from its window")
        })
    });
    wait_until(cx, "it drawn", |cx| {
        shows(cx, window, "hello from its window")
    });
}
