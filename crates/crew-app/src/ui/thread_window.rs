//! A thread in a window of its own. It is a [`Workspace`] without a connection: the main window
//! owns that, and all of them share the one state.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use crew_core::ids::ThreadId;
use crew_proto::{RuntimeInfo, ServerMsg};
use gpui_kit::component::TitleBar;
use gpui_kit::*;

use super::title_bar::TITLE_BAR_HEIGHT;
use super::workspace::{StartupHooks, Workspace};
use crate::client::{ClientEvent, ClientHandle};
use crate::model::State;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

const WIDTH: f32 = 760.;
const HEIGHT: f32 = 720.;
const MIN_WIDTH: f32 = 560.;
const MIN_HEIGHT: f32 = 400.;
/// From the window it was opened from, and from the thread window before it.
const STEP: f32 = 32.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Main,
    Thread(ThreadId),
}

/// What every window has in common.
pub(super) struct Shared {
    pub(super) kind: Kind,
    pub(super) windows: Windows,
    pub(super) state: Rc<State>,
    pub(super) client: ClientHandle,
    pub(super) editors: Vec<String>,
    pub(super) runtimes: Vec<RuntimeInfo>,
}

type Held = (AnyWindowHandle, WeakEntity<Workspace>);

#[derive(Default)]
struct Open {
    main: Option<Held>,
    threads: Vec<(ThreadId, Held)>,
}

/// Crew's open windows. A window being updated can't be updated again, so calls from one into
/// another are deferred.
#[derive(Clone, Default)]
pub(super) struct Windows(Rc<RefCell<Open>>);

impl Windows {
    pub(super) fn set_main(&self, window: AnyWindowHandle, ws: WeakEntity<Workspace>) {
        self.0.borrow_mut().main = Some((window, ws));
    }

    pub(super) fn of(&self, thread: ThreadId) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        let open = self.0.borrow();
        let (_, (window, ws)) = open.threads.iter().find(|(t, _)| *t == thread)?;
        Some((*window, ws.upgrade()?))
    }

    pub(super) fn others(&self, but: Kind) -> Vec<WeakEntity<Workspace>> {
        let open = self.0.borrow();
        let main = open.main.iter().map(|(_, ws)| (Kind::Main, ws));
        let threads = open
            .threads
            .iter()
            .map(|(t, (_, ws))| (Kind::Thread(*t), ws));
        main.chain(threads)
            .filter(|(kind, _)| *kind != but)
            .map(|(_, ws)| ws.clone())
            .collect()
    }

    fn threads(&self) -> Vec<(ThreadId, Held)> {
        self.0.borrow().threads.clone()
    }
}

/// Whose windows a batch from crewd is about.
#[derive(Default)]
pub(super) struct Concerns {
    all: bool,
    threads: HashSet<ThreadId>,
    /// Their projects' other threads too: a run holds the folder and the agent.
    runs: HashSet<ThreadId>,
    /// Something besides a run's own events, which only its thread shows.
    pub(super) wider: bool,
}

impl Concerns {
    pub(super) fn add(&mut self, event: &ClientEvent) {
        let ClientEvent::Msg(msg) = event else {
            self.all = true;
            self.wider = true;
            return;
        };
        self.wider |= !matches!(msg, ServerMsg::Event { .. });
        match msg {
            ServerMsg::Event { thread, .. }
            | ServerMsg::Message { thread, .. }
            | ServerMsg::MessageRemoved { thread, .. }
            | ServerMsg::RunRemoved { thread, .. }
            | ServerMsg::Approval { thread, .. }
            | ServerMsg::DraftsChanged { thread, .. } => {
                self.threads.insert(*thread);
            }
            ServerMsg::RunStatus { thread, .. } => {
                self.runs.insert(*thread);
            }
            _ => self.all = true,
        }
    }

    pub(super) fn thread(&self, thread: ThreadId, state: &State) -> bool {
        self.all
            || self.threads.contains(&thread)
            || self.runs.contains(&thread)
            || self
                .runs
                .iter()
                .any(|t| state.thread_project(*t) == state.thread_project(thread))
    }
}

impl Workspace {
    pub(super) fn own_thread(&self) -> Option<ThreadId> {
        match self.kind {
            Kind::Main => None,
            Kind::Thread(thread) => Some(thread),
        }
    }

    /// The window has it, its message box and its details. The main window, if it showed the
    /// thread, goes to the channel: two message boxes would fight over one draft.
    pub(super) fn open_in_window(
        &mut self,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.own_thread().is_some() || self.bring_forward(thread, cx) {
            return;
        }
        let steps = self.windows.threads().len() as f32 + 1.;
        let from = window.bounds();
        let bounds = Bounds {
            origin: from.origin + point(px(STEP * steps), px(STEP * steps)),
            size: size(px(WIDTH), px(HEIGHT)),
        };
        self.open_window_at(thread, bounds, window, cx);
    }

    fn open_window_at(
        &mut self,
        thread: ThreadId,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self.state().thread(thread).map(|t| t.title.clone()) else {
            return;
        };
        self.watch_thread(thread, cx);
        let shared = Shared {
            kind: Kind::Thread(thread),
            windows: self.windows.clone(),
            state: self.state.clone(),
            client: self.client.clone(),
            editors: self.editors.clone(),
            runtimes: self.runtimes.clone(),
        };
        let conn = self.conn.clone();
        let bundled = self.bundled_crewd.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: true,
                traffic_light_position: Some(crate::app::traffic_lights()),
            }),
            app_owns_titlebar_drag: true,
            window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
            ..Default::default()
        };
        let opened = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| {
                let mut own = Self::build(conn, shared, StartupHooks::default(), window, cx);
                own.bundled_crewd = bundled;
                own.show_own_thread(thread, window, cx);
                own
            })
        });
        let (handle, own) = match opened {
            Ok(opened) => opened,
            Err(e) => {
                if self.nav.thread != Some(thread) {
                    self.unwatch_thread(thread, cx);
                }
                self.show_error(format!("The window didn't open: {e}"), window, cx);
                return;
            }
        };
        let held = (handle, own.downgrade());
        self.windows.0.borrow_mut().threads.push((thread, held));
        if self.nav.thread == Some(thread) {
            self.back_to_channel(window, cx);
        }
        cx.notify();
    }

    fn show_own_thread(&mut self, thread: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        self.nav.thread = Some(thread);
        self.nav.channel = self.state().thread(thread).map(|t| t.channel);
        self.nav.stick_to_bottom = true;
        self.sync_composer_mode(cx);
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        self.sync(cx);
        self.sync_inspector(window, cx);
    }

    /// Whether `thread` has a window, which comes to the front.
    pub(super) fn bring_forward(&self, thread: ThreadId, cx: &mut App) -> bool {
        let Some((window, _)) = self.windows.of(thread) else {
            return false;
        };
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, _| window.activate_window())
                .ok();
        });
        true
    }

    /// After the state changed.
    pub(super) fn tell_windows(&self, concerns: &Concerns, cx: &mut App) {
        for (thread, (window, ws)) in self.windows.threads() {
            if !concerns.thread(thread, self.state()) {
                continue;
            }
            let runtimes = self.runtimes.clone();
            cx.defer(move |cx| {
                window
                    .update(cx, |_, window, cx| {
                        ws.update(cx, |ws, cx| {
                            ws.runtimes = runtimes;
                            ws.catch_up(window, cx);
                        })
                    })
                    .ok();
            });
        }
    }

    fn catch_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_composer_mode(cx);
        self.sync(cx);
        self.sync_inspector(window, cx);
        self.sync_review_comments(cx);
        self.sync_review_summary(window, cx);
        cx.notify();
    }

    pub(super) fn render_own_title_bar(
        &self,
        thread: ThreadId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state();
        let title = state
            .thread(thread)
            .map_or_else(String::new, |t| t.title.clone());
        let place = self
            .nav
            .channel
            .and_then(|c| state.channel(c))
            .map(|c| {
                let project = state.project(c.project).map_or("", |p| p.name.as_str());
                format!("{project} · #{}", c.name)
            })
            .unwrap_or_default();
        let run_now = state
            .thread_job(thread)
            .map(|job| self.render_job_header(job, cx).1);
        let clean_up = state
            .cleanup_waiting(thread)
            .is_some()
            .then(|| self.render_clean_up("thread-clean-up".into(), thread, cx));
        TitleBar::new()
            .h(scale::chrome(TITLE_BAR_HEIGHT))
            .bg(color("bg-100"))
            .border_color(color("border-100"))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(ui_px(10.))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .px(ui_px(8.))
                    .child(
                        div()
                            .id("window-title")
                            .min_w_0()
                            .truncate()
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .aria_label(title.clone())
                            .child(title)
                            .test_support(),
                    )
                    .child(
                        div()
                            .id("window-place")
                            .flex_shrink(100.)
                            .min_w_0()
                            .truncate()
                            .text_size(scale::text(12.))
                            .text_color(color("text-tertiary"))
                            .aria_label(place.clone())
                            .child(place)
                            .test_support(),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(ui_px(8.))
                    .pr(ui_px(12.))
                    .children(run_now)
                    .children(clean_up)
                    .child(self.render_activity_toggle(cx)),
            )
            .into_any_element()
    }
}
