//! Small one-shot animations shared by the library screens. GPUI draws their end at once under
//! Reduce Motion.

use std::f32::consts::PI;
use std::time::Duration;

use gpui_kit::*;

pub fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

pub const SHAKE: Duration = Duration::from_millis(240);

#[cfg(test)]
fn record(key: &str, t: f32) {
    super::common::test_motion::PHASES.with(|p| p.borrow_mut().insert(key.to_string(), t));
}

#[cfg(not(test))]
fn record(_: &str, _: f32) {}

#[cfg(test)]
fn record_slide(key: &str, from: f32, to: f32) {
    super::common::test_motion::SLIDES.with(|s| s.borrow_mut().insert(key.to_string(), (from, to)));
}

#[cfg(not(test))]
fn record_slide(_: &str, _: f32, _: f32) {}

/// Fades `el` in while it rises `dy` px into place, without moving anything around it. `run`
/// names one play: a new value plays it again. `key` names its phase in tests.
pub fn fade_slide<E: Styled + IntoElement + 'static>(
    run: impl Into<ElementId>,
    key: impl Into<SharedString>,
    el: E,
    dy: f32,
    dur: Duration,
) -> AnimationElement<E> {
    let key = key.into();
    el.with_animation(
        run,
        Animation::new(dur).with_easing(ease_out_cubic),
        move |el, t| {
            record(&key, t);
            el.opacity(t).relative().top(px(dy * (1. - t)))
        },
    )
}

/// Moves `el` from `from` to `to` px down from its place.
pub fn slide_between<E: Styled + IntoElement + 'static>(
    run: impl Into<ElementId>,
    key: impl Into<SharedString>,
    el: E,
    from: f32,
    to: f32,
    dur: Duration,
) -> AnimationElement<E> {
    let key = key.into();
    record_slide(&key, from, to);
    el.with_animation(
        run,
        Animation::new(dur).with_easing(ease_out_cubic),
        move |el, t| {
            record(&key, t);
            el.top(px(from + (to - from) * t))
        },
    )
}

/// One horizontal shake: ±4 px over three half-cycles.
pub fn shake_offset(t: f32) -> f32 {
    4. * (3. * PI * t).sin()
}

pub fn shake<E: Styled + IntoElement + 'static>(
    run: impl Into<ElementId>,
    key: impl Into<SharedString>,
    el: E,
) -> AnimationElement<E> {
    let key = key.into();
    el.with_animation(run, Animation::new(SHAKE), move |el, t| {
        record(&key, t);
        el.relative().left(px(shake_offset(t)))
    })
}

/// When item `i` of a staggered group starts; items past `cap` start with it.
pub fn stagger(i: usize, step: Duration, cap: usize) -> Duration {
    step * i.min(cap) as u32
}

/// Runs `f` with an eased 0 to 1 that starts `delay` after the element first shows.
pub fn after<E: Styled + IntoElement + 'static>(
    run: impl Into<ElementId>,
    key: impl Into<SharedString>,
    el: E,
    delay: Duration,
    dur: Duration,
    f: impl Fn(E, f32) -> E + 'static,
) -> AnimationElement<E> {
    let key = key.into();
    let total = delay + dur;
    let lead = delay.as_secs_f32() / total.as_secs_f32();
    el.with_animation(run, Animation::new(total), move |el, t| {
        let local = ease_out_cubic(((t - lead) / (1. - lead)).clamp(0., 1.));
        record(&key, local);
        f(el, local)
    })
}

#[cfg(test)]
mod tests {
    use super::{ease_out_cubic, shake_offset, stagger};
    use std::time::Duration;

    #[test]
    fn easing_ends_at_one() {
        assert_eq!(ease_out_cubic(0.), 0.);
        assert_eq!(ease_out_cubic(1.), 1.);
        assert!(ease_out_cubic(0.5) > 0.5);
        assert!(shake_offset(0.).abs() < 1e-4);
        assert!(shake_offset(1.).abs() < 1e-3);
        let step = Duration::from_millis(30);
        assert_eq!(stagger(2, step, 12), Duration::from_millis(60));
        assert_eq!(stagger(20, step, 12), Duration::from_millis(360));
    }
}
