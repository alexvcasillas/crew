use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{AgentSpec, Runtime};
use crew_core::event::RunStatus;
use crew_core::ids::AgentId;
use crew_core::policy::HandoffPolicy;
use crew_core::store::{ApprovalStatus, Author};
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, DisplayId, ElementId, Entity, TestAppContext};

use super::inspector_tests::{
    answer_of, ask_permission, hand_off, pending, run_of, start_forge, waiting_claude,
};
use super::test_ui::{
    assert_level, bounds_of, click, has, hover, label_of, moves, press, renders, shows, wait_until,
};
use super::thread_tests::{World, agent, live_run, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, fixture, short_home};

fn busy_claude(dir: &Path) -> PathBuf {
    fake_claude(
        dir,
        &format!(
            "head -n 4 '{}'\nexec sleep 60",
            fixture("edit_and_test.jsonl").display()
        ),
    )
}

fn has_within(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    scope: impl Into<ElementId>,
    inner: &'static str,
) -> bool {
    let scope = scope.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        if window.try_find(scope.clone()).is_none() {
            return false;
        }
        window.within(scope).try_find(inner).is_some()
    })
    .unwrap()
}

#[gpui_kit::test]
fn the_live_ring_hugs_the_avatar_while_working(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    let ring = format!("live-ring-{run}");
    wait_until(cx, "the ring", |cx| has(cx, window, ring.clone()));
    // Wait for the steps, so the card is taller than the avatar.
    wait_until(cx, "a step", |cx| has(cx, window, ("run-step", 0usize)));
    let ring_box = bounds_of(cx, window, ring.clone()).unwrap();
    let row = bounds_of(cx, window, format!("live-{run}")).unwrap();
    assert_eq!(ring_box.size.width, ring_box.size.height, "a square ring");
    assert_eq!(
        ring_box.size.width.as_f32(),
        40.,
        "32 px avatar, 2 gap, 2 ring"
    );
    assert!(
        row.size.height > ring_box.size.height,
        "the card is taller than the ring, which doesn't stretch to it"
    );
    assert!(
        has_within(cx, window, format!("live-chip-{run}"), "provider-claude"),
        "the live run's chip has the Claude mark"
    );

    // A queued run is a quiet line, with no card and no ring.
    w.post("@Forge then tidy up");
    let queued = run_of(cx, &ws, w.thread, w.agents[0], RunStatus::Queued).id;
    wait_until(cx, "the queued line", |cx| {
        has(cx, window, format!("queued-{queued}"))
    });
    assert!(!has(cx, window, format!("live-{queued}")));
    assert!(!has(cx, window, format!("live-ring-{queued}")), "no ring");
    assert!(
        has(cx, window, ring.clone()),
        "the working one keeps its own"
    );

    hover(cx, window, format!("queued-{queued}"));
    click(cx, window, format!("queued-take-back-{queued}"));
    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the runs to end", |cx| {
        !has(cx, window, format!("live-{run}")) && !has(cx, window, format!("live-{queued}"))
    });
}

#[gpui_kit::test]
fn runtime_chips_carry_their_provider_mark(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let nova: AgentId = w.ask(Request::CreateAgent {
        spec: AgentSpec {
            runtime: Runtime::Codex,
            model: "gpt-6-luna".into(),
            ..agent("Nova", "Engineer")
        },
    });
    let forge = w.agents[0];
    let (window, ws) = open_thread(cx, home.path(), &w);
    wait_until(cx, "both agents", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agents().len() == 2)
    });

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    let codex = format!("settings-agent-chip-{nova}");
    let claude = format!("settings-agent-chip-{forge}");
    wait_until(cx, "the agent list", |cx| {
        has(cx, window, codex.clone()) && has(cx, window, claude.clone())
    });
    assert_eq!(
        label_of(cx, window, codex.clone()).as_deref(),
        Some("codex · luna"),
        "the chip still reads as before"
    );
    assert!(has_within(cx, window, codex.clone(), "provider-openai"));
    assert!(!has_within(cx, window, codex, "provider-claude"));
    assert!(has_within(cx, window, claude.clone(), "provider-claude"));
    assert!(!has_within(cx, window, claude, "provider-openai"));
}

#[gpui_kit::test]
fn approval_cards_line_up_with_message_bodies(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    let message = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .find(|m| m.author == Author::You)
            .map(|m| m.id)
            .unwrap()
    });
    let rx = ask_permission(&w, run, serde_json::json!({"command": "rm -rf build"}));
    let mut asked = None;
    wait_until(cx, "the ask", |cx| {
        asked = ws.read_with(cx, |ws, _| {
            ws.state().pending_approvals(w.thread).last().map(|a| a.id)
        });
        asked.is_some()
    });
    let id = asked.unwrap();
    let card = format!("approval-{id}");
    wait_until(cx, "the card", |cx| has(cx, window, card.clone()));

    let body = bounds_of(cx, window, format!("message-body-{message}")).unwrap();
    let pending = bounds_of(cx, window, card.clone()).unwrap();
    let thread = bounds_of(cx, window, "thread-messages").unwrap();
    assert_eq!(
        pending.origin.x, body.origin.x,
        "the card starts where text does"
    );
    assert_eq!(
        (pending.origin.x - thread.origin.x).as_f32(),
        24. + 32. + 12.,
        "past the avatar"
    );
    assert!(pending.size.width.as_f32() <= 560.);

    click(cx, window, format!("approval-decline-{id}"));
    assert!(!answer_of(cx, &rx).allow);
    wait_until(cx, "the card to go", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().approval(id).unwrap().status == ApprovalStatus::Declined
        }) && !has(cx, window, card.clone())
    });

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

#[gpui_kit::test]
fn the_inspector_timer_sits_level_with_its_words(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    wait_until(cx, "the timer", |cx| has(cx, window, "inspector-elapsed"));
    assert_level(cx, window, "inspector-elapsed", "inspector-working-word");

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

#[gpui_kit::test]
fn a_roll_clips_to_its_digits(cx: &mut TestAppContext) {
    use super::common::test_motion::CLIPS;
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    wait_until(cx, "the timer", |cx| {
        has(cx, window, format!("run-elapsed-{run}"))
    });
    // Past 0s, which has nothing to roll from.
    super::common::test_motion::CLOCK_SHIFT
        .set(super::common::test_motion::CLOCK_SHIFT.get() + 5_000);
    CLIPS.with(|c| c.borrow_mut().clear());
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    let clips = CLIPS.with(|c| c.borrow().clone());
    assert!(!clips.is_empty(), "a roll is drawn");
    // A pixel either side keeps the digits' antialiased edges.
    let edge = 1.5;
    for c in clips {
        assert!(
            c.clip.top() >= c.bounds.top() && c.clip.bottom() <= c.bounds.bottom(),
            "the clip stays inside the counter: {c:?}"
        );
        assert!(
            (c.digits.top() - c.clip.top()).as_f32() <= edge
                && (c.clip.bottom() - c.digits.bottom()).as_f32() <= edge,
            "the clip hugs the digits, not the line: {c:?}"
        );
    }

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

#[gpui_kit::test]
fn a_shorter_time_rolls_inside_its_counter(cx: &mut TestAppContext) {
    use super::common::test_motion::CLOCK_SHIFT;
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    let started = ws.read_with(cx, |ws, _| ws.state().run(run).unwrap().started_at);
    let real_now = super::common::now_ms() - CLOCK_SHIFT.get();
    // An hour and a fraction of a second in: it rolls from 59m 59s to 1h 0m.
    CLOCK_SHIFT.set(started + 3_600_000 + 300 - real_now);
    let counter = format!("run-elapsed-{run}");
    wait_until(cx, "an hour in", |cx| {
        label_of(cx, window, counter.clone()).as_deref() == Some("1h 0m")
    });
    let (outer, from) = cx
        .update_window(window, |_, window, _| {
            let outer = window.find(counter.clone()).bounds();
            let from = window
                .within(counter.clone())
                .find(("roll-from", 0usize))
                .bounds();
            (outer, from)
        })
        .unwrap();
    assert!(
        from.origin.x >= outer.origin.x && from.right() <= outer.right(),
        "59m 59s reaches past its counter: {from:?} in {outer:?}"
    );

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

/// How often `ws` is rendered over the next few frames.
fn redraws(cx: &mut TestAppContext, window: AnyWindowHandle, ws: &Entity<Workspace>) -> usize {
    let before = renders(ws);
    for _ in 0..5 {
        cx.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }
    renders(ws) - before
}

#[gpui_kit::test]
fn a_working_run_moves_without_drawing_the_window_again(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    let ring = format!("live-ring-{run}-pulse");
    wait_until(cx, "a step", |cx| has(cx, window, ("run-step", 0usize)));

    assert!(moves(cx, window, &ring), "the ring pulses");
    assert!(
        moves(cx, window, "status-working-spinner"),
        "a spinner turns"
    );
    assert_eq!(redraws(cx, window, &ws), 0, "nothing else changed");

    // The dimmed sidebar draws its own, still moving.
    click(cx, window, "sidebar-filter-options");
    assert!(moves(cx, window, "status-working-spinner"), "under a menu");
    click(cx, window, "sidebar-filter-options");
    assert!(moves(cx, window, "status-working-spinner"), "and after it");
    assert_eq!(redraws(cx, window, &ws), 0, "lifted again");

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

#[gpui_kit::test]
fn animations_skip_every_other_refresh_at_120_hz(cx: &mut TestAppContext) {
    use super::common::test_motion::PHASES;
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    wait_until(cx, "a step", |cx| has(cx, window, ("run-step", 0usize)));
    let refresh = Duration::from_secs_f64(1. / 120.);
    cx.simulate_display_refresh_interval_change(DisplayId::new(1), Some(refresh));

    let drawn = |cx: &mut TestAppContext| {
        PHASES.with(|p| p.borrow_mut().clear());
        cx.update_window(window, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        PHASES.with(|p| p.borrow().contains_key("status-working-spinner"))
    };
    // In place under the dimmed sidebar too.
    for _ in 0..2 {
        cx.executor().advance_clock(Duration::from_millis(40));
        assert!(drawn(cx), "a frame is due");
        assert!(!drawn(cx), "the next refresh comes too soon");
        cx.executor().advance_clock(Duration::from_millis(17));
        assert!(drawn(cx), "and then one is due again");
        click(cx, window, "sidebar-filter-options");
    }

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

/// Asserts the card `card` starts where your message's text does, past
/// the avatar. A card, not a folded line, stays no wider than 560 px.
fn assert_inset(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    w: &World,
    card: &str,
    pending: bool,
) {
    let message = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .find(|m| m.author == Author::You)
            .map(|m| m.id)
            .unwrap()
    });
    let body = bounds_of(cx, window, format!("message-body-{message}")).unwrap();
    let bounds = bounds_of(cx, window, card.to_string()).unwrap();
    let thread = bounds_of(cx, window, "thread-messages").unwrap();
    assert_eq!(
        bounds.origin.x, body.origin.x,
        "{card} starts where text does"
    );
    assert_eq!(
        (bounds.origin.x - thread.origin.x).as_f32(),
        24. + 32. + 12.
    );
    if pending {
        assert!(bounds.size.width.as_f32() <= 560.);
    }
}

#[gpui_kit::test]
fn handoff_cards_line_up_with_message_bodies(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), waiting_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");

    hand_off(&w, run, "Scout", "check the edit");
    let id = pending(cx, &ws, w.thread);
    let card = format!("approval-{id}");
    wait_until(cx, "the handoff card", |cx| has(cx, window, card.clone()));
    assert_inset(cx, window, &ws, &w, &card, true);

    click(cx, window, format!("approval-decline-{id}"));
    wait_until(cx, "the folded line", |cx| {
        label_of(cx, window, card.clone()).is_some_and(|l| !l.starts_with("Needs you"))
    });
    assert_inset(cx, window, &ws, &w, &card, false);
    std::fs::write(tmp.path().join("go"), "").unwrap();
    let () = w.ask(Request::StopThread { thread: w.thread });
}

#[gpui_kit::test]
fn budget_pause_cards_line_up_with_message_bodies(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), waiting_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let () = w.ask(Request::SetThreadHandoff {
        thread: w.thread,
        policy: Some(HandoffPolicy::Budget),
        budget: Some(1),
    });
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");
    hand_off(&w, run, "Scout", "one");
    hand_off(&w, run, "Scout", "two");
    let id = pending(cx, &ws, w.thread);
    let card = format!("approval-{id}");
    wait_until(cx, "the pause card", |cx| {
        label_of(cx, window, card.clone()).is_some_and(|l| l.starts_with("Paused."))
    });
    assert_inset(cx, window, &ws, &w, &card, true);
    std::fs::write(tmp.path().join("go"), "").unwrap();
    let () = w.ask(Request::StopThread { thread: w.thread });
}

const MCP_TOOL: &str = "mcp__plugin_chrome-devtools-mcp_chrome-devtools__navigate_page";

#[gpui_kit::test]
fn a_long_tool_name_wraps_inside_its_card(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Sentinel"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Sentinel open the page");
    let run = live_run(cx, &ws, w.thread);
    let client = w.client.clone();
    std::thread::spawn(move || {
        let _ = futures::executor::block_on(client.request(Request::PermissionAsk {
            run,
            tool: MCP_TOOL.into(),
            input: serde_json::json!({"url": "https://example.com"}),
            tool_use_id: None,
        }));
    });
    let id = pending(cx, &ws, w.thread);
    let card = format!("approval-{id}");
    wait_until(cx, "the card", |cx| has(cx, window, card.clone()));
    assert_eq!(
        label_of(cx, window, card.clone()),
        Some(format!("Needs you · Sentinel wants to run {MCP_TOOL}")),
        "the label keeps the real name"
    );
    let outer = bounds_of(cx, window, card.clone()).unwrap();
    let title = bounds_of(cx, window, format!("approval-wants-{id}")).unwrap();
    assert!(outer.size.width.as_f32() <= 560.);
    assert!(
        title.origin.x + title.size.width <= outer.origin.x + outer.size.width,
        "the title stays inside the card: {title:?} in {outer:?}"
    );

    click(cx, window, format!("approval-decline-{id}"));
    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

const LONG_MCP_TOOL: &str = "mcp__plugin_x_a-server-with-a-very-long-name-for-tests__navigate_to_the_page_and_wait_until_the_network_is_idle";

#[gpui_kit::test]
fn a_long_activity_title_stays_inside_its_row(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let line = format!(
        r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_01","name":"{LONG_MCP_TOOL}","input":{{}}}}]}},"session_id":"s"}}"#
    );
    let claude = fake_claude(
        tmp.path(),
        &format!(
            "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"cwd\":\"/work/demo\",\"session_id\":\"s\",\"model\":\"m\",\"tools\":[]}}'\nprintf '%s\\n' '{line}'\nexec sleep 60"
        ),
    );
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge open the page");
    let run = live_run(cx, &ws, w.thread);
    click(cx, window, "inspector-tab-activity");
    let verb: ElementId = ("activity-verb", 0usize).into();
    wait_until(cx, "the row", |cx| has(cx, window, verb.clone()));
    let row = bounds_of(cx, window, ("activity-row", 0usize)).unwrap();
    let title = bounds_of(cx, window, verb).unwrap();
    assert!(
        title.origin.x + title.size.width <= row.origin.x + row.size.width,
        "the title is cut inside the row: {title:?} in {row:?}"
    );
    let card = bounds_of(cx, window, format!("run-card-{run}")).unwrap();
    let step = bounds_of(cx, window, ("run-step-verb", 0usize)).unwrap();
    assert!(
        step.origin.x + step.size.width <= card.origin.x + card.size.width,
        "the step is cut inside the card: {step:?} in {card:?}"
    );
    assert_eq!(
        label_of(cx, window, ("run-step", 0usize)).as_deref(),
        Some(
            "a-server-with-a-very-long-name-for-tests · navigate to the page and wait until the network is idle"
        )
    );

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}

fn six_calls_claude(dir: &Path) -> PathBuf {
    let mut script = String::from(
        "printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"cwd\":\"/work/demo\",\"session_id\":\"s\",\"model\":\"m\",\"tools\":[]}'\n",
    );
    for i in 1..=6 {
        script.push_str(&format!(
            "printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"toolu_{i}\",\"name\":\"Bash\",\"input\":{{\"command\":\"echo {i}\"}}}}]}},\"session_id\":\"s\"}}'\n"
        ));
    }
    script.push_str("exec sleep 60");
    fake_claude(dir, &script)
}

#[gpui_kit::test]
fn answered_asks_tag_their_steps_not_the_thread(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), six_calls_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge run the six");
    let run = live_run(cx, &ws, w.thread);
    wait_until(cx, "six steps", |cx| has(cx, window, ("run-step", 5usize)));
    let mut ids = Vec::new();
    for i in 1..=6 {
        let client = w.client.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answer = futures::executor::block_on(client.request(Request::PermissionAsk {
                run,
                tool: "Bash".into(),
                input: serde_json::json!({"command": format!("echo {i}")}),
                // Every other ask has no id and is matched by its input.
                tool_use_id: (i % 2 == 1).then(|| format!("toolu_{i}")),
            }));
            let _ = tx.send(answer.is_ok());
        });
        let id = pending(cx, &ws, w.thread);
        wait_until(cx, "the card", |cx| {
            has(cx, window, format!("approval-{id}"))
        });
        click(cx, window, format!("approval-allow-{id}"));
        wait_until(cx, "the answer", |_| rx.try_recv().is_ok());
        ids.push(id);
    }
    wait_until(cx, "every step tagged", |cx| {
        (0..6usize).all(|ix| {
            label_of(cx, window, ("run-step", ix)).is_some_and(|l| l.ends_with(" · allowed by you"))
        })
    });
    for (ix, id) in ids.iter().enumerate() {
        assert!(
            !has(cx, window, format!("approval-{id}")),
            "no line for ask {ix}"
        );
        assert_eq!(
            label_of(cx, window, ("run-step", ix)).unwrap(),
            format!("Running echo {} · allowed by you", ix + 1)
        );
    }

    // Activity tags the same rows.
    click(cx, window, "inspector-tab-activity");
    wait_until(cx, "the tagged rows", |cx| {
        shows(cx, window, "Run echo 1 · allowed by you")
            && shows(cx, window, "Run echo 6 · allowed by you")
    });

    click(cx, window, format!("run-stop-{run}"));
    wait_until(cx, "the run to end", |cx| {
        !has(cx, window, format!("live-{run}"))
    });
}
