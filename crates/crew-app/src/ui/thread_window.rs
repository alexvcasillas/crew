//! A thread in a window of its own. It is a [`Workspace`] without a connection: the main window
//! owns that, and all of them share the one state.

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use crew_core::event::Event;
use crew_core::ids::{ApprovalId, ThreadId};
use crew_proto::{RuntimeInfo, ServerMsg};
use gpui_kit::component::button::Button;
use gpui_kit::component::{Sizable as _, TitleBar, WindowExt as _};
use gpui_kit::*;

use super::attach::AttachedFile;
use super::composer::Picked;
use super::diff_view::SavedMessage;
use super::half_written::HalfWritten;
use super::title_bar::TITLE_BAR_HEIGHT;
use super::workspace::{Place, StartupHooks, Workspace};
use crate::client::{ClientEvent, ClientHandle};
use crate::model::State;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

pub(super) const OWN_WINDOW: &str = "Open in its own window";

const WIDTH: f32 = 760.;
const HEIGHT: f32 = 720.;
const MIN_WIDTH: f32 = 560.;
const MIN_HEIGHT: f32 = 400.;
/// From the window it was opened from, and from the thread window before it.
const STEP: f32 = 32.;
/// Enough of the title bar to drag a window by.
const GRIP: f32 = 80.;
const PLACES_KEY: &str = "thread-windows";
const SAVE_AFTER: Duration = Duration::from_millis(300);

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
    pub(super) deciding: Waiting<ApprovalId>,
    pub(super) ask_picks: super::asks::Picks,
    pub(super) pr_acting: Waiting<PrActing>,
    pub(super) voice: Entity<super::voice::Voice>,
}

/// What waits for crewd in any window, so another can't ask for it again.
pub(super) struct Waiting<T>(Rc<RefCell<HashSet<T>>>);

impl<T> Clone for Waiting<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Default for Waiting<T> {
    fn default() -> Self {
        Self(Rc::default())
    }
}

impl<T: Eq + Hash> Waiting<T> {
    pub(super) fn insert(&self, what: T) -> bool {
        self.0.borrow_mut().insert(what)
    }

    pub(super) fn remove(&self, what: &T) {
        self.0.borrow_mut().remove(what);
    }

    pub(super) fn contains(&self, what: &T) -> bool {
        self.0.borrow().contains(what)
    }
}

pub(super) type PrActing = (ThreadId, String, &'static str);

type Held = (AnyWindowHandle, WeakEntity<Workspace>);

#[derive(Default)]
struct Open {
    main: Option<Held>,
    /// Closed while threads have windows. It goes on: it has the connection.
    main_hidden: bool,
    threads: Vec<(ThreadId, Held)>,
    saving: Option<Task<()>>,
}

/// Where a window is on `screen`, whose top left corner is 0,0.
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedPlace {
    thread: ThreadId,
    #[serde(default)]
    screen: Option<String>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn on_screen(place: Bounds<Pixels>, screen: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = place.size.min(&screen.size);
    let last = screen.bottom_right() - point(size.width, size.height);
    Bounds::new(place.origin.min(&last).max(&screen.origin), size)
}

/// Whether the title bar can be dragged.
fn in_reach(place: Bounds<Pixels>, screen: Bounds<Pixels>) -> bool {
    let bar = Bounds::new(place.origin, size(place.size.width, px(TITLE_BAR_HEIGHT)));
    let shown = bar.intersect(&screen).size;
    shown.width >= px(GRIP) && shown.height >= px(TITLE_BAR_HEIGHT / 2.)
}

/// Crew's open windows. A window being updated can't be updated again, so calls from one into
/// another are deferred.
#[derive(Clone, Default)]
pub(crate) struct Windows(Rc<RefCell<Open>>);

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

    /// The windows that show what waits for crewd in `thread`.
    pub(super) fn redraw(&self, thread: ThreadId, cx: &mut App) {
        let own = self.of(thread).map(|(_, ws)| ws.downgrade());
        let main = self.0.borrow().main.clone().map(|(_, ws)| ws);
        cx.defer(move |cx| {
            for ws in main.into_iter().chain(own) {
                ws.update(cx, |_, cx| cx.notify()).ok();
            }
        });
    }

    pub(super) fn main_hidden(&self) -> bool {
        self.0.borrow().main_hidden
    }

    /// Without bringing it forward.
    fn with_main(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let main = self.0.borrow().main.clone();
        cx.defer(move |cx| {
            if let Some(main) = main {
                update(&main, cx, f);
            }
        });
    }

    /// Runs `f` in the window that asked crewd something, or in the main one if that closed.
    pub(super) fn answer(
        &self,
        asked: Kind,
        cx: &AsyncApp,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let held = {
            let open = self.0.borrow();
            let own = open.threads.iter().find(|(t, _)| Kind::Thread(*t) == asked);
            own.map(|(_, held)| held).or(open.main.as_ref()).cloned()
        };
        if let Some(held) = held {
            cx.update(|cx| update(&held, cx, f));
        }
    }

    pub(super) fn show_main(&self, cx: &mut App) {
        let windows = self.clone();
        self.with_main(cx, move |_, window, cx| {
            windows.0.borrow_mut().main_hidden = false;
            window.activate_window();
            cx.notify();
        });
    }

    /// Whether one of Crew's windows is, called while `this` one is being updated.
    pub(super) fn in_front(&self, this: &Window, cx: &mut App) -> bool {
        let main = self.0.borrow().main.clone();
        let threads = self.threads().into_iter().map(|(_, held)| held);
        this.is_window_active()
            || main.into_iter().chain(threads).any(|(window, _)| {
                window
                    .update(cx, |_, window, _| window.is_window_active())
                    .unwrap_or(false)
            })
    }

    /// Brings forward the window that has the thread, or shows it in the main one.
    pub(super) fn go_to(&self, thread: ThreadId, cx: &mut App) {
        if self.bring_forward(thread, cx) {
            return;
        }
        self.show_main(cx);
        self.with_main(cx, move |main, window, cx| {
            main.open_place(Place::Thread(thread), window, cx);
        });
    }

    /// Reads where every window is, so none may be being updated.
    fn places(&self, cx: &mut App) -> serde_json::Value {
        let places: Vec<SavedPlace> = self
            .threads()
            .into_iter()
            .filter_map(|(thread, (window, _))| {
                window
                    .update(cx, |_, window, cx| {
                        let at = window.window_bounds().get_bounds();
                        let screen = window.display(cx).and_then(|d| d.uuid().ok());
                        SavedPlace {
                            thread,
                            screen: screen.map(|id| id.to_string()),
                            x: at.origin.x.into(),
                            y: at.origin.y.into(),
                            w: at.size.width.into(),
                            h: at.size.height.into(),
                        }
                    })
                    .ok()
            })
            .collect();
        serde_json::json!(places)
    }

    /// A drag moves a window many times.
    fn save_places(&self, home: PathBuf, cx: &mut App) {
        let windows = self.clone();
        let saving = cx.spawn(async move |cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let places = cx.update(|cx| windows.places(cx));
            cx.background_executor()
                .spawn(async move { write_places(&home, places) })
                .await;
        });
        self.0.borrow_mut().saving = Some(saving);
    }

    fn bring_forward(&self, thread: ThreadId, cx: &mut App) -> bool {
        let Some((window, _)) = self.of(thread) else {
            return false;
        };
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, _| window.activate_window())
                .ok();
        });
        true
    }

    /// The threads that have a window, so what is new there is seen.
    pub(super) fn shown(&self) -> Vec<ThreadId> {
        self.0.borrow().threads.iter().map(|(t, _)| *t).collect()
    }

    /// The open ones by name, `main` or the thread's id: main first, then as they were opened.
    pub(crate) fn named(&self) -> Vec<(String, AnyWindowHandle)> {
        let open = self.0.borrow();
        let main = open.main.iter().filter(|_| !open.main_hidden);
        main.map(|(window, _)| ("main".to_string(), *window))
            .chain(open.threads.iter().map(|(t, (w, _))| (t.to_string(), *w)))
            .collect()
    }

    /// For a look at a thread's window that is covered, and so behind.
    pub(crate) fn catch_up(&self, window: AnyWindowHandle, cx: &mut App) {
        let threads = self.threads().into_iter().map(|(_, held)| held);
        if let Some(held) = threads.into_iter().find(|(w, _)| *w == window) {
            update(&held, cx, |own, window, cx| {
                if !own.visible {
                    own.show_latest(window, cx);
                }
            });
        }
    }

    pub(super) fn threads(&self) -> Vec<(ThreadId, Held)> {
        self.0.borrow().threads.clone()
    }
}

fn write_places(home: &Path, places: serde_json::Value) {
    if let Err(e) = crate::prefs::write(home, PLACES_KEY, places) {
        eprintln!("crew: couldn't save where the threads' windows are: {e}");
    }
}

fn update(
    (window, ws): &Held,
    cx: &mut App,
    f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    window
        .update(cx, |_, window, cx| {
            ws.update(cx, |ws, cx| f(ws, window, cx)).ok();
        })
        .ok();
}

/// What isn't sent yet in a thread, and goes along when it changes windows.
#[derive(Default)]
pub(super) struct Unsent {
    pub(super) text: Option<String>,
    pub(super) picked: Option<Picked>,
    pub(super) files: Vec<AttachedFile>,
    pub(super) commit: Option<SavedMessage>,
    pub(super) repos: Vec<(String, SavedMessage)>,
    pub(super) viewed: Option<HashSet<String>>,
    pub(super) half: Option<HalfWritten>,
}

/// Whose windows a batch from crewd is about.
#[derive(Default)]
pub(super) struct Concerns {
    all: bool,
    threads: HashSet<ThreadId>,
    /// Their projects' other threads too: a run holds the folder and the agent.
    runs: HashSet<ThreadId>,
    /// Threads whose run began or finished a step, which lists of threads show too.
    pub(super) steps: HashSet<ThreadId>,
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
        if let ServerMsg::Event { thread, event, .. } = msg
            && matches!(
                event,
                Event::SessionStarted { .. }
                    | Event::ToolCall { .. }
                    | Event::ToolResult { .. }
                    | Event::PermissionDenied { .. }
            )
        {
            self.steps.insert(*thread);
        }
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

/// A click on Crew in the Dock brings the closed main window back.
pub fn listen_to_dock(ws: &Entity<Workspace>, cx: &mut App) {
    use futures::StreamExt as _;
    let Some(mut clicks) = crate::mac::dock_clicks() else {
        return;
    };
    let windows = ws.read(cx).windows.clone();
    cx.spawn(async move |cx| {
        while clicks.next().await.is_some() {
            cx.update(|cx| {
                if windows.main_hidden() {
                    windows.show_main(cx);
                }
            });
        }
    })
    .detach();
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
        let display = window.display(cx);
        let bounds = match &display {
            Some(display) => on_screen(bounds, display.visible_bounds()),
            None => bounds,
        };
        self.open_window_at(thread, bounds, display.map(|d| d.id()), true, window, cx);
    }

    /// The windows that were open when Crew quit.
    pub(super) fn reopen_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = crate::prefs::read(&self.conn.crew_home, PLACES_KEY) else {
            return;
        };
        let places: Vec<SavedPlace> = serde_json::from_value(saved).unwrap_or_default();
        for place in places {
            if self.windows.of(place.thread).is_some() || self.archived(place.thread) != Some(false)
            {
                continue;
            }
            let bounds = Bounds::new(
                point(px(place.x), px(place.y)),
                size(px(place.w), px(place.h)),
            );
            let display = cx
                .displays()
                .into_iter()
                .find(|d| {
                    place.screen.is_some() && d.uuid().ok().map(|id| id.to_string()) == place.screen
                })
                .or_else(|| cx.primary_display());
            let bounds = match &display {
                Some(display) if !in_reach(bounds, display.visible_bounds()) => {
                    on_screen(bounds, display.visible_bounds())
                }
                _ => bounds,
            };
            let display = display.map(|d| d.id());
            self.open_window_at(place.thread, bounds, display, false, window, cx);
        }
        self.save_places(cx);
    }

    fn save_places(&self, cx: &mut App) {
        self.windows.save_places(self.conn.crew_home.clone(), cx);
    }

    /// `None` when it is gone.
    pub(super) fn archived(&self, thread: ThreadId) -> Option<bool> {
        let thread = self.state().thread(thread)?;
        let channel = self.state().channel(thread.channel)?;
        Some(thread.archived_at.is_some() || channel.archived_at.is_some())
    }

    /// In place of the message box.
    pub(super) fn render_archived(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        const SAYS: &str = "This thread is archived.";
        let thread = self.own_thread()?;
        if self.archived(thread) != Some(true) {
            return None;
        }
        // On its own: an archived channel comes back first.
        let restores = self
            .nav
            .channel
            .and_then(|c| self.state().channel(c))
            .is_some_and(|c| c.archived_at.is_none());
        let restore = restores.then(|| {
            Button::new("thread-restore")
                .small()
                .label("Restore")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.unarchive_thread(thread, window, cx);
                }))
        });
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(ui_px(12.))
            .min_h(scale::row(52.))
            .px(scale::chrome(24.))
            .border_t_1()
            .border_color(color("border-100"))
            .text_color(color("text-secondary"))
            .child(
                div()
                    .id("thread-archived")
                    .min_w_0()
                    .aria_label(SAYS)
                    .child(SAYS)
                    .test_support(),
            )
            .children(restore);
        Some(bar.into_any_element())
    }

    fn open_window_at(
        &mut self,
        thread: ThreadId,
        bounds: Bounds<Pixels>,
        display_id: Option<DisplayId>,
        focus: bool,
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
            deciding: self.deciding.clone(),
            ask_picks: self.ask_picks.clone(),
            pr_acting: self.pr_acting.clone(),
            voice: self.voice.clone(),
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
            display_id,
            focus,
            window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
            ..Default::default()
        };
        let opened = super::overlay::open_window(options, cx, |window, cx| {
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
        let half = self.half_written(thread, cx);
        if self.nav.thread == Some(thread) {
            self.back_to_channel(window, cx);
        }
        let mut unsent = self.take_unsent(thread);
        let half = unsent.half.take().unwrap_or(half);
        update(&(handle, own.downgrade()), cx, |own, window, cx| {
            own.keep_unsent(thread, unsent);
            own.load_draft(window, cx);
            own.go_on_writing(thread, half, window, cx);
            cx.observe_window_bounds(window, |own, _, cx| own.save_places(cx))
                .detach();
        });
        self.save_places(cx);
        cx.notify();
    }

    /// The open thread, else the card the shortcuts act on.
    pub(super) fn thread_to_move_out(&self) -> Option<ThreadId> {
        if self.kind != Kind::Main || self.settings.is_some() || self.running.is_some() {
            return None;
        }
        self.nav.thread.or_else(|| self.card_for_shortcuts())
    }

    /// In a thread window, runs `f` in the main one, which comes to the front.
    pub(super) fn in_main(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> bool {
        if self.kind == Kind::Main {
            return false;
        }
        self.windows.show_main(cx);
        self.windows.with_main(cx, f);
        true
    }

    /// Runs `f` in the window that has or will have `thread`, unless that is this one.
    pub(super) fn in_window_of(
        &self,
        thread: ThreadId,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> bool {
        if self.own_thread() == Some(thread) {
            return false;
        }
        if self.bring_forward(thread, cx) {
            self.with_window_of(thread, cx, f);
            return true;
        }
        self.in_main(cx, f)
    }

    /// As [`Self::in_window_of`], but only into the thread's own window and without bringing it
    /// forward.
    pub(super) fn with_window_of(
        &self,
        thread: ThreadId,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> bool {
        let Some((window, ws)) = self
            .windows
            .of(thread)
            .filter(|_| self.own_thread() != Some(thread))
        else {
            return false;
        };
        cx.defer(move |cx| update(&(window, ws.downgrade()), cx, f));
        true
    }

    /// In a thread window, runs `f` in the main one, which stays where it is.
    pub(super) fn by_main(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> bool {
        if self.kind == Kind::Main {
            return false;
        }
        self.windows.with_main(cx, f);
        true
    }

    /// ⌘W doesn't quit Crew: alone, the main window stays.
    pub(super) fn closes_by_key(&self) -> bool {
        self.kind != Kind::Main || !self.windows.threads().is_empty()
    }

    pub(super) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closes_by_key() && self.may_close(window, cx) {
            window.remove_window();
        }
    }

    /// Whether the window goes; it is ready to. The main one only hides while threads have
    /// windows.
    pub(super) fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.kind {
            Kind::Main if self.windows.threads().is_empty() => {
                self.voice
                    .update(cx, |v, cx| v.leave(self.composer.entity_id(), cx));
                true
            }
            Kind::Main => {
                self.voice
                    .update(cx, |v, cx| v.end_talk_in(self.composer.entity_id(), cx));
                self.windows.0.borrow_mut().main_hidden = true;
                let windows = self.windows.clone();
                let native = crate::mac::NativeWindow::of(window);
                // Hidden in full screen it would leave an empty Space.
                let full = window.is_fullscreen();
                let left = native
                    .as_ref()
                    .filter(|_| full)
                    .map(|n| n.left_full_screen());
                if full {
                    window.toggle_fullscreen();
                }
                // macOS calls back into GPUI while it hides one, so not during an update.
                cx.spawn(async move |_, _| {
                    if let Some(left) = left {
                        left.await;
                    }
                    if let Some(native) = native.filter(|_| windows.main_hidden()) {
                        native.hide();
                    }
                })
                .detach();
                false
            }
            // What is typed in it would be lost.
            Kind::Thread(_) if window.has_active_dialog(cx) => false,
            Kind::Thread(thread) => {
                self.leave_window(thread, cx);
                true
            }
        }
    }

    fn leave_window(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        self.stash_draft(cx);
        self.leave_voice(cx);
        let half = self.half_written(thread, cx);
        self.drop_review(cx);
        let unsent = Unsent {
            half: Some(half),
            ..self.take_unsent(thread)
        };
        // The state changes in place only while no closed window holds it.
        self.state = Rc::default();
        self.ticker = Default::default();
        self.windows
            .0
            .borrow_mut()
            .threads
            .retain(|(t, _)| *t != thread);
        self.windows.with_main(cx, move |main, window, cx| {
            main.thread_window_closed(thread, unsent, window, cx);
        });
    }

    fn thread_window_closed(
        &mut self,
        thread: ThreadId,
        unsent: Unsent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.keep_unsent(thread, unsent);
        let now = super::common::now_ms();
        self.nav.thread_viewed.insert(thread, now);
        if let Some(channel) = self.state().thread(thread).map(|t| t.channel) {
            self.nav.viewed.insert(channel, now);
        }
        self.unwatch_thread(thread, cx);
        self.sync(cx);
        cx.notify();
        self.save_places(cx);
        if self.windows.main_hidden() && self.windows.threads().is_empty() {
            // Crew quits now, before a later save.
            write_places(&self.conn.crew_home, serde_json::json!([]));
            window.remove_window();
        }
    }

    fn show_own_thread(&mut self, thread: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        self.nav.thread = Some(thread);
        self.nav.channel = self.state().thread(thread).map(|t| t.channel);
        self.nav.stick_to_bottom = true;
        self.sync_composer_mode(cx);
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        self.sync_archived_focus(window, cx);
        self.sync(cx);
        self.sync_inspector(window, cx);
    }

    /// Without the message box, the shortcuts need another place to go through.
    fn sync_archived_focus(&self, window: &mut Window, cx: &mut App) {
        let archived = self.own_thread().and_then(|t| self.archived(t)) == Some(true);
        if archived && self.composer.read(cx).focused(window, cx) {
            self.focus.focus(window, cx);
        }
    }

    /// Whether `thread` has a window, which comes to the front.
    pub(super) fn bring_forward(&self, thread: ThreadId, cx: &mut App) -> bool {
        self.windows.bring_forward(thread, cx)
    }

    /// After the state changed.
    pub(super) fn tell_windows(&self, concerns: &Concerns, cx: &mut App) {
        for (thread, (window, ws)) in self.windows.threads() {
            if !concerns.thread(thread, self.state()) {
                continue;
            }
            let runtimes = self.runtimes.clone();
            let skills = self.recents.skills.clone();
            cx.defer(move |cx| {
                window
                    .update(cx, |_, window, cx| {
                        ws.update(cx, |ws, cx| {
                            ws.runtimes = runtimes;
                            ws.recents.skills = skills;
                            ws.catch_up(window, cx);
                        })
                    })
                    .ok();
            });
        }
    }

    pub(super) fn visibility_changed(
        &mut self,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.visible = visible;
        match self.kind {
            _ if !visible => self.ticker = Default::default(),
            Kind::Thread(_) => self.catch_up(window, cx),
            Kind::Main => {
                self.sync(cx);
                cx.notify();
            }
        }
    }

    fn catch_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(gone) = self.own_thread().filter(|t| self.archived(*t).is_none()) {
            self.leave_window(gone, cx);
            window.remove_window();
            return;
        }
        self.sync_window_title(window);
        // It catches up once it shows.
        if self.visible {
            self.show_latest(window, cx);
        }
    }

    fn show_latest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_composer_mode(cx);
        self.sync_archived_focus(window, cx);
        self.sync(cx);
        self.sync_inspector(window, cx);
        self.sync_review_comments(cx);
        self.sync_review_summary(window, cx);
        cx.notify();
    }

    fn sync_window_title(&mut self, window: &mut Window) {
        let thread = self.own_thread().and_then(|t| self.state().thread(t));
        let Some(title) = thread.map(|t| t.title.clone()) else {
            return;
        };
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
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
                    .child(self.render_activity_toggle(cx))
                    .children(
                        self.talk_button_shown(thread, cx)
                            .then(|| self.render_talk_button(thread, true, cx)),
                    ),
            )
            .into_any_element()
    }
}
