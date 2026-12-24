//! Redraws a window when a time it shows changes, such as `12s` or `5m ago`, and not before.
//! Whatever writes such a text says while it is drawn when the text will change.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::time::Duration;

use gpui_kit::{Context, Task};

use super::common::{elapsed, now_ms};
use super::workspace::Workspace;

const SECOND: i64 = 1000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

thread_local! {
    /// Unix ms at which something in the window being drawn changes.
    static NOTED: RefCell<BTreeSet<i64>> = RefCell::default();
}

/// The window shows something that changes at `at` (Unix ms).
pub(super) fn changes_at(at: i64) {
    NOTED.with(|n| n.borrow_mut().insert(at));
}

/// The window shows how many whole `unit`s fit in `ms`, which grows.
fn counts(ms: i64, unit: i64) {
    changes_at(now_ms() + (ms.max(0) / unit + 1) * unit - ms);
}

pub(super) fn counts_seconds(ms: i64) {
    counts(ms, SECOND);
}

pub(super) fn counts_minutes(ms: i64) {
    counts(ms, MINUTE);
}

/// [`elapsed`] for something still running.
pub(super) fn running(ms: i64) -> String {
    counts(ms, if ms < HOUR { SECOND } else { MINUTE });
    elapsed(ms)
}

/// The window shows how long ago something was. Many such texts change together, up to 10 s late.
pub(super) fn ages(then: i64, now: i64) {
    let ms = (now - then).max(0);
    let unit = match ms {
        _ if ms < HOUR => MINUTE,
        _ if ms < DAY => HOUR,
        _ => DAY,
    };
    changes_roughly_at(then + (ms / unit + 1) * unit);
}

pub(super) fn changes_roughly_at(at: i64) {
    const TOGETHER: i64 = 10 * SECOND;
    changes_at(at.div_euclid(TOGETHER) * TOGETHER + TOGETHER);
}

/// When to draw next. Runs that change at different moments share one redraw a second, without any
/// of them skipping one.
fn next(changes: &BTreeSet<i64>, last: i64) -> Option<i64> {
    let first = *changes.first()?;
    let shared = changes
        .iter()
        .find(|at| **at >= last + SECOND - 50 && **at < first + SECOND);
    Some(shared.copied().unwrap_or(first))
}

#[derive(Default)]
pub(super) struct Ticker {
    changes: BTreeSet<i64>,
    /// When it last ticked, in Unix ms.
    last: i64,
    next: Option<(i64, Task<()>)>,
}

impl Workspace {
    /// Takes what was said while the window was drawn; `whole` if all of the workspace was.
    pub(super) fn time_next_tick(&mut self, whole: bool, cx: &mut Context<Self>) {
        let noted = NOTED.with(|n| std::mem::take(&mut *n.borrow_mut()));
        if !whole && noted.is_empty() {
            return;
        }
        let ticker = &mut self.ticker;
        if whole {
            ticker.changes = noted;
        } else {
            ticker.changes.extend(noted);
        }
        let next = next(&ticker.changes, ticker.last).filter(|_| self.visible);
        let armed = ticker.next.as_ref().map(|(at, _)| *at);
        if armed == next || !whole && armed.is_some_and(|a| next.is_none_or(|n| a <= n)) {
            return;
        }
        ticker.next = next.map(|at| {
            // What changed while it was being drawn comes a moment later, and never in a loop.
            let wait = match at - now_ms() {
                ms if ms > 0 => ms as u64,
                _ => 100,
            };
            let wait = Duration::from_millis(wait);
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |this, cx| {
                    this.ticker.last = now_ms();
                    this.ticker.next = None;
                    cx.notify();
                })
                .ok();
            });
            (at, task)
        });
    }

    /// The timer stood still while the Mac slept.
    pub(super) fn rearm_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticker.next.take().is_some() {
            cx.notify();
        }
    }

    /// Leaves the timer as sleep does: set, but not coming. False if none was set.
    #[cfg(test)]
    pub(super) fn stop_ticker(&mut self) -> bool {
        let next = self.ticker.next.as_mut();
        next.map(|(_, timer)| *timer = Task::ready(())).is_some()
    }

    #[cfg(test)]
    pub(super) fn ticker_stopped(&self) -> bool {
        let next = self.ticker.next.as_ref();
        next.is_none_or(|(_, timer)| timer.is_ready())
    }

    /// Whether it draws again within the next second.
    #[cfg(test)]
    pub(super) fn ticks(&self) -> bool {
        let next = self.ticker.next.as_ref();
        next.is_some_and(|(at, _)| *at <= now_ms() + SECOND)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_runs_share_a_tick_a_second_and_skip_none() {
        let phases = [0, 130, 600, 910];
        let after = |t: i64| -> BTreeSet<i64> {
            phases
                .iter()
                .map(|p| (t - p).div_euclid(SECOND) * SECOND + SECOND + p)
                .collect()
        };
        let (mut now, mut last, mut ticks) = (10_005, 0, 0);
        let mut shown: Vec<i64> = phases.iter().map(|p| (now - p) / SECOND).collect();
        while now < 70_000 {
            now = next(&after(now), last).unwrap() + 2;
            last = now;
            ticks += 1;
            for (p, was) in phases.iter().zip(&mut shown) {
                let shows = (now - p) / SECOND;
                assert!(shows - *was <= 1, "skipped a second at {now}");
                *was = shows;
            }
        }
        assert!(ticks <= 62, "{ticks} ticks in a minute");
    }

    #[test]
    fn a_far_change_never_hides_a_near_one() {
        assert_eq!(next(&[600, 40_000].into(), 100), Some(600));
        assert_eq!(next(&[40_000].into(), 100), Some(40_000));
        assert_eq!(next(&BTreeSet::new(), 100), None);
    }

    #[test]
    fn a_running_time_changes_on_its_second() {
        let noted = || NOTED.with(|n| std::mem::take(&mut *n.borrow_mut()));
        let now = now_ms();
        assert_eq!(running(12_300), "12s");
        let at = *noted().first().unwrap() - now;
        assert!((700..800).contains(&at), "in {at} ms");
        assert_eq!(running(2 * HOUR + 10_000), "2h 0m");
        let at = *noted().first().unwrap() - now;
        assert!((50_000..50_100).contains(&at), "in {at} ms");
    }
}
