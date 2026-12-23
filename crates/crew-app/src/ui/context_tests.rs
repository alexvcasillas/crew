use std::path::{Path, PathBuf};
use std::time::Duration;

use crew_core::agent::{CompactAt, Runtime};
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{AgentId, JobId, ThreadId};
use crew_core::store::{FreshStart, StoredAgent, StoredRun, StoredThread};
use crew_proto::ServerMsg;
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

use super::common::now_ms;
use super::context::{Meter, meter, rounded};
use super::inspector_tests::run_of;
use super::pr_tests::reactivate;
use super::settings::agents::{CONNECTOR_NOTE, NO_SESSIONS};
use super::test_ui::{click, has, label_of, press, shows_within, type_text, wait_until};
use super::thread_tests::{World, open_thread, world};
use super::workspace::Workspace;
use crate::model::State;
use crate::model::tests::{agent, message, one_thread, run, status};
use crate::test_support::{Daemon, fake_claude, short_home};

const HOUR: i64 = 3_600_000;

struct Thread {
    state: State,
    thread: StoredThread,
    agent: StoredAgent,
    seq: u64,
}

impl Thread {
    fn new(runtime: Runtime, compact_at: Option<u64>) -> Self {
        let (mut state, _, _, thread) = one_thread();
        state.watch(thread.id);
        let mut agent = agent("Forge");
        agent.spec.runtime = runtime;
        agent.spec.compact_at = compact_at.map(CompactAt::Tokens);
        state.apply(ServerMsg::AgentChanged {
            agent: agent.clone(),
        });
        Self {
            state,
            thread,
            agent,
            seq: 0,
        }
    }

    fn run(&mut self, ord: i64, now: RunStatus) -> StoredRun {
        let run = StoredRun {
            agent: self.agent.id,
            runtime: self.agent.spec.runtime.clone(),
            session_id: if now == RunStatus::Queued { "" } else { "s" }.into(),
            ord,
            ..run(self.thread.id, now, ord)
        };
        self.state.apply(status(&run));
        run
    }

    fn event(&mut self, run: &StoredRun, event: Event) {
        self.seq += 1;
        self.state.apply(ServerMsg::Event {
            thread: self.thread.id,
            run: run.id,
            seq: self.seq as _,
            event,
        });
    }

    fn used(&mut self, run: &StoredRun, tokens: u64, window: Option<u64>, ttl: Option<u32>) {
        self.event(
            run,
            Event::Usage {
                context_tokens: tokens,
                context_window: window,
                cache_ttl: ttl,
                at: ttl.map(|_| 0),
            },
        );
    }

    fn start_fresh(&mut self, after: i64) {
        self.thread.fresh_starts = vec![FreshStart {
            agent: self.agent.id,
            after,
        }];
        self.state.apply(ServerMsg::ThreadChanged {
            thread: self.thread.clone(),
        });
    }

    fn meter(&self) -> Meter {
        meter(&self.state, self.thread.id, self.agent.id).unwrap()
    }
}

fn shown(rows: Vec<(&'static str, String, &'static str)>) -> Vec<(&'static str, String)> {
    rows.into_iter()
        .map(|(what, value, _)| (what, value))
        .collect()
}

#[test]
fn the_limit_is_the_one_the_agent_really_has() {
    for (runtime, picked, window, limit, size) in [
        // Haiku's default Compact at.
        (
            Runtime::ClaudeCode,
            None,
            Some(200_000),
            Some(120_000),
            "60k / 120k",
        ),
        (
            Runtime::ClaudeCode,
            Some(150_000),
            Some(200_000),
            Some(150_000),
            "60k / 150k",
        ),
        (
            Runtime::ClaudeCode,
            Some(400_000),
            Some(200_000),
            Some(200_000),
            "60k / 200k",
        ),
        (
            Runtime::Codex,
            None,
            Some(258_400),
            Some(258_400),
            "60k / 258k",
        ),
        (Runtime::Codex, None, None, None, "60k tokens"),
    ] {
        let mut t = Thread::new(runtime, picked);
        let run = t.run(1, RunStatus::Done);
        t.used(&run, 60_000, window, None);
        assert_eq!(t.meter().limit, limit);
        assert_eq!(t.meter().size(" / "), size);
    }
}

#[test]
fn grey_to_half_then_blue_and_amber_once_cold() {
    let mut t = Thread::new(Runtime::ClaudeCode, Some(200_000));
    let run = t.run(1, RunStatus::Done);
    assert!(
        meter(&t.state, t.thread.id, t.agent.id).is_none(),
        "nothing reported yet"
    );
    t.used(&run, 100_000, None, Some(3600));
    assert_eq!(t.meter().token(0), "text-tertiary");
    t.used(&run, 100_001, None, Some(3600));
    assert_eq!(t.meter().token(0), "accent-blue");
    assert_eq!(t.meter().token(HOUR - 1), "accent-blue");
    assert_eq!(t.meter().token(HOUR), "warning");
}

#[test]
fn rows_say_what_the_next_reply_reads_or_writes() {
    let mut t = Thread::new(Runtime::ClaudeCode, None);
    let run = t.run(1, RunStatus::Done);
    t.used(&run, 31_000, None, Some(300));
    assert_eq!(t.meter().cache_until, Some(300_000), "as long as it said");
    let until = super::common::clock(300_000);
    assert_eq!(
        shown(t.meter().rows(0)),
        [
            ("Next reply reads", "31k from cache".to_string()),
            ("Cache", format!("Warm until {until}")),
        ]
    );
    assert_eq!(
        shown(t.meter().rows(300_000)),
        [
            ("Next reply writes", "31k again".to_string()),
            ("Cache", format!("Cold since {until}")),
        ]
    );
    t.used(&run, 32_000, None, None);
    assert_eq!(
        shown(t.meter().rows(0)),
        [("Next reply reads", "32k".to_string())],
        "no cache line when the run doesn't say"
    );
    t.event(
        &run,
        Event::Compacted {
            before: Some(32_000),
            after: Some(9_000),
        },
    );
    assert_eq!(t.meter().tokens, 9_000);
}

#[test]
fn a_run_working_or_queued_turns_both_off() {
    for now in [RunStatus::Working, RunStatus::Queued] {
        let mut t = Thread::new(Runtime::ClaudeCode, None);
        let run = t.run(1, RunStatus::Done);
        t.used(&run, 31_000, None, Some(3600));
        assert!(t.meter().can_compact() && t.meter().can_start_fresh());
        t.run(2, now);
        assert!(!t.meter().can_compact() && !t.meter().can_start_fresh());
        assert_eq!(shown(t.meter().rows(0)), [("Cache", "Warm".to_string())]);
    }
}

#[test]
fn compact_only_where_it_works() {
    for (runtime, works) in [
        (Runtime::ClaudeCode, true),
        (Runtime::Codex, true),
        (Runtime::Grok, false),
        (Runtime::Gemini, false),
    ] {
        let mut t = Thread::new(runtime, None);
        let run = t.run(1, RunStatus::Done);
        t.used(&run, 31_000, None, None);
        assert_eq!(t.meter().can_compact(), works);
        assert!(t.meter().can_start_fresh());
    }
}

#[test]
fn undo_lasts_until_the_new_session_starts() {
    let mut t = Thread::new(Runtime::ClaudeCode, None);
    let thread = t.thread.id;
    for body in ["one", "two"] {
        t.state.apply(ServerMsg::Message {
            thread,
            message: message(thread, body, 1),
        });
    }
    let run = t.run(1, RunStatus::Done);
    t.used(&run, 31_000, None, Some(3600));
    t.start_fresh(1);
    let sends = |n| {
        vec![
            ("Next reply sends", format!("The thread's {n} messages")),
            ("Cache", "None yet".to_string()),
        ]
    };
    assert_eq!(t.meter().size(" of "), "0 of 120k");
    assert_eq!(shown(t.meter().rows(0)), sends(2));
    assert!(t.meter().can_undo && !t.meter().can_start_fresh() && !t.meter().can_compact());

    t.run(2, RunStatus::Queued);
    assert!(t.meter().can_undo, "it hasn't started");
    let new = t.run(3, RunStatus::Working);
    assert!(!t.meter().can_undo);
    t.event(&new, session("m"));
    t.used(&new, 12_000, None, Some(3600));
    assert_eq!((t.meter().tokens, t.meter().fresh), (12_000, None));
}

fn session(model: &str) -> Event {
    Event::SessionStarted {
        session_id: "s".into(),
        model: model.into(),
        cwd: "/w".into(),
    }
}

#[test]
fn a_fresh_session_that_ended_early_leaves_a_way_on() {
    let mut t = Thread::new(Runtime::ClaudeCode, None);
    let run = t.run(1, RunStatus::Done);
    t.used(&run, 31_000, None, Some(3600));
    t.start_fresh(1);
    t.run(2, RunStatus::Failed);
    assert!(t.meter().can_undo, "its CLI never came up");

    let new = t.run(3, RunStatus::Stopped);
    t.event(&new, session("m"));
    assert_eq!(t.meter().fresh, Some(0));
    assert!(!t.meter().can_undo && t.meter().can_start_fresh());
    t.run(4, RunStatus::Working);
    assert!(!t.meter().can_start_fresh());
}

#[test]
fn a_job_run_leaves_start_fresh_to_the_next_message() {
    let mut t = Thread::new(Runtime::ClaudeCode, None);
    let run = t.run(1, RunStatus::Done);
    t.used(&run, 31_000, None, Some(3600));
    t.start_fresh(1);
    let ran = |t: &mut Thread, ord, job, tokens| {
        let run = StoredRun {
            job,
            ..t.run(ord, RunStatus::Done)
        };
        t.state.apply(status(&run));
        t.event(&run, session("m"));
        t.used(&run, tokens, None, Some(3600));
    };
    let job = Some(JobId::new());
    ran(&mut t, 2, job, 8_000);
    assert!(t.meter().fresh.is_some() && t.meter().can_undo);
    ran(&mut t, 3, None, 12_000);
    assert_eq!((t.meter().tokens, t.meter().fresh), (12_000, None));
    ran(&mut t, 4, job, 9_000);
    assert_eq!((t.meter().tokens, t.meter().fresh), (9_000, None));
}

#[test]
fn another_models_run_says_nothing_of_the_limit_or_the_cache() {
    // The agent is on Haiku.
    let mut t = Thread::new(Runtime::ClaudeCode, Some(400_000));
    let run = t.run(1, RunStatus::Done);
    t.event(&run, session("claude-haiku-4-5-20251001"));
    t.used(&run, 31_000, Some(300_000), Some(3600));
    assert_eq!(t.meter().cache_until, Some(HOUR));

    let other = t.run(2, RunStatus::Done);
    t.event(&other, session("claude-opus-4-1"));
    t.used(&other, 40_000, Some(200_000), Some(3600));
    let m = t.meter();
    assert_eq!((m.tokens, m.limit), (40_000, Some(300_000)));
    assert_eq!(m.cache_until, None);
    assert_eq!(m.token(0), "warning");
    assert_eq!(
        shown(m.rows(0)),
        [("Next reply writes", "40k again".to_string())]
    );

    // The same goes once the agent itself moves to another model.
    t.agent.spec.model = "claude-opus-4-1".into();
    t.state.apply(ServerMsg::AgentChanged {
        agent: t.agent.clone(),
    });
    let m = t.meter();
    assert_eq!((m.limit, m.cache_until), (Some(200_000), Some(HOUR)));
}

#[test]
fn tokens_are_rounded() {
    let all = [999, 1_000, 40_807, 999_499].map(rounded);
    assert_eq!(all, ["999", "1k", "41k", "999k"]);
}

/// Its replies read 90k with an hour's cache; `/compact` leaves 12k. It waits while `hold` exists.
fn caching_claude(dir: &Path) -> PathBuf {
    let run = r#"for last in "$@"; do :; done
printf '{"type":"system","subtype":"init","cwd":"/w","session_id":"s","model":"m","tools":[]}\n'
while [ -e 'DIR/hold' ]; do sleep 0.02; done
if [ "$last" = /compact ]; then
  printf '{"type":"system","subtype":"compact_boundary","session_id":"s","compact_metadata":{"trigger":"manual","pre_tokens":90000,"post_tokens":12000}}\n'
  text=; turns=0
else
  printf '{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":400,"cache_read_input_tokens":89100,"cache_creation_input_tokens":500,"cache_creation":{"ephemeral_1h_input_tokens":500,"ephemeral_5m_input_tokens":0},"output_tokens":7}}}\n'
  text=ok; turns=1
fi
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s","duration_ms":1,"num_turns":%d,"permission_denials":[],"session_id":"s"}\n' "$text" $turns"#;
    fake_claude(dir, &run.replace("DIR", &dir.to_string_lossy()))
}

/// Forge answered once, and the run panel shows how full it is.
fn answered(
    cx: &mut TestAppContext,
    home: &Path,
    w: &World,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let (window, ws) = open_thread(cx, home, w);
    w.post("@Forge look");
    run_of(cx, &ws, w.thread, w.agents[0], RunStatus::Done);
    click(cx, window, "inspector-tab-activity");
    wait_for_size(cx, window, "Context 90k of 120k");
    (window, ws)
}

fn wait_for_size(cx: &mut TestAppContext, window: AnyWindowHandle, size: &str) {
    wait_until(cx, size, |cx| {
        label_of(cx, window, "context-usage").as_deref() == Some(size)
    });
}

fn messages(cx: &mut TestAppContext, ws: &Entity<Workspace>, thread: ThreadId) -> usize {
    ws.read_with(cx, |ws, _| ws.state().messages(thread).len())
}

fn compact_runs(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    thread: ThreadId,
    agent: AgentId,
) -> Vec<RunStatus> {
    ws.read_with(cx, |ws, _| {
        let runs = ws.state().thread_runs(thread).into_iter();
        runs.filter(|r| r.agent == agent && r.compact)
            .map(|r| r.status.clone())
            .collect()
    })
}

#[gpui_kit::test]
fn the_popover_compacts_and_starts_fresh_by_keyboard(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), caching_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = answered(cx, home.path(), &w);
    let waits = |cx: &mut TestAppContext| ws.read_with(cx, |ws, _| ws.context_waits_until());
    assert_eq!(waits(cx), None, "no timer while it's closed");

    click(cx, window, "context-usage");
    assert_eq!(
        label_of(cx, window, "context-popover").as_deref(),
        Some("Forge's context, 90k of 120k")
    );
    assert_eq!(
        label_of(cx, window, "context-Next reply reads").as_deref(),
        Some("Next reply reads: 90k from cache")
    );
    assert!(
        label_of(cx, window, "context-Cache").is_some_and(|l| l.starts_with("Cache: Warm until "))
    );
    assert!(waits(cx).is_some());
    press(cx, window, "escape");
    assert!(!has(cx, window, "context-popover"));
    assert_eq!(waits(cx), None);

    click(cx, window, "context-usage");
    click(cx, window, "context-usage");
    assert!(!has(cx, window, "context-popover"), "a second click closes");

    let before = messages(cx, &ws, w.thread);
    std::fs::write(tmp.path().join("hold"), "").unwrap();
    click(cx, window, "context-usage");
    press(cx, window, "tab");
    press(cx, window, "enter");
    wait_until(cx, "it compacting", |cx| {
        has(cx, window, "context-compacting")
    });
    assert!(!has(cx, window, "context-compact") && !has(cx, window, "context-start-fresh"));
    std::fs::remove_file(tmp.path().join("hold")).unwrap();
    wait_for_size(cx, window, "Context 12k of 120k");
    wait_until(cx, "the compact run done", |cx| {
        compact_runs(cx, &ws, w.thread, w.agents[0]) == [RunStatus::Done]
    });
    assert_eq!(messages(cx, &ws, w.thread), before, "no reply");

    press(cx, window, "tab");
    press(cx, window, "tab");
    press(cx, window, "enter");
    wait_for_size(cx, window, "Context 0 of 120k");
    assert!(!has(cx, window, "context-start-fresh"));
    click(cx, window, "context-undo");
    wait_for_size(cx, window, "Context 12k of 120k");
}

/// Test timers don't move with the clock, like the app's while the Mac sleeps.
#[gpui_kit::test]
fn coming_back_after_a_sleep_shows_the_cache_cold(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), caching_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = answered(cx, home.path(), &w);
    let left = 1_500;
    ws.update(cx, |ws, cx| {
        let run = ws.state().thread_runs(w.thread)[0].id;
        ws.change_state(cx, |s| {
            s.apply(ServerMsg::Event {
                thread: w.thread,
                run,
                seq: 1_000,
                event: Event::Usage {
                    context_tokens: 91_000,
                    context_window: None,
                    cache_ttl: Some(3600),
                    at: Some(now_ms() - HOUR + left),
                },
            })
        });
        cx.notify();
    });
    click(cx, window, "context-usage");
    let waits = |cx: &mut TestAppContext| ws.read_with(cx, |ws, _| ws.context_waits_until());
    assert!(waits(cx).is_some());
    std::thread::sleep(Duration::from_millis(left as u64 + 50));
    assert!(waits(cx).is_some(), "it slept too");
    reactivate(cx, window, &ws);
    assert_eq!(waits(cx), None);
    assert!(
        label_of(cx, window, "context-Cache").is_some_and(|l| l.starts_with("Cache: Cold since "))
    );
}

#[gpui_kit::test]
fn both_are_in_the_palette_unless_the_agent_works(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), caching_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = answered(cx, home.path(), &w);
    let offers = |cx: &mut TestAppContext, query: &str, label: &str| {
        press(cx, window, "cmd-k");
        type_text(cx, window, query);
        cx.run_until_parked();
        shows_within(cx, window, "palette", label)
    };

    std::fs::write(tmp.path().join("hold"), "").unwrap();
    w.post("@Forge again");
    run_of(cx, &ws, w.thread, w.agents[0], RunStatus::Working);
    for (query, label) in [
        ("compact context", "Compact context"),
        ("start fresh", "Start fresh"),
    ] {
        assert!(!offers(cx, query, label), "{label}");
        press(cx, window, "escape");
    }
    std::fs::remove_file(tmp.path().join("hold")).unwrap();
    wait_until(cx, "Forge idle", |cx| {
        ws.read_with(cx, |ws, _| ws.state().working_agents().is_empty())
    });

    assert!(offers(cx, "compact context", "Compact context"));
    press(cx, window, "enter");
    wait_for_size(cx, window, "Context 12k of 120k");
    wait_until(cx, "Forge idle", |cx| {
        compact_runs(cx, &ws, w.thread, w.agents[0]) == [RunStatus::Done]
    });
    assert!(offers(cx, "start fresh", "Start fresh"));
    press(cx, window, "enter");
    wait_for_size(cx, window, "Context 0 of 120k");
}

#[test]
fn the_connector_note_says_the_others_load_too() {
    assert_eq!(
        CONNECTOR_NOTE,
        "Turning on one also loads the names of the others"
    );
}

#[gpui_kit::test]
fn settings_show_what_new_sessions_started_with(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), caching_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, _) = answered(cx, home.path(), &w);
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    click(cx, window, format!("settings-agent-{}", w.agents[0]));
    wait_until(cx, "the starting context", |cx| {
        label_of(cx, window, "agent-starting-context").as_deref() == Some("90k tokens")
    });
    assert_eq!(
        label_of(cx, window, ("agent-starting-day", 0usize)).as_deref(),
        Some("Today: 90k tokens")
    );
    assert!(!has(cx, window, ("agent-starting-day", 1usize)));
    assert!(!shows_within(
        cx,
        window,
        "agent-starting-context",
        NO_SESSIONS
    ));
}
