//! How full an agent's context is in a thread: the meter in the run panel's footer and its popover.

use std::collections::HashMap;
use std::time::Duration;

use crew_core::agent::{AgentSpec, compact_at_for, runs_model};
use crew_core::event::{Event, RunStatus};
use crew_core::ids::{AgentId, RunId, ThreadId};
use crew_core::store::{Author, StoredRun};
use crew_proto::Request;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::{clock, now_ms};
use super::workspace::Workspace;
use crate::model::{LoggedEvent, State};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

const POPOVER_WIDTH: f32 = 300.;

actions!(crew_context, [ContextClose]);

pub fn bindings() -> Vec<KeyBinding> {
    vec![KeyBinding::new(
        "escape",
        ContextClose,
        Some("ContextPopover"),
    )]
}

pub(super) struct ContextPopover {
    open: bool,
    focus: FocusHandle,
    closed_at: Option<Point<Pixels>>,
    /// Redraws once, when the cache goes cold at that time.
    cold: Option<(i64, Task<()>)>,
}

impl ContextPopover {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            open: false,
            focus,
            closed_at: None,
            cold: None,
        }
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.cold = None;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Meter {
    pub agent: AgentId,
    pub name: String,
    pub tokens: u64,
    pub limit: Option<u64>,
    /// Unix milliseconds. `None` when the run didn't say.
    pub cache_until: Option<i64>,
    /// The last run was on another model, whose cache the next one can't read.
    pub other_model: bool,
    /// After Start fresh, until the new session reports: the messages it is sent.
    pub fresh: Option<usize>,
    pub can_undo: bool,
    pub busy: bool,
    pub compacting: bool,
    pub compacts: bool,
}

#[derive(Default)]
struct Reading {
    ord: i64,
    tokens: u64,
    cache_until: Option<i64>,
    other_model: bool,
}

/// Whether `run` was on the model the agent has now. `earlier` holds its events so far.
fn on_own_model(earlier: &[LoggedEvent], run: &StoredRun, spec: &AgentSpec) -> bool {
    let long = |model: &str| model.ends_with("[1m]");
    let picked = run.model_override.as_deref();
    if picked.is_some_and(|m| long(m) != long(&spec.model)) {
        return false;
    }
    let reported = earlier.iter().rev().find_map(|e| match &e.event {
        Event::SessionStarted { model, .. } if e.run == run.id => Some(model.as_str()),
        _ => None,
    });
    let model = reported.filter(|m| !m.is_empty()).or(picked);
    runs_model(&run.runtime, &spec.model, model.unwrap_or_default())
}

/// `None` until the agent's session here reported its size.
pub(crate) fn meter(state: &State, thread: ThreadId, agent: AgentId) -> Option<Meter> {
    let stored = state.thread(thread)?;
    let known = state.agent(agent)?;
    let spec = &known.spec;
    let after = stored.fresh_after(agent);
    let since = |run: &StoredRun| after.is_none_or(|after| run.ord > after);
    let says = |run: &StoredRun| run.job.is_none() && !run.compact;
    let mut runs: HashMap<RunId, &StoredRun> = HashMap::new();
    let (mut busy, mut compacting, mut starting) = (false, false, false);
    for run in state.thread_runs(thread) {
        if run.agent != agent {
            continue;
        }
        let live = matches!(run.status, RunStatus::Queued | RunStatus::Working);
        busy |= live;
        compacting |= live && run.compact;
        starting |= since(run) && says(run) && run.status == RunStatus::Working;
        if run.runtime == spec.runtime {
            runs.insert(run.id, run);
        }
    }
    let events = state.events(thread);
    let mut read: Option<Reading> = None;
    let mut window = None;
    // After Start fresh, the run whose message opened the new session.
    let mut opened: Option<i64> = None;
    let mut checked: Option<(RunId, bool)> = None;
    for (ix, e) in events.iter().enumerate().rev() {
        let Some(run) = runs.get(&e.run) else {
            continue;
        };
        match &e.event {
            Event::SessionStarted { .. } if since(run) && says(run) => opened = Some(run.ord),
            Event::Usage {
                context_tokens,
                context_window,
                cache_ttl,
                at,
            } if read.is_none() || window.is_none() => {
                let own = match checked {
                    Some((id, own)) if id == run.id => own,
                    _ => on_own_model(&events[..ix], run, spec),
                };
                checked = Some((run.id, own));
                if own {
                    window = window.or(context_window.filter(|w| *w > 0));
                }
                if read.is_none() && since(run) {
                    let until = at.zip(*cache_ttl).map(|(at, s)| at + i64::from(s) * 1000);
                    read = Some(Reading {
                        ord: run.ord,
                        tokens: *context_tokens,
                        cache_until: until.filter(|_| own),
                        other_model: !own,
                    });
                }
            }
            Event::Compacted {
                after: Some(tokens),
                ..
            } if read.is_none() && since(run) => {
                read = Some(Reading {
                    ord: run.ord,
                    tokens: *tokens,
                    ..Reading::default()
                });
            }
            _ => {}
        }
        if let Some(read) = &read
            && window.is_some()
            && (after.is_none() || opened.is_some_and(|ord| ord <= read.ord))
        {
            break;
        }
    }
    let read = read.filter(|r| after.is_none() || opened.is_some_and(|ord| ord <= r.ord));
    if read.is_none() && after.is_none() {
        return None;
    }
    let fresh = read.is_none();
    let Reading {
        tokens,
        cache_until,
        other_model,
        ..
    } = read.unwrap_or_default();
    let limit = match (compact_at_for(spec), window) {
        (Some(at), Some(window)) => Some(at.min(window)),
        (at, window) => at.or(window),
    };
    Some(Meter {
        agent,
        name: spec.name.clone(),
        tokens,
        limit,
        cache_until,
        other_model,
        fresh: fresh.then(|| {
            let said = |a: &Author| *a != Author::System;
            let messages = state.messages(thread).iter();
            messages.filter(|m| said(&m.author)).count()
        }),
        can_undo: fresh && !starting && opened.is_none(),
        busy: busy || stored.archived_at.is_some() || known.deleted_at.is_some(),
        compacting,
        compacts: spec.runtime.compacts(),
    })
}

pub(crate) fn rounded(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..999_500 => format!("{}k", (tokens + 500) / 1_000),
        _ => super::usage::short_tokens(tokens),
    }
}

impl Meter {
    pub fn can_compact(&self) -> bool {
        self.compacts && !self.busy && self.fresh.is_none()
    }

    pub fn can_start_fresh(&self) -> bool {
        !self.busy && (self.fresh.is_none() || !self.can_undo)
    }

    fn cold(&self, now: i64) -> bool {
        self.other_model || self.cache_until.is_some_and(|until| until <= now)
    }

    pub(super) fn size(&self, of: &str) -> String {
        match self.limit {
            Some(limit) => format!("{}{of}{}", rounded(self.tokens), rounded(limit)),
            None => format!("{} tokens", rounded(self.tokens)),
        }
    }

    fn filled(&self) -> f32 {
        self.limit
            .map_or(0., |limit| (self.tokens as f32 / limit as f32).min(1.))
    }

    pub(super) fn token(&self, now: i64) -> &'static str {
        if self.cold(now) {
            "warning"
        } else if self.filled() > 0.5 {
            "accent-blue"
        } else {
            "text-tertiary"
        }
    }

    /// The popover's rows: what, its value and the value's color.
    pub(super) fn rows(&self, now: i64) -> Vec<(&'static str, String, &'static str)> {
        let plain = "text-primary";
        if let Some(messages) = self.fresh {
            if !self.can_undo {
                return Vec::new();
            }
            let s = if messages == 1 { "" } else { "s" };
            return vec![
                (
                    "Next reply sends",
                    format!("The thread's {messages} message{s}"),
                    plain,
                ),
                ("Cache", "None yet".into(), plain),
            ];
        }
        let tokens = rounded(self.tokens);
        let working = self.busy && !self.compacting;
        let mut rows = Vec::new();
        if !working {
            rows.push(match self.cache_until {
                _ if self.cold(now) => ("Next reply writes", format!("{tokens} again"), "warning"),
                Some(_) => ("Next reply reads", format!("{tokens} from cache"), plain),
                None => ("Next reply reads", tokens, plain),
            });
        }
        if let Some(until) = self.cache_until {
            rows.push(if self.cold(now) {
                ("Cache", format!("Cold since {}", clock(until)), "warning")
            } else if working {
                ("Cache", "Warm".into(), "success")
            } else {
                ("Cache", format!("Warm until {}", clock(until)), "success")
            });
        }
        rows
    }
}

pub(crate) fn bar(filled: f32, token: &'static str) -> Div {
    div()
        .h(ui_px(4.))
        .rounded_full()
        .overflow_hidden()
        .bg(color("surface-300"))
        .child(
            div()
                .h_full()
                .w(relative(filled))
                .rounded_full()
                .bg(color(token)),
        )
}

impl Workspace {
    /// The meter of the agent whose run the panel shows.
    pub(crate) fn shown_meter(&self) -> Option<Meter> {
        let thread = self.nav.thread?;
        meter(self.state(), thread, self.shown_run(thread)?.agent)
    }

    #[cfg(test)]
    pub(super) fn context_waits_until(&self) -> Option<i64> {
        self.context.cold.as_ref().map(|(until, _)| *until)
    }

    fn toggle_context(&mut self, click: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let pressed_at = match click {
            ClickEvent::Mouse(m) => Some(m.down.position),
            _ => None,
        };
        // The press that closed it ends on this button: it stays closed.
        if pressed_at.is_some() && self.context.closed_at.take() == pressed_at {
            return;
        }
        if self.context.open {
            self.close_context(window, cx);
        } else {
            self.context.open = true;
            self.context.focus.focus(window, cx);
            self.sync_context(cx);
            cx.notify();
        }
    }

    fn close_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context.close();
        self.focus_workspace(window, cx);
        cx.notify();
    }

    pub(super) fn sync_context(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        let until = self
            .context
            .open
            .then(|| self.shown_meter()?.cache_until)
            .flatten()
            .filter(|until| *until > now);
        if until == self.context.cold.as_ref().map(|(at, _)| *at) {
            return;
        }
        self.context.cold = until.map(|until| {
            let wait = Duration::from_millis((until - now) as u64);
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            });
            (until, task)
        });
    }

    /// The timer stood still while the Mac slept.
    pub(super) fn rearm_context(&mut self, cx: &mut Context<Self>) {
        if self.context.cold.take().is_some() {
            self.sync_context(cx);
            cx.notify();
        }
    }

    pub(super) fn compact_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((thread, meter)) = self.nav.thread.zip(self.shown_meter())
            && meter.can_compact()
        {
            let agent = meter.agent;
            self.ask_context(Request::CompactContext { thread, agent }, window, cx);
        }
    }

    pub(super) fn start_fresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((thread, meter)) = self.nav.thread.zip(self.shown_meter())
            && meter.can_start_fresh()
        {
            let agent = meter.agent;
            self.ask_context(Request::StartFresh { thread, agent }, window, cx);
        }
    }

    fn undo_start_fresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((thread, meter)) = self.nav.thread.zip(self.shown_meter()) {
            let agent = meter.agent;
            self.ask_context(Request::UndoStartFresh { thread, agent }, window, cx);
        }
    }

    fn ask_context(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        // The button pressed goes away; its focus would go with it.
        if self.context.open {
            self.context.focus.focus(window, cx);
        }
        self.request(request, window, cx);
    }

    pub(super) fn render_context(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let meter = self.shown_meter()?;
        let now = now_ms();
        let popover = self
            .context
            .open
            .then(|| deferred(self.render_context_popover(&meter, now, cx)).with_priority(2));
        let size = meter.size(" / ");
        Some(
            div()
                .relative()
                .flex_none()
                .child(
                    Button::new("context-usage")
                        .ghost()
                        .xsmall()
                        .accessibility_label(format!("Context {}", meter.size(" of ")))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_px(8.))
                                .when(meter.limit.is_some(), |row| {
                                    row.child(bar(meter.filled(), meter.token(now)).w(ui_px(64.)))
                                })
                                .child(
                                    div()
                                        .font_family(code_family())
                                        .text_size(scale::mono(11.))
                                        .text_color(color("text-secondary"))
                                        .child(size),
                                ),
                        )
                        .on_click(
                            cx.listener(|this, e, window, cx| this.toggle_context(e, window, cx)),
                        ),
                )
                .children(popover)
                .into_any_element(),
        )
    }

    fn render_context_popover(
        &self,
        meter: &Meter,
        now: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let title = format!("{}'s context", meter.name);
        let size = meter.size(" of ");
        let rows = meter.rows(now).into_iter().map(|(what, value, token)| {
            div()
                .id(SharedString::from(format!("context-{what}")))
                .flex()
                .justify_between()
                .gap(ui_px(12.))
                .aria_label(format!("{what}: {value}"))
                .child(
                    div()
                        .flex_none()
                        .text_color(color("text-secondary"))
                        .child(what),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(color(token))
                        .child(value),
                )
                .test_support()
        });
        let buttons = if meter.compacting {
            div()
                .id("context-compacting")
                .aria_label("Compacting…")
                .text_color(color("text-secondary"))
                .child("Compacting…")
                .test_support()
                .into_any_element()
        } else {
            let button = |id: &'static str, label: &'static str| {
                Button::new(id).outline().small().label(label)
            };
            let row = div().flex().gap(ui_px(8.));
            if meter.fresh.is_some() && meter.can_undo {
                row.child(
                    button("context-undo", "Undo").on_click(
                        cx.listener(|this, _, window, cx| this.undo_start_fresh(window, cx)),
                    ),
                )
            } else {
                row.when(meter.compacts, |row| {
                    row.child(
                        button("context-compact", "Compact")
                            .disabled(!meter.can_compact())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.compact_context(window, cx)),
                            ),
                    )
                })
                .child(
                    button("context-start-fresh", "Start fresh")
                        .disabled(!meter.can_start_fresh())
                        .on_click(cx.listener(|this, _, window, cx| this.start_fresh(window, cx))),
                )
            }
            .into_any_element()
        };
        div()
            .id("context-popover")
            .key_context("ContextPopover")
            .track_focus(&self.context.focus)
            .absolute()
            .right_0()
            .bottom_full()
            .mb(ui_px(8.))
            .w(ui_px(POPOVER_WIDTH))
            .flex()
            .flex_col()
            .gap(scale::row(12.))
            .p(ui_px(14.))
            .bg(color("surface-raised"))
            .border_1()
            .border_color(color("border-200"))
            .rounded(ui_px(8.))
            .shadow_lg()
            .occlude()
            .text_size(scale::text(12.))
            .text_color(color("text-primary"))
            .role(Role::Dialog)
            .aria_label(format!("{title}, {size}"))
            .on_action(
                cx.listener(|this, _: &ContextClose, window, cx| this.close_context(window, cx)),
            )
            .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, window, cx| {
                this.context.closed_at = Some(e.position);
                this.close_context(window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_px(12.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(scale::text(13.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(code_family())
                            .text_size(scale::mono(12.))
                            .text_color(color("text-secondary"))
                            .child(size),
                    ),
            )
            .when(meter.limit.is_some(), |col| {
                col.child(bar(meter.filled(), meter.token(now)).w_full())
            })
            .child(div().flex().flex_col().gap(scale::row(4.)).children(rows))
            .child(buttons)
            .test_support()
    }
}
