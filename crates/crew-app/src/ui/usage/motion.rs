//! The Usage tab's micro-animations. Each is keyed by a stable id and
//! remembered here, so a redraw never plays one again. Under Reduce Motion
//! every change is drawn at its end at once.

use std::collections::HashMap;
use std::f32::consts::PI;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::ui::common::{RollMemory, rolling_text};

pub(super) const EASE: Duration = Duration::from_millis(350);
pub(super) const STAGGER: Duration = Duration::from_millis(30);
const RISE_SPREAD: Duration = Duration::from_millis(900);
const PULSE: Duration = Duration::from_millis(600);
const SLIDE: Duration = Duration::from_millis(180);
pub(super) const SLIDE_PX: f32 = 14.;

pub(super) fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

/// How far along a change that waits `delay` and then eases over `EASE` is,
/// `elapsed` after it started.
pub(in crate::ui) fn progress(elapsed: Duration, delay: Duration) -> f32 {
    ease_out_cubic(elapsed.saturating_sub(delay).as_secs_f32() / EASE.as_secs_f32())
}

/// Milliseconds on a clock tests can't shift, for `RollMemory`.
fn real_ms() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as i64
}

/// When column `index` of `count` starts to rise: 30 ms apart, closer
/// together only when that would spread them past `RISE_SPREAD`.
pub(super) fn rise_delay(index: usize, count: usize) -> Duration {
    let step = match count {
        0..=1 => STAGGER,
        n => STAGGER.min(RISE_SPREAD / (n as u32 - 1)),
    };
    step * index as u32
}

/// How far off its place sliding content still is `elapsed` after it began.
#[cfg(test)]
pub(in crate::ui) fn slide_offset(elapsed: Duration) -> f32 {
    SLIDE_PX * (1. - ease_out_cubic(elapsed.as_secs_f32() / SLIDE.as_secs_f32()))
}

/// Content comes in from the right when the new tab is to the right.
pub(super) fn direction(was: usize, now: usize) -> f32 {
    match now.cmp(&was) {
        std::cmp::Ordering::Greater => 1.,
        std::cmp::Ordering::Less => -1.,
        std::cmp::Ordering::Equal => 0.,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Change {
    from: f32,
    to: f32,
    at: Instant,
    delay: Duration,
    generation: u32,
}

impl Change {
    fn at(&self, now: Instant) -> f32 {
        let t = progress(now.saturating_duration_since(self.at), self.delay);
        self.from + (self.to - self.from) * t
    }

    fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) >= self.delay + EASE
    }
}

#[derive(Default)]
pub(in crate::ui) struct Motion {
    reduced: bool,
    now: Option<Instant>,
    rolls: RollMemory,
    eases: HashMap<String, Change>,
    pulses: HashMap<String, (String, Option<(Instant, u32)>)>,
    rise: Option<(u8, Instant)>,
    /// Never reused, so gpui never takes a new ease for one it has finished.
    generations: u32,
    slide: Option<(usize, f32, Instant, u32)>,
}

impl Motion {
    /// Starts a frame: what time it is and whether motion is reduced.
    pub(super) fn begin(&mut self, reduced: bool) {
        self.reduced = reduced;
        self.now = Some(Instant::now());
    }

    fn now(&self) -> Instant {
        self.now.unwrap_or_else(Instant::now)
    }

    /// A number that rolls from what it showed before.
    pub(super) fn roll(&mut self, id: &str, cur: String) -> AnyElement {
        let sid = SharedString::from(id.to_string());
        if self.reduced {
            let _ = self.rolls.from(&sid, &cur, real_ms());
            return div()
                .id(sid)
                .flex_none()
                .whitespace_nowrap()
                .aria_label(cur.clone())
                .child(cur)
                .test_support()
                .into_any_element();
        }
        let prev = self.rolls.from(&sid, &cur, real_ms());
        rolling_text(sid, &prev, &cur)
            .aria_label(cur)
            .test_support()
            .into_any_element()
    }

    /// The change `id` is in the middle of, if any. The first time, it
    /// starts from `first` (or shows `to` at once).
    fn change(&mut self, id: &str, to: f32, first: Option<f32>, delay: Duration) -> Option<Change> {
        let now = self.now();
        let generation = self.generations;
        match self.eases.get_mut(id) {
            None => {
                self.eases.insert(
                    id.to_string(),
                    Change {
                        from: first.unwrap_or(to),
                        to,
                        at: now,
                        delay,
                        generation,
                    },
                );
                self.generations += 1;
            }
            Some(c) if (c.to - to).abs() > f32::EPSILON => {
                *c = Change {
                    from: c.at(now),
                    to,
                    at: now,
                    delay: Duration::ZERO,
                    generation,
                };
                self.generations += 1;
            }
            Some(_) => {}
        }
        let c = self.eases[id];
        (!self.reduced && !c.done(now) && (c.from - c.to).abs() > f32::EPSILON).then_some(c)
    }

    fn animate<E: Styled + IntoElement + 'static>(
        &mut self,
        id: &str,
        el: E,
        to: f32,
        first: Option<f32>,
        delay: Duration,
        set: impl Fn(E, f32) -> E + 'static,
    ) -> AnyElement {
        let Some(c) = self.change(id, to, first, delay) else {
            return set(el, to).into_any_element();
        };
        // gpui keeps its own start for this id across frames, so the value
        // comes from the clock rather than from its `t`.
        el.with_animation(
            SharedString::from(format!("{id}-motion-{}", c.generation)),
            Animation::new(c.delay + EASE),
            move |el, _| set(el, c.at(Instant::now())),
        )
        .into_any_element()
    }

    /// A bar's fill: from nothing the first time, then from where it was.
    pub(super) fn grow<E: Styled + IntoElement + 'static>(
        &mut self,
        id: &str,
        el: E,
        to: f32,
    ) -> AnyElement {
        self.animate(id, el, to, Some(0.), Duration::ZERO, |el, w| {
            el.w(relative(w.clamp(0., 1.)))
        })
    }

    /// The even-pace tick: where it was, sliding to where it is now.
    pub(super) fn slide_tick<E: Styled + IntoElement + 'static>(
        &mut self,
        id: &str,
        el: E,
        at: f32,
    ) -> AnyElement {
        self.animate(id, el, at, None, Duration::ZERO, |el, x| {
            el.left(relative(x.clamp(0., 1.)))
        })
    }

    /// A chart column. They rise left to right when the chart shows a new
    /// range (`key`), and otherwise ease to their new height, so days a
    /// first scan adds just grow in.
    pub(super) fn rise<E: Styled + IntoElement + 'static>(
        &mut self,
        index: usize,
        count: usize,
        key: u8,
        el: E,
        height: f32,
    ) -> AnyElement {
        let now = self.now();
        if self.rise.is_none_or(|(k, _)| k != key) {
            self.rise = Some((key, now));
            self.eases.retain(|id, _| !id.starts_with("usage-day-"));
        }
        let started_now = self.rise.is_some_and(|(_, at)| at == now);
        let delay = if started_now {
            rise_delay(index, count)
        } else {
            Duration::ZERO
        };
        self.animate(
            &format!("usage-day-{index}-bar"),
            el,
            height,
            Some(0.),
            delay,
            |el, h| el.h(px(h.max(0.))),
        )
    }

    /// One soft glow when `value` changes on a live window.
    pub(super) fn pulse_once<E: Styled + IntoElement + 'static>(
        &mut self,
        id: &str,
        el: E,
        value: String,
        live: bool,
    ) -> AnyElement {
        let now = self.now();
        let entry = self
            .pulses
            .entry(id.to_string())
            .or_insert_with(|| (value.clone(), None));
        if entry.0 != value {
            entry.0 = value;
            if live {
                let generation = entry.1.map_or(0, |(_, g)| g + 1);
                entry.1 = Some((now, generation));
            }
        }
        let active = entry
            .1
            .filter(|(at, _)| now.saturating_duration_since(*at) < PULSE);
        match active {
            Some((_, generation)) if !self.reduced => {
                #[cfg(test)]
                let key = id.to_string();
                el.with_animation(
                    SharedString::from(format!("{id}-{generation}")),
                    Animation::new(PULSE),
                    move |el, t| {
                        #[cfg(test)]
                        crate::ui::common::test_motion::PHASES
                            .with(|p| p.borrow_mut().insert(key.clone(), t));
                        el.opacity(1. - 0.4 * (PI * t).sin())
                    },
                )
                .into_any_element()
            }
            _ => el.into_any_element(),
        }
    }

    /// Content that slides in 14 px from the side of the change.
    pub(super) fn slide_in<E: Styled + IntoElement + 'static>(
        &mut self,
        index: usize,
        el: E,
    ) -> AnyElement {
        let now = self.now();
        let slide = match self.slide {
            None => (index, 0., now, 0),
            Some((was, _, _, generation)) if was != index => {
                (index, direction(was, index), now, generation + 1)
            }
            Some(s) => s,
        };
        self.slide = Some(slide);
        let (_, dir, at, generation) = slide;
        let el = el.relative();
        if self.reduced || dir == 0. || now.saturating_duration_since(at) >= SLIDE {
            return el.left(px(0.)).into_any_element();
        }
        el.with_animation(
            SharedString::from(format!("usage-breakdown-slide-{generation}")),
            Animation::new(SLIDE).with_easing(ease_out_cubic),
            move |el, t| el.left(px(SLIDE_PX * dir * (1. - t))),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{EASE, Motion, SLIDE_PX, STAGGER, direction, progress};

    #[test]
    fn breakdowns_slide_from_the_side_of_the_change() {
        assert_eq!(SLIDE_PX * direction(1, 3), 14.);
        assert_eq!(SLIDE_PX * direction(3, 1), -14.);
        assert_eq!(direction(2, 2), 0.);
    }

    fn at(m: &mut Motion, now: Instant, reduced: bool) {
        m.reduced = reduced;
        m.now = Some(now);
    }

    #[test]
    fn a_bar_grows_from_zero_then_eases_from_where_it_was() {
        let mut m = Motion::default();
        let start = Instant::now();
        at(&mut m, start, false);
        let c = m.change("fill", 0.4, Some(0.), Duration::ZERO).unwrap();
        assert_eq!((c.from, c.to), (0., 0.4));
        at(&mut m, start + EASE / 2, false);
        let mid = m.change("fill", 0.4, Some(0.), Duration::ZERO).unwrap();
        assert_eq!(mid.generation, 0, "a redraw doesn't start it again");
        at(&mut m, start + EASE, false);
        assert!(m.change("fill", 0.4, Some(0.), Duration::ZERO).is_none());
        let later = start + EASE * 2;
        at(&mut m, later, false);
        let c = m.change("fill", 0.8, Some(0.), Duration::ZERO).unwrap();
        assert_eq!((c.from, c.to, c.generation), (0.4, 0.8, 1));
    }

    #[test]
    fn a_tick_shows_in_place_then_slides() {
        let mut m = Motion::default();
        let start = Instant::now();
        at(&mut m, start, false);
        assert!(m.change("tick", 0.4, None, Duration::ZERO).is_none());
        let c = m.change("tick", 0.6, None, Duration::ZERO).unwrap();
        assert_eq!((c.from, c.to), (0.4, 0.6));
    }

    #[test]
    fn an_ease_takes_its_full_time() {
        let mut m = Motion::default();
        let start = Instant::now();
        at(&mut m, start, false);
        let c = m.change("fill", 1., Some(0.), Duration::ZERO).unwrap();
        let half = c.at(start + EASE / 2);
        assert!((half - super::ease_out_cubic(0.5)).abs() < 1e-6, "{half}");
        assert!(c.at(start + EASE * 9 / 10) < 1.);
        assert_eq!(c.at(start + EASE), 1.);
    }

    #[test]
    fn today_and_30_days_keep_the_step_and_only_all_is_squeezed() {
        assert_eq!(super::rise_delay(1, 7), STAGGER);
        assert_eq!(super::rise_delay(1, 24), STAGGER);
        assert_eq!(super::rise_delay(1, 30), STAGGER);
        assert!(super::rise_delay(1, 400) < STAGGER);
        assert!(super::rise_delay(399, 400) <= Duration::from_millis(900));
        assert!(super::rise_delay(1, 400) < super::rise_delay(2, 400));
    }

    #[test]
    fn days_added_by_a_scan_dont_restart_the_rise() {
        let mut m = Motion::default();
        let start = Instant::now();
        at(&mut m, start, false);
        for i in 0..7 {
            m.rise(i, 7, 1, gpui_kit::div(), 100.);
        }
        at(&mut m, start + Duration::from_millis(100), false);
        for i in 0..8 {
            m.rise(i, 8, 1, gpui_kit::div(), 100.);
        }
        assert_eq!(m.eases["usage-day-0-bar"].at, start);
        assert_eq!(m.eases["usage-day-7-bar"].delay, Duration::ZERO);
        let first = m.eases["usage-day-0-bar"].generation;
        at(&mut m, start + Duration::from_millis(200), false);
        m.rise(0, 30, 2, gpui_kit::div(), 100.);
        let second = m.eases["usage-day-0-bar"].generation;
        assert_ne!(second, first, "a new rise needs an animation id of its own");
        assert_eq!(
            m.eases["usage-day-0-bar"].at,
            start + Duration::from_millis(200)
        );
        at(&mut m, start + Duration::from_millis(250), false);
        m.rise(0, 7, 3, gpui_kit::div(), 100.);
        let third = m.eases["usage-day-0-bar"].generation;
        assert!(third != first && third != second);
    }

    #[test]
    fn the_first_roll_after_reduce_motion_starts_from_the_last_value() {
        use crate::ui::common::test_motion::ROLLS;
        let mut m = Motion::default();
        at(&mut m, Instant::now(), true);
        let _ = m.roll("n", "$1".into());
        let _ = m.roll("n", "$2".into());
        at(&mut m, Instant::now(), false);
        ROLLS.with(|r| r.borrow_mut().clear());
        let _ = m.roll("n", "$3".into());
        let from = ROLLS.with(|r| r.borrow().last().map(|(_, from, _)| from.clone()));
        assert_eq!(from.as_deref(), Some("$2"));
    }

    #[test]
    fn reduced_motion_never_eases() {
        let mut m = Motion::default();
        at(&mut m, Instant::now(), true);
        assert!(m.change("fill", 0.4, Some(0.), Duration::ZERO).is_none());
        assert!(m.change("fill", 0.8, Some(0.), Duration::ZERO).is_none());
    }

    #[test]
    fn later_columns_wait_their_turn() {
        let at = Duration::from_millis(60);
        let col = |i: u32| progress(at, STAGGER * i);
        assert!(col(0) > col(2), "{} vs {}", col(0), col(2));
        assert_eq!(col(2), 0.);
        assert_eq!(col(5), 0.);
        let end = EASE + STAGGER * 5;
        assert_eq!(progress(end, STAGGER * 5), 1.);
        assert_eq!(progress(end, Duration::ZERO), 1.);
    }
}
