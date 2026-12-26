//! Draws what keeps moving above a cached [`Workspace`], so a frame of a spinner doesn't lay out
//! and paint the whole window again.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::pace::Pace;
use super::workspace::Workspace;

type Paint = Rc<dyn Fn(Bounds<Pixels>, f32, &TextStyle, &mut Window, &mut App)>;

#[derive(Clone, Copy)]
pub(super) enum Plays {
    Once(Duration),
    Forever(Duration),
    /// Drawn again on [`refresh`] only.
    Asked,
}

impl Plays {
    /// How far it is, 0 to 1, and whether it has further to go.
    fn at(self, since: Instant, cx: &App) -> (f32, bool) {
        let done = |lasts: Duration| since.elapsed().as_secs_f32() / lasts.as_secs_f32();
        match self {
            Plays::Asked => (0., false),
            Plays::Once(_) if cx.reduce_motion() => (1., false),
            Plays::Forever(_) if cx.reduce_motion() => (0., false),
            Plays::Once(lasts) => (done(lasts).min(1.), done(lasts) < 1.),
            Plays::Forever(lasts) => (done(lasts) % 1., true),
        }
    }
}

struct Mark {
    bounds: Bounds<Pixels>,
    mask: ContentMask<Pixels>,
    text: TextStyle,
    since: Instant,
    plays: Plays,
    paint: Paint,
}

struct Started {
    at: Instant,
    seen: bool,
}

#[derive(Default)]
struct Marks {
    drawn: Vec<Mark>,
    started: HashMap<GlobalElementId, Started>,
    /// Between the workspace's render and the overlay's paint. What is painted later, such as a
    /// menu or a dialog, sits above the overlay and has to draw its own.
    open: bool,
    /// Whether the workspace was drawn in this frame, and not only what moves.
    whole: bool,
    pace: Pace,
    /// The views to draw at the next frame of the animations.
    movers: HashSet<EntityId>,
    waiting: bool,
    overlay: Option<EntityId>,
}

thread_local! {
    static WINDOWS: RefCell<HashMap<WindowId, Rc<RefCell<Marks>>>> = RefCell::default();
}

fn marks(window: &Window) -> Rc<RefCell<Marks>> {
    let id = window.window_handle().window_id();
    WINDOWS.with(|w| w.borrow_mut().entry(id).or_default().clone())
}

/// Draws the current view again at the next frame of the animations. A refresh in between costs a
/// callback and draws nothing.
fn next_frame(window: &mut Window) {
    let shared = marks(window);
    let mut marks = shared.borrow_mut();
    marks.movers.insert(window.current_view());
    if !std::mem::replace(&mut marks.waiting, true) {
        drop(marks);
        wait(shared, window);
    }
}

/// Draws what is [`Plays::Asked`] in a window again, and nothing under it.
pub(super) fn refresh(window: WindowId, cx: &mut App) {
    let overlay = WINDOWS.with(|w| w.borrow().get(&window).and_then(|m| m.borrow().overlay));
    if let Some(overlay) = overlay {
        cx.notify(overlay);
    }
}

fn wait(marks: Rc<RefCell<Marks>>, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        let now = cx.background_executor().now();
        let refresh = window.refresh_interval(cx);
        if !marks.borrow_mut().pace.frame(now, refresh) {
            return wait(marks, window);
        }
        let movers = {
            let mut marks = marks.borrow_mut();
            marks.waiting = false;
            std::mem::take(&mut marks.movers)
        };
        for view in movers {
            cx.notify(view);
        }
    });
}

/// The root of a Crew window.
pub(crate) struct Shell {
    workspace: Entity<Workspace>,
    overlay: Entity<Overlay>,
}

/// Opens a window on the workspace `build` makes.
pub(crate) fn open_window(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<Workspace>,
) -> Result<(AnyWindowHandle, Entity<Workspace>)> {
    let (window, shell) = gpui_kit::open_window(options, cx, |window, cx| {
        let workspace = build(window, cx);
        cx.new(|cx| Shell {
            workspace: workspace.clone(),
            overlay: cx.new(|cx| {
                let id = window.window_handle().window_id();
                cx.on_release(move |_, _| {
                    WINDOWS.with(|w| w.borrow_mut().remove(&id));
                })
                .detach();
                marks(window).borrow_mut().overlay = Some(cx.entity_id());
                Overlay { workspace }
            }),
        })
    })?;
    Ok((window, shell.read(cx).workspace.clone()))
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.clone();
        let root = div().size_full().relative();
        // A cached view adds nothing to the accessibility tree, which is built anew each frame.
        let root = if window.is_a11y_active() {
            root.child(workspace)
        } else {
            root.child(workspace.cached(StyleRefinement::default().size_full()))
        };
        root.child(self.overlay.clone())
    }
}

/// The workspace is about to be drawn again and will name everything that moves again. With
/// `lift` false it all stays in place, as under a dimmed list, whose opacity the overlay can't see.
pub(super) fn begin(lift: bool, window: &Window) {
    let marks = marks(window);
    let mut marks = marks.borrow_mut();
    marks.drawn.clear();
    marks.open = lift;
    marks.whole = true;
    marks
        .started
        .retain(|_, s| std::mem::replace(&mut s.seen, false));
}

struct Overlay {
    workspace: Entity<Workspace>,
}

impl Render for Overlay {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                let marks = marks(window);
                marks.borrow_mut().open = false;
                let whole = std::mem::take(&mut marks.borrow_mut().whole);
                workspace.update(cx, |ws, cx| ws.time_next_tick(whole, cx));
                let mut moving = false;
                for mark in &marks.borrow().drawn {
                    let (t, more) = mark.plays.at(mark.since, cx);
                    moving |= more;
                    window.with_content_mask(Some(mark.mask), |window| {
                        (mark.paint)(mark.bounds, t, &mark.text, window, cx)
                    });
                }
                if moving {
                    next_frame(window);
                }
            },
        )
        .absolute()
        .size_0()
    }
}

/// Fills its positioned parent with what `paint` draws, given how far the animation is.
pub(super) fn moving(
    id: impl Into<ElementId>,
    plays: Plays,
    paint: impl Fn(Bounds<Pixels>, f32, &TextStyle, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let id = id.into();
    #[cfg(test)]
    let key = id.to_string();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let marks = marks(window);
            let since = window.with_global_id(id, |id, _| {
                let mut marks = marks.borrow_mut();
                let started = marks.started.entry(id.clone()).or_insert_with(|| Started {
                    at: Instant::now(),
                    seen: true,
                });
                started.seen = true;
                started.at
            });
            let text = window.text_style();
            let lifts = {
                let marks = marks.borrow();
                marks.open || (matches!(plays, Plays::Asked) && marks.whole)
            };
            #[cfg(test)]
            super::common::test_motion::LIFTED.with(|l| l.borrow_mut().insert(key.clone(), lifts));
            if lifts {
                let mask = window.content_mask();
                marks.borrow_mut().drawn.push(Mark {
                    bounds,
                    mask,
                    text,
                    since,
                    plays,
                    paint: Rc::new(paint),
                });
                return;
            }
            let (t, more) = plays.at(since, cx);
            paint(bounds, t, &text, window, cx);
            if more {
                next_frame(window);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Draws `child` as it is, but with `on` keeps what moves in it in its place, as under an opacity,
/// which the overlay can't see.
pub(super) struct InPlace<E> {
    pub(super) child: E,
    pub(super) on: bool,
}

impl<E: IntoElement> IntoElement for InPlace<E> {
    type Element = InPlaceElement;

    fn into_element(self) -> InPlaceElement {
        InPlaceElement {
            child: self.child.into_any_element(),
            on: self.on,
        }
    }
}

pub(super) struct InPlaceElement {
    child: AnyElement,
    on: bool,
}

impl IntoElement for InPlaceElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for InPlaceElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let marks = marks(window);
        let open = marks.borrow().open;
        marks.borrow_mut().open = open && !self.on;
        self.child.paint(window, cx);
        marks.borrow_mut().open = open;
    }
}
