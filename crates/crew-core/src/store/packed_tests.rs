use std::path::{Path, PathBuf};

use crate::agent::{AgentSpec, PermissionMode, Runtime};
use crate::event::{Event, PlanWindow, RunStatus, Spend, ToolKind};
use crate::ids::{AgentId, RunId, ThreadId};
use crate::store::{Author, Store, StoreError};
use serde_json::json;

struct World {
    dir: tempfile::TempDir,
    store: Store,
    thread: ThreadId,
    agent: AgentId,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("crew.db")).unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let thread = store.create_thread(c, "t").unwrap();
    let agent = store
        .create_agent(&AgentSpec {
            name: "Ada".into(),
            role: String::new(),
            runtime: Runtime::ClaudeCode,
            model: "m".into(),
            instructions: String::new(),
            permission_mode: PermissionMode::ReadOnly,
            allowed_tools: vec![],
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
            effort: None,
            compact_at: None,
        })
        .unwrap();
    World {
        dir,
        store,
        thread,
        agent,
    }
}

const LATER: i64 = i64::MAX;

fn text(s: &str) -> Event {
    Event::Message { text: s.into() }
}

fn usage(tokens: u64) -> Event {
    Event::Usage {
        context_tokens: tokens,
        context_window: Some(200_000),
        cache_ttl: Some(300),
        at: Some(1),
    }
}

fn spend(output: u64) -> Event {
    Event::Spend {
        spend: Spend {
            output_tokens: output,
            cost_micros: Some(output),
            ..Default::default()
        },
    }
}

fn call(name: &str, input: serde_json::Value) -> Event {
    Event::ToolCall {
        id: "t1".into(),
        name: name.into(),
        kind: ToolKind::Other,
        target: Some("ñandú/日本.rs".into()),
        input,
    }
}

fn check_json() -> serde_json::Value {
    json!({
        "key": "test-1", "run": RunId::new(), "thread": ThreadId::new(),
        "project": crate::ids::ProjectId::new(), "check_id": "test", "name": "Tëst",
        "tool": "cargo", "kind": "check", "started_at_ms": 1, "secs": 2, "state": "failed",
        "cached": false, "timed_out": false, "reading": "text", "tokens_full": 9,
        "tokens_summary": 3, "summary": "1 failed ✗"
    })
}

/// Every kind of event. A new kind must be added: the match has no catch-all.
fn every_event() -> Vec<Event> {
    let check: crate::checks::CheckRun = serde_json::from_value(check_json()).unwrap();
    let all = vec![
        Event::SessionStarted {
            session_id: "s1".into(),
            model: "m".into(),
            cwd: "/work/é".into(),
        },
        Event::SkillsListed {
            skills: vec!["日本".into()],
        },
        text("héllo 🦀 \u{0} \u{2028} \"quoted\" \\ \r\n\ttab"),
        Event::Thinking {
            text: "한국어 e\u{301}".into(),
        },
        call("mcp__linear__list", json!({"q": "ünï", "n": 1.5})),
        call("Skill", json!({"skill": "sup:er"})),
        Event::ToolResult {
            id: "t1".into(),
            is_error: true,
            output: "ligne\n".repeat(500),
        },
        Event::PermissionDenied {
            tool: "Bash".into(),
            input: json!({"command": "ls"}),
            reason: Some(String::new()),
        },
        usage(10),
        usage(20),
        Event::Compacted {
            before: Some(9),
            after: None,
        },
        Event::PlanLimits {
            windows: vec![PlanWindow {
                minutes: 300,
                used_percent: 4,
                resets_at_ms: None,
            }],
        },
        spend(5),
        Event::Image {
            path: "/a/ß.png".into(),
            caption: String::new(),
        },
        Event::Check {
            check: Box::new(check),
        },
        Event::Raw {
            line: "{\"type\":\"spend\"}".into(),
        },
        Event::Error {
            message: "bøom".into(),
        },
        spend(7),
        Event::TurnEnd {
            ok: true,
            summary: "listo ✅".into(),
            duration_ms: 12,
            num_turns: 3,
        },
    ];
    for e in &all {
        match e {
            Event::SessionStarted { .. }
            | Event::SkillsListed { .. }
            | Event::Message { .. }
            | Event::Thinking { .. }
            | Event::ToolCall { .. }
            | Event::ToolResult { .. }
            | Event::PermissionDenied { .. }
            | Event::TurnEnd { .. }
            | Event::Error { .. }
            | Event::Usage { .. }
            | Event::Compacted { .. }
            | Event::PlanLimits { .. }
            | Event::Spend { .. }
            | Event::Image { .. }
            | Event::Check { .. }
            | Event::Raw { .. } => {}
        }
    }
    let kinds: std::collections::HashSet<_> = all.iter().map(std::mem::discriminant).collect();
    assert_eq!(kinds.len(), 16);
    all
}

impl World {
    fn run(&self, session: &str, events: &[Event]) -> RunId {
        let r = self.store.create_run(self.thread, self.agent).unwrap();
        self.store
            .start_run(r, &Runtime::ClaudeCode, session)
            .unwrap();
        for e in events {
            self.store.append_event(r, e).unwrap();
        }
        r
    }

    fn ended(&self, session: &str, events: &[Event]) -> RunId {
        let r = self.run(session, events);
        self.store.set_run_status(r, RunStatus::Done).unwrap();
        r
    }

    fn pack(&self, r: RunId) {
        let packed = self.store.event_rows(r).unwrap().pack().unwrap();
        self.store.save_packed(&packed).unwrap();
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("crew.db")
    }

    fn sql(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.path()).unwrap()
    }

    fn rows(&self, r: RunId) -> Vec<(u64, String)> {
        let conn = self.sql();
        let mut stmt = conn
            .prepare("SELECT seq, body FROM events WHERE run_id = ?1 ORDER BY seq")
            .unwrap();
        stmt.query_map([r.to_string()], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    fn packed_count(&self) -> i64 {
        self.sql()
            .query_row("SELECT COUNT(*) FROM packed_events", [], |r| r.get(0))
            .unwrap()
    }
}

#[test]
fn every_event_survives_packing_byte_for_byte() {
    let w = world();
    let r = w.ended("s1", &every_event());
    let before = w.rows(r);
    let events = w.store.events(r, 0).unwrap();

    w.pack(r);

    assert!(w.rows(r).len() < before.len(), "the rows went");
    assert_eq!(w.store.event_bodies(r, 0).unwrap(), before);
    assert_eq!(w.store.events(r, 0).unwrap(), events);
    for from in 0..=before.len() as u64 {
        assert_eq!(
            w.store.events(r, from).unwrap(),
            events[from as usize..],
            "from {from}"
        );
    }
    let reader = w.store.open_reader().unwrap().unwrap();
    assert_eq!(reader.events(r, 0).unwrap(), events);
}

#[test]
fn text_that_is_no_event_is_kept_as_it_was() {
    let w = world();
    let r = w.ended("s1", &[text("a")]);
    let odd = "not json\n\0 é";
    w.sql()
        .execute(
            "INSERT INTO events VALUES (?1, 7, ?2)",
            [&r.to_string(), odd],
        )
        .unwrap();
    let before = w.rows(r);
    w.pack(r);
    assert_eq!(w.store.event_bodies(r, 0).unwrap(), before);
}

#[test]
fn a_late_event_follows_the_packed_ones() {
    let w = world();
    let r = w.ended("s1", &every_event());
    let n = every_event().len() as u64;
    w.pack(r);
    assert_eq!(w.store.append_event(r, &text("late")).unwrap(), n);
    assert_eq!(w.store.append_event(r, &text("later")).unwrap(), n + 1);
    let all = w.store.events(r, 0).unwrap();
    let seqs: Vec<u64> = all.iter().map(|(s, _)| *s).collect();
    assert_eq!(seqs, (0..n + 2).collect::<Vec<_>>());
    assert_eq!(all[n as usize].1, text("late"));
    assert_eq!(w.store.events(r, n).unwrap().len(), 2);
}

#[test]
fn an_event_added_while_packing_stays() {
    let w = world();
    let r = w.ended("s1", &[text("a"), text("b")]);
    let packed = w.store.event_rows(r).unwrap().pack().unwrap();
    assert_eq!(w.store.append_event(r, &text("late")).unwrap(), 2);
    w.store.save_packed(&packed).unwrap();
    let all: Vec<_> = w.store.events(r, 0).unwrap();
    assert_eq!(all, [(0, text("a")), (1, text("b")), (2, text("late"))]);
}

#[test]
fn only_runs_ended_long_enough_ago_are_picked() {
    let w = world();
    let old = w.ended("s1", &[text("a")]);
    let recent = w.ended("s2", &[text("a")]);
    let working = w.run("s3", &[text("a")]);
    let _empty = w.ended("s4", &[]);
    let conn = w.sql();
    conn.execute(
        "UPDATE runs SET ended_at = 1000 WHERE id = ?1",
        [old.to_string()],
    )
    .unwrap();
    conn.execute(
        "UPDATE runs SET ended_at = 1000 WHERE id = ?1",
        [working.to_string()],
    )
    .unwrap();
    assert_eq!(w.store.runs_to_pack(2000).unwrap(), [old]);
    assert_eq!(w.store.runs_to_pack(LATER).unwrap(), [old, recent]);
    w.pack(old);
    assert_eq!(w.store.runs_to_pack(LATER).unwrap(), [recent]);
}

#[test]
fn queries_answer_the_same_before_and_after_packing() {
    let w = world();
    w.ended("s1", &every_event());
    w.ended("s2", &[text("never started"), usage(3)]);
    w.ended(
        "s1",
        &[
            call("Read", json!({"x": {"name": "mcp__nested__x"}})),
            spend(30),
        ],
    );
    let resumed = w.run("s1", &[]);
    let ask = || {
        let mut calls = w.store.lean_call_bodies(w.agent).unwrap();
        calls.sort();
        w.store
            .save_reported_spend(
                resumed,
                &Spend {
                    output_tokens: 100,
                    cost_micros: Some(100),
                    ..Default::default()
                },
            )
            .unwrap();
        (
            w.store
                .resumable_run(w.thread, w.agent, &Runtime::ClaudeCode)
                .unwrap()
                .map(|r| r.id),
            w.store.starting_contexts(w.agent).unwrap(),
            calls,
            w.store.run(resumed).unwrap().spend,
            crate::lean::used_tools(&w.store, w.agent).unwrap(),
        )
    };
    let before = ask();
    assert!(before.0.is_some());
    assert_eq!(before.1.len(), 1);
    assert_eq!(before.2.len(), 3);
    assert_eq!(before.3.output_tokens, 70);
    for r in w.store.runs_to_pack(LATER).unwrap() {
        w.pack(r);
    }
    assert_eq!(w.packed_count(), 3);
    assert_eq!(ask(), before);
}

#[test]
fn a_run_resumed_after_its_earlier_one_was_packed_counts_only_its_own_spend() {
    let w = world();
    let first = w.ended("s1", &every_event());
    w.pack(first);
    let found = w
        .store
        .resumable_run(w.thread, w.agent, &Runtime::ClaudeCode)
        .unwrap()
        .unwrap();
    assert_eq!((found.id, found.session_id.as_str()), (first, "s1"));
    let next = w.run("s1", &[every_event().remove(0)]);
    w.store
        .save_reported_spend(
            next,
            &Spend {
                output_tokens: 10,
                cost_micros: Some(10),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(w.store.run(next).unwrap().spend.output_tokens, 3);
    let found = w
        .store
        .resumable_run(w.thread, w.agent, &Runtime::ClaudeCode)
        .unwrap();
    assert_eq!(found.unwrap().id, next);
}

#[test]
fn rows_that_differ_from_the_value_are_left_alone() {
    let w = world();
    let r = w.ended("s1", &every_event());
    let packed = w.store.event_rows(r).unwrap().pack().unwrap();
    w.sql()
        .execute(
            "UPDATE events SET body = '{\"type\":\"raw\",\"line\":\"other\"}' WHERE seq = 2",
            [],
        )
        .unwrap();
    let before = w.rows(r);
    let err = w.store.save_packed(&packed).unwrap_err();
    assert!(matches!(err, StoreError::PackMismatch(id) if id == r));
    assert_eq!(w.rows(r), before);
    assert_eq!(w.packed_count(), 0);
}

#[test]
fn failing_between_writing_and_deleting_changes_nothing() {
    let w = world();
    let r = w.ended("s1", &every_event());
    let before = w.rows(r);
    w.sql()
        .execute_batch(
            "CREATE TRIGGER stop BEFORE DELETE ON events WHEN OLD.seq = 6
             BEGIN SELECT RAISE(ABORT, 'cut off'); END",
        )
        .unwrap();
    let packed = w.store.event_rows(r).unwrap().pack().unwrap();
    assert!(w.store.save_packed(&packed).is_err());
    assert_eq!(w.rows(r), before);
    assert_eq!(w.packed_count(), 0);
    w.sql().execute_batch("DROP TRIGGER stop").unwrap();
    w.pack(r);
    assert_eq!(w.store.event_bodies(r, 0).unwrap(), before);
}

#[test]
fn a_damaged_value_fails_for_its_run_only() {
    let w = world();
    let bad = w.ended("s1", &every_event());
    let good = w.ended("s2", &every_event());
    w.pack(bad);
    w.pack(good);
    let conn = w.sql();
    let whole: Vec<u8> = conn
        .query_row(
            "SELECT events FROM packed_events WHERE run_id = ?1",
            [bad.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    let mut flipped = whole.clone();
    flipped[whole.len() / 2] ^= 0xff;
    let mut bad_sum = whole.clone();
    *bad_sum.last_mut().unwrap() ^= 1;
    for damaged in [
        flipped,
        bad_sum,
        whole[..whole.len() / 2].to_vec(),
        vec![],
        b"junk".to_vec(),
    ] {
        conn.execute(
            "UPDATE packed_events SET events = ?2 WHERE run_id = ?1",
            rusqlite::params![bad.to_string(), damaged],
        )
        .unwrap();
        let err = w.store.events(bad, 0).unwrap_err();
        assert!(matches!(err, StoreError::PackedEvents { run, .. } if run == bad));
        assert!(err.to_string().contains(&bad.to_string()), "{err}");
        assert_eq!(w.store.events(good, 0).unwrap().len(), every_event().len());
        assert_eq!(w.store.lean_call_bodies(w.agent).unwrap().len(), 2);
    }
}

#[test]
fn a_flipped_bit_is_a_packed_events_error_or_harmless() {
    let w = world();
    let bad = w.ended("s1", &every_event());
    let rows = w.rows(bad);
    let events = w.store.events(bad, 0).unwrap();
    w.pack(bad);
    let conn = w.sql();
    conn.execute_batch("PRAGMA synchronous = OFF").unwrap();
    let whole: Vec<u8> = conn
        .query_row("SELECT events FROM packed_events", [], |r| r.get(0))
        .unwrap();
    let mut wrong = Vec::new();
    for bit in 0..whole.len() * 8 {
        let mut damaged = whole.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        conn.execute("UPDATE packed_events SET events = ?1", [damaged])
            .unwrap();
        match w.store.events(bad, 0) {
            Err(StoreError::PackedEvents { run, .. }) if run == bad => {}
            // A few bits of a zlib stream change nothing in what it holds.
            Ok(same) if same == events && w.store.event_bodies(bad, 0).unwrap() == rows => {}
            other => wrong.push((bit, other.map(|e| e.len()))),
        }
    }
    assert!(
        wrong.is_empty(),
        "{} bits: {:?}",
        wrong.len(),
        wrong.first()
    );
    conn.execute("UPDATE packed_events SET events = 'text'", [])
        .unwrap();
    let err = w.store.events(bad, 0).unwrap_err();
    assert!(matches!(err, StoreError::PackedEvents { .. }), "{err}");
    assert_eq!(w.store.lean_call_bodies(w.agent).unwrap().len(), 0);
}

#[test]
fn a_full_disk_and_a_busy_database_are_not_about_one_run() {
    let w = world();
    let r = w.ended("s1", &every_event());
    let packed = w.store.event_rows(r).unwrap().pack().unwrap();
    let other = w.sql();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    w.store
        .conn
        .busy_timeout(std::time::Duration::ZERO)
        .unwrap();
    let busy = w.store.save_packed(&packed).unwrap_err();
    assert!(busy.stops_packing(), "{busy}");
    other.execute_batch("ROLLBACK").unwrap();

    let noisy: String = (0..40_000u64)
        .map(|n| format!("{:x}", n.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40))
        .collect();
    let big = w.ended("s2", &[text(&noisy)]);
    let packed = w.store.event_rows(big).unwrap().pack().unwrap();
    let pages = w.store.space().unwrap().pages;
    w.store
        .conn
        .query_row(&format!("PRAGMA max_page_count = {pages}"), [], |_| Ok(()))
        .unwrap();
    let full = w.store.save_packed(&packed).unwrap_err();
    assert!(full.stops_packing(), "{full}");

    w.sql()
        .execute(
            "INSERT INTO events VALUES (?1, 90, CAST(x'ff' AS TEXT))",
            [r.to_string()],
        )
        .unwrap();
    let unreadable = w.store.event_rows(r).err().unwrap();
    assert!(!unreadable.stops_packing(), "{unreadable}");
    assert!(!StoreError::PackMismatch(r).stops_packing());
}

#[test]
fn an_existing_database_opens_while_another_connection_writes() {
    let w = world();
    let other = w.sql();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    let store = Store::open(&w.path()).unwrap();
    assert!(started.elapsed().as_secs() < 2, "it doesn't wait");
    assert!(store.space().unwrap().gives_back);
}

fn fill(w: &World, runs: usize) -> Vec<RunId> {
    (0..runs)
        .map(|i| {
            let noise: String = (0..200)
                .map(|n| format!("{:x}", (n * 7919 + i * 104_729) % 65_521))
                .collect();
            w.ended(&format!("s{i}"), &vec![text(&noise); 60])
        })
        .collect()
}

/// As databases from before v33 are.
fn without_auto_vacuum(w: &World) {
    w.sql()
        .execute_batch("PRAGMA auto_vacuum = NONE; VACUUM;")
        .unwrap();
    assert!(!w.store.space().unwrap().gives_back);
}

#[test]
fn a_new_database_gives_space_back_in_steps() {
    let w = world();
    assert!(w.store.space().unwrap().gives_back);
    let runs = fill(&w, 20);
    let before: Vec<_> = runs.iter().map(|r| w.rows(*r)).collect();
    runs.iter().for_each(|r| w.pack(*r));
    let full = w.store.space().unwrap();
    assert!(full.free > 100, "{full:?}");
    w.store.give_back(50).unwrap();
    let after = w.store.space().unwrap();
    assert_eq!(after.free, full.free - 50);
    assert!(after.pages <= full.pages - 50);
    while w.store.space().unwrap().free > 0 {
        w.store.give_back(50).unwrap();
    }
    w.store.checkpoint().unwrap();
    let space = w.store.space().unwrap();
    let on_disk = std::fs::metadata(w.path()).unwrap().len();
    assert_eq!(on_disk, space.pages * space.page_size);
    for (r, rows) in runs.iter().zip(before) {
        assert_eq!(w.store.event_bodies(*r, 0).unwrap(), rows);
    }
}

#[test]
fn an_old_database_is_rebuilt_once_and_keeps_its_order() {
    let w = world();
    without_auto_vacuum(&w);
    let runs = fill(&w, 20);
    let messages: Vec<_> = (0..30)
        .map(|i| {
            w.store
                .add_message(w.thread, Author::You, &format!("m{i}"), None)
                .unwrap()
        })
        .collect();
    for id in messages.iter().step_by(3) {
        w.store.delete_message(*id).unwrap();
    }
    w.sql()
        .execute("UPDATE messages SET created_at = 5", [])
        .unwrap();
    let said = w.store.messages(w.thread).unwrap();
    let before: Vec<_> = runs.iter().map(|r| w.rows(*r)).collect();
    runs.iter().for_each(|r| w.pack(*r));
    let size = std::fs::metadata(w.path()).unwrap().len();

    w.store.rebuild().unwrap();

    let space = w.store.space().unwrap();
    assert!(space.gives_back);
    assert_eq!(space.free, 0);
    assert!(std::fs::metadata(w.path()).unwrap().len() < size / 2);
    assert_eq!(w.store.messages(w.thread).unwrap(), said);
    for (r, rows) in runs.iter().zip(before) {
        assert_eq!(w.store.event_bodies(*r, 0).unwrap(), rows);
    }
}

#[test]
fn a_rebuild_that_fails_leaves_the_database_working() {
    let w = world();
    without_auto_vacuum(&w);
    let r = w.ended("s1", &every_event());
    let before = w.rows(r);
    let other = w.sql();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    assert!(w.store.rebuild().is_err());
    assert!(started.elapsed().as_secs() < 2, "it doesn't wait");
    other.execute_batch("ROLLBACK").unwrap();
    assert!(!w.store.space().unwrap().gives_back);
    assert_eq!(w.store.event_bodies(r, 0).unwrap(), before);
    w.store.append_event(r, &text("still writes")).unwrap();
    w.store.rebuild().unwrap();
    assert!(w.store.space().unwrap().gives_back);
}

const CHILD_DB: &str = "CREW_TEST_PACK_DB";

/// Does nothing on its own: the test below runs it in a process it kills.
#[test]
fn child_packs_until_killed() {
    let Some(path) = std::env::var_os(CHILD_DB) else {
        return;
    };
    let store = Store::open(Path::new(&path)).unwrap();
    for r in store.runs_to_pack(LATER).unwrap() {
        store
            .save_packed(&store.event_rows(r).unwrap().pack().unwrap())
            .unwrap();
    }
    for _ in 0..200 {
        store.rebuild().unwrap();
    }
}

#[test]
fn a_killed_process_loses_nothing() {
    let w = world();
    without_auto_vacuum(&w);
    let mut runs = fill(&w, 60);
    runs.push(w.ended("last", &every_event()));
    let before: Vec<_> = runs.iter().map(|r| w.rows(*r)).collect();
    let mut packed = Vec::new();
    for ms in [30, 45, 60, 90, 150, 400] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "store::packed_tests::child_packs_until_killed"])
            .env(CHILD_DB, w.path())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(ms));
        child.kill().unwrap();
        child.wait().unwrap();
        packed.push(w.packed_count());
        let ok: String = w
            .sql()
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
        for (r, rows) in runs.iter().zip(&before) {
            assert_eq!(&w.store.event_bodies(*r, 0).unwrap(), rows);
        }
    }
    println!("packed at each kill: {packed:?}");
}
