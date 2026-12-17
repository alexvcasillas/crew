//! Update checks and upgrades of the agent CLIs, through each CLI's own commands.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use crew_core::agent::Runtime;
use crew_proto::{RuntimeInfo, UpdateState};

use crate::runtimes::{CliSpec, run_cmd};

pub const EVERY: Duration = Duration::from_secs(6 * 3600);

/// Runs the CLI's check-only command. A CLI without one is never run.
pub async fn check(spec: &CliSpec, bin: &Path) -> UpdateState {
    let Some(args) = spec.update_check else {
        return UpdateState::CouldntCheck;
    };
    match run_cmd(bin, args).await {
        Some((true, out)) => parse_check(&out),
        _ => UpdateState::CouldntCheck,
    }
}

/// `A new version of Grok Build is available: 1.0.104 -> 1.0.112 [stable]`,
/// or its `--json` form. Anything else from a check that succeeded is up to date.
fn parse_check(out: &str) -> UpdateState {
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(out.trim()) {
        return match json.get("updateAvailable").and_then(|v| v.as_bool()) {
            Some(true) => UpdateState::Available {
                to: json
                    .get("latestVersion")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            },
            Some(false) => UpdateState::UpToDate,
            None => UpdateState::CouldntCheck,
        };
    }
    let Some(line) = out
        .lines()
        .find(|l| l.to_ascii_lowercase().contains("available"))
    else {
        return UpdateState::UpToDate;
    };
    let to = line
        .split("->")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_string);
    UpdateState::Available { to }
}

/// A failed check keeps a known upgrade, so its button stays.
pub fn merge(prev: Option<&UpdateState>, new: UpdateState) -> UpdateState {
    match (prev, new) {
        (Some(known @ UpdateState::Available { .. }), UpdateState::CouldntCheck) => known.clone(),
        (_, new) => new,
    }
}

/// Calls `tick` at once and then every `period`.
pub async fn every<F, Fut>(period: Duration, mut tick: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut timer = tokio::time::interval(period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        tick().await;
    }
}

/// What the last checks found, by runtime, with when each last succeeded.
#[derive(Default)]
pub struct Updates {
    found: Mutex<HashMap<String, (UpdateState, Option<i64>)>>,
    /// The last check before crewd started, from the database.
    seeded: Mutex<Option<i64>>,
}

impl Updates {
    pub fn record(&self, r: &Runtime, state: UpdateState, now: i64) {
        let mut found = self.found.lock().unwrap();
        let key = key(r);
        let (prev, at) = found.get(&key).cloned().unzip();
        let ok = state != UpdateState::CouldntCheck;
        let state = merge(prev.as_ref(), state);
        let at = if ok { Some(now) } else { at.flatten() };
        found.insert(key, (state, at));
    }

    pub fn seed(&self, at: i64) {
        *self.seeded.lock().unwrap() = Some(at);
    }

    /// Fills in `update` and `checked_at`.
    pub fn apply(&self, infos: &mut [RuntimeInfo]) {
        let found = self.found.lock().unwrap();
        let seeded = *self.seeded.lock().unwrap();
        for info in infos {
            match found.get(&key(&info.runtime)) {
                Some((state, at)) => {
                    info.update = Some(state.clone());
                    info.checked_at = *at;
                }
                None if info.checks_updates => info.checked_at = seeded,
                None => {}
            }
        }
    }

    /// The newest successful check of any CLI.
    pub fn last_checked(&self) -> Option<i64> {
        let found = self.found.lock().unwrap();
        found
            .values()
            .filter_map(|(_, at)| *at)
            .max()
            .or(*self.seeded.lock().unwrap())
    }
}

fn key(r: &Runtime) -> String {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_output_is_read() {
        assert_eq!(
            parse_check(
                r#"{"currentVersion":"1.0.104","latestVersion":"1.0.112","updateAvailable":true}"#
            ),
            UpdateState::Available {
                to: Some("1.0.112".into())
            }
        );
        assert_eq!(
            parse_check(r#"{"updateAvailable":false}"#),
            UpdateState::UpToDate
        );
        assert_eq!(
            parse_check("Grok Build is up to date."),
            UpdateState::UpToDate
        );
    }

    #[test]
    fn a_failed_check_keeps_the_last_good_time() {
        let u = Updates::default();
        u.record(&Runtime::Grok, UpdateState::UpToDate, 10);
        u.record(&Runtime::Grok, UpdateState::CouldntCheck, 20);
        let mut infos = vec![RuntimeInfo::missing(Runtime::Grok)];
        u.apply(&mut infos);
        assert_eq!(infos[0].update, Some(UpdateState::CouldntCheck));
        assert_eq!(infos[0].checked_at, Some(10));
        assert_eq!(u.last_checked(), Some(10));
    }
}
