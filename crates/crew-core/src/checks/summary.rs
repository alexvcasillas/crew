//! Turning a finished check into the short text an agent reads.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::read::{self, Diag, Level, Parsed, Scan, TAIL};
use super::{Check, CheckKind, Reading, Runner};

/// The summary stays under about 2,000 tokens.
pub const MAX_CHARS: usize = 8_000;
const BUDGET: usize = MAX_CHARS - 600;
const STOPPED_LINES: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub secs: u64,
    pub log: PathBuf,
    pub log_lines: u64,
    pub report: Option<PathBuf>,
    /// Folder the check ran in, cut from paths in the summary.
    pub root: PathBuf,
    /// The log passed its cap and lost its middle.
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub passed: Option<u64>,
    pub failed: Option<u64>,
    pub skipped: Option<u64>,
    pub errors: Option<u64>,
    pub warnings: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub text: String,
    pub passed: bool,
    pub reading: Reading,
    pub counts: Counts,
    pub failures: usize,
    pub tokens_full: u64,
    pub tokens_summary: u64,
}

pub fn tokens(chars: u64) -> u64 {
    chars.div_ceil(4)
}

pub fn summarize(check: &Check, outcome: &Outcome) -> Summary {
    let mut scan = Scan::new(check, &outcome.root);
    let read_ok = read::for_each_line(&outcome.log, |l| scan.line(l)).is_ok();
    let mut root = outcome.root.display().to_string();
    if !root.ends_with('/') {
        root.push('/');
    }
    let mut parsed = scan.finish();

    let mut report_ok = false;
    if let Some(report) = outcome.report.as_deref().filter(|r| r.is_file()) {
        report_ok = if check.runner() == Runner::Eslint {
            read::eslint_json(report, &root, &mut parsed)
        } else {
            read::junit(report, &root, &mut parsed)
        };
    }

    let reading = if report_ok {
        Reading::Structured
    } else if parsed.recognized {
        if check.writes_report() || check.reading == Reading::Basic {
            Reading::Text
        } else {
            check.reading
        }
    } else {
        Reading::Basic
    };

    let tests = parsed.tests.as_ref();
    let failed_tests = tests
        .map(|t| t.failed)
        .unwrap_or(0)
        .max(parsed.failures_total);
    let passed = !outcome.timed_out
        && outcome.signal.is_none()
        && outcome.exit == Some(0)
        && failed_tests == 0
        && parsed.errors == 0;

    let text = render(check, outcome, &parsed, reading, passed, read_ok);
    let counts = Counts {
        passed: tests.map(|t| t.passed),
        failed: tests.map(|t| t.failed),
        skipped: tests.map(|t| t.skipped),
        errors: Some(parsed.errors),
        warnings: Some(parsed.warnings),
    };
    let log_bytes = std::fs::metadata(&outcome.log)
        .map(|m| m.len())
        .unwrap_or(0);
    Summary {
        tokens_summary: tokens(text.chars().count() as u64),
        tokens_full: tokens(log_bytes),
        text,
        passed,
        reading,
        counts,
        failures: failed_tests as usize,
    }
}

pub fn duration(secs: u64) -> String {
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m {s}s"),
    }
}

fn limit(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} min", secs / 60)
    } else {
        duration(secs)
    }
}

pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

fn footer(outcome: &Outcome) -> String {
    let mut out = String::new();
    if outcome.truncated {
        out.push_str("The log passed 50 MB, so Crew kept its first 1 MB and last 49 MB.\n");
    }
    out.push_str(&format!(
        "Full log: {} ({} lines)",
        outcome.log.display(),
        group(outcome.log_lines)
    ));
    out
}

fn exit_note(outcome: &Outcome, basic: bool) -> String {
    match (outcome.signal, outcome.exit) {
        (Some(sig), _) => format!("stopped by signal {sig}"),
        (None, Some(code)) if basic => format!("exit code {code}"),
        (None, Some(code)) => format!("exited with code {code}"),
        (None, None) => "no exit code".into(),
    }
}

fn counts_text(check: &Check, parsed: &Parsed) -> String {
    let mut parts = Vec::new();
    if let Some(t) = &parsed.tests {
        parts.push(format!("{} passed", t.passed));
        let failed = t.failed.max(parsed.failures_total);
        if failed > 0 {
            parts.push(format!("{failed} failed"));
        }
        if t.skipped > 0 {
            parts.push(format!("{} skipped", t.skipped));
        }
    }
    if parsed.errors > 0 {
        parts.push(plural(parsed.errors, "error"));
    }
    if parsed.warnings > 0 {
        match check.kind {
            CheckKind::Tests => {}
            CheckKind::Build => parts.push(format!(
                "{} (warnings not shown)",
                plural(parsed.warnings, "warning")
            )),
            _ => parts.push(plural(parsed.warnings, "warning")),
        }
    }
    if parts.is_empty()
        && parsed.recognized
        && matches!(check.kind, CheckKind::Lint | CheckKind::Typecheck)
    {
        parts.push("0 problems".into());
    }
    parts.join(", ")
}

fn render_diag(d: &Diag) -> String {
    let mut out = read::cut(&d.text);
    if let Some(loc) = &d.location {
        out.push('\n');
        out.push_str(&read::cut(loc));
    }
    out
}

/// Adds blocks while they fit the budget; returns how many fit.
fn add_blocks(
    body: &mut Vec<String>,
    used: &mut usize,
    blocks: impl Iterator<Item = String>,
) -> usize {
    let mut n = 0;
    for b in blocks {
        if *used + b.len() + 1 > BUDGET {
            break;
        }
        *used += b.len() + 1;
        body.push(b);
        n += 1;
    }
    n
}

/// Earlier error-looking lines, then the last lines, within the budget.
fn raw_lines(parsed: &Parsed, tail: usize, with_errors: bool, used: usize) -> Vec<String> {
    let start = parsed.tail.len().saturating_sub(tail);
    let tail_lines: Vec<&(u64, String)> = parsed.tail.iter().skip(start).collect();
    let first_tail = tail_lines.first().map(|(n, _)| *n).unwrap_or(u64::MAX);
    let mut out = Vec::new();
    let mut room = BUDGET.saturating_sub(used);
    if with_errors {
        for (n, l) in &parsed.error_lines {
            if *n >= first_tail {
                break;
            }
            let l = read::cut(l);
            if l.len() + 1 > room / 2 {
                break;
            }
            room -= l.len() + 1;
            out.push(l);
        }
        if !out.is_empty() {
            out.push("...".into());
            room = room.saturating_sub(4);
        }
    }
    let mut kept: Vec<String> = Vec::new();
    for (_, l) in tail_lines.iter().rev() {
        let l = read::cut(l);
        if l.len() + 1 > room {
            break;
        }
        room -= l.len() + 1;
        kept.push(l);
    }
    kept.reverse();
    out.extend(kept);
    out
}

fn render(
    check: &Check,
    outcome: &Outcome,
    parsed: &Parsed,
    reading: Reading,
    passed: bool,
    read_ok: bool,
) -> String {
    let label = &check.name;
    let verb = if passed { "passed" } else { "failed" };
    let dur = duration(outcome.secs);
    let short_log = parsed.lines as usize <= TAIL && !outcome.truncated && read_ok;

    if outcome.timed_out {
        let mut lines = vec![format!(
            "{label} stopped after {} (the project's limit). Last lines:",
            limit(outcome.secs)
        )];
        let used = lines[0].len();
        lines.extend(raw_lines(parsed, STOPPED_LINES, false, used));
        lines.push(footer(outcome));
        return lines.join("\n");
    }

    if reading == Reading::Basic {
        let head = format!("{label} {verb} in {dur} ({})", exit_note(outcome, true));
        if short_log {
            return short(head, parsed);
        }
        let mut lines = vec![format!(
            "{head}. Crew couldn't read this runner's output, so here are the error-looking lines and the last 40 lines:"
        )];
        let used = lines[0].len();
        lines.extend(raw_lines(parsed, TAIL, true, used));
        lines.push(footer(outcome));
        return lines.join("\n");
    }

    let counts = counts_text(check, parsed);
    let mut head = format!("{label} {verb} in {dur}");
    if !counts.is_empty() {
        head.push_str(": ");
        head.push_str(&counts);
    }
    let explained = parsed.failures_total > 0 || parsed.errors > 0;
    if !passed && !explained {
        head.push_str(&format!(" ({})", exit_note(outcome, false)));
        if short_log {
            return short(head, parsed);
        }
        let mut lines = vec![format!("{head}. Last lines:")];
        let used = lines[0].len();
        lines.extend(raw_lines(parsed, TAIL, true, used));
        lines.push(footer(outcome));
        return lines.join("\n");
    }
    head.push('.');

    let mut body = vec![head];
    let mut used = body[0].len();
    let errors: Vec<&Diag> = parsed
        .diags
        .iter()
        .filter(|d| d.level == Level::Error)
        .collect();
    let shown_errors = add_blocks(&mut body, &mut used, errors.iter().map(|d| render_diag(d)));

    let show_warnings = matches!(
        check.kind,
        CheckKind::Lint | CheckKind::Typecheck | CheckKind::Other
    );
    let mut shown_warnings = 0;
    if show_warnings {
        let warnings = parsed.diags.iter().filter(|d| d.level == Level::Warning);
        shown_warnings = add_blocks(&mut body, &mut used, warnings.map(render_diag));
    }

    let shown_failures = add_blocks(
        &mut body,
        &mut used,
        parsed.failures.iter().map(|f| {
            let mut out = format!("FAIL {}", read::cut(&f.title));
            for l in &f.lines {
                out.push('\n');
                out.push_str(&read::cut(l));
            }
            if let Some(loc) = &f.location {
                out.push_str("\nat ");
                out.push_str(&read::cut(loc));
            }
            out
        }),
    );

    let more_failures = parsed.failures_total.saturating_sub(shown_failures as u64);
    if more_failures > 0 {
        let mut dirs = parsed.dirs.clone();
        for f in parsed.failures.iter().take(shown_failures) {
            if let Some(d) = f
                .file
                .as_deref()
                .and_then(|f| f.rsplit_once('/'))
                .map(|(d, _)| format!("{d}/"))
                && let Some(n) = dirs.get_mut(&d)
            {
                *n = n.saturating_sub(1);
            }
        }
        let top = dirs
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)));
        let what = if more_failures == 1 {
            "failure"
        } else {
            "failures"
        };
        body.push(match top {
            Some((dir, _)) => format!("{more_failures} more {what} not shown, most in {dir}."),
            None => format!("{more_failures} more {what} not shown."),
        });
    }
    let more_errors = parsed.errors.saturating_sub(shown_errors as u64);
    if more_errors > 0 {
        body.push(format!("{} more not shown.", plural(more_errors, "error")));
    }
    if show_warnings {
        let more = parsed.warnings.saturating_sub(shown_warnings as u64);
        if more > 0 {
            body.push(format!("{} more not shown.", plural(more, "warning")));
        }
    }
    if !passed || outcome.truncated {
        body.push(footer(outcome));
    }
    body.join("\n")
}

/// A log short enough to send whole, under a one-line header.
fn short(head: String, parsed: &Parsed) -> String {
    let mut out = format!("{head}:");
    for (_, l) in &parsed.tail {
        out.push('\n');
        out.push_str(&read::cut(l));
    }
    out
}
