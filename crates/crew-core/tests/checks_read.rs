use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crew_core::checks::{Check, CheckKind, Outcome, Reading, Runner, Summary, summarize};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/checks/logs")
        .join(name)
}

fn check(name: &str, kind: CheckKind, runner: Runner, reading: Reading) -> Check {
    Check {
        id: name.to_lowercase(),
        name: name.into(),
        kind,
        command: vec!["x".into()],
        package: None,
        runner: Some(runner),
        report_flags: Vec::new(),
        reading,
        allow_filter: false,
        timeout_secs: 600,
        cache: true,
        on: true,
    }
}

fn tests(runner: Runner, reading: Reading) -> Check {
    check("Tests", CheckKind::Tests, runner, reading)
}

fn outcome(log: PathBuf, exit: i32, secs: u64) -> Outcome {
    let lines = fs::read(&log)
        .map(|b| b.iter().filter(|c| **c == b'\n').count() as u64)
        .unwrap_or(0);
    Outcome {
        exit: Some(exit),
        signal: None,
        timed_out: false,
        secs,
        log,
        log_lines: lines,
        report: None,
        root: PathBuf::from("/work/web"),
        truncated: false,
    }
}

fn temp_log(dir: &tempfile::TempDir, body: &str) -> PathBuf {
    let path = dir.path().join("test-1.log");
    fs::write(&path, body).unwrap();
    path
}

fn footer(o: &Outcome) -> String {
    format!(
        "Full log: {} ({} lines)",
        o.log.display(),
        group(o.log_lines)
    )
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[test]
fn passed_is_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut body = String::new();
    for i in 0..300 {
        body.push_str(&format!("PASS src/t{i}.test.ts\n"));
    }
    body.push_str("Test Suites: 300 passed, 300 total\nTests:       4 skipped, 314 passed, 318 total\nTime: 38 s\n");
    let o = outcome(temp_log(&dir, &body), 0, 38);
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert_eq!(s.text, "Tests passed in 38s: 314 passed, 4 skipped.");
    assert!(s.passed);
    assert_eq!(s.reading, Reading::Text);
    assert_eq!(s.counts.passed, Some(314));
    assert_eq!(s.counts.skipped, Some(4));
    assert_eq!(s.counts.failed, Some(0));
    assert!(s.tokens_summary < s.tokens_full);
}

#[test]
fn jest_text_failures() {
    let o = outcome(fixture("jest-text.log"), 1, 41);
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert_eq!(
        s.text,
        format!(
            "Tests failed in 41s: 2 passed, 2 failed, 1 skipped.\n\
             FAIL src/auth/login.test.cjs > rejects a wrong password\n\
             TypeError: Cannot read properties of undefined (reading 'id')\n\
             at src/auth/login.test.cjs:1\n\
             FAIL src/auth/session.test.cjs > refreshes an expired token\n\
             Expected: 200\n\
             Received: 401\n\
             at src/auth/session.test.cjs:1\n\
             {}",
            footer(&o)
        )
    );
    assert!(!s.passed);
    assert_eq!(s.failures, 2);
}

#[test]
fn junit_xml_failures() {
    let mut o = outcome(fixture("vitest-junit.log"), 1, 2);
    o.report = Some(fixture("vitest-junit.xml"));
    let s = summarize(&tests(Runner::Vitest, Reading::Structured), &o);
    assert_eq!(
        s.text,
        format!(
            "Tests failed in 2s: 1 passed, 2 failed, 1 skipped.\n\
             FAIL vt/total.test.js > cart > adds tax\n\
             AssertionError: expected 100 to be 108 // Object.is equality\n\
             - 108\n\
             + 100\n\
             at vt/total.test.js:3\n\
             FAIL vt/total.test.js > throws\n\
             TypeError: Cannot read properties of undefined (reading 'id')\n\
             at vt/total.test.js:7\n\
             {}",
            footer(&o)
        )
    );
    assert_eq!(s.reading, Reading::Structured);
}

#[test]
fn jest_junit_strips_the_project_root_and_node_modules_frames() {
    let mut o = outcome(fixture("jest-junit.log"), 1, 3);
    o.report = Some(fixture("jest-junit.xml"));
    let s = summarize(&tests(Runner::Jest, Reading::Structured), &o);
    assert!(
        s.text.starts_with(
            "Tests failed in 3s: 2 passed, 2 failed, 1 skipped.\n\
             FAIL src/auth/session.test.cjs > refreshes an expired token\n\
             Expected: 200\n\
             Received: 401\n\
             at src/auth/session.test.cjs:1\n"
        ),
        "{}",
        s.text
    );
    assert!(!s.text.contains("node_modules"), "{}", s.text);
}

#[test]
fn vitest_text_failures() {
    let o = outcome(fixture("vitest-text.log"), 1, 2);
    let s = summarize(&tests(Runner::Vitest, Reading::Text), &o);
    assert!(
        s.text.starts_with(
            "Tests failed in 2s: 1 passed, 2 failed, 1 skipped.\n\
             FAIL vt/total.test.js > cart > adds tax\n\
             AssertionError: expected 100 to be 108 // Object.is equality\n\
             - 108\n\
             + 100\n\
             at vt/total.test.js:3\n\
             FAIL vt/total.test.js > throws\n"
        ),
        "{}",
        s.text
    );
}

#[test]
fn pytest_junit() {
    let mut o = outcome(fixture("pytest.log"), 1, 1);
    o.report = Some(fixture("pytest-junit.xml"));
    let s = summarize(&tests(Runner::Pytest, Reading::Structured), &o);
    assert_eq!(
        s.text,
        format!(
            "Tests failed in 1s: 2 passed, 1 failed, 1 skipped.\n\
             FAIL tests.test_auth > test_refresh\n\
             assert 401 == 200\n\
             +  where 401 = <Response>.status\n\
             at tests/test_auth.py:12\n\
             {}",
            footer(&o)
        )
    );
}

#[test]
fn pytest_text_when_the_report_is_missing() {
    let o = outcome(fixture("pytest.log"), 1, 1);
    let mut pytest = tests(Runner::Pytest, Reading::Structured);
    pytest.report_flags = vec![format!("--junitxml={}", crew_core::checks::REPORT)];
    let s = summarize(&pytest, &o);
    assert_eq!(
        s.text,
        format!(
            "Tests failed in 1s: 2 passed, 1 failed, 1 skipped.\n\
             FAIL tests/test_auth.py::test_refresh\n\
             assert 401 == 200\n\
             {}",
            footer(&o)
        )
    );
    assert_eq!(s.reading, Reading::Text);
}

#[test]
fn go_test_json() {
    let o = outcome(fixture("go-test.json.log"), 1, 3);
    let s = summarize(&tests(Runner::GoTest, Reading::Structured), &o);
    assert_eq!(
        s.text,
        format!(
            "Tests failed in 3s: 1 passed, 1 failed, 1 skipped, 1 error.\n\
             error: undefined: taxRate\n\
             cart/total.go:14:9\n\
             FAIL example.com/app/auth > TestRefresh\n\
             got 401, want 200\n\
             at session_test.go:21\n\
             {}",
            footer(&o)
        )
    );
}

#[test]
fn cargo_test_text() {
    let o = outcome(fixture("cargo-test.log"), 101, 1);
    let s = summarize(&tests(Runner::CargoTest, Reading::Text), &o);
    assert_eq!(
        s.text,
        format!(
            "Tests failed in 1s: 1 passed, 2 failed, 1 skipped.\n\
             FAIL tests::adds_tax\n\
             assertion `left == right` failed\n\
             left: 100\n\
             right: 108\n\
             at src/lib.rs:4\n\
             FAIL tests::panics\n\
             index out of bounds: the len is 0 but the index is 3\n\
             at src/lib.rs:7\n\
             {}",
            footer(&o)
        )
    );
}

#[test]
fn cargo_test_compile_errors_are_never_dropped() {
    let o = outcome(fixture("cargo-test-compile-error.log"), 101, 1);
    let s = summarize(&tests(Runner::CargoTest, Reading::Text), &o);
    assert_eq!(
        s.text,
        format!(
            "Tests failed in 1s: 2 errors.\n\
             error[E0308]: mismatched types\n\
             src/lib.rs:1:47\n\
             error[E0308]: mismatched types\n\
             src/lib.rs:1:50\n\
             {}",
            footer(&o)
        )
    );
    assert_eq!(s.counts.errors, Some(2));
}

#[test]
fn cargo_build_json_errors() {
    let o = outcome(fixture("cargo-build.json.log"), 101, 72);
    let build = check(
        "Build",
        CheckKind::Build,
        Runner::CargoBuild,
        Reading::Structured,
    );
    let s = summarize(&build, &o);
    assert_eq!(
        s.text,
        format!(
            "Build failed in 1m 12s: 3 errors.\n\
             error[E0308]: mismatched types\n\
             src/lib.rs:1:63: expected `String`, found `u32`\n\
             error[E0308]: mismatched types\n\
             src/lib.rs:1:66: expected `u32`, found `String`\n\
             error[E0425]: cannot find function `missing_fn` in this scope\n\
             src/lib.rs:2:25: not found in this scope\n\
             {}",
            footer(&o)
        )
    );
}

#[test]
fn clippy_shows_its_warnings() {
    let o = outcome(fixture("cargo-clippy.json.log"), 0, 3);
    let lint = check(
        "Clippy",
        CheckKind::Lint,
        Runner::CargoClippy,
        Reading::Structured,
    );
    let s = summarize(&lint, &o);
    assert_eq!(
        s.text,
        "Clippy passed in 3s: 2 warnings.\n\
         warning: unused variable: `unused`\n\
         src/lib.rs:1:35\n\
         warning[clippy::ptr_arg]: writing `&Vec` instead of `&[_]` involves a new object where a slice will do\n\
         src/lib.rs:2:17"
    );
    assert!(s.passed);
}

#[test]
fn tsc_errors() {
    let o = outcome(fixture("tsc.log"), 2, 4);
    let tc = check(
        "Typecheck",
        CheckKind::Typecheck,
        Runner::Tsc,
        Reading::Structured,
    );
    let s = summarize(&tc, &o);
    assert_eq!(
        s.text,
        format!(
            "Typecheck failed in 4s: 2 errors.\n\
             error TS2322: Type 'undefined' is not assignable to type 'string'.\n\
             src/auth/session.ts:2:14\n\
             error TS2304: Cannot find name 'refreshToken'.\n\
             src/auth/session.ts:3:30\n\
             {}",
            footer(&o)
        )
    );
}

const ESLINT_EXPECTED: &str = "Lint failed in 2s: 3 errors, 1 warning.\n\
     error: 'unused' is assigned a value but never used (no-unused-vars)\n\
     src/a.js:1:7\n\
     error: 'console' is not defined (no-undef)\n\
     src/a.js:2:1\n\
     error: 'undefinedThing' is not defined (no-undef)\n\
     src/a.js:2:13\n\
     warning: Unexpected console statement (no-console)\n\
     src/a.js:2:1\n";

#[test]
fn eslint_json() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = outcome(temp_log(&dir, ""), 1, 2);
    o.report = Some(fixture("eslint.json"));
    let lint = check("Lint", CheckKind::Lint, Runner::Eslint, Reading::Structured);
    let s = summarize(&lint, &o);
    assert_eq!(s.text, format!("{ESLINT_EXPECTED}{}", footer(&o)));
}

#[test]
fn eslint_stylish_text() {
    let o = outcome(fixture("eslint-stylish.log"), 1, 2);
    let lint = check("Lint", CheckKind::Lint, Runner::Eslint, Reading::Text);
    let s = summarize(&lint, &o);
    assert_eq!(s.text, format!("{ESLINT_EXPECTED}{}", footer(&o)));
}

#[test]
fn gcc_clang_errors() {
    let o = outcome(fixture("clang.log"), 2, 3);
    let build = check("Build", CheckKind::Build, Runner::Unknown, Reading::Basic);
    let s = summarize(&build, &o);
    assert_eq!(
        s.text,
        format!(
            "Build failed in 3s: 1 error, 1 warning (warnings not shown).\n\
             error: use of undeclared identifier 'count'\n\
             src/main.c:12:5\n\
             {}",
            footer(&o)
        )
    );
}

fn jest_failure(file: &str, n: usize) -> String {
    format!(
        "FAIL {file}\n  ● case {n}\n\n    expect(received).toBe(expected)\n\n    Expected: 108\n    Received: 100\n\n      at Object.<anonymous> ({file}:{n}:5)\n\n"
    )
}

#[test]
fn many_failures_capped() {
    let dir = tempfile::tempdir().unwrap();
    let mut body = String::new();
    for n in 0..40 {
        body.push_str(&jest_failure(&format!("src/cart/total{n}.test.ts"), n));
    }
    for n in 0..3 {
        body.push_str(&jest_failure(&format!("src/auth/a{n}.test.ts"), n));
    }
    body.push_str("Tests:       43 failed, 271 passed, 314 total\n");
    let o = outcome(temp_log(&dir, &body), 1, 52);
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert!(
        s.text
            .starts_with("Tests failed in 52s: 271 passed, 43 failed.\n"),
        "{}",
        s.text
    );
    assert_eq!(s.text.matches("\nFAIL ").count(), 10, "{}", s.text);
    assert!(
        s.text.ends_with(&format!(
            "33 more failures not shown, most in src/cart/.\n{}",
            footer(&o)
        )),
        "{}",
        s.text
    );
    assert!(s.text.len() < 8_000);
    assert_eq!(s.failures, 43);
}

#[test]
fn huge_failure_messages_stay_under_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let mut body = String::new();
    let long = "x".repeat(5_000);
    for n in 0..10 {
        body.push_str(&format!(
            "FAIL src/f{n}.test.ts\n  ● case {n}\n\n    {long}\n    {long}\n    {long}\n\n"
        ));
    }
    body.push_str("Tests:       10 failed, 10 total\n");
    let o = outcome(temp_log(&dir, &body), 1, 5);
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert!(s.text.len() < 8_000, "{}", s.text.len());
    assert!(s.text.contains("Full log: "));
}

#[test]
fn timeout_says_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = outcome(
        temp_log(
            &dir,
            "PASS src/cart/total.test.ts\nRUNS src/search/index.test.ts\n",
        ),
        0,
        600,
    );
    o.exit = None;
    o.signal = Some(9);
    o.timed_out = true;
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert_eq!(
        s.text,
        format!(
            "Tests stopped after 10 min (the project's limit). Last lines:\n\
             PASS src/cart/total.test.ts\n\
             RUNS src/search/index.test.ts\n\
             {}",
            footer(&o)
        )
    );
    assert!(!s.passed);
}

#[test]
fn signal_never_passes() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = outcome(temp_log(&dir, "Tests:       3 passed, 3 total\n"), 0, 4);
    o.exit = None;
    o.signal = Some(15);
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert!(!s.passed);
    assert!(
        s.text
            .starts_with("Tests failed in 4s: 3 passed (stopped by signal 15):"),
        "{}",
        s.text
    );
}

#[test]
fn nonzero_exit_never_passes() {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.xml");
    fs::write(
        &report,
        r#"<testsuites><testsuite name="a" tests="3"><testcase classname="a.test.ts" name="one"/><testcase classname="a.test.ts" name="two"/><testcase classname="a.test.ts" name="three"/></testsuite></testsuites>"#,
    )
    .unwrap();
    let mut o = outcome(
        temp_log(
            &dir,
            "ERROR: Coverage for lines (61%) does not meet global threshold (80%)\n",
        ),
        1,
        5,
    );
    o.report = Some(report);
    let s = summarize(&tests(Runner::Vitest, Reading::Structured), &o);
    assert!(!s.passed);
    assert_eq!(
        s.text,
        "Tests failed in 5s: 3 passed (exited with code 1):\n\
             ERROR: Coverage for lines (61%) does not meet global threshold (80%)"
            .to_string()
    );
}

#[test]
fn unknown_output_is_basic() {
    let dir = tempfile::tempdir().unwrap();
    let mut body = String::from(
        "Running 42 tests using 4 workers\n[warn] slow test: checkout.spec.ts (31s)\n",
    );
    for n in 0..60 {
        body.push_str(&format!("  ok {n} spec\n"));
    }
    body.push_str("42 passed (4.0m)\n");
    let o = outcome(temp_log(&dir, &body), 0, 243);
    let e2e = check(
        "E2E tests",
        CheckKind::Tests,
        Runner::Unknown,
        Reading::Basic,
    );
    let s = summarize(&e2e, &o);
    let tail: Vec<&str> = body
        .lines()
        .rev()
        .take(40)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert_eq!(
        s.text,
        format!(
            "E2E tests passed in 4m 3s (exit code 0). Crew couldn't read this runner's output, so here are the error-looking lines and the last 40 lines:\n\
             [warn] slow test: checkout.spec.ts (31s)\n\
             ...\n\
             {}\n\
             {}",
            tail.join("\n"),
            footer(&o)
        )
    );
    assert!(s.passed);
    assert_eq!(s.reading, Reading::Basic);
}

#[test]
fn unrecognised_text_falls_back_to_basic() {
    let dir = tempfile::tempdir().unwrap();
    let body = "something else entirely\n".repeat(50);
    let o = outcome(temp_log(&dir, &body), 1, 2);
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert_eq!(s.reading, Reading::Basic);
    assert!(!s.passed);
    assert!(
        s.text
            .starts_with("Tests failed in 2s (exit code 1). Crew couldn't read"),
        "{}",
        s.text
    );
}

#[test]
fn summary_never_longer_than_log() {
    let dir = tempfile::tempdir().unwrap();
    let o = outcome(temp_log(&dir, "a\nb\nc\n"), 1, 1);
    let s = summarize(&tests(Runner::Unknown, Reading::Basic), &o);
    assert_eq!(s.text, "Tests failed in 1s (exit code 1):\na\nb\nc");
}

#[test]
fn truncated_log_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = outcome(temp_log(&dir, "Tests:       1 failed, 1 total\n"), 1, 1);
    o.truncated = true;
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert!(
        s.text
            .contains("The log passed 50 MB, so Crew kept its first 1 MB and last 49 MB."),
        "{}",
        s.text
    );
}

#[test]
fn ansi_colours_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let o = outcome(
        temp_log(
            &dir,
            "\x1b[1m\x1b[31mTests:\x1b[39m\x1b[22m       \x1b[32m5 passed\x1b[39m, 5 total\n",
        ),
        0,
        1,
    );
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    assert_eq!(s.text, "Tests passed in 1s: 5 passed.");
}

/// Counts what each thread allocates, so a test can bound memory and work whatever the machine is doing.
struct Counting;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
    static TOTAL: Cell<usize> = const { Cell::new(0) };
}

fn took(size: usize) {
    let live = LIVE.get() + size;
    LIVE.set(live);
    PEAK.set(PEAK.get().max(live));
    TOTAL.set(TOTAL.get() + size);
}

// SAFETY: every call goes to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        took(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get().saturating_sub(layout.size()));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A log of `size` bytes whose last tenth is one line with no newline: its summary, and the most
/// memory held at once and all memory taken while reading it.
fn read_huge(size: usize) -> (Summary, usize, usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge.log");
    let mut file = std::io::BufWriter::new(fs::File::create(&path).unwrap());
    let line = b"compiling module \xff\xfe with bytes \xc3\x28 error: bad \xf0\x28\x8c\x28\n";
    let mut written = 0;
    while written < size / 10 * 9 {
        file.write_all(line).unwrap();
        written += line.len();
    }
    file.write_all(&vec![b'z'; size / 10]).unwrap();
    drop(file);
    let o = outcome(path, 1, 30);
    let (live, total) = (LIVE.get(), TOTAL.get());
    PEAK.set(live);
    let s = summarize(&tests(Runner::Jest, Reading::Text), &o);
    (s, PEAK.get() - live, TOTAL.get() - total)
}

#[test]
fn non_utf8_and_huge_logs_stay_bounded() {
    const MB: usize = 1024 * 1024;
    let (_, _, small) = read_huge(6 * MB);
    let (s, held, large) = read_huge(60 * MB);
    assert!(s.text.len() < 8_000, "{}", s.text.len());
    assert!(!s.passed);
    assert!(s.tokens_full > 10_000_000);
    assert!(held < MB / 2, "held {held} bytes at once");
    // Reading any part again takes its buffer again, so this grows with the work.
    assert!(large < small * 12, "{small} bytes for 6 MB, {large} for 60");
}
