//! Spaces the frames of the working animations evenly, as close to 60 a second as the screen can
//! without going under it.

use std::time::{Duration, Instant};

const FRAMES: f32 = 60.;

/// How many refreshes go by per frame: 1 at 60 Hz, 2 at 120, 4 at 240. The margin takes
/// 119.88 Hz for 120.
fn every(refresh: Duration) -> u32 {
    let hz = 1. / refresh.as_secs_f32();
    ((hz / FRAMES + 0.05) as u32).max(1)
}

#[derive(Default)]
pub(super) struct Pace {
    due: Option<Instant>,
}

impl Pace {
    /// Whether the refresh at `now` draws a frame. By time and not by counting, since a window in
    /// the background is refreshed less often than the screen.
    pub(super) fn frame(&mut self, now: Instant, refresh: Option<Duration>) -> bool {
        let Some(refresh) = refresh.filter(|r| !r.is_zero() && every(*r) > 1) else {
            return true;
        };
        let step = refresh * every(refresh);
        self.due = Some(match self.due {
            Some(due) if now + refresh / 2 < due => return false,
            // Follows the screen slowly, so a late refresh doesn't shift the ones after it.
            Some(due) if now < due + refresh => {
                let early = due.saturating_duration_since(now);
                due + step + now.saturating_duration_since(due) / 4 - early / 4
            }
            _ => now + step,
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which of `n` refreshes of a screen at `hz` draw, each up to `jitter` ms off its time.
    fn drawn(hz: f64, reported: f64, n: usize, jitter: f64) -> Vec<usize> {
        let start = Instant::now() + Duration::from_secs(1);
        let refresh = Some(Duration::from_secs_f64(1. / reported));
        let mut pace = Pace::default();
        (0..n)
            .filter(|&i| {
                let off = jitter / 1000. * ((i * 7919) as f64).sin();
                let at = start + Duration::from_secs_f64(1. + i as f64 / hz + off);
                pace.frame(at, refresh)
            })
            .collect()
    }

    #[test]
    fn frames_are_even_and_never_under_sixty() {
        for (hz, step) in [
            (59.94, 1),
            (60., 1),
            (75., 1),
            (100., 1),
            (119.88, 2),
            (120., 2),
            (144., 2),
            (165., 2),
            (240., 4),
        ] {
            let even: Vec<usize> = (0..10_000).step_by(step).collect();
            assert_eq!(drawn(hz, hz, 10_000, 0.), even, "{hz} Hz");
            assert_eq!(drawn(hz, hz, 10_000, 1.), even, "{hz} Hz, uneven");
        }
    }

    #[test]
    fn a_screen_a_little_off_its_reported_rate_stays_even() {
        for hz in [119.5, 119.88, 120.4] {
            let even: Vec<usize> = (0..50_000).step_by(2).collect();
            assert_eq!(drawn(hz, 120., 50_000, 1.), even, "{hz} Hz");
        }
    }

    #[test]
    fn a_window_refreshed_less_often_draws_each_time() {
        let all: Vec<usize> = (0..100).collect();
        assert_eq!(drawn(30., 120., 100, 1.), all);
    }

    #[test]
    fn a_pause_starts_the_rhythm_again() {
        let refresh = Duration::from_secs_f64(1. / 120.);
        let start = Instant::now();
        let mut pace = Pace::default();
        assert!(pace.frame(start, Some(refresh)));
        let later = start + Duration::from_secs(5);
        let frames: Vec<bool> = (0..4)
            .map(|i| pace.frame(later + refresh * i, Some(refresh)))
            .collect();
        assert_eq!(frames, [true, false, true, false]);
    }
}
