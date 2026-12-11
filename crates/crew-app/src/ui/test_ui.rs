//! Helpers for the window tests: open the app on a Crew home and drive it
//! in real time, since crewd and the client run on threads of their own.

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

/// A window as `app::run` opens it, pointed at `home`. The client's
/// thread wakes the test executor, so parking is allowed.
pub fn open(cx: &mut TestAppContext, home: &Path) -> (AnyWindowHandle, Entity<Workspace>) {
    open_sized(cx, home, 1440.)
}

/// Like [`open`], `width` px wide.
pub fn open_sized(
    cx: &mut TestAppContext,
    home: &Path,
    width: f32,
) -> (AnyWindowHandle, Entity<Workspace>) {
    open_sized_tall(cx, home, width, 900.)
}

/// Like [`open`], tall enough that long forms need no scrolling.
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
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Workspace::new(conn, window, cx))
        })
        .unwrap()
    });
    cx.run_until_parked();
    OPENED.with(|o| o.borrow_mut().push((window, ws.clone())));
    (window, ws)
}

thread_local! {
    /// The workspace of each window this test opened.
    static OPENED: std::cell::RefCell<Vec<(AnyWindowHandle, Entity<Workspace>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The workspace `window` shows.
fn workspace_of(window: AnyWindowHandle) -> Entity<Workspace> {
    OPENED.with(|o| {
        o.borrow()
            .iter()
            .find(|(w, _)| *w == window)
            .map(|(_, ws)| ws.clone())
            .expect("a window opened with test_ui::open")
    })
}

/// Runs the app until `done` holds, in real time. Panics after [`WAIT`].
pub fn wait_until(
    cx: &mut TestAppContext,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let started = Instant::now();
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(started.elapsed() < WAIT, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until the open agent form is saved with nothing pending. The
/// form shows no status for this, so tests read it.
pub fn wait_saved(cx: &mut TestAppContext, ws: &Entity<Workspace>) {
    wait_until(cx, "the agent saved", |cx| saved(cx, ws));
}

/// Whether the open agent form is saved with nothing pending.
pub fn saved(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> bool {
    ws.read_with(cx, |ws, _| {
        ws.settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .is_some_and(|f| f.saved && !f.saving && f.error.is_none())
    })
}

/// Waits until the element labelled `id` stops moving. Animations run
/// on the real clock, so a click sent while one plays can come up
/// somewhere else than it went down.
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

/// Whether an element with the accessible label `label` is on screen.
pub fn shows(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find_by_label(label).is_some()
    })
    .unwrap()
}

/// Whether an element with the accessible label `label` is inside the
/// element `scope`.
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

/// The accessible label of the element `id`, if it is on screen.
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

/// The accessible description of the element `id`, if it is on screen.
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

/// Where the element `id` is drawn, if it is on screen.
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

/// Moves the pointer over an element, as a hand would before clicking
/// what only shows on hover.
pub fn hover(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.hover(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Clicks each element in turn, redrawing between clicks but taking in
/// nothing from crewd, as a quick hand would before any answer is back.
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

/// Types `text` into whatever has focus.
pub fn type_text(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    cx.update_window(window, |_, window, cx| window.input(text, cx))
        .unwrap();
    cx.run_until_parked();
}

/// Presses each space-separated key, such as `"down enter"`.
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

/// Opens `channel` as a person would: its project's card, then the
/// channel in the overview.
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
