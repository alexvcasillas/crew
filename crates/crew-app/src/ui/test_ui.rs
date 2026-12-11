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
