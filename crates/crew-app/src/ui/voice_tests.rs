//! Voice in the app: a fake Hex, a fake voice.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use crew_core::event::RunStatus;
use crew_core::ids::{ApprovalId, MessageId, ThreadId};
use crew_core::store::{
    ApprovalKind, ApprovalStatus, Author, StoredApproval, StoredMessage, StoredRun,
};
use crew_proto::{Request, ServerMsg};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext,
    VisualTestContext,
};

use super::scheduled_tests::{job, run, run_msg};
use super::test_ui::{
    bounds_of, click, has, label_of, press, renders, shows, type_text, wait_to_settle, wait_until,
};
use super::thread_tests::{World, open_thread, world_named};
use super::voice::{Mic, Voice};
use super::workspace::{Place, Workspace};
use crate::client::ClientEvent;
use crate::prefs::{ReadAloud, VoicePrefs};
use crate::test_support::{Daemon, short_home};
use crate::voice::aloud::Spoken;
use crate::voice::aloud::fake::FakeSpeaker;
use crate::voice::fake_hex::FakeHex;

const LOUD: f32 = -25.;
const QUIET: f32 = -70.;

struct Try {
    home: tempfile::TempDir,
    _tmp: tempfile::TempDir,
    daemon: RefCell<Option<Daemon>>,
    w: World,
    other: ThreadId,
    hex: FakeHex,
    speaker: FakeSpeaker,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
}

impl Try {
    fn new(cx: &mut TestAppContext) -> Self {
        let home = short_home();
        let tmp = tempfile::tempdir().unwrap();
        let daemon = Daemon::start(home.path().into());
        let root = tmp.path().join("repo");
        let w = world_named(home.path(), &root, "supakit", None, &["Forge", "Sentinel"]);
        let other = w.ask(Request::CreateThread {
            channel: w.channel,
            title: "The other one".into(),
            first_line: false,
        });
        let (window, ws) = open_thread(cx, home.path(), &w);
        let (hex, speaker) = (FakeHex::start(), FakeSpeaker::default());
        let t = Self {
            home,
            _tmp: tmp,
            daemon: RefCell::new(Some(daemon)),
            w,
            other,
            hex,
            speaker,
            window,
            ws,
        };
        t.voice(cx).update(cx, |v, _| {
            v.discovery = t.hex.discovery();
            v.speaker = std::rc::Rc::new(t.speaker.clone());
            v.has_hex = || true;
            v.open_hex = || {};
        });
        t
    }

    fn voice(&self, cx: &mut TestAppContext) -> Entity<Voice> {
        self.ws.read_with(cx, |ws, _| ws.voice.clone())
    }

    fn prefs(&self, cx: &mut TestAppContext, change: impl FnOnce(&mut VoicePrefs)) {
        self.voice(cx).update(cx, |v, cx| {
            let mut prefs = v.prefs().clone();
            change(&mut prefs);
            v.set_prefs(prefs, cx);
        });
    }

    /// Recordings started and finished.
    fn counts(&self) -> (usize, usize) {
        let s = self.hex.state();
        (s.started, s.finished)
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        text(cx, &self.ws)
    }

    fn says(&self, heard: &str) {
        self.hex.state().transcript = heard.into();
    }

    /// Clicks the microphone, says it and clicks again.
    fn dictate(&self, cx: &mut TestAppContext, heard: &str) {
        self.says(heard);
        click(cx, self.window, "composer-mic");
        self.hex.wait("recording", |s| s.recording);
        wait_until(cx, "levels", |cx| {
            self.voice(cx).read_with(cx, |v, _| v.levels() > 0)
        });
        click(cx, self.window, "composer-mic");
        wait_until(cx, "the end", |cx| {
            !has(cx, self.window, "composer-listening")
        });
    }

    fn yours(&self, cx: &mut TestAppContext) -> Vec<(MessageId, String)> {
        self.ws.read_with(cx, |ws, _| {
            let all = ws.state().messages(self.w.thread).iter();
            all.filter(|m| m.author == Author::You)
                .map(|m| (m.id, m.body.clone()))
                .collect()
        })
    }

    fn take_in(&self, cx: &mut TestAppContext, msgs: Vec<ServerMsg>) {
        cx.update_window(self.window, |_, window, cx| {
            self.ws.update(cx, |ws, cx| {
                ws.take_in(msgs.into_iter().map(ClientEvent::Msg).collect(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn run(&self, cx: &mut TestAppContext, thread: ThreadId) -> StoredRun {
        let of = job("x", "x", self.w.agents[0], &self.w, thread);
        let mut live = run(&of, RunStatus::Working, None, 60_000);
        live.job = None;
        self.take_in(cx, vec![run_msg(&live)]);
        live
    }

    fn reply(&self, cx: &mut TestAppContext, mut live: StoredRun, body: &str) -> MessageId {
        live.status = RunStatus::Done;
        live.ended_at = Some(live.started_at + 30_000);
        let message = StoredMessage {
            id: MessageId::new(),
            thread: live.thread,
            author: Author::Agent(live.agent),
            body: body.into(),
            created_at: live.started_at + 30_000,
            run: Some(live.id),
            approval: None,
            quiet: false,
            job_message: false,
            edited: false,
            attachments: vec![],
            ask: None,
        };
        let id = message.id;
        let thread = live.thread;
        self.take_in(
            cx,
            vec![ServerMsg::Message { thread, message }, run_msg(&live)],
        );
        id
    }

    fn asks(&self, cx: &mut TestAppContext, live: &StoredRun) -> StoredApproval {
        let approval = StoredApproval {
            id: ApprovalId::new(),
            thread: live.thread,
            run: live.id,
            kind: ApprovalKind::Permission {
                tool: "Bash".into(),
                input: serde_json::json!({"command": "rm -rf build"}),
                tool_use_id: None,
            },
            status: ApprovalStatus::Pending,
            created_at: live.started_at + 1,
            decided_at: None,
        };
        self.tells_of(cx, &approval);
        approval
    }

    fn tells_of(&self, cx: &mut TestAppContext, approval: &StoredApproval) {
        let (thread, approval) = (approval.thread, approval.clone());
        self.take_in(cx, vec![ServerMsg::Approval { thread, approval }]);
    }

    fn bar(&self, cx: &mut TestAppContext) -> String {
        label_of(cx, self.window, "talk-bar").unwrap_or_default()
    }

    fn wait_bar(&self, cx: &mut TestAppContext, what: &str) {
        wait_until(cx, what, |cx| self.bar(cx).contains(what));
    }

    fn done_reading(&self, cx: &mut TestAppContext) {
        self.speaker.tell(Spoken::Done);
        cx.run_until_parked();
    }

    /// Says it into Talk, and is quiet after.
    fn answer(&self, cx: &mut TestAppContext, heard: &str) {
        self.hex.wait("recording", |s| s.recording);
        // The room, before the first word.
        wait_until(cx, "levels", |cx| {
            self.voice(cx).read_with(cx, |v, _| v.levels() > 5)
        });
        self.says(heard);
        self.hex.state().level = LOUD;
        std::thread::sleep(Duration::from_millis(600));
        self.hex.state().level = QUIET;
    }

    /// Has said "Keep this." in Talk. `writes_down` once Hex is writing it down, slowly.
    fn said_in_talk(&self, cx: &mut TestAppContext, window: AnyWindowHandle, writes_down: bool) {
        click(cx, window, "thread-talk");
        self.hex.wait("recording", |s| s.recording);
        wait_until(cx, "levels", |cx| {
            self.voice(cx).read_with(cx, |v, _| v.levels() > 5)
        });
        self.says("Keep this.");
        self.hex.state().level = LOUD;
        std::thread::sleep(Duration::from_millis(600));
        cx.run_until_parked();
        if writes_down {
            self.hex.state().slow_text = Duration::from_millis(700);
            self.hex.state().level = QUIET;
            wait_until(cx, "the end of the recording", |_| {
                !self.hex.state().recording
            });
        }
        self.hex.state().level = QUIET;
    }

    fn show(&self, cx: &mut TestAppContext, thread: ThreadId) {
        cx.update_window(self.window, |_, window, cx| {
            self.ws.update(cx, |ws, cx| {
                ws.open_place(Place::Thread(thread), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn move_out(
        &self,
        cx: &mut TestAppContext,
        thread: ThreadId,
    ) -> (AnyWindowHandle, Entity<Workspace>) {
        cx.update_window(self.window, |_, window, cx| {
            self.ws
                .update(cx, |ws, cx| ws.open_in_window(thread, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let (window, ws) = self
            .ws
            .read_with(cx, |ws, _| ws.windows.of(thread))
            .expect("the thread's window");
        wait_until(cx, "the thread", |cx| has(cx, window, "composer-mic"));
        (window, ws)
    }

    fn nothing_recorded(&self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        self.hex.wait("end of the recording", |s| !s.recording);
    }
}

fn text(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> String {
    ws.read_with(cx, |ws, cx| ws.composer.read(cx).text(cx))
}

fn key(cx: &mut TestAppContext, window: AnyWindowHandle, down: bool, held: bool) {
    let keystroke = Keystroke::parse("ctrl-v").unwrap();
    cx.update_window(window, |_, window, cx| {
        use gpui_kit::InputEvent as _;
        let event = match down {
            true => KeyDownEvent {
                keystroke,
                is_held: held,
                prefer_character_input: false,
            }
            .to_platform_input(),
            false => KeyUpEvent { keystroke }.to_platform_input(),
        };
        window.dispatch_event(event, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_microphone_fills_the_message_box_and_never_sends(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "composer-input");
    type_text(cx, t.window, "First this.");
    t.says("Forge, then have Sentinel look at it.");
    click(cx, t.window, "composer-mic");
    wait_until(cx, "the recording", |cx| {
        label_of(cx, t.window, "composer-mic").as_deref() == Some("Stop listening")
    });
    assert!(has(cx, t.window, "composer-listening"));
    assert!(!has(cx, t.window, "composer-send"));
    click(cx, t.window, "composer-mic");
    wait_until(cx, "the text", |cx| {
        !has(cx, t.window, "composer-listening")
    });
    assert_eq!(
        t.text(cx),
        "First this. @Forge then have Sentinel look at it."
    );
    assert_eq!(
        label_of(cx, t.window, "composer-hint").as_deref(),
        Some("Goes to Forge")
    );
    assert_eq!(t.yours(cx), vec![], "nothing was sent");
    assert_eq!(t.hex.state().refused, 0);

    press(cx, t.window, "enter");
    wait_until(cx, "your message", |cx| t.yours(cx).len() == 1);
    assert!(
        !shows(cx, t.window, "spoken"),
        "you read and sent it yourself"
    );
}

#[gpui_kit::test]
fn holding_the_key_records_until_it_comes_up(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "composer-input");
    t.says("Good.");
    key(cx, t.window, true, false);
    t.hex.wait("recording", |s| s.recording);
    for _ in 0..3 {
        key(cx, t.window, true, true);
    }
    wait_until(cx, "the recording", |cx| {
        label_of(cx, t.window, "composer-speaking-hint")
            .unwrap()
            .starts_with("Let go of ⌃V")
    });
    assert_eq!(t.counts(), (1, 0));
    key(cx, t.window, false, false);
    wait_until(cx, "the text", |cx| t.text(cx) == "Good.");
    assert_eq!(t.counts(), (1, 1));
}

#[gpui_kit::test]
fn escape_forgets_what_was_said(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "composer-input");
    type_text(cx, t.window, "Kept");
    t.says("Forget me");
    for held in [false, true] {
        match held {
            true => key(cx, t.window, true, false),
            false => click(cx, t.window, "composer-mic"),
        }
        t.hex.wait("recording", |s| s.recording);
        press(cx, t.window, if held { "ctrl-escape" } else { "escape" });
        t.nothing_recorded(cx);
        assert!(!has(cx, t.window, "composer-listening"));
    }
    key(cx, t.window, false, false);
    assert_eq!(t.hex.state().cancelled, 2);
    assert_eq!(t.text(cx), "Kept");
    type_text(cx, t.window, "!");
    assert_eq!(t.text(cx), "Kept!", "you can go on typing");
}

#[gpui_kit::test]
fn a_recording_always_ends(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let start = |cx: &mut TestAppContext| {
        click(cx, t.window, "composer-input");
        key(cx, t.window, true, false);
        t.hex.wait("recording", |s| s.recording);
    };

    cx.update_window(t.window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();

    // Another app comes to the front while the key is down. A hidden window isn't drawn.
    start(cx);
    VisualTestContext::from_window(t.window, cx).deactivate_window();
    t.nothing_recorded(cx);
    key(cx, t.window, false, false);
    cx.update_window(t.window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();

    // The window loses the keyboard while the key is down.
    start(cx);
    cx.update_window(t.window, |_, window, cx| window.blur(cx))
        .unwrap();
    has(cx, t.window, "composer-mic");
    t.nothing_recorded(cx);
    key(cx, t.window, false, false);

    // Another thread opens.
    start(cx);
    cx.update_window(t.window, |_, window, cx| {
        t.ws.update(cx, |ws, cx| {
            ws.open_place(Place::Thread(t.other), window, cx)
        });
    })
    .unwrap();
    t.nothing_recorded(cx);
    key(cx, t.window, false, false);
    assert_eq!(t.text(cx), "");

    // A page covers the message box.
    start(cx);
    press(cx, t.window, "cmd-,");
    has(cx, t.window, "settings-general");
    t.nothing_recorded(cx);
    key(cx, t.window, false, false);
    press(cx, t.window, "escape");

    // Crew quits.
    start(cx);
    cx.quit();
    t.hex.wait("end of the recording", |s| !s.recording);
}

#[gpui_kit::test]
fn closing_a_threads_window_ends_its_recording(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    cx.update_window(t.window, |_, window, cx| {
        t.ws.update(cx, |ws, cx| ws.open_in_window(t.w.thread, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let (window, _) =
        t.ws.read_with(cx, |ws, _| ws.windows.of(t.w.thread))
            .expect("the thread's window");
    wait_until(cx, "the thread", |cx| has(cx, window, "composer-mic"));
    click(cx, window, "composer-input");
    key(cx, window, true, false);
    t.hex.wait("recording", |s| s.recording);
    press(cx, window, "cmd-w");
    t.nothing_recorded(cx);
    assert_eq!(cx.windows().len(), 1);
}

#[gpui_kit::test]
fn only_the_bars_are_drawn_again_while_it_listens(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "composer-mic");
    t.hex.wait("recording", |s| s.recording);
    let levels = |cx: &mut TestAppContext| t.voice(cx).read_with(cx, |v, _| v.levels());
    wait_until(cx, "the first level", |cx| levels(cx) > 0);
    let before = renders(&t.ws);
    wait_until(cx, "more levels", |cx| levels(cx) > 6);
    assert_eq!(renders(&t.ws), before);
    press(cx, t.window, "escape");
    t.nothing_recorded(cx);
}

#[gpui_kit::test]
fn says_why_it_cant_listen(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let nowhere = t.home.path().join("no-hex.json");
    let trouble = |cx: &mut TestAppContext, says: &str, helps: &str| {
        wait_until(cx, says, |cx| {
            label_of(cx, t.window, "composer-voice-trouble").as_deref() == Some(says)
        });
        assert_eq!(
            label_of(cx, t.window, "composer-voice-help").as_deref(),
            Some(helps)
        );
    };

    t.voice(cx).update(cx, |v, _| {
        v.discovery = nowhere;
        v.has_hex = || false;
    });
    click(cx, t.window, "composer-mic");
    trouble(
        cx,
        "Speaking to Crew needs Hex, a free app that turns speech into text on your Mac.",
        "Get Hex",
    );
    click(cx, t.window, "composer-voice-help");
    assert_eq!(cx.opened_url().as_deref(), Some("https://anoma.ly/hex/"));

    t.voice(cx).update(cx, |v, _| v.has_hex = || true);
    click(cx, t.window, "composer-mic");
    trouble(cx, "Hex isn't running.", "Open Hex");
    click(cx, t.window, "composer-voice-help");
    trouble(cx, "Opening Hex…", "Try again");

    t.voice(cx)
        .update(cx, |v, _| v.discovery = t.hex.discovery());
    t.hex.state().refuses = Some((409, r#"{"code":"dictation-busy"}"#));
    click(cx, t.window, "composer-voice-help");
    trouble(cx, "Hex is busy with another dictation.", "Try again");

    t.hex.state().refuses = None;
    t.dictate(cx, "");
    trouble(cx, "Didn't hear anything.", "Try again");
    click(cx, t.window, "composer-input");
    type_text(cx, t.window, "x");
    assert!(
        !has(cx, t.window, "composer-voice-trouble"),
        "you type instead"
    );
}

#[gpui_kit::test]
fn a_misheard_name_is_offered_and_never_replaced_by_itself(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.dictate(cx, "Forge, do it like Supercut does. Then crude Supercut.");
    let heard = "@Forge do it like Supercut does. Then crude Supercut.";
    assert_eq!(t.text(cx), heard);
    let marks = |cx: &mut TestAppContext| {
        t.ws.read_with(cx, |ws, cx| ws.composer.read(cx).marked_words())
    };
    let supercut = ("Supercut".to_string(), "supakit".to_string());
    assert_eq!(marks(cx), [supercut.clone(), supercut.clone()]);

    wait_until(cx, "the menu", |cx| has(cx, t.window, "mark-menu"));
    wait_to_settle(cx, t.window, "mark-menu");
    let menu = bounds_of(cx, t.window, "mark-menu").unwrap();
    let area = bounds_of(cx, t.window, "composer-input").unwrap();
    let gap = area.top() - menu.bottom();
    assert!(gap.abs() < gpui_kit::px(12.), "{gap:?} from the word");
    assert_eq!(
        label_of(cx, t.window, "mark-use").as_deref(),
        Some("Use supakit")
    );
    assert_eq!(
        label_of(cx, t.window, "mark-keep").as_deref(),
        Some("Keep “Supercut”")
    );
    press(cx, t.window, "enter");
    assert_eq!(
        t.text(cx),
        "@Forge do it like supakit does. Then crude Supercut."
    );
    wait_until(cx, "the next word's menu", |cx| {
        has(cx, t.window, "mark-menu")
    });
    press(cx, t.window, "escape");
    assert_eq!(marks(cx), []);
    assert!(!has(cx, t.window, "mark-menu"));
    assert_eq!(t.yours(cx), vec![], "enter chose, and didn't send");
}

#[gpui_kit::test]
fn talk_reads_listens_and_sends_after_three_seconds(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let live = t.run(cx, t.w.thread);
    click(cx, t.window, "thread-talk");
    assert_eq!(
        label_of(cx, t.window, "thread-talk").as_deref(),
        Some("End talk")
    );
    assert!(!has(cx, t.window, "talk-bar"), "Forge still works");
    assert!(has(cx, t.window, "composer-input"));

    t.reply(
        cx,
        live,
        "The list is **done**. See `src/list.rs`.\n\n```\ncode\n```",
    );
    assert_eq!(
        t.bar(cx),
        "Reading Forge's reply. Listens for your answer after this"
    );
    assert!(!has(cx, t.window, "composer-input"));
    let read = t.speaker.all().concat().join(" ");
    assert!(read.starts_with("The list is done."), "{read}");
    assert!(
        !read.contains("list.rs") && !read.contains("code"),
        "{read}"
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(t.hex.state().started, 0, "it doesn't hear itself");

    t.done_reading(cx);
    assert_eq!(t.bar(cx), "Getting ready. Goes to Forge");
    t.wait_bar(cx, "Listening. Goes to Forge");
    t.answer(cx, "Good. Also do the threads list.");
    t.wait_bar(cx, "“Good. Also do the threads list.”");
    assert!(
        t.bar(cx).ends_with("To Forge · sends in 3 s"),
        "{}",
        t.bar(cx)
    );
    // It hears you go on talking until it sends.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(t.bar(cx).ends_with("sends in 2 s"), "{}", t.bar(cx));
    assert_eq!(t.yours(cx), vec![]);
    for _ in 0..2 {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
    wait_until(cx, "your message", |cx| t.yours(cx).len() == 1);
    assert_eq!(t.yours(cx)[0].1, "Good. Also do the threads list.");
    t.nothing_recorded(cx);
    let id = t.yours(cx)[0].0;
    wait_until(cx, "the mark", |cx| {
        t.voice(cx).read_with(cx, |v, _| v.was_spoken(id))
    });
}

#[gpui_kit::test]
fn edit_and_escape_take_it_to_the_message_box(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    for by_key in [false, true] {
        let live = t.run(cx, t.w.thread);
        if !by_key {
            click(cx, t.window, "thread-talk");
        }
        t.reply(cx, live, "Done.");
        t.done_reading(cx);
        t.answer(cx, "Wait.");
        t.wait_bar(cx, "“Wait.”");
        match by_key {
            true => press(cx, t.window, "escape"),
            false => click(cx, t.window, "talk-edit"),
        }
        assert!(!has(cx, t.window, "talk-bar"));
        t.nothing_recorded(cx);
    }
    assert_eq!(t.text(cx), "Wait.\n\nWait.");
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert_eq!(t.yours(cx), vec![]);
}

#[gpui_kit::test]
fn by_click_only_it_waits_for_the_click(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.prefs(cx, |p| p.sends_by_itself = false);
    let live = t.run(cx, t.w.thread);
    click(cx, t.window, "thread-talk");
    t.reply(cx, live, "Done.");
    t.done_reading(cx);
    t.answer(cx, "Fine.");
    t.wait_bar(cx, "“Fine.”");
    cx.executor().advance_clock(Duration::from_secs(20));
    cx.run_until_parked();
    assert_eq!(t.bar(cx), "“Fine.”. To Forge");
    assert_eq!(t.yours(cx), vec![]);
    click(cx, t.window, "talk-send");
    wait_until(cx, "your message", |cx| t.yours(cx).len() == 1);
}

#[gpui_kit::test]
fn nothing_said_answers_a_permission_request(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let live = t.run(cx, t.w.thread);
    click(cx, t.window, "thread-talk");
    let mut ask = t.asks(cx, &live);
    let card = format!("approval-{}", ask.id);
    assert_eq!(t.bar(cx), "Reading Forge's question");
    assert!(has(cx, t.window, card.clone()));
    assert_eq!(t.speaker.all().len(), 1);
    t.done_reading(cx);
    std::thread::sleep(Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(
        t.hex.state().started,
        0,
        "Talk doesn't listen while one is open"
    );

    // Dictating goes to the message box only.
    t.dictate(cx, "Yes, allow it. Approve.");
    assert_eq!(t.text(cx), "Yes, allow it. Approve.");
    let pending =
        t.ws.read_with(cx, |ws, _| ws.state().approval(ask.id).map(|a| a.status));
    assert_eq!(pending, Some(ApprovalStatus::Pending));

    // One that comes in while it listens stops that.
    ask.status = ApprovalStatus::Approved;
    t.tells_of(cx, &ask);
    t.reply(cx, live, "Done.");
    t.done_reading(cx);
    let started = t.hex.state().started;
    t.hex.wait("recording", |s| s.recording);
    let live = t.run(cx, t.w.thread);
    let next = t.asks(cx, &live);
    t.nothing_recorded(cx);
    assert_eq!(t.hex.state().finished, 1, "only the dictated one");
    assert!(has(cx, t.window, format!("approval-{}", next.id)));
    assert!(t.hex.state().started <= started + 1);
}

#[gpui_kit::test]
fn skip_and_end_talk_stop_at_once(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let live = t.run(cx, t.w.thread);
    click(cx, t.window, "thread-talk");
    t.reply(cx, live, "One. Two.");
    assert!(t.speaker.speaking());
    click(cx, t.window, "talk-skip");
    assert!(!t.speaker.speaking());
    t.hex.wait("recording", |s| s.recording);
    click(cx, t.window, "talk-end");
    t.nothing_recorded(cx);
    assert!(!has(cx, t.window, "talk-bar"));

    let live = t.run(cx, t.w.thread);
    click(cx, t.window, "thread-talk");
    t.reply(cx, live, "Three.");
    assert!(t.speaker.speaking());
    click(cx, t.window, "thread-talk");
    assert!(!t.speaker.speaking());
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert!(!t.hex.state().recording);
}

#[gpui_kit::test]
fn talk_is_in_one_thread_and_follows_no_other(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "thread-talk");
    t.hex.wait("recording", |s| s.recording);
    let elsewhere = t.run(cx, t.other);
    t.reply(cx, elsewhere, "Not for you.");
    assert_eq!(t.speaker.all().len(), 0);

    cx.update_window(t.window, |_, window, cx| {
        t.ws.update(cx, |ws, cx| {
            ws.open_place(Place::Thread(t.other), window, cx)
        });
    })
    .unwrap();
    t.nothing_recorded(cx);
    assert!(!has(cx, t.window, "talk-bar"));
    let talks =
        |cx: &mut TestAppContext, thread| t.voice(cx).read_with(cx, |v, _| v.talks_in(thread));
    assert!(!talks(cx, t.w.thread));
}

#[gpui_kit::test]
fn a_page_over_the_bar_holds_talk(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "thread-talk");
    t.hex.wait("recording", |s| s.recording);
    press(cx, t.window, "cmd-,");
    has(cx, t.window, "settings-general");
    t.nothing_recorded(cx);
    press(cx, t.window, "escape");
    has(cx, t.window, "talk-bar");
    cx.run_until_parked();
    t.hex.wait("recording again", |s| s.recording);
    click(cx, t.window, "talk-end");
    t.nothing_recorded(cx);
}

#[gpui_kit::test]
fn always_reads_what_you_look_at_and_never_listens(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let live = t.run(cx, t.w.thread);
    t.reply(cx, live, "Quiet.");
    assert_eq!(t.speaker.all().len(), 0, "in Talk only");
    t.prefs(cx, |p| p.read = ReadAloud::Always);
    let live = t.run(cx, t.w.thread);
    let id = t.reply(cx, live, "Aloud. And more.");
    assert_eq!(t.bar(cx), "Reading Forge's reply");
    assert!(
        has(cx, t.window, "composer-input"),
        "you can type meanwhile"
    );
    t.speaker.tell(Spoken::Sentence(1));
    cx.run_until_parked();
    let now = t
        .voice(cx)
        .read_with(cx, |v, _| v.read_now(id).map(|s| s.spoken.clone()));
    assert_eq!(now.as_deref(), Some("And more."));
    t.done_reading(cx);
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert!(!has(cx, t.window, "talk-bar"));
    assert_eq!(t.hex.state().started, 0);
}

#[gpui_kit::test]
fn talk_works_in_a_threads_own_window(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    cx.update_window(t.window, |_, window, cx| {
        t.ws.update(cx, |ws, cx| ws.open_in_window(t.w.thread, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let (window, _) =
        t.ws.read_with(cx, |ws, _| ws.windows.of(t.w.thread))
            .expect("the thread's window");
    wait_until(cx, "the thread", |cx| has(cx, window, "thread-talk"));
    let live = t.run(cx, t.w.thread);
    click(cx, window, "thread-talk");
    t.reply(cx, live, "Done here.");
    assert!(has(cx, window, "talk-skip"));
    assert!(!has(cx, t.window, "talk-bar"));
    t.done_reading(cx);
    t.hex.wait("recording", |s| s.recording);
    press(cx, window, "cmd-w");
    t.nothing_recorded(cx);
    assert!(!t.speaker.speaking());
}

#[gpui_kit::test]
fn turned_off_nothing_shows(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "thread-talk");
    t.hex.wait("recording", |s| s.recording);
    t.prefs(cx, |p| p.speak = false);
    t.nothing_recorded(cx);
    for gone in ["composer-mic", "thread-talk", "talk-bar"] {
        assert!(!has(cx, t.window, gone), "{gone}");
    }
    click(cx, t.window, "composer-input");
    key(cx, t.window, true, false);
    assert_eq!(t.hex.state().started, 1);
}

#[gpui_kit::test]
fn settings_are_kept_and_work_with_the_keyboard(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    press(cx, t.window, "cmd-,");
    click(cx, t.window, "settings-nav-voice");
    wait_until(cx, "the voices", |cx| has(cx, t.window, "voice-voice"));
    assert_eq!(
        label_of(cx, t.window, "voice-read-talk").as_deref(),
        Some("In Talk (selected)")
    );
    click(cx, t.window, "voice-read-always");
    press(cx, t.window, "tab");
    click(cx, t.window, "voice-send-after");
    press(cx, t.window, "tab enter");
    let kept = |prefs: VoicePrefs| (prefs.read, prefs.sends_by_itself, prefs.speak);
    let want = (ReadAloud::Always, false, true);
    let now = t.voice(cx).read_with(cx, |v, _| v.prefs().clone());
    assert_eq!(kept(now), want);
    wait_until(cx, "the file", |_| {
        kept(VoicePrefs::load(t.home.path())) == want
    });
    click(cx, t.window, "voice-speak-off");
    press(cx, t.window, "escape");
    assert!(!has(cx, t.window, "composer-mic"));
}

#[gpui_kit::test]
fn a_narrow_header_keeps_the_way_out_of_talk(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let least = gpui_kit::size(
        gpui_kit::px(crate::app::WINDOW_MIN_WIDTH),
        gpui_kit::px(crate::app::WINDOW_MIN_HEIGHT),
    );
    cx.simulate_window_resize(t.window, least);
    let big = |zoom| crate::prefs::Appearance {
        ui_size: 18,
        zoom,
        ..Default::default()
    };
    cx.update(|cx| crate::theme::scale::set_appearance(big(200), cx));
    cx.run_until_parked();
    assert!(!super::test_ui::has(cx, t.window, "thread-talk"));
    cx.update(|cx| crate::theme::scale::set_appearance(big(100), cx));
    let wide = gpui_kit::size(gpui_kit::px(1300.), least.height);
    cx.simulate_window_resize(t.window, wide);
    super::test_ui::click(cx, t.window, "thread-talk");
    cx.simulate_window_resize(t.window, least);
    cx.update(|cx| crate::theme::scale::set_appearance(big(200), cx));
    cx.run_until_parked();
    assert_eq!(
        super::test_ui::label_of(cx, t.window, "thread-talk").as_deref(),
        Some("End talk")
    );
}

fn dictate_over_talk(cx: &mut TestAppContext, writes_down: bool) {
    let t = Try::new(cx);
    t.said_in_talk(cx, t.window, writes_down);
    let place = t.ws.read_with(cx, |ws, _| ws.composer.entity_id());
    let mic = |cx: &mut TestAppContext| t.voice(cx).read_with(cx, |v, _| v.mic(place));
    // Only then does losing the keyboard end what ⌃V records.
    cx.update_window(t.window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    key(cx, t.window, true, false);
    wait_until(cx, "what was said in Talk", |cx| t.text(cx) == "Keep this.");
    t.says("And this.");
    wait_until(cx, "the new recording", |_| {
        let s = t.hex.state();
        s.recording && s.started == 2
    });
    assert!(has(cx, t.window, "composer-listening"));
    assert_eq!(mic(cx), Mic::Listening { held: true });
    key(cx, t.window, false, false);
    wait_until(cx, "both", |cx| t.text(cx).contains("And this."));
    assert!(t.text(cx).starts_with("Keep this."), "{}", t.text(cx));
    assert_eq!(t.hex.state().cancelled, 0);
    assert_eq!(t.yours(cx), vec![]);
    wait_until(cx, "the end", |cx| mic(cx) == Mic::Off);
    assert!(!has(cx, t.window, "talk-bar"));
}

#[gpui_kit::test]
fn dictating_while_you_speak_in_talk_keeps_both(cx: &mut TestAppContext) {
    dictate_over_talk(cx, false);
}

#[gpui_kit::test]
fn dictating_while_talk_writes_down_keeps_both(cx: &mut TestAppContext) {
    dictate_over_talk(cx, true);
}

#[gpui_kit::test]
fn dictating_in_another_window_keeps_what_talk_heard(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let (window, ws) = t.move_out(cx, t.other);
    t.said_in_talk(cx, t.window, true);
    click(cx, window, "composer-mic");
    wait_until(cx, "what was said in Talk", |cx| t.text(cx) == "Keep this.");
    t.says("Over here.");
    t.hex.wait("recording", |s| s.recording && s.started == 2);
    click(cx, window, "composer-mic");
    wait_until(cx, "the other text", |cx| text(cx, &ws) == "Over here.");
    assert_eq!(t.text(cx), "Keep this.");
}

#[gpui_kit::test]
fn ending_talk_keeps_what_is_being_written_down(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.said_in_talk(cx, t.window, true);
    click(cx, t.window, "thread-talk");
    assert!(!has(cx, t.window, "talk-bar"));
    wait_until(cx, "the text", |cx| t.text(cx) == "Keep this.");
    assert_eq!(t.yours(cx), vec![]);
}

#[gpui_kit::test]
fn switching_threads_keeps_what_is_being_written_down(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.said_in_talk(cx, t.window, true);
    t.show(cx, t.other);
    std::thread::sleep(Duration::from_millis(900));
    cx.run_until_parked();
    assert_eq!(t.text(cx), "", "it was said in the other thread");
    t.show(cx, t.w.thread);
    assert_eq!(t.text(cx), "Keep this.");
}

#[gpui_kit::test]
fn closing_the_window_keeps_what_is_being_written_down(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let (window, _) = t.move_out(cx, t.w.thread);
    t.said_in_talk(cx, window, true);
    press(cx, window, "cmd-w");
    assert_eq!(cx.windows().len(), 1);
    std::thread::sleep(Duration::from_millis(900));
    cx.run_until_parked();
    t.show(cx, t.w.thread);
    assert_eq!(t.text(cx), "Keep this.");
}

#[gpui_kit::test]
fn nothing_is_read_while_you_dictate(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.prefs(cx, |p| p.read = ReadAloud::Always);
    for body in ["One.", "Two."] {
        let live = t.run(cx, t.w.thread);
        t.reply(cx, live, body);
    }
    assert_eq!(t.speaker.all(), [["One."]]);
    t.says("Good.");
    click(cx, t.window, "composer-mic");
    assert!(!t.speaker.speaking());
    t.hex.wait("recording", |s| s.recording);
    let live = t.run(cx, t.w.thread);
    t.reply(cx, live, "Three.");
    assert!(!t.speaker.speaking());
    assert_eq!(t.speaker.all().len(), 1);
    click(cx, t.window, "composer-mic");
    wait_until(cx, "the text", |cx| t.text(cx) == "Good.");
    assert_eq!(t.speaker.all(), [["One."], ["Two."]]);
    t.done_reading(cx);
    assert_eq!(t.speaker.all().len(), 3);
}

#[gpui_kit::test]
fn a_question_is_read_once_and_not_after_its_answer(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let (window, _) = t.move_out(cx, t.other);
    t.prefs(cx, |p| p.read = ReadAloud::Always);
    let live = t.run(cx, t.w.thread);
    t.reply(cx, live, "One.");
    let live = t.run(cx, t.w.thread);
    let mut here = t.asks(cx, &live);
    t.done_reading(cx);
    assert_eq!(t.speaker.all().len(), 2, "the question");
    t.done_reading(cx);
    assert_eq!(t.speaker.all().len(), 2);
    assert!(!t.speaker.speaking());

    here.status = ApprovalStatus::Approved;
    t.tells_of(cx, &here);
    t.reply(cx, live, "Two.");
    assert_eq!(t.speaker.all().len(), 3);
    // Both are answered before their turn.
    for thread in [t.w.thread, t.other] {
        let live = t.run(cx, thread);
        let mut ask = t.asks(cx, &live);
        ask.status = ApprovalStatus::Approved;
        t.tells_of(cx, &ask);
    }
    t.done_reading(cx);
    assert_eq!(t.speaker.all().len(), 3);
    assert!(!has(cx, window, "talk-bar"));
}

#[gpui_kit::test]
fn turned_off_nothing_that_waits_is_read(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let first = t.run(cx, t.w.thread);
    click(cx, t.window, "thread-talk");
    t.reply(cx, first, "One.");
    let second = t.run(cx, t.w.thread);
    t.reply(cx, second, "Two.");
    assert_eq!(t.speaker.all(), [["One."]]);
    t.prefs(cx, |p| p.read = ReadAloud::Off);
    cx.run_until_parked();
    assert!(!t.speaker.speaking());
    assert_eq!(t.speaker.all().len(), 1);
}

#[gpui_kit::test]
fn the_voice_is_looked_up_before_it_speaks_and_not_on_the_ui_thread(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.prefs(cx, |p| p.read = ReadAloud::Always);
    t.speaker.forget_voice();
    let live = t.run(cx, t.w.thread);
    t.reply(cx, live, "One.");
    assert!(t.speaker.speaking());
    assert!(t.speaker.knew_its_voice(), "macOS is slow to find it");

    // Stopped meanwhile, it stays silent.
    t.done_reading(cx);
    t.speaker.forget_voice();
    let news = t.ws.read_with(cx, |ws, _| super::voice::News {
        place: ws.composer.entity_id(),
        window: t.window.window_id(),
        thread: t.w.thread,
        asks: vec![],
        new_asks: vec![],
        replies: vec![crate::voice::talk::Say {
            who: "Forge".into(),
            question: false,
            message: None,
            sentences: vec![crate::voice::say::Sentence::plain("Two.")],
        }],
    });
    t.voice(cx).update(cx, |v, cx| {
        v.tell(news, cx);
        v.end_talk(cx);
    });
    cx.run_until_parked();
    assert_eq!(t.speaker.all().len(), 1);
}

#[gpui_kit::test]
fn talk_says_when_it_cannot_tell_that_you_stop(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.hex.state().levels = 0;
    click(cx, t.window, "thread-talk");
    t.wait_bar(cx, "Hex couldn't listen.");
    t.nothing_recorded(cx);
    assert_eq!(t.hex.state().cancelled, 1);
    t.hex.state().levels = usize::MAX;
    click(cx, t.window, "talk-help");
    t.hex.wait("recording", |s| s.recording);
    click(cx, t.window, "talk-end");
    t.nothing_recorded(cx);

    // In the message box you end it yourself.
    t.hex.state().levels = 0;
    t.says("Go on.");
    click(cx, t.window, "composer-mic");
    t.hex.wait("recording", |s| s.recording);
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert!(has(cx, t.window, "composer-listening"));
    click(cx, t.window, "composer-mic");
    wait_until(cx, "the text", |cx| t.text(cx) == "Go on.");
}

#[gpui_kit::test]
fn quitting_while_it_starts_ends_the_recording(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.hex.state().slow = Duration::from_millis(1200);
    click(cx, t.window, "composer-mic");
    std::thread::sleep(Duration::from_millis(100));
    cx.quit();
    let s = t.hex.state();
    assert_eq!((s.started, s.cancelled, s.recording), (1, 1, false));
}

#[gpui_kit::test]
fn closing_the_last_window_while_it_starts_ends_the_recording(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.hex.state().slow = Duration::from_millis(1200);
    click(cx, t.window, "composer-mic");
    std::thread::sleep(Duration::from_millis(100));
    assert!(VisualTestContext::from_window(t.window, cx).simulate_close());
    cx.quit();
    let s = t.hex.state();
    assert_eq!((s.started, s.cancelled, s.recording), (1, 1, false));
}

#[gpui_kit::test]
fn quitting_waits_for_nothing_else(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.hex.state().slow_text = Duration::from_secs(4);
    t.says("Too late.");
    click(cx, t.window, "composer-mic");
    t.hex.wait("recording", |s| s.recording);
    cx.run_until_parked();
    click(cx, t.window, "composer-mic");
    t.hex.wait("end of the recording", |s| !s.recording);
    let asked = Instant::now();
    cx.quit();
    assert!(asked.elapsed() < Duration::from_secs(1));
}

#[gpui_kit::test]
fn a_refused_message_is_added_to_the_draft(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    click(cx, t.window, "composer-input");
    type_text(cx, t.window, "Mine.");
    click(cx, t.window, "thread-talk");
    t.answer(cx, "Do it.");
    t.wait_bar(cx, "“Do it.”");
    t.daemon.take();
    click(cx, t.window, "talk-send");
    wait_until(cx, "the spoken text", |cx| t.text(cx) == "Mine.\n\nDo it.");
}

#[gpui_kit::test]
fn a_refused_typed_message_joins_what_you_wrote_since(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    for elsewhere in [false, true] {
        cx.update_window(t.window, |_, window, cx| {
            let composer = t.ws.read(cx).composer.clone();
            composer.update(cx, |c, cx| {
                c.set_text("Read this", window, cx);
                c.set_files(vec![super::attach_tests::gone("plan.txt")], cx);
                c.send(window, cx);
            });
        })
        .unwrap();
        cx.update_window(t.window, |_, window, cx| {
            let composer = t.ws.read(cx).composer.clone();
            assert_eq!(composer.read(cx).text(cx), "");
            composer.update(cx, |c, cx| c.set_text("Since", window, cx));
            if elsewhere {
                t.ws.update(cx, |ws, cx| {
                    ws.open_place(Place::Thread(t.other), window, cx);
                });
            }
            t.ws.update(cx, |ws, _| ws.last_error = None);
        })
        .unwrap();
        wait_until(cx, "crewd's refusal", |cx| {
            t.ws.read_with(cx, |ws, _| ws.last_error.is_some())
        });
        if elsewhere {
            assert_eq!(t.text(cx), "");
            t.show(cx, t.w.thread);
        }
        assert_eq!(t.text(cx), "Since\n\nRead this");
        let files =
            t.ws.read_with(cx, |ws, cx| ws.composer.read(cx).files().len());
        assert_eq!(files, 1);
    }
}

#[gpui_kit::test]
fn nothing_said_in_talk_is_a_command(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    for (n, heard, sent) in [
        (1, "/compact now.", "compact now."),
        (2, "Forge, /compact", "@Forge compact"),
    ] {
        click(cx, t.window, "thread-talk");
        t.answer(cx, heard);
        t.wait_bar(cx, "compact");
        click(cx, t.window, "talk-send");
        wait_until(cx, "your message", |cx| t.yours(cx).len() == n);
        assert_eq!(t.yours(cx)[n - 1].1, sent);
        click(cx, t.window, "thread-talk");
        t.nothing_recorded(cx);
    }
}

#[gpui_kit::test]
fn talk_gives_way_to_every_other_control(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.run(cx, t.w.thread);
    let mut shown = [false; 2];
    for width in (720..1200).step_by(8) {
        let size = gpui_kit::size(gpui_kit::px(width as f32), gpui_kit::px(700.));
        cx.simulate_window_resize(t.window, size);
        let mut controls = |cx: &mut TestAppContext, speak: bool| {
            t.prefs(cx, |p| p.speak = speak);
            cx.run_until_parked();
            shown[usize::from(has(cx, t.window, "thread-talk"))] = true;
            let width = |cx: &mut TestAppContext, id: &'static str| {
                bounds_of(cx, t.window, id).map(|b| f32::from(b.size.width).round())
            };
            [
                width(cx, "thread-own-window"),
                width(cx, "thread-live-count"),
                width(cx, "thread-handoffs"),
            ]
        };
        let without = controls(cx, false);
        for (with, without) in controls(cx, true).into_iter().zip(without) {
            assert_eq!(with.is_some(), without.is_some(), "at {width}");
            // Text boxes shrink by a hair beside others that shrink.
            let lost = without.unwrap_or(0.) - with.unwrap_or(0.);
            assert!(lost < 4., "{lost} px less at {width}");
        }
    }
    assert_eq!(shown, [true; 2]);
}

#[gpui_kit::test]
fn what_waits_is_read_once_the_window_being_read_is_gone(cx: &mut TestAppContext) {
    let leaves: [fn(&Try, &mut TestAppContext, AnyWindowHandle); 3] = [
        |_, cx, window| press(cx, window, "cmd-w"),
        |t, cx, _| t.show(cx, t.other),
        // Only hides it, as the other thread has a window.
        |t, cx, _| press(cx, t.window, "cmd-w"),
    ];
    for (n, leave) in leaves.into_iter().enumerate() {
        let t = Try::new(cx);
        let away = third(&t, cx);
        let (window, _) = t.move_out(cx, away);
        let (read, waits) = match n {
            0 => (away, t.w.thread),
            _ => (t.w.thread, away),
        };
        t.prefs(cx, |p| p.read = ReadAloud::Always);
        for (thread, body) in [(read, "One."), (waits, "Two.")] {
            let live = t.run(cx, thread);
            t.reply(cx, live, body);
        }
        assert_eq!(t.speaker.all(), [["One."]], "{n}");
        leave(&t, cx, window);
        cx.run_until_parked();
        assert_eq!(t.speaker.all(), [["One."], ["Two."]], "{n}");
        t.done_reading(cx);
        let live = t.run(cx, waits);
        t.reply(cx, live, "Three.");
        assert_eq!(t.speaker.all().len(), 3, "{n}");
    }
}

fn third(t: &Try, cx: &mut TestAppContext) -> ThreadId {
    let id = t.w.ask(Request::CreateThread {
        channel: t.w.channel,
        title: "A third".into(),
        first_line: false,
    });
    wait_until(cx, "the third thread", |cx| {
        t.ws.read_with(cx, |ws, _| ws.state().thread(id).is_some())
    });
    id
}

#[gpui_kit::test]
fn what_waits_is_not_read_while_you_dictate(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let (window, _) = t.move_out(cx, t.other);
    t.prefs(cx, |p| p.read = ReadAloud::Always);
    for (thread, body) in [(t.other, "One."), (t.w.thread, "Two.")] {
        let live = t.run(cx, thread);
        t.reply(cx, live, body);
    }
    t.says("Good.");
    click(cx, t.window, "composer-mic");
    t.hex.wait("recording", |s| s.recording);
    press(cx, window, "cmd-w");
    cx.run_until_parked();
    assert_eq!(t.speaker.all(), [["One."]]);
    assert!(!t.speaker.speaking());
    assert!(t.hex.state().recording);
    click(cx, t.window, "composer-mic");
    wait_until(cx, "the text", |cx| t.text(cx) == "Good.");
    assert_eq!(t.speaker.all(), [["One."], ["Two."]]);
}

#[gpui_kit::test]
fn it_says_listening_only_once_hex_records(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.hex.state().slow = Duration::from_millis(600);
    let label =
        |cx: &mut TestAppContext, id: &'static str| label_of(cx, t.window, id).unwrap_or_default();
    click(cx, t.window, "composer-mic");
    assert_eq!(label(cx, "composer-listening"), "Getting ready");
    assert_eq!(label(cx, "composer-speaking-hint"), "Esc to cancel");
    assert_eq!(label(cx, "composer-mic"), "Stop");
    wait_until(cx, "the recording", |cx| {
        label(cx, "composer-listening") == "Listening"
    });
    assert!(t.hex.state().recording);
    assert!(label(cx, "composer-speaking-hint").starts_with("Click the microphone"));
    press(cx, t.window, "escape");
    t.nothing_recorded(cx);

    click(cx, t.window, "thread-talk");
    assert_eq!(t.bar(cx), "Getting ready");
    t.wait_bar(cx, "Listening");
    assert!(t.hex.state().recording);
}

#[gpui_kit::test]
fn it_is_not_listening_while_talk_writes_down(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    t.said_in_talk(cx, t.window, true);
    key(cx, t.window, true, false);
    let says = label_of(cx, t.window, "composer-listening");
    assert_eq!(says.as_deref(), Some("Getting ready"));
    wait_until(cx, "the new recording", |cx| {
        label_of(cx, t.window, "composer-listening").as_deref() == Some("Listening")
    });
    let s = t.hex.state();
    assert!(s.recording && s.started == 2);
}
