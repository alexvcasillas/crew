//! Draws what keeps moving above a cached [`Workspace`], so a frame of a spinner doesn't lay out
//! and paint the whole window again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::workspace::Workspace;

type Paint = Rc<dyn Fn(Bounds<Pixels>, f32, &TextStyle, &mut Window, &mut App)>;

#[derive(Clone, Copy)]
pub(super) enum Plays {
    Once(Duration),
    Forever(Duration),
}

impl Plays {
    /// How far it is, 0 to 1, and whether it has further to go.
    fn at(self, since: Instant, cx: &App) -> (f32, bool) {
        let done = |lasts: Duration| since.elapsed().as_secs_f32() / lasts.as_secs_f32();
        match self {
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
}

thread_local! {
    static WINDOWS: RefCell<HashMap<WindowId, Rc<RefCell<Marks>>>> = RefCell::default();
}

fn marks(window: &Window) -> Rc<RefCell<Marks>> {
    let id = window.window_handle().window_id();
    WINDOWS.with(|w| w.borrow_mut().entry(id).or_default().clone())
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
            workspace,
            overlay: cx.new(|cx| {
                let id = window.window_handle().window_id();
                cx.on_release(move |_, _| {
                    WINDOWS.with(|w| w.borrow_mut().remove(&id));
                })
                .detach();
                Overlay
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
    marks
        .started
        .retain(|_, s| std::mem::replace(&mut s.seen, false));
}

struct Overlay;

impl Render for Overlay {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        canvas(
            |_, _, _| {},
            |_, _, window, cx| {
                let marks = marks(window);
                marks.borrow_mut().open = false;
                let mut moving = false;
                for mark in &marks.borrow().drawn {
                    let (t, more) = mark.plays.at(mark.since, cx);
                    moving |= more;
                    window.with_content_mask(Some(mark.mask), |window| {
                        (mark.paint)(mark.bounds, t, &mark.text, window, cx)
                    });
                }
                if moving {
                    window.request_animation_frame();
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
            if marks.borrow().open {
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
                window.request_animation_frame();
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}
