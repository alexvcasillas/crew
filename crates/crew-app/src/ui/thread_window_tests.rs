use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use crew_core::ids::ThreadId;
use crew_core::store::{Author, StoredMessage};
use crew_proto::{Request, ServerMsg};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, Pixels, TestAppContext, WindowVisibility,
    point, px, size,
};
use serde_json::{Value, json};

use super::attach::AttachedFile;
use super::sidebar::ChannelBadge;
use super::test_ui::{
    click, clock_moves_on, has, label_of, press, renders, shows, type_text, wait_until,
};
use super::thread_tests::{World, live_run, open_thread, world};
use super::workspace::{Place, Workspace};
use crate::test_support::{Daemon, fake_claude, fixture, short_home};

pub(super) struct Try {
    home: tempfile::TempDir,
    tmp: tempfile::TempDir,
    _daemon: Daemon,
    pub(super) w: World,
    pub(super) other: ThreadId,
    pub(super) main: AnyWindowHandle,
    pub(super) ws: Entity<Workspace>,
}

/// Two threads in a channel, the first open in the main window.
pub(super) fn two_threads(cx: &mut TestAppContext) -> Try {
    two_threads_after(cx, |_, _, _| {})
}

/// Runs go on until the test ends.
pub(super) fn two_threads_with_runs(cx: &mut TestAppContext) -> Try {
    try_with(
        cx,
        |home| Daemon::start_with(home.into(), fake_claude(home, "sleep 60")),
        |_, _, _| {},
    )
}

/// Runs finish at once, so pictures can be attached to them.
pub(super) fn two_threads_with_pictures(cx: &mut TestAppContext) -> Try {
    let answer = format!("cat '{}'", fixture("usage.jsonl").display());
    try_with(
        cx,
        |home| Daemon::start_with(home.into(), fake_claude(home, &answer)),
        |_, _, _| {},
    )
}

/// `before` runs before Crew starts.
fn two_threads_after(cx: &mut TestAppContext, before: impl FnOnce(&Path, &World, ThreadId)) -> Try {
    try_with(cx, |home| Daemon::start(home.into()), before)
}

fn try_with(
    cx: &mut TestAppContext,
    start: impl FnOnce(&Path) -> Daemon,
    before: impl FnOnce(&Path, &World, ThreadId),
) -> Try {
    let home = short_home();
    let tmp = tempfile::tempdir().unwrap();
    let daemon = start(home.path());
    let w = world(home.path(), tmp.path(), &["Forge"]);
    let other = w.ask(Request::CreateThread {
        channel: w.channel,
        title: "The other one".into(),
        first_line: false,
    });
    before(home.path(), &w, other);
    let restarts = crate::prefs::read(home.path(), "thread-windows").is_some();
    let (main, ws) = match restarts {
        true => super::test_ui::open(cx, home.path()),
        false => open_thread(cx, home.path(), &w),
    };
    Try {
        home,
        tmp,
        _daemon: daemon,
        w,
        other,
        main,
        ws,
    }
}

impl Try {
    pub(super) fn file(&self, name: &str) -> std::path::PathBuf {
        self.tmp.path().join(name)
    }

    pub(super) fn move_out(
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

    pub(super) fn window_of(
        &self,
        cx: &mut TestAppContext,
        thread: ThreadId,
    ) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        self.ws.read_with(cx, |ws, _| ws.windows.of(thread))
    }

    fn in_front(&self, cx: &mut TestAppContext) -> Option<AnyWindowHandle> {
        cx.run_until_parked();
        cx.update(|cx| cx.active_window())
    }

    pub(super) fn main_shows(&self, cx: &mut TestAppContext) -> Option<ThreadId> {
        self.ws.read_with(cx, |ws, _| ws.open_thread_id())
    }

    pub(super) fn go(&self, cx: &mut TestAppContext, thread: ThreadId) {
        cx.update_window(self.main, |_, window, cx| {
            self.ws.update(cx, |ws, cx| {
                ws.open_place(Place::Thread(thread), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn pick_from_menu(&self, cx: &mut TestAppContext, row: String, item: usize) {
        cx.update_window(self.main, |_, window, cx| {
            window.render_frame(cx);
            window.right_click(row, cx);
        })
        .unwrap();
        wait_until(cx, "the menu", |cx| has(cx, self.main, "popup-menu"));
        cx.update_window(self.main, |_, window, cx| {
            window.render_frame(cx);
            window.within("popup-menu").click(item, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
}

pub(super) fn text(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> String {
    ws.read_with(cx, |ws, cx| ws.composer.read(cx).text(cx))
}

pub(super) fn files(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Vec<String> {
    ws.read_with(cx, |ws, cx| {
        let composer = ws.composer.read(cx);
        composer.files().iter().map(|f| f.name.clone()).collect()
    })
}

fn attach(cx: &mut TestAppContext, ws: &Entity<Workspace>, name: &str) {
    ws.update(cx, |ws, cx| {
        let file = AttachedFile {
            path: Path::new("/nowhere").join(name),
            name: name.into(),
            size: 1,
            pasted: false,
        };
        ws.composer
            .update(cx, |composer, cx| composer.set_files(vec![file], cx));
    });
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

#[gpui_kit::test]
fn the_header_button_opens_the_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    assert_eq!(
        label_of(cx, t.main, "thread-own-window").as_deref(),
        Some("Open in its own window")
    );
    click(cx, t.main, "thread-own-window");
    cx.run_until_parked();
    assert!(t.window_of(cx, t.w.thread).is_some());
}

#[gpui_kit::test]
fn the_shortcut_opens_the_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    press(cx, t.main, "alt-cmd-o");
    cx.run_until_parked();
    assert!(t.window_of(cx, t.w.thread).is_some());
}

#[gpui_kit::test]
fn a_cards_menu_opens_the_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    press(cx, t.main, "cmd-[");
    let card = format!("thread-{}", t.other);
    wait_until(cx, "the card", |cx| has(cx, t.main, card.clone()));
    t.pick_from_menu(cx, card, 1);
    assert!(t.window_of(cx, t.other).is_some());
}

#[gpui_kit::test]
fn the_sidebar_shows_which_threads_have_a_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    click(cx, t.main, "sidebar-switch");
    let row = format!("thread-row-{}", t.w.thread);
    let icon = format!("thread-row-window-{}", t.w.thread);
    wait_until(cx, "the row", |cx| has(cx, t.main, row.clone()));
    assert!(!has(cx, t.main, icon.clone()));
    t.pick_from_menu(cx, row.clone(), 1);
    let (window, _) = t.window_of(cx, t.w.thread).expect("its window");
    assert!(has(cx, t.main, icon.clone()));
    assert!(!has(cx, t.main, format!("thread-row-window-{}", t.other)));

    cx.update_window(t.main, |_, window, _| window.activate_window())
        .unwrap();
    click(cx, t.main, row);
    assert_eq!(t.in_front(cx), Some(window));
    assert_eq!(t.main_shows(cx), None);

    press(cx, window, "cmd-w");
    wait_until(cx, "the icon gone", |cx| !has(cx, t.main, icon.clone()));
}

#[gpui_kit::test]
fn another_thread_opens_in_the_main_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    cx.update_window(window, |_, window, cx| {
        own.update(cx, |own, cx| {
            own.open_place(Place::Thread(t.other), window, cx)
        });
    })
    .unwrap();
    assert_eq!(t.in_front(cx), Some(t.main));
    assert_eq!(t.main_shows(cx), Some(t.other));
    assert_eq!(
        own.read_with(cx, |own, _| own.open_thread_id()),
        Some(t.w.thread)
    );
}

#[gpui_kit::test]
fn settings_and_new_threads_open_in_the_main_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    press(cx, window, "cmd-,");
    assert_eq!(t.in_front(cx), Some(t.main));
    assert!(t.ws.read_with(cx, |ws, _| ws.settings.is_some()));
    assert!(own.read_with(cx, |own, _| own.settings.is_none()));
    press(cx, t.main, "cmd-1");
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    press(cx, window, "cmd-n");
    assert_eq!(t.in_front(cx), Some(t.main));
    assert!(t.ws.read_with(cx, |ws, _| ws.nav.drafting));
    assert_eq!(
        own.read_with(cx, |own, _| own.open_thread_id()),
        Some(t.w.thread)
    );
}

#[gpui_kit::test]
fn what_you_wrote_goes_along_both_ways(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    click(cx, t.main, "composer-input");
    type_text(cx, t.main, "half a thought");
    attach(cx, &t.ws, "plan.txt");

    let (window, own) = t.move_out(cx, t.w.thread);
    assert_eq!(text(cx, &own), "half a thought");
    assert_eq!(files(cx, &own), ["plan.txt"]);

    click(cx, window, "composer-input");
    type_text(cx, window, " more");
    press(cx, window, "cmd-w");
    cx.run_until_parked();
    assert!(t.window_of(cx, t.w.thread).is_none());
    assert_eq!(cx.windows().len(), 1);

    t.go(cx, t.w.thread);
    assert_eq!(t.main_shows(cx), Some(t.w.thread));
    assert_eq!(text(cx, &t.ws), "half a thought more");
    assert_eq!(files(cx, &t.ws), ["plan.txt"]);

    let (_, own) = t.move_out(cx, t.w.thread);
    assert_eq!(text(cx, &own), "half a thought more");
    assert_eq!(files(cx, &own), ["plan.txt"]);
}

/// `/nowhere/plan.txt` can't be read, so crewd refuses the message.
fn refuse_a_message(cx: &mut TestAppContext, window: AnyWindowHandle, ws: &Entity<Workspace>) {
    click(cx, window, "composer-input");
    type_text(cx, window, "read this");
    attach(cx, ws, "plan.txt");
    click(cx, window, "composer-send");
}

#[gpui_kit::test]
fn a_refused_message_goes_back_to_the_threads_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    refuse_a_message(cx, window, &own);
    wait_until(cx, "the text back in its window", |cx| {
        text(cx, &own) == "read this"
    });
    assert_eq!(files(cx, &own), ["plan.txt"]);
    assert_eq!(
        label_of(cx, window, "composer-hint").as_deref(),
        Some("Can't read plan.txt.")
    );
}

#[gpui_kit::test]
fn a_message_refused_after_its_window_closed_is_kept(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    cx.update_window(window, |_, window, cx| {
        let composer = own.read(cx).composer.clone();
        composer.update(cx, |c, cx| {
            c.set_text("read this", window, cx);
            c.set_files(
                vec![AttachedFile {
                    path: "/nowhere/plan.txt".into(),
                    name: "plan.txt".into(),
                    size: 1,
                    pasted: false,
                }],
                cx,
            );
            c.send(window, cx);
        });
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        own.update(cx, |own, cx| own.close_window(window, cx));
    })
    .unwrap();
    wait_until(cx, "crewd's refusal", |cx| {
        t.ws.read_with(cx, |ws, _| ws.last_error.is_some())
    });
    assert!(t.window_of(cx, t.w.thread).is_none());
    t.go(cx, t.w.thread);
    assert_eq!(text(cx, &t.ws), "read this");
    assert_eq!(files(cx, &t.ws), ["plan.txt"]);
}

#[gpui_kit::test]
fn the_close_button_keeps_what_you_wrote(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, _) = t.move_out(cx, t.w.thread);
    click(cx, window, "composer-input");
    type_text(cx, window, "half a thought");
    assert!(gpui_kit::VisualTestContext::from_window(window, cx).simulate_close());
    cx.run_until_parked();
    assert!(t.window_of(cx, t.w.thread).is_none());
    t.go(cx, t.w.thread);
    assert_eq!(text(cx, &t.ws), "half a thought");
}

#[gpui_kit::test]
fn a_closed_main_window_comes_back_with_what_it_showed(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    t.go(cx, t.other);
    press(cx, t.main, "cmd-w");
    cx.run_until_parked();
    assert!(t.ws.read_with(cx, |ws, _| ws.windows.main_hidden()));
    assert!(t.window_of(cx, t.w.thread).is_some());

    // What a thread window sends elsewhere brings it back.
    cx.update_window(window, |_, window, cx| {
        own.update(cx, |own, cx| {
            own.open_place(Place::Thread(t.other), window, cx)
        });
    })
    .unwrap();
    assert_eq!(t.in_front(cx), Some(t.main));
    assert!(!t.ws.read_with(cx, |ws, _| ws.windows.main_hidden()));
    assert_eq!(t.main_shows(cx), Some(t.other));
}

/// Hidden in full screen it would leave an empty Space.
#[gpui_kit::test]
fn the_main_window_leaves_full_screen_to_hide(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    t.move_out(cx, t.w.thread);
    cx.update_window(t.main, |_, window, _| window.toggle_fullscreen())
        .unwrap();
    press(cx, t.main, "cmd-w");
    cx.run_until_parked();
    let full = cx.update_window(t.main, |_, window, _| window.is_fullscreen());
    assert!(!full.unwrap());
    assert!(t.ws.read_with(cx, |ws, _| ws.windows.main_hidden()));
}

#[gpui_kit::test]
fn closing_the_last_window_closes_crew(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (first, _) = t.move_out(cx, t.w.thread);
    let (second, _) = t.move_out(cx, t.other);
    press(cx, t.main, "cmd-w");
    press(cx, first, "cmd-w");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2, "one thread, and the hidden main");
    press(cx, second, "cmd-w");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 0);
}

#[gpui_kit::test]
fn the_main_window_alone_closes(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    press(cx, t.main, "cmd-w");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "⌘W would quit Crew");
    assert!(gpui_kit::VisualTestContext::from_window(t.main, cx).simulate_close());
}

#[gpui_kit::test]
fn what_waits_for_crewd_waits_in_every_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    let id = crew_core::ids::ApprovalId::new();
    let key = (t.w.thread, String::new(), "update");
    cx.update_window(window, |_, window, cx| {
        own.update(cx, |own, cx| {
            own.decide(id, true, None, window, cx);
            let update = crew_proto::PrAction::UpdateBranch { rebase: false };
            own.pr_act(t.w.thread, String::new(), "update", update, window, cx);
        })
    })
    .unwrap();
    t.ws.read_with(cx, |ws, _| {
        assert!(ws.deciding.contains(&id));
        assert!(ws.pr_acting.contains(&key));
    });
    wait_until(cx, "the refusals", |cx| {
        t.ws.read_with(cx, |ws, _| {
            !ws.deciding.contains(&id) && !ws.pr_acting.contains(&key)
        })
    });
}

#[gpui_kit::test]
fn the_app_to_open_in_reaches_every_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (_, own) = t.move_out(cx, t.w.thread);
    t.ws.update(cx, |ws, cx| ws.choose_editor("Finder".into(), cx));
    let choice = own.read_with(cx, |own, _| own.editor_choice.clone());
    assert_eq!(choice.as_deref(), Some("Finder"));
}

fn archive(t: &Try, thread: ThreadId, archived: bool) {
    t.w.ask::<Value>(Request::ArchiveThread { thread, archived });
}

#[gpui_kit::test]
fn an_archived_threads_window_stays_readable(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    t.w.post("still here");
    let (window, _) = t.move_out(cx, t.w.thread);
    wait_until(cx, "the message", |cx| shows(cx, window, "still here"));
    archive(&t, t.w.thread, true);
    wait_until(cx, "the bar", |cx| has(cx, window, "thread-archived"));
    assert_eq!(
        label_of(cx, window, "thread-archived").as_deref(),
        Some("This thread is archived.")
    );
    assert!(shows(cx, window, "still here"));
    assert!(!has(cx, window, "composer-input"));

    click(cx, window, "thread-restore");
    wait_until(cx, "the message box", |cx| {
        has(cx, window, "composer-input")
    });
    assert!(!has(cx, window, "thread-archived"));
}

#[gpui_kit::test]
fn a_thread_in_an_archived_channel_has_no_restore(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, _) = t.move_out(cx, t.w.thread);
    t.w.ask::<Value>(Request::CreateChannel {
        project: t.w.project,
        name: "second".into(),
        agents: Vec::new(),
        own_agents: false,
    });
    t.w.ask::<Value>(Request::ArchiveChannel {
        channel: t.w.channel,
        stop_runs: false,
    });
    wait_until(cx, "the bar", |cx| has(cx, window, "thread-archived"));
    assert!(!has(cx, window, "thread-restore"));
}

#[gpui_kit::test]
fn a_removed_threads_window_closes(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    t.move_out(cx, t.w.thread);
    t.w.ask::<Value>(Request::RemoveProject {
        project: t.w.project,
    });
    wait_until(cx, "the window gone", |cx| cx.windows().len() == 1);
    assert!(t.window_of(cx, t.w.thread).is_none());
}

#[gpui_kit::test]
fn an_archived_threads_window_closes_with_the_keyboard(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, _) = t.move_out(cx, t.w.thread);
    click(cx, window, "composer-input");
    archive(&t, t.w.thread, true);
    wait_until(cx, "the bar", |cx| has(cx, window, "thread-archived"));
    press(cx, window, "cmd-w");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
}

fn saved(cx: &mut TestAppContext, t: &Try) -> Vec<Value> {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    crate::prefs::read(t.home.path(), "thread-windows")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn place(thread: ThreadId, x: f32, y: f32) -> Value {
    json!({"thread": thread, "x": x, "y": y, "w": 700., "h": 500.})
}

fn save_places(home: &Path, places: &[Value]) {
    crate::prefs::write(home, "thread-windows", json!(places)).unwrap();
}

fn bounds_of_window(cx: &mut TestAppContext, window: AnyWindowHandle) -> Bounds<Pixels> {
    cx.update_window(window, |_, window, _| window.bounds())
        .unwrap()
}

#[gpui_kit::test]
fn where_the_windows_are_is_kept(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, _) = t.move_out(cx, t.w.thread);
    wait_until(cx, "it saved", |cx| saved(cx, &t).len() == 1);
    assert_eq!(saved(cx, &t)[0]["thread"], json!(t.w.thread));
    assert_eq!(saved(cx, &t)[0]["w"], json!(760.));
    cx.simulate_window_resize(window, size(px(640.), px(480.)));
    wait_until(cx, "the new size", |cx| {
        saved(cx, &t)[0]["w"] == json!(640.)
    });
    press(cx, window, "cmd-w");
    wait_until(cx, "it forgotten", |cx| saved(cx, &t).is_empty());
}

#[gpui_kit::test]
fn thread_windows_come_back_in_the_same_place(cx: &mut TestAppContext) {
    let t = two_threads_after(cx, |home, w, other| {
        save_places(
            home,
            &[place(w.thread, 100., 120.), place(other, 5_000., 90.)],
        );
    });
    wait_until(cx, "the windows", |cx| cx.windows().len() == 3);
    let (window, _) = t.window_of(cx, t.w.thread).unwrap();
    let same = Bounds::new(point(px(100.), px(120.)), size(px(700.), px(500.)));
    assert_eq!(bounds_of_window(cx, window), same);
    assert!(has(cx, window, "thread-messages"));

    let (window, _) = t.window_of(cx, t.other).unwrap();
    let screen = cx.update(|cx| cx.primary_display().unwrap().visible_bounds());
    let back = bounds_of_window(cx, window);
    assert_eq!(back.size, same.size);
    assert!(back.right() <= screen.right(), "{back:?} on {screen:?}");
}

#[gpui_kit::test]
fn archived_and_removed_threads_windows_stay_closed(cx: &mut TestAppContext) {
    let t = two_threads_after(cx, |home, w, other| {
        w.ask::<Value>(Request::ArchiveThread {
            thread: other,
            archived: true,
        });
        save_places(
            home,
            &[
                place(other, 10., 10.),
                place(ThreadId::new(), 10., 10.),
                place(w.thread, 10., 10.),
            ],
        );
    });
    wait_until(cx, "the window", |cx| t.window_of(cx, t.w.thread).is_some());
    assert_eq!(cx.windows().len(), 2);
    wait_until(cx, "the others forgotten", |cx| saved(cx, &t).len() == 1);
}

/// Counts a window's redraws until dropped.
fn redraws(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
) -> (Rc<Cell<usize>>, gpui_kit::Subscription) {
    let count = Rc::new(Cell::new(0));
    let seen = count.clone();
    let watch = cx.update(|cx| cx.observe(ws, move |_, _| seen.set(seen.get() + 1)));
    (count, watch)
}

fn post_to(t: &Try, thread: ThreadId, body: &str) {
    t.w.ask::<Value>(Request::PostMessage {
        thread,
        body: body.into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    });
}

fn has_message(cx: &mut TestAppContext, t: &Try, thread: ThreadId, body: &str) {
    wait_until(cx, "the message", |cx| {
        t.ws.read_with(cx, |ws, _| {
            ws.state().messages(thread).iter().any(|m| m.body == body)
        })
    });
}

#[gpui_kit::test]
fn a_message_redraws_only_the_windows_that_show_it(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (_, one) = t.move_out(cx, t.w.thread);
    let (_, two) = t.move_out(cx, t.other);
    cx.run_until_parked();
    let (ones, _watch) = redraws(cx, &one);
    let (twos, _watch) = redraws(cx, &two);
    post_to(&t, t.w.thread, "only here");
    has_message(cx, &t, t.w.thread, "only here");
    cx.run_until_parked();
    assert!(ones.get() > 0);
    assert_eq!(twos.get(), 0);
}

#[gpui_kit::test]
fn a_hidden_window_waits_to_catch_up(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    wait_until(cx, "it drawn", |cx| has(cx, window, "thread-messages"));
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    let (count, _watch) = redraws(cx, &own);
    post_to(&t, t.w.thread, "while away");
    has_message(cx, &t, t.w.thread, "while away");
    cx.run_until_parked();
    assert_eq!(count.get(), 0);

    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    cx.run_until_parked();
    assert!(count.get() > 0);
    assert!(shows(cx, window, "while away"));
}

#[gpui_kit::test]
fn only_windows_that_show_tick(cx: &mut TestAppContext) {
    let t = two_threads_with_runs(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    post_to(&t, t.w.thread, "@Forge look");
    live_run(cx, &own, t.w.thread);
    cx.run_until_parked();
    assert!(clock_moves_on(cx, &own, 2_000) > 0);
    assert!(clock_moves_on(cx, &t.ws, 2_000) > 0);

    for (window, ws) in [(window, &own), (t.main, &t.ws)] {
        cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
        assert_eq!(clock_moves_on(cx, ws, 2_000), 0);
        cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
        assert!(clock_moves_on(cx, ws, 2_000) > 0);
    }
}

#[gpui_kit::test]
fn a_thread_with_a_window_has_nothing_unread(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    t.move_out(cx, t.w.thread);
    t.ws.update(cx, |ws, _| {
        ws.nav.channel = None;
        ws.nav.viewed.clear();
    });
    let unread = |cx: &mut TestAppContext| {
        t.ws.read_with(cx, |ws, _| match ws.channel_badge(t.w.channel) {
            ChannelBadge::Unread(n) => n,
            _ => 0,
        })
    };
    answer_in(cx, &t, t.w.thread);
    assert_eq!(unread(cx), 0);
    answer_in(cx, &t, t.other);
    assert_eq!(unread(cx), 1);
}

/// A finished run's answer, as crewd sends it.
fn answer_in(cx: &mut TestAppContext, t: &Try, thread: ThreadId) {
    t.ws.update(cx, |ws, cx| {
        ws.change_state(cx, |state| {
            state.apply(ServerMsg::Message {
                thread,
                message: StoredMessage {
                    author: Author::System,
                    ..crate::model::tests::message(thread, "done", 10)
                },
            });
        });
    });
}

#[gpui_kit::test]
fn a_window_is_called_as_its_thread(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (window, _) = t.move_out(cx, t.w.thread);
    t.w.ask::<Value>(Request::RenameThread {
        thread: t.w.thread,
        title: "A better name".into(),
    });
    wait_until(cx, "the new name", |cx| {
        gpui_kit::VisualTestContext::from_window(window, cx)
            .window_title()
            .as_deref()
            == Some("A better name")
    });
}

#[gpui_kit::test]
fn the_ui_tools_pick_a_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (first, _) = t.move_out(cx, t.w.thread);
    let (second, _) = t.move_out(cx, t.other);
    cx.update_window(second, |_, window, _| window.activate_window())
        .unwrap();
    let windows = t.ws.read_with(cx, |ws, _| ws.windows.clone());
    let ask = |cx: &mut TestAppContext, cmd: Value| {
        let answer = cx.update(|cx| crate::ui_control::handle(&cmd, &windows, cx));
        cx.run_until_parked();
        answer
    };
    let own = t.w.thread.to_string();
    let other = t.other.to_string();
    let listed = |answer: Value| -> Vec<(String, bool)> {
        let rows = answer.as_array().unwrap().iter();
        rows.map(|w| {
            let id = w["window"].as_str().unwrap().to_string();
            (id, w["front"] == json!(true))
        })
        .collect()
    };
    assert_eq!(
        listed(ask(cx, json!({"do": "windows"})).unwrap()),
        [
            ("main".to_string(), false),
            (own.clone(), false),
            (other.clone(), true)
        ]
    );

    // As it is, or drawn again first.
    let look = |as_is: bool| json!({"do": "snapshot", "window": "main", "as_is": as_is});
    let before = renders(&t.ws);
    let seen = ask(cx, look(true)).unwrap();
    assert!(!seen["elements"].as_array().unwrap().is_empty());
    assert_eq!(renders(&t.ws), before);
    ask(cx, look(false)).unwrap();
    assert!(renders(&t.ws) > before);

    // The one in front, unless told.
    ask(cx, json!({"do": "click", "id": "toggle-activity"})).unwrap();
    assert!(has(cx, second, "inspector"));
    assert!(!has(cx, first, "inspector"));
    let told = json!({"do": "click", "id": "toggle-activity", "window": own});
    ask(cx, told).unwrap();
    assert!(has(cx, first, "inspector"));
    let sidebar = json!({"do": "click", "id": "sidebar-switch", "window": "main"});
    ask(cx, sidebar).unwrap();

    press(cx, t.main, "cmd-w");
    cx.run_until_parked();
    let left = listed(ask(cx, json!({"do": "windows"})).unwrap());
    assert_eq!(
        left.iter().map(|(w, _)| w).collect::<Vec<_>>(),
        [&own, &other]
    );
    let closed = ask(cx, json!({"do": "snapshot", "window": "main"}));
    assert_eq!(closed.unwrap_err(), "No window main is open.");
}

#[gpui_kit::test]
fn recent_skills_reach_every_window(cx: &mut TestAppContext) {
    let t = two_threads(cx);
    let (_, own) = t.move_out(cx, t.w.thread);
    t.ws.update(cx, |ws, _| ws.recents.used_skill("global:unslop"));
    post_to(&t, t.w.thread, "news");
    has_message(cx, &t, t.w.thread, "news");
    cx.run_until_parked();
    let skills = own.read_with(cx, |own, _| own.recents.skills.clone());
    assert_eq!(skills, ["global:unslop"]);
}

#[gpui_kit::test]
fn the_ui_tools_see_what_is_new_in_a_covered_window(cx: &mut TestAppContext) {
    let t = two_threads_with_runs(cx);
    let (window, own) = t.move_out(cx, t.w.thread);
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    post_to(&t, t.w.thread, "@Forge look");
    live_run(cx, &own, t.w.thread);
    cx.run_until_parked();
    let windows = t.ws.read_with(cx, |ws, _| ws.windows.clone());
    let cmd =
        json!({"do": "snapshot", "window": t.w.thread, "contains": "Forge is working. Replies"});
    let seen = cx
        .update(|cx| crate::ui_control::handle(&cmd, &windows, cx))
        .unwrap();
    assert_ne!(seen["elements"], json!([]));
}
