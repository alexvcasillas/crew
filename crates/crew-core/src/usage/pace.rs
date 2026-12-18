use serde::{Deserialize, Serialize};

use super::limits::LimitProblem;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pace {
    Under,
    OnPace,
    Over,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaceInfo {
    pub pace: Pace,
    /// Share of the window gone by, 0 to 1.
    pub elapsed: f64,
    pub runs_out_at_ms: Option<i64>,
}

/// `used_percent` is 0 to 100.
pub fn pace(
    used_percent: f64,
    resets_at_ms: Option<i64>,
    duration_secs: u32,
    now_ms: i64,
) -> PaceInfo {
    let unknown = PaceInfo {
        pace: Pace::Unknown,
        elapsed: 0.0,
        runs_out_at_ms: None,
    };
    let Some(resets_at) = resets_at_ms else {
        return unknown;
    };
    let remaining_ms = resets_at - now_ms;
    if duration_secs == 0 || remaining_ms <= 0 {
        return unknown;
    }
    let duration_ms = duration_secs as f64 * 1000.0;
    let elapsed = 1.0 - (remaining_ms as f64 / duration_ms).clamp(0.0, 1.0);
    let used = used_percent / 100.0;
    let pace = if used > elapsed + 0.05 + 1e-9 {
        Pace::Over
    } else if used < elapsed - 0.15 - 1e-9 {
        Pace::Under
    } else {
        Pace::OnPace
    };
    let elapsed_ms = elapsed * duration_ms;
    let runs_out_at_ms = if used > 0.0 && used < 1.0 && elapsed_ms > 0.0 {
        let t = (1.0 - used) * elapsed_ms / used;
        (t < remaining_ms as f64).then(|| now_ms + t.round() as i64)
    } else {
        None
    };
    PaceInfo {
        pace,
        elapsed,
        runs_out_at_ms,
    }
}

pub struct RefreshPolicy;

impl RefreshPolicy {
    pub const MIN_SECS: u64 = 300;
    pub const OPEN_STALE_SECS: u64 = 60;
    pub const MAX_BACKOFF_SECS: u64 = 1800;
    pub const SIGN_IN_RECHECK_SECS: u64 = 30;

    /// Seconds until the next try. `previous` is the last delay and
    /// `previous_problem` what the try before this one ran into.
    pub fn next_delay(
        problem: Option<LimitProblem>,
        previous_problem: Option<LimitProblem>,
        previous: u64,
        retry_after: Option<u64>,
    ) -> u64 {
        match problem {
            None => Self::MIN_SECS,
            Some(LimitProblem::SignInNeeded) => {
                if previous_problem == Some(LimitProblem::SignInNeeded) {
                    previous
                        .saturating_mul(2)
                        .clamp(Self::SIGN_IN_RECHECK_SECS, Self::MAX_BACKOFF_SECS)
                } else {
                    Self::SIGN_IN_RECHECK_SECS
                }
            }
            Some(LimitProblem::RateLimited | LimitProblem::Unreachable | LimitProblem::UsedUp) => {
                let doubled = previous
                    .saturating_mul(2)
                    .clamp(Self::MIN_SECS, Self::MAX_BACKOFF_SECS);
                doubled.max(retry_after.unwrap_or(0))
            }
        }
    }

    pub fn refresh_on_open(
        last_fetch_ms: Option<i64>,
        last_attempt_ms: Option<i64>,
        now_ms: i64,
    ) -> bool {
        let older =
            |at: Option<i64>, secs: u64| at.is_none_or(|at| now_ms - at > secs as i64 * 1000);
        older(last_fetch_ms, Self::OPEN_STALE_SECS) && older(last_attempt_ms, Self::MIN_SECS)
    }
}
