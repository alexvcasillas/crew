//! Small one-shot animations shared by the library screens. GPUI draws their end at once under
//! Reduce Motion.

use std::time::Duration;

use gpui_kit::*;

pub fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

#[cfg(test)]
fn record(key: &str, t: f32) {
    super::common::test_motion::PHASES.with(|p| p.borrow_mut().insert(key.to_string(), t));
}

#[cfg(not(test))]
fn record(_: &str, _: f32) {}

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
    el.with_animation(
        run,
        Animation::new(dur).with_easing(ease_out_cubic),
        move |el, t| {
            record(&key, t);
            el.top(px(from + (to - from) * t))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::ease_out_cubic;

    #[test]
    fn easing_ends_at_one() {
        assert_eq!(ease_out_cubic(0.), 0.);
        assert_eq!(ease_out_cubic(1.), 1.);
        assert!(ease_out_cubic(0.5) > 0.5);
    }
}
