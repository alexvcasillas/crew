use std::collections::HashMap;
use std::f32::consts::TAU;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crew_core::agent::{AgentSpec, Runtime};
use crew_core::store::{PrState, ThreadPr};
use gpui_kit::component::{Icon, IconName, IconNamed as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::overlay::{Plays, moving};
use crate::model::ThreadStatus;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

/// How far a link's focus ring reaches past it. A clipping parent leaves this much room.
pub const RING: f32 = 2.;

/// Text that opens something. Tab reaches it; Enter and Space press it.
/// The caller sets its hover, which can only be set once.
pub fn link(id: impl Into<ElementId>) -> base::Button {
    base::Button::new(id)
        .role(Role::Link)
        .justify_start()
        .min_w_0()
        .line_height(scale::relative_line())
        .rounded(ui_px(3.))
        .cursor_pointer()
        .focus_visible(|s| {
            s.shadow(vec![BoxShadow {
                color: color("accent-blue"),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: ui_px(RING),
                inset: false,
            }])
        })
}

/// Unix ms, like crewd's timestamps.
pub fn now_ms() -> i64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    #[cfg(test)]
    let now = now + test_motion::CLOCK_SHIFT.get();
    now
}

/// A shift of the app's clock, and each animation's last phase, for tests.
#[cfg(test)]
pub(crate) mod test_motion {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::time::Duration;

    use gpui_kit::ElementId;

    thread_local! {
        pub(crate) static CLOCK_SHIFT: Cell<i64> = const { Cell::new(0) };
        pub(crate) static PHASES: RefCell<HashMap<String, f32>> = RefCell::new(HashMap::new());
        /// How often each workspace was rendered, not only told to.
        pub(crate) static RENDERS: RefCell<HashMap<gpui_kit::EntityId, usize>> = RefCell::default();
        /// Whether each animation was last drawn above the window and not in its place.
        pub(crate) static LIFTED: RefCell<HashMap<String, bool>> = RefCell::default();
        static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
        pub(crate) static ROLLS: RefCell<Vec<(String, String, String)>> = const { RefCell::new(Vec::new()) };
        /// Each rolling slot drawn: its bounds, what it clips to, and the
        /// band from the digits' cap height down to their baseline.
        pub(crate) static CLIPS: RefCell<Vec<Clip>> = const { RefCell::new(Vec::new()) };
    }

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct Clip {
        pub bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
        pub clip: gpui_kit::Bounds<gpui_kit::Pixels>,
        pub digits: gpui_kit::Bounds<gpui_kit::Pixels>,
    }

    #[derive(Default)]
    struct Held {
        now: Duration,
        /// `None` for a run that had finished before it was first seen.
        starts: HashMap<ElementId, Option<Duration>>,
    }

    /// From here on, animations started with `motion::play` move only by `advance`.
    pub(crate) fn hold() {
        HELD.with(|h| *h.borrow_mut() = Some(Held::default()));
    }

    /// False when the clock isn't held.
    pub(crate) fn advance(by: Duration) -> bool {
        HELD.with(|h| h.borrow_mut().as_mut().map(|h| h.now += by).is_some())
    }

    /// How far `run` is, 0 to 1, from the first frame that drew it. `t` is GPUI's own progress:
    /// a run first seen at 1 is over, and GPUI won't play it again.
    pub(crate) fn held_progress(run: &ElementId, dur: Duration, t: f32) -> Option<f32> {
        HELD.with(|h| {
            let mut h = h.borrow_mut();
            let h = h.as_mut()?;
            let start = *h
                .starts
                .entry(run.clone())
                .or_insert((t < 1.).then_some(h.now));
            Some(start.map_or(1., |start| {
                ((h.now - start).as_secs_f32() / dur.as_secs_f32()).min(1.)
            }))
        })
    }

    pub(super) fn record(id: &str, phase: f32) {
        PHASES.with(|p| p.borrow_mut().insert(id.to_string(), phase));
    }
}

pub fn runtime_chip(spec: &AgentSpec) -> String {
    match spec.runtime {
        Runtime::ClaudeCode => format!("claude · {}", short_model(&spec.model)),
        Runtime::Codex => format!("codex · {}", codex_short(&spec.model, None)),
        Runtime::Grok => format!("grok · {}", spec.model),
        Runtime::Gemini => format!("agy · {}", spec.model),
    }
}

/// The Claude mark, from lobe-icons (MIT, see THIRD_PARTY_NOTICES.md).
const CLAUDE_SVG: &[u8] = include_bytes!("../../assets/icons/claude.svg");
/// The OpenAI mark, from lobe-icons (MIT, see THIRD_PARTY_NOTICES.md).
const OPENAI_SVG: &[u8] = include_bytes!("../../assets/icons/openai.svg");
/// The Grok (xAI) mark, from lobe-icons (MIT, see THIRD_PARTY_NOTICES.md).
const GROK_SVG: &[u8] = include_bytes!("../../assets/icons/grok.svg");
/// The Gemini mark in its own colors, from lobe-icons (MIT, see THIRD_PARTY_NOTICES.md).
/// Drawn as an image, because an icon is tinted as a one-color mask.
const GEMINI_SVG: &[u8] = include_bytes!("../../assets/icons/gemini.svg");

fn gemini_image() -> std::sync::Arc<Image> {
    static IMAGE: std::sync::LazyLock<std::sync::Arc<Image>> = std::sync::LazyLock::new(|| {
        std::sync::Arc::new(Image::from_bytes(ImageFormat::Svg, GEMINI_SVG.to_vec()))
    });
    IMAGE.clone()
}

pub fn provider_icon(runtime: &Runtime, size: f32) -> AnyElement {
    let (id, label, mark) = match runtime {
        Runtime::ClaudeCode => (
            "provider-claude",
            "Claude mark",
            Some((CLAUDE_SVG, "brand-claude")),
        ),
        Runtime::Codex => (
            "provider-openai",
            "OpenAI mark",
            Some((OPENAI_SVG, "text-primary")),
        ),
        Runtime::Grok => (
            "provider-grok",
            "Grok mark",
            Some((GROK_SVG, "text-primary")),
        ),
        Runtime::Gemini => ("provider-gemini", "Gemini mark", None),
    };
    let child = match mark {
        Some((svg, token)) => Icon::default()
            .data(svg)
            .size(ui_px(size))
            .text_color(color(token))
            .into_any_element(),
        None => img(gemini_image()).size(ui_px(size)).into_any_element(),
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(ui_px(size))
        .aria_label(label)
        .child(child)
        .test_support()
        .into_any_element()
}

pub fn runtime_badge(spec: &AgentSpec) -> Div {
    runtime_badge_for(&spec.runtime, runtime_chip(spec))
}

/// A long model id, such as agy's, is cut to fit rather than spilling over its neighbors.
pub fn runtime_badge_for(runtime: &Runtime, text: String) -> Div {
    chip_frame()
        .flex_shrink(1.)
        .min_w_0()
        .max_w_full()
        .flex()
        .items_center()
        .gap(ui_px(4.))
        .child(provider_icon(runtime, 12.))
        .child(div().min_w_0().truncate().child(text))
}

const CODEX_FAMILIES: [&str; 4] = ["luna", "sol", "terra", "astra"];

/// `luna` for `gpt-6-luna`; an empty id is Codex's own default.
pub fn codex_short(id: &str, label: Option<&str>) -> String {
    if id.trim().is_empty() {
        return "default".into();
    }
    let family = |text: &str| {
        let last = text.rsplit([' ', '-']).next()?.to_lowercase();
        CODEX_FAMILIES.contains(&last.as_str()).then_some(last)
    };
    label
        .and_then(family)
        .or_else(|| family(id))
        .unwrap_or_else(|| id.to_string())
}

/// `claude-haiku-4-5` reads as `haiku`. Other names stay as they are.
pub fn short_model(model: &str) -> &str {
    let rest = model.strip_prefix("claude-").unwrap_or(model);
    match rest.split('-').next() {
        Some(family) if !family.is_empty() && family != rest => family,
        _ => rest,
    }
}

/// Tabs and CRs become spaces; control, bidi and zero-width characters are dropped, so they cannot hide or reorder what you read.
pub fn clean_line(text: &str) -> String {
    crew_core::text::clean_line(text)
}

pub fn clean_lines(text: &str) -> String {
    text.lines().map(clean_line).collect::<Vec<_>>().join("\n")
}

/// `4m 12s`, `12s` or `1h 3m`.
pub fn elapsed(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

/// How long ago `then` was at `now` (both Unix ms): `now`, `5m ago`,
/// `3h ago` or `2d ago`.
pub fn ago(then: i64, now: i64) -> String {
    super::counting::ages(then, now);
    let mins = (now - then).max(0) / 60_000;
    match mins {
        0 => "now".into(),
        m if m < 60 => format!("{m}m ago"),
        m if m < 24 * 60 => format!("{}h ago", m / 60),
        m => format!("{}d ago", m / (24 * 60)),
    }
}

/// `text` cut to `max` characters by dropping its start, for paths whose
/// end says the most: `…/crates/app`.
pub fn cut_start(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        return text.to_string();
    }
    let tail: String = text.chars().skip(n + 1 - max).collect();
    format!("…{tail}")
}

/// The local wall-clock time of `ms`, such as `10:05`.
pub fn clock(ms: i64) -> String {
    use chrono::{Local, TimeZone as _};
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(String::new, |t| t.format("%H:%M").to_string())
}

pub fn status_word(status: ThreadStatus) -> (&'static str, &'static str) {
    match status {
        ThreadStatus::Working => ("Working", "accent-blue"),
        ThreadStatus::NeedsYou => ("Needs you", "warning"),
        ThreadStatus::Idle => ("Idle", "text-tertiary"),
        ThreadStatus::Queued => ("Queued", "text-tertiary"),
    }
}

thread_local! {
    static LETTERS: std::cell::RefCell<std::collections::HashMap<String, String>> =
        std::cell::RefCell::default();
}

/// First letter, or the first two once an earlier name took it: Scout then Sentinel read `S` and `Se`.
pub fn monogram_letters(names: &[&str]) -> Vec<String> {
    let first = |name: &str| name.chars().next().map(|c| c.to_lowercase().to_string());
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut chars = name.chars();
            let one: String = chars
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_default();
            let clash = names[..i].iter().any(|n| first(n) == first(name));
            match chars.next() {
                Some(second) if clash => format!("{one}{}", second.to_lowercase()),
                _ => one,
            }
        })
        .collect()
}

pub fn set_agent_names(names: &[&str]) {
    let letters = monogram_letters(names);
    LETTERS.with(|l| {
        let mut l = l.borrow_mut();
        l.clear();
        l.extend(names.iter().map(|n| n.to_string()).zip(letters));
    });
}

pub fn monogram(name: &str, size: f32) -> Div {
    let letter: String = LETTERS
        .with(|l| l.borrow().get(name).cloned())
        .unwrap_or_else(|| {
            name.chars()
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_default()
        });
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(ui_px(size))
        .rounded(ui_px(6.))
        .bg(color("surface-300"))
        .border_1()
        .border_color(color("border-200"))
        .text_size(scale::text((size * 0.45).round().max(10.)))
        .font_weight(weight(FontWeight::SEMIBOLD))
        .text_color(color("text-primary"))
        .child(letter)
}

pub fn chip(text: impl IntoElement) -> Div {
    chip_frame().child(text)
}

/// "#42 → development".
pub fn pr_label(pr: &ThreadPr) -> String {
    format!("#{} → {}", pr.number, pr.base)
}

pub fn pr_state_word(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open",
        PrState::Merged => "merged",
        PrState::Closed => "closed",
    }
}

pub fn pr_chip(id: SharedString, pr: &ThreadPr, cx: &App) -> impl IntoElement + use<> {
    let label = pr_label(pr);
    let token = match pr.state {
        PrState::Open => "success",
        PrState::Merged => "accent-purple",
        PrState::Closed => "text-tertiary",
    };
    let url = pr.url.clone();
    pr_ref_chip(
        chip_frame(),
        id,
        pr.number,
        format!("→ {}", pr.base),
        label.clone(),
        cx,
    )
    .cursor_pointer()
    .text_color(color(token))
    .hover(|chip| chip.bg(color("border-200")))
    .aria_label(label)
    .aria_description(pr_state_word(pr.state))
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        if url.starts_with("https://") {
            cx.open_url(&url);
        }
    })
    .test_support()
}

const PR_CHIP_MAX: f32 = 280.;
const PR_BRANCH_MIN: f32 = 48.;

/// `#57` stays whole and the chip gives way before its neighbours: the
/// branch is cut with an ellipsis, and wraps onto a hidden line when even
/// a few letters of it don't fit.
pub fn pr_ref_chip(
    frame: Div,
    id: SharedString,
    number: u64,
    branch: String,
    full: String,
    cx: &App,
) -> Stateful<Div> {
    let number = format!("#{number}");
    let mono = |text: &str| text_width(cx, font(code_family()), scale::mono(11.), text);
    // Both sides' padding, and a border if the frame has one.
    let edges = ui_px(6.) * 2. + px(2.);
    let gap = ui_px(4.);
    let branch_width = mono(&branch);
    let whole = mono(&number) + gap + branch_width + edges + px(1.);
    frame
        .id(id.clone())
        .flex()
        .flex_wrap()
        .flex_basis(whole.min(ui_px(PR_CHIP_MAX)))
        .flex_shrink(GIVES_WAY_FIRST)
        .min_w(mono(&number) + edges)
        .h(scale::mono(16.))
        .overflow_hidden()
        .gap_x(gap)
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
        })
        .child(
            div()
                .id(SharedString::from(format!("{id}-number")))
                .flex_none()
                .aria_label(number.clone())
                .child(number)
                .test_support(),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id}-branch")))
                .flex_grow(1.)
                .flex_basis(branch_width.min(ui_px(PR_BRANCH_MIN)))
                .min_w_0()
                .truncate()
                .child(branch)
                .test_support(),
        )
}

/// The width of `text`'s first line, rounded up.
pub fn text_width(cx: &App, face: Font, size: Pixels, text: &str) -> Pixels {
    let system = cx.text_system();
    let id = system.resolve_font(&face);
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter_map(|c| system.advance(id, size, c).ok())
        .fold(px(0.), |width, advance| width + advance.width)
        .ceil()
}

/// A flex shrink so much bigger than the rest's that the element shrinks
/// to its minimum before they shrink at all.
pub const GIVES_WAY_FIRST: f32 = 1_000_000.;

pub fn pr_chip_id(base: &str, pr: &ThreadPr) -> SharedString {
    match pr.repo.as_str() {
        "" => SharedString::from(base.to_string()),
        repo => SharedString::from(format!("{base}-{repo}")),
    }
}

fn chip_frame() -> Div {
    div()
        .flex_none()
        .px(ui_px(6.))
        .rounded(ui_px(4.))
        .bg(color("surface-300"))
        .font_family(code_family())
        .text_size(scale::mono(11.))
        .line_height(scale::mono(16.))
        .text_color(color("text-secondary"))
}

const TITLE_SWEEP: Duration = Duration::from_millis(1200);
const TITLE_FADE: Duration = Duration::from_millis(150);

/// While a title is generated the first line shows with a sweeping band (static under Reduce motion).
/// When a generated title just `replaced` the first line, the two cross-fade.
pub fn thread_title_text(
    id: impl Into<SharedString>,
    title: &str,
    generating: bool,
    replaced: Option<&str>,
) -> AnyElement {
    let id: SharedString = id.into();
    if generating {
        return gpui_kit::component::shimmer::ShimmerText::new(title.to_string())
            .id(SharedString::from(format!("{id}-shimmer")))
            .duration(TITLE_SWEEP)
            .highlight_color(color("title-band"))
            .min_w_0()
            .truncate()
            .into_any_element();
    }
    let text = div().min_w_0().truncate().child(title.to_string());
    let Some(first_line) = replaced else {
        return text.into_any_element();
    };
    let fade = |name: &str| ElementId::Name(format!("{id}-{name}-{title}").into());
    div()
        .relative()
        .min_w_0()
        .child(
            text.with_animation(fade("in"), Animation::new(TITLE_FADE), |el, t| {
                el.opacity(t)
            }),
        )
        .child(
            generating_title(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .min_w_0()
                    .truncate(),
            )
            .child(first_line.to_string())
            .with_animation(fade("out"), Animation::new(TITLE_FADE), |el, t| {
                el.opacity(1. - t)
            }),
        )
        .into_any_element()
}

pub fn generating_title<E: Styled>(el: E) -> E {
    el.font_weight(weight(FontWeight::MEDIUM))
        .text_color(color("text-tertiary"))
}

pub fn switch(on: bool) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .when(on, |t| t.justify_end())
        .w(ui_px(28.))
        .h(ui_px(16.))
        .p(ui_px(2.))
        .rounded_full()
        .bg(color(if on { "text-primary" } else { "border-200" }))
        .child(div().size(ui_px(12.)).rounded_full().bg(color(if on {
            "bg-100"
        } else {
            "text-tertiary"
        })))
}

pub fn job_clock(id: String) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .flex_none()
        .child(
            Icon::default()
                .data(super::scheduled_view::CLOCK_SVG)
                .size(ui_px(12.))
                .text_color(color("text-tertiary")),
        )
        .test_support()
}

pub fn dot(token: &str) -> Div {
    div()
        .flex_none()
        .size(ui_px(6.))
        .rounded_full()
        .bg(color(token))
}

const SPIN: Duration = Duration::from_millis(800);
const ROLL: Duration = Duration::from_millis(220);
const PULSE: Duration = Duration::from_millis(1600);

/// `id` keeps its turn going across redraws.
pub fn spinner(id: impl Into<ElementId>, size: f32, token: &str) -> impl IntoElement {
    let id = id.into();
    #[cfg(test)]
    let key = id.to_string();
    let color = color(token);
    div().relative().flex_none().size(ui_px(size)).child(moving(
        id,
        Plays::Forever(SPIN),
        move |bounds, turn, _, window, cx| {
            #[cfg(test)]
            test_motion::record(&key, turn);
            let scale = window.scale_factor();
            let turned = TransformationMatrix::unit()
                .translate(bounds.center().scale(scale))
                .rotate(percentage(turn).into())
                .translate(bounds.center().scale(-scale));
            let path = IconName::LoaderCircle.path();
            let _ = window.paint_svg(bounds, path, None, turned, color, cx);
        },
    ))
}

pub fn skeleton(id: impl Into<SharedString>, w: impl Into<Length>, h: Pixels) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex_none()
        .w(w.into())
        .h(h)
        .rounded(ui_px(4.))
        .bg(color("surface-200"))
        .aria_label("Loading")
}

/// The live avatar ring's opacity at `phase` (0 to 1) of a pulse: 1.0 at
/// the ends, 0.4 halfway.
pub fn pulse_opacity(phase: f32) -> f32 {
    0.7 + 0.3 * (phase * TAU).cos()
}

/// Fills its positioned parent with the quad `shape` makes of its bounds, pulsing.
pub fn pulsing(
    id: impl Into<ElementId>,
    shape: impl Fn(Bounds<Pixels>, f32) -> PaintQuad + 'static,
) -> impl IntoElement {
    let id = id.into();
    #[cfg(test)]
    let key = id.to_string();
    moving(
        id,
        Plays::Forever(PULSE),
        move |bounds, phase, _, window, _| {
            #[cfg(test)]
            test_motion::record(&key, phase);
            window.paint_quad(shape(bounds, pulse_opacity(phase)));
        },
    )
}

/// When the length changed, as from `59s` to `1m 0s`, every position did.
pub fn changed_positions(prev: &str, cur: &str) -> Vec<usize> {
    let (a, b): (Vec<char>, Vec<char>) = (prev.chars().collect(), cur.chars().collect());
    if a.len() != b.len() {
        return (0..b.len()).collect();
    }
    (0..b.len()).filter(|&i| a[i] != b[i]).collect()
}

/// What each rolling number showed before, shows now, and when it changed.
#[derive(Default)]
pub struct RollMemory(HashMap<SharedString, (String, String, i64)>);

impl RollMemory {
    /// The value `id` rolls from to show `cur` at `now` (Unix ms). Once a
    /// roll has had its time it is `cur`: gpui forgets a roll's progress
    /// when its element is not drawn, so it would play again.
    pub fn from(&mut self, id: &SharedString, cur: &str, now: i64) -> String {
        let (prev, shown, at) = self
            .0
            .entry(id.clone())
            .or_insert_with(|| (cur.to_string(), cur.to_string(), now));
        if shown != cur {
            *prev = std::mem::replace(shown, cur.to_string());
            *at = now;
        } else if now - *at > ROLL.as_millis() as i64 {
            prev.clone_from(shown);
        }
        prev.clone()
    }
}

/// Text whose changed characters roll up from `prev` to `cur`. It takes
/// the line height of the text around it, so it sits on the same baseline.
pub fn rolling_text(id: impl Into<ElementId>, prev: &str, cur: &str) -> Stateful<Div> {
    let id = id.into();
    #[cfg(test)]
    if prev != cur {
        test_motion::ROLLS.with(|r| {
            r.borrow_mut()
                .push((id.to_string(), prev.to_string(), cur.to_string()))
        });
    }
    let row = div().id(id).flex().flex_none();
    if prev.chars().count() != cur.chars().count() {
        return row.child(rolling_slot(0, prev.to_string(), cur.to_string(), cur));
    }
    let changed = changed_positions(prev, cur);
    let prev: Vec<char> = prev.chars().collect();
    row.children(cur.chars().enumerate().map(|(i, c)| {
        if changed.contains(&i) {
            rolling_slot(i, prev[i].to_string(), c.to_string(), cur).into_any_element()
        } else {
            div()
                .flex_none()
                .whitespace_nowrap()
                .child(c.to_string())
                .into_any_element()
        }
    }))
}

/// Two hidden copies lay the slot out like text, `from` with no height so
/// `to` sets the line and the baseline, as wide as the wider of the two.
/// The roll is painted over them, clipped to the digits themselves, so it
/// never shows in the line's space above or below them.
/// Named after the whole text `cur` so each change starts a fresh roll.
fn rolling_slot(ix: usize, from: String, to: String, cur: &str) -> impl IntoElement {
    let shown = (
        SharedString::from(from.clone()),
        SharedString::from(to.clone()),
    );
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .child(
            div()
                .id(("roll-from", ix))
                .h(px(0.))
                .opacity(0.)
                .whitespace_nowrap()
                .child(from)
                .test_support(),
        )
        .child(div().opacity(0.).whitespace_nowrap().child(to))
        .child(moving(
            SharedString::from(format!("roll-{ix}-{cur}")),
            Plays::Once(ROLL),
            move |bounds, t, text, window, cx| {
                let (from, to) = &shown;
                paint_roll(bounds, from, to, ease_out_cubic(t), text, window, cx);
            },
        ))
}

/// How far the clip reaches past the digits, for their antialiased edges.
const DIGIT_EDGE: f32 = 1.;

/// Paints `from` leaving upwards and `to` arriving from below, clipped to
/// the band the digits fill: from cap height down to the baseline, which
/// sits where gpui puts any line's, centring its ascent and descent.
fn paint_roll(
    bounds: Bounds<Pixels>,
    from: &SharedString,
    to: &SharedString,
    t: f32,
    style: &TextStyle,
    window: &mut Window,
    cx: &mut App,
) {
    let size = style.font_size.to_pixels(window.rem_size());
    let shape = |text: &SharedString, window: &mut Window| {
        window
            .text_system()
            .shape_line(text.clone(), size, &[style.to_run(text.len())], None)
    };
    let (from, to) = (shape(from, window), shape(to, window));
    let line = bounds.size.height;
    let baseline = bounds.top() + (line - to.ascent - to.descent) / 2. + to.ascent;
    let text = window.text_system();
    let cap = text.cap_height(text.resolve_font(&style.font()), size);
    let digits = Bounds::from_corners(
        point(bounds.left(), baseline - cap),
        point(bounds.right(), baseline),
    );
    let clip = Bounds::from_corners(
        point(
            bounds.left(),
            (digits.top() - px(DIGIT_EDGE)).max(bounds.top()),
        ),
        point(
            bounds.right(),
            (digits.bottom() + px(DIGIT_EDGE)).min(bounds.bottom()),
        ),
    );
    #[cfg(test)]
    test_motion::CLIPS.with(|c| {
        c.borrow_mut().push(test_motion::Clip {
            bounds,
            clip,
            digits,
        })
    });
    let travel = clip.size.height;
    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
        for (shaped, dy) in [(&from, -travel * t), (&to, travel * (1. - t))] {
            let at = point(bounds.left(), bounds.top() + dy);
            let _ = shaped.paint(at, line, TextAlign::Left, None, window, cx);
        }
    });
}

fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_roll_plays_once() {
        let mut memory = super::RollMemory::default();
        let id = "count".into();
        assert_eq!(memory.from(&id, "1", 0), "1");
        assert_eq!(memory.from(&id, "2", 1_000), "1");
        assert_eq!(memory.from(&id, "2", 1_100), "1", "still rolling");
        assert_eq!(memory.from(&id, "2", 5_000), "2", "settled");
    }

    use super::{
        ago, changed_positions, codex_short, cut_start, elapsed, monogram_letters, pulse_opacity,
        runtime_chip, short_model,
    };
    use crate::ui::settings::agents::blank_spec;
    use crew_core::agent::{AgentSpec, Runtime};

    #[test]
    fn every_runtime_has_its_vendors_mark() {
        for svg in [super::GROK_SVG, super::OPENAI_SVG] {
            let text = std::str::from_utf8(svg).unwrap();
            assert!(
                text.starts_with("<svg fill=\"currentColor\""),
                "follows the theme"
            );
            assert!(text.contains("<path d="));
        }
        assert!(!super::CLAUDE_SVG.is_empty());
        let gemini = std::str::from_utf8(super::GEMINI_SVG).unwrap();
        assert!(gemini.contains("#3186FF") && gemini.contains("linearGradient"));
        assert!(!gemini.contains("currentColor"), "keeps its own colors");
    }

    #[test]
    fn pr_label_names_number_and_base() {
        use crew_core::store::{PrState, ThreadPr};
        let pr = ThreadPr {
            thread: crew_core::ids::ThreadId::new(),
            repo: String::new(),
            branch: "crew/fix".into(),
            number: 42,
            url: String::new(),
            state: PrState::Open,
            base: "development".into(),
            title: String::new(),
            head_sha: String::new(),
            seen_open: true,
            cleanup: None,
            checked_at: 0,
            watch: Default::default(),
        };
        assert_eq!(super::pr_label(&pr), "#42 → development");
        assert_eq!(super::pr_state_word(PrState::Open), "open");
        assert_eq!(super::pr_state_word(PrState::Merged), "merged");
        assert_eq!(super::pr_state_word(PrState::Closed), "closed");
    }

    #[test]
    fn monograms_take_two_letters_once_an_initial_is_taken() {
        assert_eq!(
            monogram_letters(&["Forge", "Scout", "Triage", "Sentinel", "sage", "X"]),
            ["F", "S", "T", "Se", "Sa", "X"]
        );
    }

    #[test]
    fn model_names_read_short() {
        assert_eq!(short_model("claude-haiku-4-5"), "haiku");
        assert_eq!(short_model("claude-opus-4-1"), "opus");
        assert_eq!(short_model("sonnet"), "sonnet");
        assert_eq!(short_model("claude-sonnet"), "sonnet");
    }

    #[test]
    fn codex_models_read_as_their_family() {
        assert_eq!(codex_short("gpt-6-luna", Some("GPT-6-Luna")), "luna");
        assert_eq!(codex_short("gpt-6.1-terra", Some("GPT-6.1 Terra")), "terra");
        assert_eq!(codex_short("gpt-6.1-sol", None), "sol");
        assert_eq!(codex_short("gpt-a", Some("GPT A")), "gpt-a");
        assert_eq!(codex_short("", None), "default");
        let codex = AgentSpec {
            runtime: Runtime::Codex,
            model: "gpt-6-luna".into(),
            ..blank_spec()
        };
        assert_eq!(runtime_chip(&codex), "codex · luna");
        let claude = AgentSpec {
            model: "claude-opus-4-1".into(),
            ..blank_spec()
        };
        assert_eq!(runtime_chip(&claude), "claude · opus");
    }

    #[test]
    fn ago_reads_in_the_largest_unit() {
        let min = 60_000;
        assert_eq!(ago(1000, 30_000), "now");
        assert_eq!(ago(0, 5 * min), "5m ago");
        assert_eq!(ago(0, 3 * 60 * min + 5), "3h ago");
        assert_eq!(ago(0, 49 * 60 * min), "2d ago");
        assert_eq!(ago(10, 0), "now", "a clock ahead");
    }

    #[test]
    fn cut_start_keeps_the_end() {
        assert_eq!(cut_start("/work/demo", 20), "/work/demo");
        assert_eq!(cut_start("/work/demo/crates/app", 10), "…rates/app");
        assert_eq!(cut_start("/work/demo/crates/app", 10).chars().count(), 10);
    }

    #[test]
    fn elapsed_reads_like_a_stopwatch() {
        assert_eq!(elapsed(12_400), "12s");
        assert_eq!(elapsed(252_000), "4m 12s");
        assert_eq!(elapsed(3_780_000), "1h 3m");
        assert_eq!(elapsed(-5), "0s");
    }

    #[test]
    fn only_changed_characters_roll() {
        assert_eq!(changed_positions("22s", "23s"), [1]);
        assert_eq!(changed_positions("29s", "30s"), [0, 1]);
        assert_eq!(changed_positions("4m 12s", "4m 13s"), [4]);
        assert_eq!(changed_positions("4m 59s", "5m 0s"), [0, 1, 2, 3, 4]);
        assert_eq!(changed_positions("23s", "23s"), Vec::<usize>::new());
        assert_eq!(changed_positions("59s", "1m 0s"), [0, 1, 2, 3, 4], "longer");
        assert_eq!(changed_positions("1m 0s", "9s"), [0, 1], "shorter");
        assert_eq!(changed_positions("", "0s"), [0, 1]);
        assert_eq!(
            changed_positions(&elapsed(9_000), &elapsed(10_000)),
            [0, 1, 2]
        );
    }

    #[test]
    fn the_ring_pulses_between_full_and_forty_percent() {
        assert!((pulse_opacity(0.) - 1.).abs() < 1e-6);
        assert!((pulse_opacity(0.5) - 0.4).abs() < 1e-6);
        assert!((pulse_opacity(1.) - 1.).abs() < 1e-6);
        assert!((pulse_opacity(0.25) - 0.7).abs() < 1e-6);
    }
}

pub fn with_font_probe<E: ParentElement>(el: E, key: impl FnOnce() -> String) -> E {
    #[cfg(test)]
    {
        let key = key();
        let mut el = el;
        el.extend([canvas(
            move |_, window, _| font_probe::record(key, window),
            |_, _, _, _| {},
        )
        .absolute()
        .into_any_element()]);
        el
    }
    #[cfg(not(test))]
    {
        let _ = key;
        el
    }
}

#[cfg(test)]
pub mod font_probe {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use gpui_kit::{FontWeight, Pixels, Window};

    thread_local! {
        static DRAWN: RefCell<HashMap<String, (Pixels, FontWeight)>> = RefCell::new(HashMap::new());
    }

    pub(super) fn record(key: String, window: &Window) {
        let style = window.text_style();
        let size = style.font_size.to_pixels(window.rem_size());
        DRAWN.with(|s| s.borrow_mut().insert(key, (size, style.font_weight)));
    }

    pub fn size_of(key: &str) -> Option<Pixels> {
        DRAWN.with(|s| s.borrow().get(key).map(|d| d.0))
    }

    pub fn weight_of(key: &str) -> Option<FontWeight> {
        DRAWN.with(|s| s.borrow().get(key).map(|d| d.1))
    }
}

/// `el.bg(fill)`; tests read the fill back by `key`, as a window snapshot carries no paint.
pub fn with_fill<E: Styled>(el: E, fill: Hsla, key: impl FnOnce() -> String) -> E {
    #[cfg(test)]
    fill_probe::record(key(), fill);
    #[cfg(not(test))]
    let _ = key;
    el.bg(fill)
}

#[cfg(test)]
pub mod fill_probe {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use gpui_kit::Hsla;

    thread_local! {
        static FILLED: RefCell<HashMap<String, Hsla>> = RefCell::new(HashMap::new());
    }

    pub(super) fn record(key: String, fill: Hsla) {
        FILLED.with(|f| f.borrow_mut().insert(key, fill));
    }

    pub fn fill_of(key: &str) -> Option<Hsla> {
        FILLED.with(|f| f.borrow().get(key).copied())
    }
}
