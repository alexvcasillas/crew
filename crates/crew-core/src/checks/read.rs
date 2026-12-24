//! Reading a check's log, streamed line by line, into failures and
//! diagnostics. Each runner's format has its own small parser.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde_json::Value;

use super::{Check, Runner};

/// Longer lines are cut, so one huge line can't fill memory.
const MAX_LINE: usize = 8 * 1024;
/// Lines kept for "Last lines".
pub(crate) const TAIL: usize = 40;
const ERROR_LINES: usize = 30;
pub(crate) const KEPT_FAILURES: usize = 10;
const KEPT_DIAGS: usize = 40;
const FAILURE_LINES: usize = 40;
const DEDUPE_LIMIT: usize = 10_000;
const MAX_REPORT: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct Failure {
    pub title: String,
    pub lines: Vec<String>,
    pub location: Option<String>,
    pub file: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Error,
    Warning,
}

#[derive(Debug, Clone)]
pub(crate) struct Diag {
    pub level: Level,
    pub text: String,
    pub location: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Tests {
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Parsed {
    /// The runner's own format was found.
    pub recognized: bool,
    pub tests: Option<Tests>,
    pub failures: Vec<Failure>,
    pub failures_total: u64,
    /// Failures per folder, for "most in src/cart/".
    pub dirs: HashMap<String, u64>,
    failure_titles: HashSet<String>,
    pub diags: Vec<Diag>,
    pub errors: u64,
    pub warnings: u64,
    seen_diags: HashSet<(String, Option<String>)>,
    pub tail: VecDeque<(u64, String)>,
    pub error_lines: Vec<(u64, String)>,
    pub lines: u64,
}

impl Parsed {
    fn tests(&mut self) -> &mut Tests {
        self.tests.get_or_insert_with(Tests::default)
    }

    pub(crate) fn add_failure(&mut self, f: Failure) {
        if self.failure_titles.len() < DEDUPE_LIMIT && !self.failure_titles.insert(f.title.clone())
        {
            return;
        }
        self.failures_total += 1;
        if let Some(dir) = f.file.as_deref().and_then(dir_of) {
            *self.dirs.entry(dir).or_default() += 1;
        }
        if self.failures.len() < KEPT_FAILURES {
            self.failures.push(f);
        }
    }

    pub(crate) fn add_diag(&mut self, d: Diag) {
        let key = (d.text.clone(), d.location.clone());
        if self.seen_diags.len() < DEDUPE_LIMIT && !self.seen_diags.insert(key) {
            return;
        }
        match d.level {
            Level::Error => self.errors += 1,
            Level::Warning => self.warnings += 1,
        }
        let kept = self.diags.iter().filter(|k| k.level == d.level).count();
        if kept < KEPT_DIAGS {
            self.diags.push(d);
        }
    }

    pub(crate) fn clear_tests(&mut self) {
        self.tests = None;
        self.failures.clear();
        self.failures_total = 0;
        self.dirs.clear();
        self.failure_titles.clear();
    }
}

fn dir_of(file: &str) -> Option<String> {
    let (dir, _) = file.rsplit_once('/')?;
    Some(format!("{dir}/"))
}

/// Calls `f` for each line, decoded lossily, without colour codes, cut to
/// [`MAX_LINE`]. Memory stays bounded whatever the file holds.
pub(crate) fn for_each_line(path: &Path, f: impl FnMut(&str)) -> std::io::Result<()> {
    lines_of(File::open(path)?, f)
}

/// Taking only a `Read` means nothing can be read twice.
fn lines_of(log: impl Read, mut f: impl FnMut(&str)) -> std::io::Result<()> {
    let mut reader = BufReader::with_capacity(64 * 1024, log);
    let mut line: Vec<u8> = Vec::with_capacity(1024);
    let mut skipping = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if !line.is_empty() {
                emit(&line, &mut f);
            }
            return Ok(());
        }
        let (chunk, newline) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (&buf[..i], true),
            None => (buf, false),
        };
        if !skipping {
            let room = MAX_LINE.saturating_sub(line.len());
            line.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if chunk.len() > room {
                skipping = true;
            }
        }
        let used = chunk.len() + usize::from(newline);
        reader.consume(used);
        if newline {
            emit(&line, &mut f);
            line.clear();
            skipping = false;
        }
    }
}

fn emit(raw: &[u8], f: &mut impl FnMut(&str)) {
    let text = String::from_utf8_lossy(raw);
    let text = text.strip_suffix('\r').unwrap_or(&text);
    // Progress bars redraw with `\r`: only the last state counts.
    let text = text.rsplit('\r').next().unwrap_or(text);
    if text.contains('\x1b') {
        f(&strip_ansi(text));
    } else {
        f(text);
    }
}

pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {
                chars.next();
            }
        }
    }
    out
}

pub(crate) fn looks_like_error(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "error",
        "fail",
        "panic",
        "exception",
        "fatal",
        "[warn",
        "warning",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Jest,
    Vitest,
    Pytest,
    CargoText,
    LibtestJson,
    CargoJson,
    GoJson,
    EslintStylish,
    None,
}

/// Formats where a clean run prints nothing.
fn quiet_when_clean(runner: Runner) -> bool {
    matches!(runner, Runner::Tsc | Runner::Eslint | Runner::GoBuild)
}

pub(crate) struct Scan {
    root: String,
    format: Format,
    cargo: bool,
    pub parsed: Parsed,
    current: Option<Failure>,
    file: Option<String>,
    /// A rustc `error:` header waiting for its `-->` line.
    pending: Option<Diag>,
    go_out: HashMap<(String, String), Vec<String>>,
    eslint_file: Option<String>,
}

impl Scan {
    pub(crate) fn new(check: &Check, root: &Path) -> Self {
        let runner = check.runner();
        let format = match runner {
            Runner::Jest => Format::Jest,
            Runner::Vitest => Format::Vitest,
            Runner::Pytest => Format::Pytest,
            Runner::CargoTest => Format::CargoText,
            Runner::CargoNextest => Format::LibtestJson,
            Runner::CargoBuild | Runner::CargoClippy => Format::CargoJson,
            Runner::GoTest => Format::GoJson,
            Runner::Eslint => Format::EslintStylish,
            _ => Format::None,
        };
        let mut root = root.display().to_string();
        if !root.ends_with('/') {
            root.push('/');
        }
        let mut parsed = Parsed::default();
        if quiet_when_clean(runner) && check.reading != super::Reading::Basic {
            parsed.recognized = true;
        }
        Scan {
            root,
            format,
            cargo: matches!(
                runner,
                Runner::CargoTest | Runner::CargoNextest | Runner::CargoBuild | Runner::CargoClippy
            ),
            parsed,
            current: None,
            file: None,
            pending: None,
            go_out: HashMap::new(),
            eslint_file: None,
        }
    }

    pub(crate) fn rel(&self, path: &str) -> String {
        let p = path.strip_prefix(&self.root).unwrap_or(path);
        p.strip_prefix("./").unwrap_or(p).to_string()
    }

    pub(crate) fn line(&mut self, line: &str) {
        let n = self.parsed.lines;
        self.parsed.lines += 1;
        if self.parsed.tail.len() == TAIL {
            self.parsed.tail.pop_front();
        }
        self.parsed.tail.push_back((n, line.to_string()));
        if self.parsed.error_lines.len() < ERROR_LINES && looks_like_error(line) {
            self.parsed.error_lines.push((n, line.to_string()));
        }
        let json = line.starts_with('{');
        if !json || self.format == Format::None {
            self.diagnostics(line);
        }
        match self.format {
            Format::Jest => self.jest(line),
            Format::Vitest => self.vitest(line),
            Format::Pytest => self.pytest(line),
            Format::CargoText => self.cargo_text(line),
            Format::LibtestJson if json => self.libtest_json(line),
            Format::LibtestJson => self.cargo_text(line),
            Format::CargoJson if json => self.cargo_json(line),
            Format::GoJson if json => self.go_json(line),
            Format::EslintStylish => self.eslint_stylish(line),
            _ => {}
        }
    }

    pub(crate) fn finish(mut self) -> Parsed {
        self.end_failure();
        if let Some(d) = self.pending.take()
            && self.cargo
        {
            self.parsed.add_diag(d);
        }
        if self.parsed.errors > 0 || self.parsed.warnings > 0 {
            self.parsed.recognized = true;
        }
        self.parsed
    }

    fn end_failure(&mut self) {
        if let Some(f) = self.current.take() {
            let (lines, loc) = pick_lines(&f.lines, &self.root);
            self.parsed.add_failure(Failure {
                lines,
                location: f.location.or(loc),
                ..f
            });
        }
    }

    fn push_failure_line(&mut self, line: &str) {
        if let Some(f) = self.current.as_mut()
            && f.lines.len() < FAILURE_LINES
        {
            f.lines.push(line.to_string());
        }
    }

    // --- Compiler diagnostics, looked for in every log ---

    fn diagnostics(&mut self, line: &str) {
        if let Some(mut d) = self.pending.take() {
            if let Some(loc) = line.trim_start().strip_prefix("--> ") {
                d.location = Some(self.rel(loc.trim()));
                self.parsed.add_diag(d);
                return;
            }
            if self.cargo {
                self.parsed.add_diag(d);
            }
        }
        if let Some(d) = self.rustc_header(line) {
            self.pending = Some(d);
            return;
        }
        if !may_hold_location(line) {
            return;
        }
        if let Some(d) = self
            .gcc(line)
            .or_else(|| self.tsc(line))
            .or_else(|| self.go_diag(line))
        {
            self.parsed.add_diag(d);
        }
    }

    fn rustc_header(&self, line: &str) -> Option<Diag> {
        let (level, rest) = if let Some(r) = line.strip_prefix("error") {
            (Level::Error, r)
        } else {
            let r = line.strip_prefix("warning")?;
            (Level::Warning, r)
        };
        let (code, msg) = if let Some(r) = rest.strip_prefix('[') {
            let (code, r) = r.split_once("]: ")?;
            if code.is_empty()
                || !code
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
            {
                return None;
            }
            (Some(code), r)
        } else {
            (None, rest.strip_prefix(": ")?)
        };
        if code.is_none() && rustc_noise(msg) {
            return None;
        }
        let word = if level == Level::Error {
            "error"
        } else {
            "warning"
        };
        let text = match code {
            Some(code) => format!("{word}[{code}]: {msg}"),
            None => format!("{word}: {msg}"),
        };
        Some(Diag {
            level,
            text,
            location: None,
        })
    }

    fn gcc(&self, line: &str) -> Option<Diag> {
        for (marker, level, word) in [
            (": fatal error: ", Level::Error, "fatal error"),
            (": error: ", Level::Error, "error"),
            (": warning: ", Level::Warning, "warning"),
        ] {
            let Some(i) = line.find(marker) else { continue };
            let left = &line[..i];
            let mut parts = left.rsplitn(3, ':');
            let col = parts.next()?;
            let row = parts.next()?;
            let path = parts.next()?;
            if path.is_empty() || path.starts_with(' ') || !is_num(col) || !is_num(row) {
                return None;
            }
            let msg = &line[i + marker.len()..];
            return Some(Diag {
                level,
                text: format!("{word}: {msg}"),
                location: Some(format!("{}:{row}:{col}", self.rel(path))),
            });
        }
        None
    }

    fn tsc(&self, line: &str) -> Option<Diag> {
        // `src/a.ts(2,14): error TS2322: ...`
        if let Some(i) = line
            .find("): error TS")
            .or_else(|| line.find("): warning TS"))
        {
            let (path, pos) = line[..i].rsplit_once('(')?;
            let (row, col) = pos.split_once(',')?;
            if !is_num(row) || !is_num(col) || path.starts_with(' ') {
                return None;
            }
            let text = &line[i + 3..];
            let level = if text.starts_with("error") {
                Level::Error
            } else {
                Level::Warning
            };
            return Some(Diag {
                level,
                text: text.to_string(),
                location: Some(format!("{}:{row}:{col}", self.rel(path))),
            });
        }
        // `src/a.ts:2:14 - error TS2322: ...` (pretty output)
        let i = line.find(" - error TS")?;
        let mut parts = line[..i].rsplitn(3, ':');
        let col = parts.next()?;
        let row = parts.next()?;
        let path = parts.next()?;
        if !is_num(row) || !is_num(col) {
            return None;
        }
        Some(Diag {
            level: Level::Error,
            text: line[i + 3..].to_string(),
            location: Some(format!("{}:{row}:{col}", self.rel(path))),
        })
    }

    fn go_diag(&self, line: &str) -> Option<Diag> {
        if line.starts_with(char::is_whitespace) {
            return None;
        }
        let i = line.find(".go:")?;
        let path = &line[..i + 3];
        let mut rest = line[i + 4..].splitn(3, ':');
        let row = rest.next()?;
        let col = rest.next()?;
        let msg = rest.next()?.trim();
        if !is_num(row) || !is_num(col) || msg.is_empty() || path.contains(' ') {
            return None;
        }
        Some(Diag {
            level: Level::Error,
            text: format!("error: {msg}"),
            location: Some(format!("{}:{row}:{col}", self.rel(path))),
        })
    }

    // --- jest ---

    fn jest(&mut self, line: &str) {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("FAIL ").or_else(|| t.strip_prefix("PASS ")) {
            self.end_failure();
            let file = rest.trim();
            let file = match file.rfind(" (") {
                Some(i) if file.ends_with(')') => &file[..i],
                _ => file,
            };
            self.file = Some(self.rel(file));
            return;
        }
        if let Some(name) = t.strip_prefix("● ") {
            self.end_failure();
            if name == "Console" {
                return;
            }
            let name = name.replace(" › ", " > ");
            let title = match &self.file {
                Some(file) => format!("{file} > {name}"),
                None => name,
            };
            self.current = Some(Failure {
                title,
                lines: Vec::new(),
                location: None,
                file: self.file.clone(),
            });
            return;
        }
        if let Some(rest) = t.strip_prefix("Tests:") {
            self.end_failure();
            self.parsed.recognized = true;
            let counts = self.parsed.tests();
            for part in rest.split(',') {
                let mut words = part.split_whitespace();
                let (Some(n), Some(what)) = (words.next(), words.next()) else {
                    continue;
                };
                let Ok(n) = n.parse::<u64>() else { continue };
                match what {
                    "passed" => counts.passed += n,
                    "failed" => counts.failed += n,
                    "skipped" | "pending" | "todo" => counts.skipped += n,
                    _ => {}
                }
            }
            return;
        }
        if t.starts_with("Test Suites:") || t == "Summary of all failing tests" {
            self.end_failure();
            return;
        }
        self.push_failure_line(line);
    }

    // --- vitest ---

    fn vitest(&mut self, line: &str) {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("FAIL ") {
            self.end_failure();
            let title = rest.trim().to_string();
            let file = title.split(" > ").next().map(|f| self.rel(f));
            self.current = Some(Failure {
                title,
                lines: Vec::new(),
                location: None,
                file,
            });
            return;
        }
        if t.starts_with('⎯') {
            self.end_failure();
            return;
        }
        if let Some(rest) = t.strip_prefix("Tests ") {
            self.end_failure();
            let mut found = false;
            let mut counts = Tests::default();
            for part in rest.split('|') {
                let mut words = part.split_whitespace();
                let (Some(n), Some(what)) = (words.next(), words.next()) else {
                    continue;
                };
                let Ok(n) = n.parse::<u64>() else { continue };
                found = true;
                match what {
                    "passed" => counts.passed += n,
                    "failed" => counts.failed += n,
                    "skipped" | "todo" => counts.skipped += n,
                    _ => {}
                }
            }
            if found {
                self.parsed.recognized = true;
                self.parsed.tests = Some(counts);
            }
            return;
        }
        if t.starts_with("Test Files ") {
            self.end_failure();
            return;
        }
        self.push_failure_line(line);
    }

    // --- pytest text ---

    fn pytest(&mut self, line: &str) {
        let t = line.trim();
        for prefix in ["FAILED ", "ERROR "] {
            if let Some(rest) = t.strip_prefix(prefix) {
                let (title, msg) = match rest.split_once(" - ") {
                    Some((a, b)) => (a, Some(b)),
                    None => (rest, None),
                };
                if !title.contains("::") && !title.ends_with(".py") {
                    continue;
                }
                let file = title.split("::").next().map(str::to_string);
                self.parsed.add_failure(Failure {
                    title: title.to_string(),
                    lines: msg.map(|m| vec![cut(m)]).unwrap_or_default(),
                    location: None,
                    file,
                });
                return;
            }
        }
        if t.starts_with('=')
            && t.ends_with('=')
            && (t.contains(" passed") || t.contains(" failed") || t.contains(" error"))
        {
            let inner = t.trim_matches('=').trim();
            let inner = inner.rsplit_once(" in ").map(|(a, _)| a).unwrap_or(inner);
            let mut counts = Tests::default();
            let mut found = false;
            for part in inner.split(',') {
                let mut words = part.split_whitespace();
                let (Some(n), Some(what)) = (words.next(), words.next()) else {
                    continue;
                };
                let Ok(n) = n.parse::<u64>() else { continue };
                found = true;
                match what {
                    "passed" => counts.passed += n,
                    "failed" | "error" | "errors" => counts.failed += n,
                    "skipped" | "xfailed" | "deselected" => counts.skipped += n,
                    _ => {}
                }
            }
            if found {
                self.parsed.recognized = true;
                self.parsed.tests = Some(counts);
            }
        }
    }

    // --- cargo test (libtest text) ---

    fn cargo_text(&mut self, line: &str) {
        if let Some(rest) = line.strip_prefix("test result: ") {
            self.end_failure();
            self.parsed.recognized = true;
            let counts = self.parsed.tests();
            for part in rest.split(';') {
                let words: Vec<&str> = part.split_whitespace().collect();
                let (Some(n), Some(what)) = (
                    words
                        .iter()
                        .rev()
                        .nth(1)
                        .and_then(|n| n.parse::<u64>().ok()),
                    words.last(),
                ) else {
                    continue;
                };
                match *what {
                    "passed" => counts.passed += n,
                    "failed" => counts.failed += n,
                    "ignored" => counts.skipped += n,
                    _ => {}
                }
            }
            return;
        }
        if let Some(rest) = line.strip_prefix("---- ")
            && let Some(name) = rest
                .strip_suffix(" stdout ----")
                .or_else(|| rest.strip_suffix(" stderr ----"))
        {
            self.end_failure();
            self.current = Some(Failure {
                title: name.to_string(),
                lines: Vec::new(),
                location: None,
                file: None,
            });
            return;
        }
        if line == "failures:" || line.starts_with("running ") {
            self.end_failure();
            return;
        }
        if self.current.is_some() {
            self.cargo_failure_line(line);
        }
    }

    fn cargo_failure_line(&mut self, line: &str) {
        if line.starts_with("note: run with `RUST_BACKTRACE")
            || line.starts_with("stack backtrace:")
        {
            return;
        }
        if let Some(i) = line.find("panicked at ") {
            let rest = line[i + "panicked at ".len()..].trim_end_matches(':');
            // Older libtest: `panicked at 'message', src/lib.rs:4:5`
            let (msg, loc) = match rest.rsplit_once(", ") {
                Some((m, l)) if m.starts_with('\'') => (Some(m.trim_matches('\'')), l),
                _ => (None, rest),
            };
            let loc = loc_line(loc).map(|l| self.rel(&l));
            let file = loc
                .as_deref()
                .and_then(|l| l.rsplit_once(':'))
                .map(|(f, _)| f.to_string());
            if let Some(f) = self.current.as_mut() {
                f.location = f.location.take().or(loc);
                f.file = f.file.take().or(file);
                if let Some(msg) = msg {
                    f.lines.push(msg.to_string());
                }
            }
            return;
        }
        self.push_failure_line(line);
    }

    // --- cargo nextest / libtest JSON ---

    fn libtest_json(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(kind) = v.get("type").and_then(Value::as_str) else {
            return;
        };
        self.parsed.recognized = true;
        let event = v.get("event").and_then(Value::as_str).unwrap_or("");
        match (kind, event) {
            ("suite", "ok" | "failed") => {
                let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
                let (p, f, i) = (n("passed"), n("failed"), n("ignored"));
                let counts = self.parsed.tests();
                counts.passed += p;
                counts.failed += f;
                counts.skipped += i;
            }
            ("test", "failed" | "timeout") => {
                let name = v
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                self.end_failure();
                self.current = Some(Failure {
                    title: name,
                    lines: Vec::new(),
                    location: None,
                    file: None,
                });
                let out = v
                    .get("stdout")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                for l in out.lines().take(200) {
                    self.cargo_failure_line(l);
                }
                self.end_failure();
            }
            _ => {}
        }
    }

    // --- cargo --message-format=json ---

    fn cargo_json(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match v.get("reason").and_then(Value::as_str) {
            Some("build-finished") => self.parsed.recognized = true,
            Some("compiler-message") => {
                self.parsed.recognized = true;
                let Some(m) = v.get("message") else { return };
                let level = match m.get("level").and_then(Value::as_str) {
                    Some("error" | "error: internal compiler error") => Level::Error,
                    Some("warning") => Level::Warning,
                    _ => return,
                };
                let spans = m.get("spans").and_then(Value::as_array);
                let primary = spans.and_then(|s| {
                    s.iter()
                        .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
                        .or_else(|| s.first())
                });
                let msg = m.get("message").and_then(Value::as_str).unwrap_or("");
                let Some(span) = primary else {
                    // `aborting due to...` and the like have no span.
                    if level == Level::Error && !rustc_noise(msg) {
                        self.parsed.add_diag(Diag {
                            level,
                            text: format!("error: {msg}"),
                            location: None,
                        });
                    }
                    return;
                };
                let code = m
                    .get("code")
                    .and_then(|c| c.get("code"))
                    .and_then(Value::as_str)
                    .filter(|c| {
                        c.contains("::")
                            || (c.starts_with('E') && c[1..].chars().all(|d| d.is_ascii_digit()))
                    });
                let word = if level == Level::Error {
                    "error"
                } else {
                    "warning"
                };
                let text = match code {
                    Some(code) => format!("{word}[{code}]: {msg}"),
                    None => format!("{word}: {msg}"),
                };
                let file = span.get("file_name").and_then(Value::as_str).unwrap_or("?");
                let row = span.get("line_start").and_then(Value::as_u64).unwrap_or(0);
                let col = span
                    .get("column_start")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let mut loc = format!("{}:{row}:{col}", self.rel(file));
                if let Some(label) = span
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|l| !l.is_empty())
                {
                    loc.push_str(": ");
                    loc.push_str(label);
                }
                self.parsed.add_diag(Diag {
                    level,
                    text,
                    location: Some(loc),
                });
            }
            _ => {}
        }
    }

    // --- go test -json ---

    fn go_json(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(action) = v.get("Action").and_then(Value::as_str) else {
            return;
        };
        self.parsed.recognized = true;
        let output = v.get("Output").and_then(Value::as_str).unwrap_or("");
        if action == "build-output" {
            for l in output.lines() {
                self.diagnostics(l);
            }
            return;
        }
        let pkg = v
            .get("Package")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(test) = v.get("Test").and_then(Value::as_str) else {
            if action == "output" {
                for l in output.lines() {
                    self.diagnostics(l);
                }
            }
            return;
        };
        let key = (pkg.clone(), test.to_string());
        match action {
            "output" => {
                let t = output.trim();
                let noise = [
                    "=== RUN",
                    "=== PAUSE",
                    "=== CONT",
                    "=== NAME",
                    "--- PASS",
                    "--- FAIL",
                    "--- SKIP",
                ];
                if t.is_empty() || noise.iter().any(|n| t.starts_with(n)) {
                    return;
                }
                if self.go_out.len() < 1_000 || self.go_out.contains_key(&key) {
                    let lines = self.go_out.entry(key).or_default();
                    if lines.len() < 20 {
                        lines.push(output.trim_end().to_string());
                    }
                }
            }
            "pass" => {
                self.go_out.remove(&key);
                self.parsed.tests().passed += 1;
            }
            "skip" => {
                self.go_out.remove(&key);
                self.parsed.tests().skipped += 1;
            }
            "fail" => {
                self.parsed.tests().failed += 1;
                let out = self.go_out.remove(&key).unwrap_or_default();
                let mut location = None;
                let mut lines = Vec::new();
                for l in &out {
                    let t = l.trim();
                    if let Some(i) = t.find(".go:")
                        && let Some((row, msg)) = t[i + 4..].split_once(": ")
                        && is_num(row)
                        && !t[..i].contains(' ')
                    {
                        location.get_or_insert_with(|| format!("{}:{row}", &t[..i + 3]));
                        lines.push(cut(msg));
                    } else {
                        lines.push(cut(t));
                    }
                }
                lines.truncate(3);
                self.parsed.add_failure(Failure {
                    title: format!("{pkg} > {test}"),
                    lines,
                    location,
                    file: Some(format!("{pkg}/x")),
                });
            }
            _ => {}
        }
    }

    // --- eslint stylish ---

    fn eslint_stylish(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        if line.trim_start().starts_with('✖') {
            self.parsed.recognized = true;
            return;
        }
        if !line.starts_with(char::is_whitespace) {
            self.eslint_file = Some(self.rel(line.trim()));
            return;
        }
        let parts: Vec<&str> = line
            .trim()
            .split("  ")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() < 3 {
            return;
        }
        let Some((row, col)) = parts[0].split_once(':') else {
            return;
        };
        if !is_num(row) || !is_num(col) {
            return;
        }
        let level = match parts[1] {
            "error" => Level::Error,
            "warning" => Level::Warning,
            _ => return,
        };
        let (msg, rule) = if parts.len() >= 4 {
            (
                parts[2..parts.len() - 1].join(" "),
                Some(parts[parts.len() - 1]),
            )
        } else {
            (parts[2].to_string(), None)
        };
        let file = self.eslint_file.clone().unwrap_or_default();
        self.parsed.add_diag(eslint_diag(
            level,
            &msg,
            rule,
            format!("{file}:{row}:{col}"),
        ));
    }
}

pub(crate) fn eslint_diag(level: Level, msg: &str, rule: Option<&str>, location: String) -> Diag {
    let word = if level == Level::Error {
        "error"
    } else {
        "warning"
    };
    let msg = msg.strip_suffix('.').unwrap_or(msg);
    let text = match rule {
        Some(rule) => format!("{word}: {msg} ({rule})"),
        None => format!("{word}: {msg}"),
    };
    Diag {
        level,
        text,
        location: Some(location),
    }
}

fn rustc_noise(msg: &str) -> bool {
    [
        "could not compile",
        "aborting due to",
        "test failed",
        "build failed",
        "unused manifest key",
        "Some errors have",
        "For more information",
    ]
    .iter()
    .any(|p| msg.starts_with(p))
        || msg.ends_with("warnings emitted")
        || msg.ends_with("warning emitted")
        || (msg.contains(" generated ") && msg.contains("warning"))
}

/// Every located diagnostic has a line or column right before a `:`, `)` or space. One cheap pass
/// that spares most lines the substring searches.
fn may_hold_location(line: &str) -> bool {
    let mut after_digit = false;
    for b in line.bytes() {
        if after_digit && matches!(b, b':' | b')' | b' ') {
            return true;
        }
        after_digit = b.is_ascii_digit();
    }
    false
}

fn is_num(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `path:line:col` (or `path:line`) as `path:line`.
fn loc_line(s: &str) -> Option<String> {
    let s = s.trim();
    let mut parts = s.rsplitn(3, ':');
    let last = parts.next()?;
    let mid = parts.next()?;
    match parts.next() {
        Some(path) if is_num(mid) && is_num(last) => Some(format!("{path}:{mid}")),
        None if is_num(last) => Some(format!("{mid}:{last}")),
        _ => None,
    }
}

const LINE_CHARS: usize = 300;

pub(crate) fn cut(s: &str) -> String {
    if s.len() <= LINE_CHARS {
        return s.to_string();
    }
    let mut end = LINE_CHARS;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// A stack frame's `path:line`, or `None` for frames in dependencies.
fn stack_location(line: &str, root: &str) -> Option<Option<String>> {
    let t = line.trim();
    let rest = t.strip_prefix("at ").or_else(|| t.strip_prefix("❯ "))?;
    let inner = match (rest.rfind('('), rest.ends_with(')')) {
        (Some(i), true) => &rest[i + 1..rest.len() - 1],
        _ => rest,
    };
    if inner.contains("node_modules") || inner.starts_with("node:") || inner.contains("<anonymous>")
    {
        return Some(None);
    }
    let inner = inner.strip_prefix("file://").unwrap_or(inner);
    let loc = loc_line(inner).map(|l| {
        let l = l.strip_prefix(root).unwrap_or(&l).to_string();
        l.strip_prefix("./").map(str::to_string).unwrap_or(l)
    });
    Some(loc)
}

fn is_code_frame(t: &str) -> bool {
    let s = t.trim_start_matches('>').trim_start();
    if s.starts_with('|') || s.chars().all(|c| c == '^' || c == ' ' || c == '~') {
        return true;
    }
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && s[digits..].trim_start().starts_with('|')
}

/// The first few lines worth reading from a failure, and where it happened.
pub(crate) fn pick_lines(raw: &[String], root: &str) -> (Vec<String>, Option<String>) {
    let mut location = None;
    let mut lines = Vec::new();
    let pytest: Vec<&str> = raw
        .iter()
        .filter_map(|l| l.trim_start().strip_prefix("E "))
        .map(str::trim)
        .collect();
    for l in raw {
        let t = l.trim();
        if let Some(loc) = stack_location(t, root) {
            if location.is_none() {
                location = loc;
            }
            continue;
        }
        // pytest: `tests/test_auth.py:12: AssertionError`
        if let Some(i) = t.find(".py:")
            && let Some((row, _)) = t[i + 4..].split_once(':')
            && is_num(row)
            && !t[..i].contains(' ')
        {
            location.get_or_insert_with(|| format!("{}:{row}", &t[..i + 3]));
            continue;
        }
        if !pytest.is_empty() || lines.len() >= 3 {
            continue;
        }
        if t.is_empty()
            || is_code_frame(t)
            || t.starts_with("expect(")
            || t.starts_with("Error: expect(")
            || t.starts_with("- Expected")
            || t.starts_with("+ Received")
        {
            continue;
        }
        lines.push(cut(t));
    }
    if !pytest.is_empty() {
        lines = pytest
            .into_iter()
            .filter(|l| !l.is_empty())
            .take(3)
            .map(cut)
            .collect();
    }
    (lines, location)
}

/// Reads a JUnit XML report into test counts and failures.
pub(crate) fn junit(path: &Path, root: &str, parsed: &mut Parsed) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() > MAX_REPORT {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(doc) = roxmltree::Document::parse(&text) else {
        return false;
    };
    parsed.clear_tests();
    let mut counts = Tests::default();
    for case in doc.descendants().filter(|n| n.has_tag_name("testcase")) {
        let failure = case
            .children()
            .find(|c| c.has_tag_name("failure") || c.has_tag_name("error"));
        if case.children().any(|c| c.has_tag_name("skipped")) {
            counts.skipped += 1;
            continue;
        }
        let Some(failure) = failure else {
            counts.passed += 1;
            continue;
        };
        counts.failed += 1;
        let name = case.attribute("name").unwrap_or("?").trim();
        let file = case
            .attribute("file")
            .or_else(|| case.attribute("classname"))
            .map(|f| f.trim())
            .filter(|f| !f.is_empty());
        let title = match file {
            Some(f) => format!("{} > {name}", f.strip_prefix(root).unwrap_or(f)),
            None => name.to_string(),
        };
        let body = failure.text().unwrap_or("").trim();
        let raw: Vec<String> = if body.is_empty() {
            failure
                .attribute("message")
                .map(|m| vec![m.to_string()])
                .unwrap_or_default()
        } else {
            body.lines().take(200).map(str::to_string).collect()
        };
        let (lines, location) = pick_lines(&raw, root);
        let file = location
            .as_deref()
            .and_then(|l| l.rsplit_once(':'))
            .map(|(f, _)| f.to_string())
            .or_else(|| file.map(str::to_string));
        parsed.add_failure(Failure {
            title,
            lines,
            location,
            file,
        });
    }
    parsed.tests = Some(counts);
    parsed.recognized = true;
    true
}

/// Reads eslint's `--format json` report.
pub(crate) fn eslint_json(path: &Path, root: &str, parsed: &mut Parsed) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() > MAX_REPORT {
        return false;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(Value::Array(files)) = serde_json::from_reader::<_, Value>(BufReader::new(file)) else {
        return false;
    };
    for f in &files {
        let path = f.get("filePath").and_then(Value::as_str).unwrap_or("?");
        let path = path.strip_prefix(root).unwrap_or(path);
        let Some(messages) = f.get("messages").and_then(Value::as_array) else {
            continue;
        };
        for m in messages {
            let level = match m.get("severity").and_then(Value::as_u64) {
                Some(2) => Level::Error,
                Some(1) => Level::Warning,
                _ => continue,
            };
            let msg = m.get("message").and_then(Value::as_str).unwrap_or("");
            let rule = m.get("ruleId").and_then(Value::as_str);
            let row = m.get("line").and_then(Value::as_u64).unwrap_or(0);
            let col = m.get("column").and_then(Value::as_u64).unwrap_or(0);
            parsed.add_diag(eslint_diag(level, msg, rule, format!("{path}:{row}:{col}")));
        }
    }
    parsed.recognized = true;
    true
}
