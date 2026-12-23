use std::path::Path;
use std::time::{Duration, Instant};

use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ElementId, Entity, Pixels, Point, TestAppContext,
    WindowBounds, WindowOptions, px, size,
};

use crew_core::ids::ChannelId;

use super::workspace::Workspace;
use crate::connection::ConnectionConfig;

/// Generous, for a loaded CI runner.
pub const WAIT: Duration = Duration::from_secs(20);

/// The client's thread wakes the test executor, so parking is allowed.
pub fn open(cx: &mut TestAppContext, home: &Path) -> (AnyWindowHandle, Entity<Workspace>) {
    open_sized(cx, home, 1440.)
}

pub fn open_sized(
    cx: &mut TestAppContext,
    home: &Path,
    width: f32,
) -> (AnyWindowHandle, Entity<Workspace>) {
    open_sized_tall(cx, home, width, 900.)
}

pub fn open_tall(cx: &mut TestAppContext, home: &Path) -> (AnyWindowHandle, Entity<Workspace>) {
    open_sized_tall(cx, home, 1440., 1800.)
}

pub fn open_sized_tall(
    cx: &mut TestAppContext,
    home: &Path,
    width: f32,
    height: f32,
) -> (AnyWindowHandle, Entity<Workspace>) {
    cx.executor().allow_parking();
    let conn = ConnectionConfig {
        crew_home: home.to_path_buf(),
    };
    let (window, ws) = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::app::init(home, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::default(),
                size: size(px(width), px(height)),
            })),
            ..Default::default()
        };
        let window = super::overlay::open_window(options, cx, |window, cx| {
            cx.new(|cx| Workspace::new(conn, window, cx))
        })
        .unwrap();
        super::notify::listen_to_notifications(&window.1, cx);
        window
    });
    cx.run_until_parked();
    OPENED.with(|o| o.borrow_mut().push((window, ws.clone())));
    (window, ws)
}

thread_local! {
    static OPENED: std::cell::RefCell<Vec<(AnyWindowHandle, Entity<Workspace>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn workspace_of(window: AnyWindowHandle) -> Entity<Workspace> {
    OPENED.with(|o| {
        o.borrow()
            .iter()
            .find(|(w, _)| *w == window)
            .map(|(_, ws)| ws.clone())
            .expect("a window opened with test_ui::open")
    })
}

pub fn wait_until(
    cx: &mut TestAppContext,
    what: &str,
    done: impl FnMut(&mut TestAppContext) -> bool,
) {
    wait_within(cx, what, WAIT, done);
}

/// For steps that run real processes, whose time grows with the machine's load.
pub fn wait_within(
    cx: &mut TestAppContext,
    what: &str,
    limit: Duration,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let started = Instant::now();
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(started.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn wait_saved(cx: &mut TestAppContext, ws: &Entity<Workspace>) {
    wait_until(cx, "the agent saved", |cx| saved(cx, ws));
}

pub fn saved(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> bool {
    ws.read_with(cx, |ws, _| {
        ws.settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .is_some_and(|f| f.saved && !f.saving && f.error.is_none())
    })
}

/// Animations run on the real clock, so a click sent while one plays can land elsewhere.
pub fn wait_to_settle(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    let mut last = None;
    wait_until(cx, id, |cx| {
        let now = bounds_of(cx, window, id.to_string());
        let settled = now.is_some() && now == last;
        last = now;
        settled
    });
}

pub fn wait_to_show(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) {
    wait_until(cx, label, |cx| shows(cx, window, label));
}

pub fn shows(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find_by_label(label).is_some()
    })
    .unwrap()
}

pub fn shows_within(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    scope: impl Into<ElementId>,
    label: &str,
) -> bool {
    let scope = scope.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        if window.try_find(scope.clone()).is_none() {
            return false;
        }
        window.within(scope).try_find_by_label(label).is_some()
    })
    .unwrap()
}

pub fn has(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) -> bool {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
    .unwrap()
}

pub fn label_of(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
) -> Option<String> {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .try_find(id)
            .and_then(|e| e.label().map(str::to_string))
    })
    .unwrap()
}

pub fn description_of(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
) -> Option<String> {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .try_find(id)
            .and_then(|e| e.description().map(str::to_string))
    })
    .unwrap()
}

pub fn bounds_of(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
) -> Option<Bounds<Pixels>> {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id).map(|e| e.bounds())
    })
    .unwrap()
}

pub fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

pub fn hover(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.hover(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Redraws between clicks but takes in nothing from crewd, as a quick hand would.
pub fn click_quickly(cx: &mut TestAppContext, window: AnyWindowHandle, ids: &[ElementId]) {
    cx.update_window(window, |_, window, cx| {
        for id in ids {
            window.render_frame(cx);
            window.click(id.clone(), cx);
        }
    })
    .unwrap();
    cx.run_until_parked();
}

pub fn type_text(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    cx.update_window(window, |_, window, cx| window.input(text, cx))
        .unwrap();
    cx.run_until_parked();
}

pub fn press(cx: &mut TestAppContext, window: AnyWindowHandle, keys: &str) {
    for key in keys.split_whitespace() {
        cx.update_window(window, |_, window, cx| window.press(key, cx))
            .unwrap();
        cx.run_until_parked();
    }
}

pub fn notifications(cx: &mut TestAppContext, window: AnyWindowHandle) -> usize {
    use gpui_kit::component::WindowExt as _;
    cx.update_window(window, |_, window, cx| window.notifications(cx).len())
        .unwrap()
}

pub fn open_channel(cx: &mut TestAppContext, window: AnyWindowHandle, channel: ChannelId) {
    let ws = workspace_of(window);
    let project_of = |cx: &mut TestAppContext| {
        ws.read_with(cx, |ws, _| ws.state().channel(channel).map(|c| c.project))
    };
    wait_until(cx, "the channel's project", |cx| {
        project_of(cx).is_some_and(|p| has(cx, window, format!("project-{p}")))
    });
    let project = project_of(cx).unwrap();
    click(cx, window, format!("project-{project}"));
    let row = format!("overview-channel-{channel}");
    wait_until(cx, "the channel in the overview", |cx| {
        has(cx, window, row.clone())
    });
    click(cx, window, row);
    wait_until(cx, "the channel view", |cx| has(cx, window, "channel-view"));
}

/// Whether animation `id` advances into the next frame, drawn as the
/// platform draws it rather than by a full refresh.
pub fn moves(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> bool {
    use super::common::test_motion::PHASES;
    let phase = || PHASES.with(|p| p.borrow_mut().remove(id));
    PHASES.with(|p| p.borrow_mut().clear());
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    let Some(before) = phase() else {
        return false;
    };
    std::thread::sleep(Duration::from_millis(150));
    cx.update_window(window, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let Some(after) = phase() else {
        return false;
    };
    (after - before).rem_euclid(1.) > 0.05
}

/// How often `ws` was rendered so far.
pub fn renders(ws: &Entity<Workspace>) -> usize {
    super::common::test_motion::RENDERS
        .with(|r| r.borrow().get(&ws.entity_id()).copied().unwrap_or(0))
}

/// What element `id` says in the window as it was last drawn, unlike [`label_of`], which draws
/// it first.
pub fn label_on_screen(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
) -> Option<String> {
    let id = id.into();
    cx.update_window(window, |_, window, _| {
        window
            .try_find(id)
            .and_then(|e| e.label().map(str::to_string))
    })
    .unwrap()
}

/// Moves the clock on until `id` on screen changes by itself, or `ms` have passed.
pub fn changes_within(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
    ms: i64,
) -> bool {
    use super::common::test_motion::CLOCK_SHIFT;
    let id = id.into();
    // A blinking caret draws the window too. Only an active window tells it that it lost focus.
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    label_of(cx, window, id.clone());
    cx.update_window(window, |_, window, cx| window.blur(cx))
        .unwrap();
    label_of(cx, window, id.clone());
    cx.run_until_parked();
    let before = label_on_screen(cx, window, id.clone());
    CLOCK_SHIFT.set(CLOCK_SHIFT.get() + ms);
    cx.executor()
        .advance_clock(Duration::from_millis(ms as u64));
    cx.run_until_parked();
    label_on_screen(cx, window, id) != before
}

/// How many times `ws` redraws while the clock moves `ms` on.
pub fn clock_moves_on(cx: &mut TestAppContext, ws: &Entity<Workspace>, ms: i64) -> usize {
    use super::common::test_motion::CLOCK_SHIFT;
    use std::cell::Cell;
    use std::rc::Rc;
    let redraws = Rc::new(Cell::new(0));
    let watch = {
        let redraws = redraws.clone();
        cx.update(|cx| cx.observe(ws, move |_, _| redraws.set(redraws.get() + 1)))
    };
    let shift = |ms| CLOCK_SHIFT.set(CLOCK_SHIFT.get() + ms);
    let last = ms.min(2_000);
    shift(ms - last);
    // Together with the timers' clock, or a redraw in between would put the next tick off.
    for _ in 0..last / 100 {
        shift(100);
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
    drop(watch);
    redraws.get()
}

/// What rolling counter `id` showed after the clock moves `ms` on: the
/// value it rolled from and the one it rolled to.
pub fn rolled_on(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: &str,
    ms: i64,
) -> Option<(String, String)> {
    use super::common::test_motion::{CLOCK_SHIFT, ROLLS};
    ROLLS.with(|r| r.borrow_mut().clear());
    CLOCK_SHIFT.set(CLOCK_SHIFT.get() + ms);
    cx.executor().advance_clock(Duration::from_millis(1100));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    ROLLS.with(|r| {
        r.borrow()
            .iter()
            .rev()
            .find(|(at, _, _)| at == id)
            .map(|(_, from, to)| (from.clone(), to.clone()))
    })
}

/// Asserts `roll` sits on the same line box as the words `beside` it:
/// the same top and the same height, so their text shares a baseline.
pub fn assert_level(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    roll: impl Into<ElementId>,
    beside: impl Into<ElementId>,
) {
    let (roll, beside) = (roll.into(), beside.into());
    let a = bounds_of(cx, window, roll.clone()).expect("the rolling text");
    let b = bounds_of(cx, window, beside.clone()).expect("the words beside it");
    let (top, height) = (
        (a.origin.y - b.origin.y).as_f32(),
        (a.size.height - b.size.height).as_f32(),
    );
    assert!(
        top.abs() < 0.5 && height.abs() < 0.5,
        "{roll} is {top}px lower and {height}px taller than {beside}: {a:?} vs {b:?}"
    );
}
