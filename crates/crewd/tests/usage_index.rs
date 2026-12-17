use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crew_core::store::Store;
use crewd::{IndexOptions, StoreLock, UsageRoots, scan_pass};

const MIB: usize = 1024 * 1024;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crew-core/tests/fixtures/usage")
        .join(name)
}

struct Home {
    dir: tempfile::TempDir,
    store: Mutex<Store>,
    db: PathBuf,
}

impl Home {
    fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("crew.db");
        let store = Mutex::new(Store::open(&db).unwrap());
        Home { dir, store, db }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn put(&self, rel: &str, from: &Path) -> PathBuf {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::copy(from, &p).unwrap();
        p
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
        p
    }

    fn roots(&self) -> UsageRoots {
        UsageRoots {
            claude: vec![self.path("claude")],
            codex_home: Some(self.path("codex")),
        }
    }

    fn pass(&self) -> u32 {
        self.pass_with(&self.roots(), &IndexOptions::default())
    }

    fn pass_with(&self, roots: &UsageRoots, opts: &IndexOptions) -> u32 {
        let opts = IndexOptions {
            pause: Duration::ZERO,
            ..opts.clone()
        };
        scan_pass(
            roots,
            &self.store,
            &opts,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap()
    }

    fn sums(&self, tool: &str) -> [i64; 5] {
        let raw = rusqlite::Connection::open(&self.db).unwrap();
        raw.query_row(
            "SELECT COALESCE(SUM(b.input), 0), COALESCE(SUM(b.cache_read), 0), \
             COALESCE(SUM(b.cache_write_5m), 0), COALESCE(SUM(b.cache_write_1h), 0), \
             COALESCE(SUM(b.output), 0) \
             FROM usage_buckets b JOIN usage_files f ON f.id = b.file_id WHERE f.tool = ?1",
            [tool],
            |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]),
        )
        .unwrap()
    }

    fn sessions(&self) -> Vec<String> {
        let raw = rusqlite::Connection::open(&self.db).unwrap();
        let mut stmt = raw
            .prepare("SELECT DISTINCT session FROM usage_buckets ORDER BY session")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn append(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn assistant(key: &str, session: Option<&str>, input: u64) -> String {
    let session = session
        .map(|s| format!(r#""sessionId":"{s}","#))
        .unwrap_or_default();
    format!(
        r#"{{"type":"assistant",{session}"timestamp":"2026-10-20T10:00:00Z","message":{{"id":"{key}","model":"claude-opus-5","usage":{{"input_tokens":{input},"output_tokens":1}}}}}}"#
    ) + "\n"
}

fn claude_and_codex() -> Home {
    let h = Home::new();
    h.put(
        "claude/projects/-work-demo/sess-0001.jsonl",
        &fixture("claude-session.jsonl"),
    );
    h.put(
        "codex/sessions/2026/10/14/rollout-x.jsonl",
        &fixture("codex-rollout.jsonl"),
    );
    h
}

const CLAUDE_SUMS: [i64; 5] = [9, 3500, 3200, 3000, 55];

#[test]
fn a_pass_indexes_both_tools() {
    let h = claude_and_codex();
    assert_eq!(h.pass(), 5);
    assert_eq!(h.sums("claude"), CLAUDE_SUMS);
    assert_eq!(h.sums("codex"), [19591, 42112, 0, 0, 854]);
}

#[test]
fn a_second_pass_reads_only_new_lines() {
    let h = claude_and_codex();
    h.pass();
    let p = h.path("claude/projects/-work-demo/sess-0001.jsonl");
    append(&p, assistant("msg_new", Some("sess-0001"), 100).as_bytes());
    assert_eq!(h.pass(), 1);
    assert_eq!(h.sums("claude"), [109, 3500, 3200, 3000, 56]);
    assert_eq!(h.pass(), 0);
}

#[test]
fn a_half_written_line_waits() {
    let h = claude_and_codex();
    h.pass();
    let p = h.path("claude/projects/-work-demo/sess-0001.jsonl");
    let line = assistant("msg_half", Some("sess-0001"), 100);
    append(&p, line.trim_end().as_bytes());
    assert_eq!(h.pass(), 0);
    append(&p, b"\n");
    assert_eq!(h.pass(), 1);
}

#[test]
fn a_rewritten_log_is_not_counted_twice() {
    let h = claude_and_codex();
    h.pass();
    let p = h.path("claude/projects/-work-demo/sess-0001.jsonl");
    let first = fs::read_to_string(fixture("claude-session.jsonl"))
        .unwrap()
        .lines()
        .nth(1)
        .unwrap()
        .to_string();
    fs::remove_file(&p).unwrap();
    fs::write(&p, first + "\n").unwrap();
    h.pass();
    assert_eq!(h.sums("claude"), [6, 3400, 1200, 0, 45]);
}

#[test]
fn a_deleted_log_keeps_its_history() {
    let h = claude_and_codex();
    h.pass();
    fs::remove_file(h.path("claude/projects/-work-demo/sess-0001.jsonl")).unwrap();
    h.pass();
    assert_eq!(h.sums("claude"), CLAUDE_SUMS);
}

#[test]
fn a_copied_log_never_counts_twice() {
    let h = claude_and_codex();
    h.pass();
    h.put(
        "claude/projects/-other/copy.jsonl",
        &fixture("claude-session.jsonl"),
    );
    assert_eq!(h.pass(), 0);
    assert_eq!(h.sums("claude"), CLAUDE_SUMS);
}

#[test]
fn the_session_falls_back_to_the_file_name() {
    let h = Home::new();
    h.write(
        "claude/projects/-p/abc.jsonl",
        assistant("m1", None, 1).as_bytes(),
    );
    h.write(
        "claude/projects/-p/abc/subagents/agent-1.jsonl",
        assistant("m2", None, 1).as_bytes(),
    );
    assert_eq!(h.pass(), 2);
    assert_eq!(h.sessions(), ["abc"]);
}

#[test]
fn both_claude_homes_are_read_once() {
    let h = claude_and_codex();
    let roots = UsageRoots {
        claude: vec![h.path("claude"), h.path("claude")],
        codex_home: None,
    };
    assert_eq!(h.pass_with(&roots, &IndexOptions::default()), 2);
    assert_eq!(h.sums("claude"), CLAUDE_SUMS);
}

#[test]
fn a_missing_folder_is_fine() {
    let h = Home::new();
    let roots = UsageRoots {
        claude: vec![h.path("nope")],
        codex_home: Some(h.path("nada")),
    };
    assert_eq!(h.pass_with(&roots, &IndexOptions::default()), 0);
}

fn big_claude_log(h: &Home, rel: &str, bytes: usize) -> PathBuf {
    let pad = "p".repeat(800);
    let mut text = String::with_capacity(bytes + 2048);
    let mut i = 0;
    while text.len() < bytes {
        let line = assistant(&format!("msg_{i}"), Some("big"), 1 + i % 7);
        text.push_str(&line.replacen(
            r#""type":"assistant","#,
            &format!(r#""type":"assistant","pad":"{pad}","#),
            1,
        ));
        i += 1;
    }
    h.write(rel, text.as_bytes())
}

#[test]
fn a_stop_flag_pauses_and_a_later_pass_resumes() {
    let h = Home::new();
    big_claude_log(&h, "claude/projects/-p/big.jsonl", 20 * MIB);
    let opts = IndexOptions {
        chunk_bytes: MIB,
        pause: Duration::ZERO,
        progress_from_bytes: 0,
        ..IndexOptions::default()
    };
    let stop = AtomicBool::new(false);
    let mut calls = 0;
    scan_pass(&h.roots(), &h.store, &opts, &stop, &mut |_| {
        calls += 1;
        stop.store(true, Ordering::SeqCst);
    })
    .unwrap();
    assert_eq!(calls, 1);
    let progress = h.store.lock().unwrap().usage_progress().unwrap();
    assert!(progress[0].done_bytes > 0);
    assert!(progress[0].done_bytes < progress[0].total_bytes);

    h.pass_with(&h.roots(), &opts);
    let progress = h.store.lock().unwrap().usage_progress().unwrap();
    assert_eq!(progress[0].done_bytes, progress[0].total_bytes);

    let other = Home::new();
    other.put(
        "claude/projects/-p/big.jsonl",
        &h.path("claude/projects/-p/big.jsonl"),
    );
    other.pass_with(&other.roots(), &opts);
    assert_eq!(h.sums("claude"), other.sums("claude"));
}

#[test]
fn a_log_deleted_mid_scan_lets_progress_finish() {
    let h = Home::new();
    big_claude_log(&h, "claude/projects/-p/big.jsonl", 4 * MIB);
    let opts = IndexOptions {
        chunk_bytes: MIB,
        pause: Duration::ZERO,
        progress_from_bytes: 0,
        ..IndexOptions::default()
    };
    let stop = AtomicBool::new(false);
    scan_pass(&h.roots(), &h.store, &opts, &stop, &mut |_| {
        stop.store(true, Ordering::SeqCst);
    })
    .unwrap();
    let before = h.sums("claude");
    fs::remove_file(h.path("claude/projects/-p/big.jsonl")).unwrap();
    h.pass_with(&h.roots(), &opts);
    let progress = h.store.lock().unwrap().usage_progress().unwrap();
    assert_eq!(progress[0].done_bytes, progress[0].total_bytes);
    assert_eq!(h.sums("claude"), before);
    assert!(h.store.lock().unwrap().usage_pending().unwrap().is_empty());
}

#[test]
fn a_partial_last_line_lets_progress_finish() {
    let h = Home::new();
    let complete = assistant("m1", Some("s"), 5);
    let partial = assistant("m2", Some("s"), 7);
    let p = h.write(
        "claude/projects/-p/crashed.jsonl",
        format!("{complete}{}", partial.trim_end()).as_bytes(),
    );
    assert_eq!(h.pass(), 1);
    assert_eq!(h.pass(), 0);
    let progress = h.store.lock().unwrap().usage_progress().unwrap();
    assert_eq!(progress[0].done_bytes, progress[0].total_bytes);
    assert!(h.store.lock().unwrap().usage_pending().unwrap().is_empty());

    append(&p, b"\n");
    assert_eq!(h.pass(), 1);
    assert_eq!(h.sums("claude")[0], 12);
}

fn new_log(n: u64) -> String {
    (0..n)
        .map(|i| assistant(&format!("new_{i}"), Some("fresh"), 5))
        .collect()
}

fn set_mtime(path: &Path, secs: u64) {
    fs::File::options()
        .append(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn a_log_replaced_before_it_is_read_is_read_from_the_start() {
    let h = Home::new();
    let old = big_claude_log(&h, "claude/projects/-p/old.jsonl", 3 * MIB);
    let opts = IndexOptions {
        chunk_bytes: MIB,
        pause: Duration::ZERO,
        progress_from_bytes: 0,
        ..IndexOptions::default()
    };
    let stop = AtomicBool::new(false);
    scan_pass(&h.roots(), &h.store, &opts, &stop, &mut |_| {
        stop.store(true, Ordering::SeqCst);
    })
    .unwrap();
    set_mtime(&old, 1_000);
    let first = h.write("claude/projects/-p/first.jsonl", new_log(0).as_bytes());
    fs::write(&first, assistant("first_0", Some("first"), 1)).unwrap();
    set_mtime(&first, 2_000);

    let replacement = h.write("replacement.jsonl", new_log(40).as_bytes());
    let mut replaced = false;
    scan_pass(
        &h.roots(),
        &h.store,
        &opts,
        &AtomicBool::new(false),
        &mut |_| {
            if !replaced {
                fs::rename(&replacement, &old).unwrap();
                replaced = true;
            }
        },
    )
    .unwrap();
    assert!(replaced);
    assert_eq!(h.sums("claude")[0], 1 + 40 * 5);
    assert_eq!(h.sessions(), ["first", "fresh"]);
}

#[test]
fn a_log_replaced_while_it_is_read_counts_only_the_new_one() {
    let h = Home::new();
    let old = big_claude_log(&h, "claude/projects/-p/old.jsonl", 3 * MIB);
    let replacement = h.write("replacement.jsonl", new_log(40).as_bytes());
    let opts = IndexOptions {
        chunk_bytes: MIB,
        pause: Duration::ZERO,
        progress_from_bytes: 0,
        ..IndexOptions::default()
    };
    let mut replaced = false;
    scan_pass(
        &h.roots(),
        &h.store,
        &opts,
        &AtomicBool::new(false),
        &mut |_| {
            if !replaced {
                fs::rename(&replacement, &old).unwrap();
                replaced = true;
            }
        },
    )
    .unwrap();
    assert_eq!(h.sums("claude")[0], 40 * 5);
    assert_eq!(h.sessions(), ["fresh"]);
}

struct Timed<'a> {
    inner: &'a Mutex<Store>,
    took: Mutex<Vec<Duration>>,
}

impl StoreLock for Timed<'_> {
    fn with<R>(&self, f: impl FnOnce(&mut Store) -> R) -> R {
        let start = Instant::now();
        let r = self.inner.with(f);
        self.took.lock().unwrap().push(start.elapsed());
        r
    }
}

#[test]
fn the_store_is_never_locked_while_parsing() {
    let h = Home::new();
    big_claude_log(&h, "claude/projects/-p/big.jsonl", 40 * MIB);
    let timed = Timed {
        inner: &h.store,
        took: Mutex::default(),
    };
    let opts = IndexOptions {
        chunk_bytes: 4 * MIB,
        pause: Duration::ZERO,
        ..IndexOptions::default()
    };
    scan_pass(
        &h.roots(),
        &timed,
        &opts,
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .unwrap();
    let took = timed.took.into_inner().unwrap();
    assert!(took.len() >= 10, "{} calls", took.len());
    let longest = took.iter().max().unwrap();
    assert!(*longest < Duration::from_millis(750), "{longest:?}");
}
