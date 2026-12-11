use chrono::{Local, TimeZone as _};
use crew_core::event::RunStatus;
use crew_core::store::{ApprovalKind, StoredJob, StoredRun};
use gpui_kit::*;

use crate::model::State;
use crate::theme::color;
use crate::theme::scale::ui_px;

/// How many days back a time's day reads as a weekday.
const WEEKDAY_DAYS: i64 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tick {
    Quiet,
    Found,
    Waiting,
    Failed,
    Running,
}

impl Tick {
    pub(super) fn token(self) -> &'static str {
        match self {
            Tick::Quiet => "border-200",
            Tick::Found => "success",
            Tick::Waiting => "warning",
            Tick::Failed => "danger",
            Tick::Running => "accent-blue",
        }
    }

    pub(super) fn word(self) -> &'static str {
        match self {
            Tick::Quiet => "quiet",
            Tick::Found => "found",
            Tick::Waiting => "waiting",
            Tick::Failed => "failed",
            Tick::Running => "running",
        }
    }
}

pub(super) fn tick(state: &State, job: &StoredJob, run: &StoredRun) -> Tick {
    match run.status {
        RunStatus::Queued | RunStatus::Working => {
            let waiting = state
                .pending_approvals(run.thread)
                .iter()
                .any(|a| a.run == run.id && !matches!(a.kind, ApprovalKind::Blocked { .. }));
            if waiting {
                Tick::Waiting
            } else {
                Tick::Running
            }
        }
        RunStatus::Failed => Tick::Failed,
        _ if State::job_run_found(job, run) => Tick::Found,
        _ => Tick::Quiet,
    }
}

/// A job that tells after every run marks each done run found, so its
/// tick is green, but only a run that said it found something says so.
pub(super) fn ended_words(job: &StoredJob, run: &StoredRun) -> (&'static str, bool) {
    match run.status {
        RunStatus::Stopped => ("Stopped", false),
        RunStatus::Interrupted => ("Interrupted", false),
        _ if run.found == Some(true) => ("Found something", true),
        _ if State::job_run_found(job, run) => ("Done", false),
        _ => ("Nothing new", false),
    }
}

pub(super) fn tick_mark(tick: Tick) -> Div {
    div()
        .flex_none()
        .w(ui_px(3.))
        .h(ui_px(12.))
        .rounded(ui_px(1.))
        .bg(color(tick.token()))
}

pub(super) fn days_after(ms: i64, now: i64) -> i64 {
    let day = |t: i64| {
        Local
            .timestamp_millis_opt(t)
            .single()
            .map(|t| t.date_naive())
    };
    match (day(ms), day(now)) {
        (Some(a), Some(b)) => (a - b).num_days(),
        _ => 0,
    }
}

pub(super) fn local_format(ms: i64, format: &str) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(String::new, |t| t.format(format).to_string())
}

pub(super) fn first_line(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// A time named with its day, as the job form's Next line does:
/// `today 13:00`, `yesterday 20:00`, `tomorrow 09:00`, `Mon 14:00` this
/// week, else `21 Nov 14:00`.
pub(super) fn day_time(ms: i64, now: i64) -> String {
    format!("{} {}", day_word(ms, now), local_format(ms, "%H:%M"))
}

pub(super) fn day_word(ms: i64, now: i64) -> String {
    match days_after(ms, now) {
        0 => "today".into(),
        -1 => "yesterday".into(),
        1 => "tomorrow".into(),
        n if n.abs() <= WEEKDAY_DAYS => local_format(ms, "%a"),
        _ => local_format(ms, "%-d %b"),
    }
}

pub(super) fn same_day(ms: i64, other: i64) -> bool {
    days_after(ms, other) == 0
}
