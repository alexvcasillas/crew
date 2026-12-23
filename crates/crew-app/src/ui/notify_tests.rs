//! macOS notifications, through the test platform's record of them.

use crew_core::ids::ThreadId;
use crew_proto::Request;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, SystemNotificationResponse, TestAppContext,
    VisualTestContext,
};

use super::inspector_tests::{answer_of, ask_permission, pending, start_forge, waiting_claude};
use super::test_ui::{click, open_channel, wait_until};
use super::thread_tests::{World, open_thread, world};
use super::workspace::{Place, Workspace};
use crate::test_support::{Daemon, short_home};

struct Setup {
    tmp: tempfile::TempDir,
    _home: tempfile::TempDir,
    _daemon: Daemon,
    w: World,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
}

fn setup(cx: &mut TestAppContext) -> Setup {
    cx.update(|cx| cx.set_app_identity("dev.crew.test", "Crew"));
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    Setup {
        tmp,
        _home: home,
        _daemon: daemon,
        w,
        window,
        ws,
    }
}

impl Setup {
    fn title(&self, cx: &mut TestAppContext) -> String {
        let thread = self.w.thread;
        self.ws
            .read_with(cx, |ws, _| ws.state().thread(thread).unwrap().title.clone())
    }

    fn go(&self) {
        std::fs::write(self.tmp.path().join("go"), "").unwrap();
    }
}

fn background(cx: &mut TestAppContext, window: AnyWindowHandle) {
    VisualTestContext::from_window(window, cx).deactivate_window();
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[gpui_kit::test]
fn an_ask_in_the_background_says_what_it_wants_and_goes_once_answered(cx: &mut TestAppContext) {
    let s = setup(cx);
    let run = start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    background(cx, s.window);

    let answer = ask_permission(
        &s.w,
        run,
        serde_json::json!({"command": "cargo test -p crewd"}),
    );
    let id = pending(cx, &s.ws, s.w.thread);
    wait_until(cx, "the notification", |cx| {
        !cx.shown_system_notifications().is_empty()
    });
    let shown = cx.shown_system_notifications();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(
        shown[0].title.as_ref(),
        format!("Forge needs you · {}", s.title(cx))
    );
    assert_eq!(shown[0].body.as_ref(), "Bash: cargo test -p crewd");
    let tag = shown[0].tag.clone();

    open_channel(cx, s.window, s.w.channel);
    assert_eq!(s.ws.read_with(cx, |ws, _| ws.open_thread_id()), None);
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: tag.clone(),
        action_id: None,
    });
    wait_until(cx, "the thread opened", |cx| {
        s.ws.read_with(cx, |ws, _| ws.open_thread_id()) == Some(s.w.thread)
    });

    click(cx, s.window, format!("approval-allow-{id}"));
    assert!(answer_of(cx, &answer).allow);
    wait_until(cx, "the notification cleared", |cx| {
        cx.dismissed_system_notifications().contains(&tag)
    });
    s.go();
}

#[gpui_kit::test]
fn nothing_is_sent_while_crew_is_in_front(cx: &mut TestAppContext) {
    let s = setup(cx);
    cx.update_window(s.window, |_, window, _| window.activate_window())
        .unwrap();
    let run = start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    let answer = ask_permission(&s.w, run, serde_json::json!({"command": "ls"}));
    let id = pending(cx, &s.ws, s.w.thread);
    settle(cx);
    assert!(cx.shown_system_notifications().is_empty());
    click(cx, s.window, format!("approval-allow-{id}"));
    answer_of(cx, &answer);
    s.go();
    settle(cx);
    assert!(
        cx.shown_system_notifications().is_empty(),
        "nor when it ends"
    );
}

#[gpui_kit::test]
fn a_run_that_ends_in_the_background_says_so(cx: &mut TestAppContext) {
    let s = setup(cx);
    start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    background(cx, s.window);
    s.go();
    wait_until(cx, "the notification", |cx| {
        !cx.shown_system_notifications().is_empty()
    });
    let shown = cx.shown_system_notifications();
    assert_eq!(
        shown[0].title.as_ref(),
        format!("Forge finished · {}", s.title(cx))
    );
    assert_eq!(shown[0].body.as_ref(), "ok");
}

#[gpui_kit::test]
fn the_settings_turn_each_kind_off(cx: &mut TestAppContext) {
    let s = setup(cx);
    s.ws.update(cx, |ws, cx| {
        ws.set_notify(
            crate::prefs::NotifyPrefs {
                asks: false,
                runs: false,
            },
            cx,
        )
    });
    let run = start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    background(cx, s.window);
    let answer = ask_permission(&s.w, run, serde_json::json!({"command": "ls"}));
    pending(cx, &s.ws, s.w.thread);
    s.go();
    drop(answer);
    settle(cx);
    assert!(cx.shown_system_notifications().is_empty());
}

#[gpui_kit::test]
fn the_switches_in_general_are_saved(cx: &mut TestAppContext) {
    let s = setup(cx);
    super::test_ui::press(cx, s.window, "cmd-,");
    wait_until(cx, "the switch", |cx| {
        super::test_ui::has(cx, s.window, "settings-notify-asks")
    });
    assert_eq!(
        super::test_ui::label_of(cx, s.window, "settings-notify-asks").as_deref(),
        Some("When an agent needs me")
    );
    click(cx, s.window, "settings-notify-runs");
    wait_until(cx, "saved", |_| {
        crate::prefs::NotifyPrefs::load(s._home.path())
            == crate::prefs::NotifyPrefs {
                asks: true,
                runs: false,
            }
    });
}

#[gpui_kit::test]
fn a_click_closes_settings_to_show_the_thread(cx: &mut TestAppContext) {
    let s = setup(cx);
    let run = start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    super::test_ui::press(cx, s.window, "cmd-,");
    wait_until(cx, "settings", |cx| {
        s.ws.read_with(cx, |ws, _| ws.settings.is_some())
    });
    background(cx, s.window);
    let _answer = ask_permission(&s.w, run, serde_json::json!({"command": "ls"}));
    pending(cx, &s.ws, s.w.thread);
    wait_until(cx, "the notification", |cx| {
        !cx.shown_system_notifications().is_empty()
    });
    let tag = cx.shown_system_notifications()[0].tag.clone();
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag,
        action_id: None,
    });
    wait_until(cx, "settings closed on the thread", |cx| {
        s.ws.read_with(cx, |ws, _| {
            ws.settings.is_none() && ws.open_thread_id() == Some(s.w.thread)
        })
    });
    s.go();
}

#[gpui_kit::test]
fn a_run_is_told_once_even_when_crewd_sends_its_end_again(cx: &mut TestAppContext) {
    let s = setup(cx);
    start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    background(cx, s.window);
    s.go();
    wait_until(cx, "the notification", |cx| {
        !cx.shown_system_notifications().is_empty()
    });
    let root = s.tmp.path().join("repo");
    let () = s.w.ask(crew_proto::Request::RemoveProject {
        project: s.w.project,
    });
    let _: crew_core::ids::ProjectId = s.w.ask(crew_proto::Request::CreateProject {
        name: "demo".into(),
        root: root.to_string_lossy().into_owned(),
        main_branch: "main".into(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    });
    settle(cx);
    assert_eq!(cx.shown_system_notifications().len(), 1);
}

#[gpui_kit::test]
fn a_run_seen_ending_in_front_is_not_told_later(cx: &mut TestAppContext) {
    let s = setup(cx);
    cx.update_window(s.window, |_, window, _| window.activate_window())
        .unwrap();
    let run = start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    s.go();
    wait_until(cx, "the run ended", |cx| {
        s.ws.read_with(cx, |ws, _| {
            ws.state()
                .run(run)
                .is_some_and(|r| r.status == crew_core::event::RunStatus::Done)
        })
    });
    background(cx, s.window);
    let root = s.tmp.path().join("repo");
    let () = s.w.ask(crew_proto::Request::RemoveProject {
        project: s.w.project,
    });
    let _: crew_core::ids::ProjectId = s.w.ask(crew_proto::Request::CreateProject {
        name: "demo".into(),
        root: root.to_string_lossy().into_owned(),
        main_branch: "main".into(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    });
    settle(cx);
    assert!(cx.shown_system_notifications().is_empty());
}

/// The thread in its own window, and another one open in the main window.
fn in_own_window(cx: &mut TestAppContext, s: &Setup) -> (AnyWindowHandle, ThreadId) {
    let other = s.w.ask(Request::CreateThread {
        channel: s.w.channel,
        title: "The other one".into(),
        first_line: false,
    });
    let thread = s.w.thread;
    cx.update_window(s.window, |_, window, cx| {
        s.ws.update(cx, |ws, cx| ws.open_in_window(thread, window, cx));
    })
    .unwrap();
    wait_until(cx, "the other thread", |cx| {
        s.ws.read_with(cx, |ws, _| ws.state().thread(other).is_some())
    });
    cx.update_window(s.window, |_, window, cx| {
        s.ws.update(cx, |ws, cx| {
            ws.open_place(Place::Thread(other), window, cx);
        });
    })
    .unwrap();
    let own = s.ws.read_with(cx, |ws, _| ws.windows.of(thread)).unwrap().0;
    (own, other)
}

fn click_notification(cx: &mut TestAppContext, thread: ThreadId) {
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: format!("run:1:{thread}").into(),
        action_id: None,
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_click_brings_forward_the_window_that_has_the_thread(cx: &mut TestAppContext) {
    let s = setup(cx);
    let (own, other) = in_own_window(cx, &s);
    assert!(!VisualTestContext::from_window(s.window, cx).simulate_close());
    click_notification(cx, s.w.thread);
    assert_eq!(cx.update(|cx| cx.active_window()), Some(own));
    assert_eq!(
        s.ws.read_with(cx, |ws, _| ws.open_thread_id()),
        Some(other),
        "the main window stays as it was"
    );
    assert!(
        s.ws.read_with(cx, |ws, _| ws.windows.main_hidden()),
        "the main window doesn't come along"
    );

    click_notification(cx, other);
    assert_eq!(cx.update(|cx| cx.active_window()), Some(s.window));
}

#[gpui_kit::test]
fn a_click_brings_back_a_closed_main_window(cx: &mut TestAppContext) {
    let s = setup(cx);
    let (_, other) = in_own_window(cx, &s);
    assert!(!VisualTestContext::from_window(s.window, cx).simulate_close());
    assert!(s.ws.read_with(cx, |ws, _| ws.windows.main_hidden()));
    click_notification(cx, other);
    assert!(!s.ws.read_with(cx, |ws, _| ws.windows.main_hidden()));
    assert_eq!(cx.update(|cx| cx.active_window()), Some(s.window));
}

#[gpui_kit::test]
fn nothing_is_sent_while_a_threads_window_is_in_front(cx: &mut TestAppContext) {
    let s = setup(cx);
    let (own, _) = in_own_window(cx, &s);
    cx.update_window(own, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let run = start_forge(cx, &s.ws, &s.w, "@Forge do it WAIT");
    let answer = ask_permission(&s.w, run, serde_json::json!({"command": "ls"}));
    let id = pending(cx, &s.ws, s.w.thread);
    settle(cx);
    assert!(cx.shown_system_notifications().is_empty());
    click(cx, own, format!("approval-allow-{id}"));
    assert!(answer_of(cx, &answer).allow);
    s.go();
}
