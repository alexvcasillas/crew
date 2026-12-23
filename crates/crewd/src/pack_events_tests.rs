use std::collections::HashSet;

use crew_core::agent::Runtime;
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{RunId, ThreadId};
use crew_core::store::{RunFilter, Store};
use crew_proto::{Request, ServerMsg};
use rusqlite::{Connection, params};

use super::Packing;
use crate::jobs::tests::{Setup, flag, logged_calls, setup_with};

fn setup() -> Setup {
    let s = setup_with(|dir| Store::open(&dir.join("crew.db")).unwrap());
    s.svc.clock().set_awake(true);
    s
}

fn text(s: &str) -> Event {
    Event::Message { text: s.into() }
}

impl Setup {
    fn sql(&self) -> Connection {
        Connection::open(self.dir.join("crew.db")).unwrap()
    }

    fn thread(&self) -> ThreadId {
        self.svc
            .db()
            .store
            .create_thread(self.channel, "t")
            .unwrap()
    }

    /// A finished run that ended `hours` before the clock's now.
    fn ended(&self, thread: ThreadId, hours: i64, events: &[Event]) -> RunId {
        let db = self.svc.db();
        let run = db.store.create_run(thread, self.agent).unwrap();
        db.store.start_run(run, &Runtime::ClaudeCode, "s").unwrap();
        for e in events {
            db.store.append_event(run, e).unwrap();
        }
        db.store.set_run_status(run, RunStatus::Done).unwrap();
        self.end_at(run, hours);
        run
    }

    fn end_at(&self, run: RunId, hours: i64) {
        let ended = self.svc.clock().now().timestamp_millis() - hours * 3_600_000;
        self.sql()
            .execute(
                "UPDATE runs SET ended_at = ?2 WHERE id = ?1",
                params![run.to_string(), ended],
            )
            .unwrap();
    }

    fn packed(&self) -> HashSet<String> {
        let conn = self.sql();
        let mut stmt = conn.prepare("SELECT run_id FROM packed_events").unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    async fn pack(&self) {
        self.svc.pack_ended_runs(&mut Packing::default()).await;
    }

    fn backlog(&self, thread: ThreadId) -> Vec<ServerMsg> {
        self.svc.subscribe(thread).unwrap().msgs
    }
}

fn ids(runs: &[RunId]) -> HashSet<String> {
    runs.iter().map(RunId::to_string).collect()
}

#[tokio::test]
async fn packs_runs_that_ended_a_day_ago_and_opens_their_thread_the_same() {
    let s = setup();
    let t = s.thread();
    let old = s.ended(t, 25, &[text("één"), text("two")]);
    let other = s.ended(t, 100, &[text("three")]);
    s.ended(t, 23, &[text("recent")]);
    let working = s.ended(t, 100, &[text("working")]);
    s.sql()
        .execute(
            "UPDATE runs SET status = 'working' WHERE id = ?1",
            [working.to_string()],
        )
        .unwrap();
    let before = s.backlog(t);
    s.pack().await;
    assert_eq!(s.packed(), ids(&[old, other]));
    assert_eq!(s.backlog(t), before);
}

#[tokio::test]
async fn does_nothing_in_a_dark_wake() {
    let s = setup();
    let old = s.ended(s.thread(), 48, &[text("a")]);
    s.svc.clock().set_awake(false);
    s.pack().await;
    assert!(s.packed().is_empty());
    s.svc.clock().set_awake(true);
    s.pack().await;
    assert_eq!(s.packed(), ids(&[old]));
}

#[tokio::test]
async fn a_run_that_fails_its_check_is_left_alone_and_the_others_go_on() {
    let s = setup();
    let t = s.thread();
    let bad = s.ended(t, 50, &[text("bad"), text("b")]);
    let good = s.ended(t, 49, &[text("good")]);
    // Changes the row between reading and saving.
    s.sql()
        .execute_batch(&format!(
            "CREATE TRIGGER meddle AFTER INSERT ON packed_events WHEN NEW.run_id = '{bad}'
             BEGIN UPDATE events SET body = '{{\"type\":\"raw\",\"line\":\"x\"}}'
             WHERE run_id = NEW.run_id AND seq = 1; END"
        ))
        .unwrap();
    let before = s.backlog(t);
    let mut packing = Packing::default();
    s.svc.pack_ended_runs(&mut packing).await;
    assert_eq!(s.packed(), ids(&[good]));
    assert_eq!(s.backlog(t), before);
    assert_eq!(packing.skip, HashSet::from([bad]));
}

#[tokio::test]
async fn a_damaged_run_shows_an_error_and_the_rest_of_its_thread() {
    let s = setup();
    let t = s.thread();
    let bad = s.ended(t, 50, &[text("bad")]);
    let good = s.ended(t, 49, &[text("good")]);
    s.pack().await;
    s.sql()
        .execute(
            "UPDATE packed_events SET events = x'00' WHERE run_id = ?1",
            [bad.to_string()],
        )
        .unwrap();
    let events: Vec<_> = s
        .backlog(t)
        .into_iter()
        .filter_map(|m| match m {
            ServerMsg::Event { run, event, .. } => Some((run, event)),
            _ => None,
        })
        .collect();
    let [(first, Event::Error { message }), second] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(*first, bad);
    assert!(message.contains("can't be read"), "{message}");
    assert_eq!(*second, (good, text("good")));
    let edits = s.svc.run_edits(t, &s.dir).unwrap();
    assert_eq!(edits, [(bad, vec![]), (good, vec![])]);
    s.svc.agent_profile(s.agent).await.unwrap();
}

#[tokio::test]
async fn a_thread_opens_whichever_bit_of_a_packed_run_is_damaged() {
    let s = setup();
    let t = s.thread();
    let said = [text("a \"quoted\" line\n"), text("bad é")];
    let bad = s.ended(t, 50, &said);
    let good = s.ended(t, 49, &[text("good")]);
    s.pack().await;
    let conn = s.sql();
    conn.execute_batch("PRAGMA synchronous = OFF").unwrap();
    let id = bad.to_string();
    let whole: Vec<u8> = conn
        .query_row(
            "SELECT events FROM packed_events WHERE run_id = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let mut harmless = 0;
    for bit in 0..whole.len() * 8 {
        let mut damaged = whole.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        conn.execute(
            "UPDATE packed_events SET events = ?2 WHERE run_id = ?1",
            params![id, damaged],
        )
        .unwrap();
        let backlog = s.svc.subscribe(t);
        let events: Vec<_> = backlog
            .unwrap_or_else(|e| panic!("bit {bit}: {e}"))
            .msgs
            .into_iter()
            .filter_map(|m| match m {
                ServerMsg::Event { run, event, .. } => Some((run, event)),
                _ => None,
            })
            .collect();
        assert_eq!(events.last(), Some(&(good, text("good"))), "bit {bit}");
        match &events[..events.len() - 1] {
            [(run, Event::Error { .. })] => assert_eq!(*run, bad),
            // A few bits of a zlib stream change nothing in what it holds.
            same => {
                assert_eq!(same, said.clone().map(|e| (bad, e)), "bit {bit}");
                harmless += 1;
            }
        }
        s.svc.run_edits(t, &s.dir).unwrap();
    }
    assert!(
        harmless < whole.len(),
        "{harmless} of {} bits",
        whole.len() * 8
    );
}

#[tokio::test]
async fn a_run_that_cant_be_read_doesnt_hold_up_later_ones() {
    let s = setup();
    let t = s.thread();
    let bad = s.ended(t, 50, &[text("bad")]);
    let good = s.ended(t, 49, &[text("good")]);
    s.sql()
        .execute(
            "INSERT INTO events VALUES (?1, 1, CAST(x'ff' AS TEXT))",
            [bad.to_string()],
        )
        .unwrap();
    let mut packing = Packing::default();
    s.svc.pack_ended_runs(&mut packing).await;
    s.svc.pack_ended_runs(&mut packing).await;
    assert_eq!(s.packed(), ids(&[good]));
    assert_eq!(packing.skip, HashSet::from([bad]));
    assert_eq!(packing.told.len(), 1, "{:?}", packing.told);
    assert!(packing.told[0].contains(&bad.to_string()));
}

#[tokio::test]
async fn a_busy_database_stops_the_pass_and_the_next_one_goes_on() {
    let s = setup();
    let run = s.ended(s.thread(), 50, &[text("a")]);
    let other = s.sql();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut packing = Packing::default();
    s.svc.pack_ended_runs(&mut packing).await;
    assert!(packing.skip.is_empty());
    assert_eq!(packing.told.len(), 1, "{:?}", packing.told);
    assert!(packing.told[0].contains("stopped for now"));
    other.execute_batch("ROLLBACK").unwrap();
    s.svc.pack_ended_runs(&mut packing).await;
    assert_eq!(s.packed(), ids(&[run]));
}

#[tokio::test]
async fn too_little_disk_space_is_told_once() {
    let s = setup();
    fill(&s);
    old_kind(&s);
    let mut packing = Packing {
        keep_free: u64::MAX / 2,
        ..Packing::default()
    };
    for _ in 0..3 {
        s.svc.pack_ended_runs(&mut packing).await;
    }
    assert_eq!(packing.told.len(), 1, "{:?}", packing.told);
    assert!(packing.told[0].contains("disk space"));
    assert!(!s.svc.db().store.space().unwrap().gives_back);
    packing.keep_free = 0;
    s.svc.pack_ended_runs(&mut packing).await;
    assert!(s.svc.db().store.space().unwrap().gives_back);
}

#[tokio::test]
async fn a_run_resumes_the_session_of_a_packed_one() {
    let s = setup();
    let t = s.thread();
    let post = async |body: &str| {
        s.svc
            .handle(Request::PostMessage {
                thread: t,
                body: body.into(),
                skill: None,
                model_override: None,
                attachments: vec![],
            })
            .await
            .unwrap();
        let runs = s.svc.db().store.runs(RunFilter {
            status: None,
            thread: Some(t),
        });
        let run = runs.unwrap().last().unwrap().id;
        s.until_ended(run).await;
        run
    };
    let first = post("@Forge one").await;
    s.end_at(first, 48);
    let said = s.svc.db().store.events(first, 0).unwrap();
    s.pack().await;
    assert_eq!(s.packed(), ids(&[first]));
    let second = post("@Forge two").await;
    assert_ne!(first, second);
    let calls = logged_calls(&s.dir);
    let session = s.svc.db().store.run(first).unwrap().session_id;
    assert_eq!(flag(calls.last().unwrap(), "--resume"), Some(&*session));
    assert_eq!(s.svc.db().store.events(first, 0).unwrap(), said);
}

fn noise(seed: u64) -> String {
    let mut x = seed + 1;
    (0..1000)
        .map(|_| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            format!("{:x}", (x >> 33) & 0xffff)
        })
        .collect()
}

/// 12 MB of events that pack well, as rows.
fn fill(s: &Setup) -> ThreadId {
    let t = s.thread();
    for run in 0..6 {
        let one = text(&noise(run));
        s.ended(t, 48, &vec![one; 500]);
    }
    t
}

fn old_kind(s: &Setup) {
    s.sql()
        .execute_batch("PRAGMA auto_vacuum = NONE; VACUUM;")
        .unwrap();
}

#[tokio::test]
async fn an_old_database_shrinks_once_nothing_runs() {
    let s = setup();
    let t = fill(&s);
    old_kind(&s);
    let size = || std::fs::metadata(s.dir.join("crew.db")).unwrap().len();
    let full = size();
    let before = s.backlog(t);
    let working = s.ended(s.thread(), 0, &[]);
    let status = |status: &str| {
        s.sql()
            .execute(
                "UPDATE runs SET status = ?2 WHERE id = ?1",
                params![working.to_string(), status],
            )
            .unwrap();
    };
    status("working");
    s.pack().await;
    assert_eq!(s.packed().len(), 6);
    assert!(!s.svc.db().store.space().unwrap().gives_back);

    status("done");
    s.pack().await;
    assert!(s.svc.db().store.space().unwrap().gives_back);
    assert!(size() < full / 4, "{} of {full}", size());
    assert_eq!(s.backlog(t), before);
}

#[tokio::test]
async fn a_rebuild_that_fails_is_tried_again() {
    let s = setup();
    let t = fill(&s);
    old_kind(&s);
    let before = s.backlog(t);
    let runs = s.svc.db().store.runs_to_pack(i64::MAX).unwrap();
    for run in runs {
        let db = s.svc.db();
        let packed = db.store.event_rows(run).unwrap().pack().unwrap();
        db.store.save_packed(&packed).unwrap();
    }
    let other = s.sql();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    s.pack().await;
    assert!(!s.svc.db().store.space().unwrap().gives_back);
    assert_eq!(s.backlog(t), before);
    other.execute_batch("ROLLBACK").unwrap();
    s.pack().await;
    assert!(s.svc.db().store.space().unwrap().gives_back);
    assert_eq!(s.backlog(t), before);
}

#[tokio::test]
async fn a_new_database_shrinks_in_steps_and_keeps_some_room() {
    let s = setup();
    let t = fill(&s);
    let before = s.backlog(t);
    s.pack().await;
    let space = s.svc.db().store.space().unwrap();
    assert!(
        space.free <= super::SPARE_BYTES / space.page_size,
        "{space:?}"
    );
    assert!(space.free > 0, "{space:?}");
    let size = std::fs::metadata(s.dir.join("crew.db")).unwrap().len();
    assert_eq!(size, space.pages * space.page_size);
    assert_eq!(s.backlog(t), before);
}

#[test]
fn a_rebuild_needs_room_for_two_copies_and_some() {
    let gb = 1 << 30;
    assert!(super::has_room(gb, 3 * gb, gb));
    assert!(!super::has_room(gb, 3 * gb - 1, gb));
}

/// Prints sizes, times and memory for a database like a real one:
/// `cargo test --release -p crewd --lib pack_events::tests::measure -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn measure() {
    let s = setup();
    let source = sources();
    let mut at = 0;
    let mut take = |len: usize| {
        at = (at * 31 + 7919) % (source.len() - len);
        let from = source.ceil_char_boundary(at);
        source[from..source.floor_char_boundary(from + len)].to_string()
    };
    let mut threads = Vec::new();
    let mut biggest = None;
    for n in 0..300 {
        if n % 10 == 0 {
            threads.push(s.thread());
        }
        // Three runs of 3 MB, all in the first thread; the others hold 200 events of 900 bytes.
        let big = n < 3;
        let mut events = vec![Event::SessionStarted {
            session_id: "s".into(),
            model: "m".into(),
            cwd: "/work/demo".into(),
        }];
        for i in 0..50 {
            let long = if big { 57_000 } else { 2_600 };
            events.push(Event::ToolCall {
                id: format!("toolu_{n}_{i}"),
                name: "Edit".into(),
                kind: crew_core::event::ToolKind::Edit,
                target: Some(format!("/work/demo/src/file{i}.rs")),
                input: serde_json::json!({"file_path": format!("/work/demo/src/file{i}.rs"), "old_string": take(200)}),
            });
            events.push(Event::ToolResult {
                id: format!("toolu_{n}_{i}"),
                is_error: false,
                output: take(long),
            });
            events.push(text(&take(300)));
            events.push(Event::Usage {
                context_tokens: 1000 * i,
                context_window: Some(200_000),
                cache_ttl: Some(300),
                at: Some(1),
            });
        }
        let run = s.ended(threads[n / 10], 48, &events);
        biggest.get_or_insert(run);
    }
    s.sql()
        .execute_batch("PRAGMA auto_vacuum = NONE; VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let mb = |n: u64| n as f64 / f64::from(1 << 20);
    let size = || mb(std::fs::metadata(s.dir.join("crew.db")).unwrap().len());
    let events: i64 = s
        .sql()
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap();
    println!("events: {events}, before: {:.1} MB", size());
    let open = |what: &str| {
        for (name, thread) in [("3 x 3 MB", threads[0]), ("10 usual runs", threads[5])] {
            let mut ms: Vec<f64> = (0..21)
                .map(|_| {
                    let started = std::time::Instant::now();
                    std::hint::black_box(s.backlog(thread));
                    started.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            println!(
                "opening {name} {what}: median {:.1} ms, max {:.1} ms",
                ms[10], ms[20]
            );
        }
    };
    open("as rows");

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waiting = {
        let (svc, stop) = (s.svc.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut waits = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let started = std::time::Instant::now();
                drop(svc.db());
                waits.push(started.elapsed().as_secs_f64() * 1000.0);
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            waits.sort_by(|a, b| b.total_cmp(a));
            waits
        })
    };
    let (peak_before, live_before) = memory();
    let cpu = cpu_ms();
    let started = std::time::Instant::now();
    s.pack().await;
    println!("whole pass: {:.1} s", started.elapsed().as_secs_f64());
    println!("CPU, with the sampler: {} ms", cpu_ms() - cpu);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let waits = waiting.join().unwrap();
    println!("longest waits for the database, ms: {:.1?}", &waits[..6]);
    let (peak, live) = memory();
    println!(
        "memory: {:.0} MB before, {:.0} after; peak {:.0} -> {:.0} MB",
        mb(live_before),
        mb(live),
        mb(peak_before),
        mb(peak)
    );
    println!("after: {:.1} MB", size());
    assert_eq!(s.packed().len(), 300);
    open("packed");
    let started = std::time::Instant::now();
    s.svc.db().store.events(biggest.unwrap(), 0).unwrap();
    println!(
        "one 3 MB run packed: {:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
}

/// Crew's own code, as text that packs like real events.
fn sources() -> String {
    fn walk(dir: &std::path::Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push_str(&std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = String::new();
    for krate in ["crewd", "crew-core", "crew-app"] {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        walk(&root.join(krate).join("src"), &mut out);
    }
    out
}

fn usage() -> libc::rusage {
    // SAFETY: getrusage fills the zeroed struct it is given.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    }
}

fn cpu_ms() -> i64 {
    let u = usage();
    let ms = |t: libc::timeval| t.tv_sec * 1000 + i64::from(t.tv_usec) / 1000;
    ms(u.ru_utime) + ms(u.ru_stime)
}

/// The most and the current resident memory, in bytes.
fn memory() -> (u64, u64) {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    (usage().ru_maxrss as u64, kb * 1024)
}
