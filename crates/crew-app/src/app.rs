use std::path::Path;

use gpui_kit::*;

use crate::connection::ConnectionConfig;
use crate::fonts;
use crate::theme::scale;
use crate::ui::workspace::Workspace;

actions!(
    crew,
    [
        /// Quit Crew (⌘Q).
        Quit,
        /// Search threads, agents and files (⌘K).
        Search,
        /// Start a new thread in the current channel (⌘N).
        NewThread,
        /// Stop every run in every project (⇧⌘.).
        StopAll,
        /// Open settings (⌘,).
        OpenSettings,
        /// Show the threads (⌘1).
        ShowThreads,
        /// Show what is running now (⌘2), on the tab open last.
        ShowRunning,
        /// Show the Usage tab (⌘3).
        ShowUsage,
        /// Go from the open thread to its channel (⌘[).
        BackToChannel,
        /// Approve the newest request in the open thread (⌘↵).
        ApproveLatest,
        /// Open the open thread, else the selected card, in its own window (⌥⌘O).
        OpenInWindow,
        /// Close the window (⌘W).
        CloseWindow,
        /// Rename the selected thread card (⌘R).
        RenameThread,
        /// Archive the selected thread card (⌘⌫).
        ArchiveThread,
        /// Zoom the window in a step (⌘+).
        ZoomIn,
        /// Zoom the window out a step (⌘−).
        ZoomOut,
        /// Zoom the window back to 100% (⌘0).
        ResetZoom,
        /// Ask for a folder to add as a project. No shortcut; the palette
        /// runs it.
        AddProject,
        /// Show the scheduled jobs. No shortcut; the palette and the
        /// sidebar open it.
        ShowScheduled,
        /// Start a new scheduled job. No shortcut; the palette runs it.
        NewScheduledJob,
        /// Try the open project's PRs together in one test build. No
        /// shortcut; the palette runs it.
        TryPrsTogether,
        /// Speak into the message box while the keys are down (⌃V).
        Speak,
        /// Compact the shown agent's context in the open thread. No
        /// shortcut; the palette runs it.
        CompactContext,
        /// Give the shown agent a new session in the open thread. No
        /// shortcut; the palette runs it.
        StartFresh,
    ]
);

const TRAFFIC_LIGHTS_X: f32 = 16.;
const TRAFFIC_LIGHT_SIZE: f32 = 14.;

/// Centred in the title bar, which grows with text size and zoom; the lights don't scale.
pub fn traffic_lights() -> Point<Pixels> {
    let title = crate::ui::title_bar_height();
    point(px(TRAFFIC_LIGHTS_X), (title - px(TRAFFIC_LIGHT_SIZE)) / 2.)
}

pub const WINDOW_MIN_WIDTH: f32 = 960.;
pub const WINDOW_MIN_HEIGHT: f32 = 600.;

pub struct Shortcut {
    pub binding: KeyBinding,
    pub label: &'static str,
}

fn shortcut<A: Action>(keys: &'static str, action: A, label: &'static str) -> Shortcut {
    Shortcut {
        binding: KeyBinding::new(keys, action, None),
        label,
    }
}

/// Text fields keep their own meaning for these keys (⌘⌫ deletes to line start).
fn outside_text<A: Action>(keys: &'static str, action: A, label: &'static str) -> Shortcut {
    Shortcut {
        binding: KeyBinding::new(keys, action, Some("!Input")),
        label,
    }
}

pub fn bindings() -> Vec<Shortcut> {
    vec![
        shortcut("cmd-q", Quit, "Quit"),
        shortcut("cmd-k", Search, "Search"),
        shortcut("cmd-n", NewThread, "New thread"),
        shortcut("cmd-shift-.", StopAll, "Stop all runs"),
        shortcut("cmd-,", OpenSettings, "Settings"),
        shortcut("cmd-1", ShowThreads, "Threads"),
        shortcut("cmd-2", ShowRunning, "Running now"),
        shortcut("cmd-shift-r", ShowRunning, "Running now"),
        shortcut("cmd-3", ShowUsage, "Usage"),
        shortcut("cmd-[", BackToChannel, "Back to channel"),
        shortcut("cmd-enter", ApproveLatest, "Approve the newest request"),
        shortcut("alt-cmd-o", OpenInWindow, "Open in its own window"),
        shortcut("cmd-w", CloseWindow, "Close window"),
        outside_text("cmd-r", RenameThread, "Rename thread"),
        outside_text("cmd-backspace", ArchiveThread, "Archive thread"),
        outside_text("cmd-=", ZoomIn, "Bigger"),
        outside_text("cmd--", ZoomOut, "Smaller"),
        outside_text("cmd-0", ResetZoom, "Reset zoom"),
        shortcut("ctrl-v", Speak, "Speak"),
    ]
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Crew").items([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Quit Crew", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New thread", NewThread),
            MenuItem::action("Open in its own window", OpenInWindow),
        ]),
        Menu::new("View").items([
            MenuItem::action("Threads", ShowThreads),
            MenuItem::action("Running now", ShowRunning),
            MenuItem::action("Usage", ShowUsage),
            MenuItem::separator(),
            MenuItem::action("Search…", Search),
        ]),
        Menu::new("Runs").items([MenuItem::action("Stop all runs", StopAll)]),
    ]
}

/// Call after `gpui_kit::init`.
pub fn init(crew_home: &Path, cx: &mut App) {
    fonts::load(cx);
    scale::load(crew_home.to_path_buf(), cx);
    crate::theme::init(crew_home, cx);
    cx.bind_keys(bindings().into_iter().map(|s| s.binding));
    // ⌘+ too, which the shortcuts list shows as one row with ⌘=.
    cx.bind_keys([KeyBinding::new("cmd-+", ZoomIn, Some("!Input"))]);
    cx.bind_keys(crate::ui::composer::bindings());
    cx.bind_keys(crate::ui::dictate::bindings());
    cx.bind_keys(crate::ui::talk_bar::bindings());
    cx.bind_keys(crate::ui::context::bindings());
    cx.bind_keys(crate::ui::diff_view::bindings());
    cx.bind_keys(crate::ui::running_view::bindings());
    cx.bind_keys(crate::ui::settings::bindings());
    cx.bind_keys(crate::ui::palette::bindings());
    cx.bind_keys(crate::ui::sidebar::bindings());
    cx.set_menus(menus());
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &ZoomIn, cx| scale::step_zoom(1, cx));
    cx.on_action(|_: &ZoomOut, cx| scale::step_zoom(-1, cx));
    cx.on_action(|_: &ResetZoom, cx| scale::step_zoom(0, cx));
}

/// `CREW_REDUCE_MOTION=1` or `0`, which wins over the system setting.
pub fn reduce_motion_override(value: Option<&str>) -> Option<bool> {
    match value?.trim() {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// Follows the system's Reduce Motion, unless `CREW_REDUCE_MOTION` says.
pub fn follow_reduce_motion(cx: &mut App) {
    let env = std::env::var("CREW_REDUCE_MOTION").ok();
    match reduce_motion_override(env.as_deref()) {
        Some(reduce) => cx.set_reduce_motion(reduce),
        None => gpui_kit::base::apply_system_reduce_motion(cx),
    }
}

/// `CREW_APP_SIZE=960x600`, in debug builds only, for screenshots at other sizes.
fn dev_window_size() -> Option<(f32, f32)> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let value = std::env::var("CREW_APP_SIZE").ok()?;
    let (w, h) = value.split_once('x')?;
    Some((
        w.trim().parse::<f32>().ok()?.max(WINDOW_MIN_WIDTH),
        h.trim().parse::<f32>().ok()?.max(WINDOW_MIN_HEIGHT),
    ))
}

pub fn run() {
    let app = application().with_assets(gpui_kit::assets::Assets);
    app.run(move |cx| {
        let conn = ConnectionConfig::from_env();
        gpui_kit::init(cx);
        follow_reduce_motion(cx);
        init(&conn.crew_home, cx);
        let (width, height) = dev_window_size().unwrap_or((1440., 900.));
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Crew".into()),
                appears_transparent: true,
                traffic_light_position: Some(traffic_lights()),
            }),
            app_owns_titlebar_drag: true,
            window_min_size: Some(size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT))),
            ..Default::default()
        };
        let window = crate::ui::open_window(options, cx, |window, cx| {
            cx.new(|cx| Workspace::new(conn, window, cx))
        })
        .expect("failed to open the Crew window");
        crate::ui::listen_to_notifications(&window.1, cx);
        crate::ui::listen_to_dock(&window.1, cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::{bindings, reduce_motion_override};

    #[test]
    fn system_reduce_motion_reads_the_environment_override() {
        assert_eq!(reduce_motion_override(Some("1")), Some(true));
        assert_eq!(reduce_motion_override(Some("0")), Some(false));
        assert_eq!(reduce_motion_override(Some("")), None);
        assert_eq!(reduce_motion_override(None), None);
    }

    #[test]
    fn keymap_has_the_crew_shortcuts() {
        let keys: Vec<String> = bindings()
            .iter()
            .map(|s| {
                s.binding
                    .keystrokes()
                    .iter()
                    .map(|k| k.unparse(gpui_kit::OperatingSystem::Mac))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(
            keys,
            [
                "cmd-q",
                "cmd-k",
                "cmd-n",
                "cmd-shift-.",
                "cmd-,",
                "cmd-1",
                "cmd-2",
                "cmd-shift-r",
                "cmd-3",
                "cmd-[",
                "cmd-enter",
                "alt-cmd-o",
                "cmd-w",
                "cmd-r",
                "cmd-backspace",
                "cmd-=",
                "cmd--",
                "cmd-0",
                "ctrl-v",
            ]
        );
        let labels: Vec<&str> = bindings().iter().map(|s| s.label).collect();
        assert!(labels.contains(&"Stop all runs"), "{labels:?}");
    }
}
