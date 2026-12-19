//! Board 6: "Update available" on an agent added from the library, and the edited state.

use crew_core::ids::AgentId;
use crew_library::{Line, diff_counts, format_tokens, line_diff};
use crew_proto::{LibraryUpdate, Request};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::decode;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::motion::{after, ease_out_cubic, stagger};
use crate::ui::workspace::Workspace;

pub const TITLE: &str = "The library has a newer version";
pub const UNEDITED_BODY: &str = "Nothing changes in your copy until you update.";
pub const EDITED_BODY: &str =
    "You've changed this agent's instructions since you added it. Updating replaces your changes.";
pub const STAYS: &str = "Your name, runtime, model and permissions stay as they are.";
pub const HELP: &str = "Keep mine hides this notice until the library changes again.";

pub const LINE_FADE: std::time::Duration = std::time::Duration::from_millis(120);
pub const LINE_STEP: std::time::Duration = std::time::Duration::from_millis(30);
pub const COLLAPSE: std::time::Duration = std::time::Duration::from_millis(200);

#[cfg(test)]
thread_local! {
    pub static DIFFS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn diff(old: &str, new: &str) -> Vec<Line> {
    #[cfg(test)]
    DIFFS_MADE.with(|n| n.set(n.get() + 1));
    line_diff(old, new)
}

/// A notice's diffs, made when its update arrives rather than on every redraw.
pub(crate) struct UpdateDiff {
    of: LibraryUpdate,
    theirs: Vec<Line>,
    mine: Vec<Line>,
    theirs_shown: Vec<bool>,
    mine_shown: Vec<bool>,
    counts: (usize, usize),
}

impl UpdateDiff {
    fn of(u: &LibraryUpdate) -> Self {
        let theirs = diff(&u.old_text, &u.new_text);
        let mine = if u.edited {
            diff(&u.old_text, &u.mine_text)
        } else {
            Vec::new()
        };
        Self {
            of: u.clone(),
            counts: diff_counts(&theirs),
            theirs_shown: shown(&theirs),
            mine_shown: shown(&mine),
            theirs,
            mine,
        }
    }
}

/// Unchanged lines kept around each change.
const CONTEXT: usize = 3;

/// Which diff lines show: each change with `CONTEXT` lines around it.
pub fn shown(lines: &[Line]) -> Vec<bool> {
    #[cfg(test)]
    DIFFS_MADE.with(|n| n.set(n.get() + 1));
    let changed: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !matches!(l, Line::Same(_)))
        .map(|(i, _)| i)
        .collect();
    (0..lines.len())
        .map(|i| changed.iter().any(|&c| c.abs_diff(i) <= CONTEXT))
        .collect()
}

pub fn sizes(u: &LibraryUpdate) -> String {
    format!(
        "{} → {} tokens",
        format_tokens(u.old_tokens),
        format_tokens(u.new_tokens)
    )
}

#[cfg(target_os = "macos")]
pub fn added_on(ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(String::new, |d| d.format("%b %-d").to_string())
}

impl Workspace {
    pub(crate) fn load_library_updates(&mut self, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::LibraryUpdates);
        cx.spawn(async move |this, cx| {
            let Ok(updates) = decode::<Vec<LibraryUpdate>>(answer.await) else {
                return;
            };
            this.update(cx, |this, cx| {
                this.library_updates = updates;
                this.refresh_update_diffs();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Keeps the diffs whose texts didn't change, including the one collapsing away.
    fn refresh_update_diffs(&mut self) {
        let old = std::mem::take(&mut self.update_diffs);
        self.update_diffs = self
            .library_updates
            .iter()
            .chain(self.update_collapse.as_ref())
            .map(|u| {
                old.iter()
                    .find(|d| d.of == *u)
                    .cloned()
                    .unwrap_or_else(|| std::rc::Rc::new(UpdateDiff::of(u)))
            })
            .collect();
    }

    /// The update for `agent`, while it is still in the crew.
    pub(crate) fn library_update(&self, agent: AgentId) -> Option<&LibraryUpdate> {
        self.state()
            .agent(agent)
            .filter(|a| a.deleted_at.is_none())?;
        self.library_updates.iter().find(|u| u.agent == agent)
    }

    fn answer_update(
        &mut self,
        agent: AgentId,
        keep: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_agent_save(cx);
        let Some(u) = self.library_update(agent).cloned() else {
            return;
        };
        let mine = self.instructions_to_be(agent, cx).unwrap_or_default();
        if !keep && !u.edited && mine != u.old_text {
            if let Some(x) = self.library_updates.iter_mut().find(|x| x.agent == agent) {
                x.edited = true;
                x.mine_text = mine;
            }
            self.refresh_update_diffs();
            cx.notify();
            return;
        }
        let request = if keep {
            Request::KeepLibraryVersion {
                agent,
                hash: u.hash.clone(),
            }
        } else {
            Request::ApplyLibraryUpdate {
                agent,
                replace_edits: u.edited,
                hash: u.hash.clone(),
            }
        };
        self.update_busy = Some(agent);
        self.update_error = None;
        let saved = self.agent_saves.when_idle();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(saved) = saved {
                saved.await.ok();
            }
            let Ok(answer) = this.update(cx, |this, _| this.client.request(request)) else {
                return;
            };
            let result = answer.await;
            this.update_in(cx, |this, window, cx| {
                this.update_busy = None;
                match result {
                    Ok(_) => {
                        this.library_updates.retain(|x| x.agent != agent);
                        if keep {
                            this.update_collapse = Some(u.clone());
                            cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(COLLAPSE).await;
                                this.update(cx, |this, cx| {
                                    if this
                                        .update_collapse
                                        .as_ref()
                                        .is_some_and(|c| c.agent == agent)
                                    {
                                        this.update_collapse = None;
                                        this.refresh_update_diffs();
                                        cx.notify();
                                    }
                                })
                                .ok();
                            })
                            .detach();
                        } else {
                            this.show_new_instructions(agent, &u.new_text, window, cx);
                        }
                    }
                    Err(e) => this.update_error = Some(e),
                }
                this.refresh_update_diffs();
                this.load_library_updates(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn render_update_dot(&self, agent: AgentId) -> Option<AnyElement> {
        self.library_update(agent)?;
        Some(
            div()
                .id(SharedString::from(format!("update-dot-{agent}")))
                .flex_none()
                .size(ui_px(6.))
                .rounded_full()
                .bg(color("accent-blue"))
                .aria_label("Update available")
                .test_support()
                .into_any_element(),
        )
    }

    pub(crate) fn render_update_badge(&self, agent: AgentId) -> Option<AnyElement> {
        let u = self.library_update(agent)?;
        let edited = u.edited.then(|| {
            div()
                .px(ui_px(6.))
                .rounded(ui_px(3.))
                .border_1()
                .border_color(color("warning-border"))
                .text_color(color("warning"))
                .text_size(scale::text(11.))
                .child("You edited it")
        });
        Some(
            div()
                .flex()
                .gap(ui_px(6.))
                .child(
                    div()
                        .id("update-badge")
                        .px(ui_px(6.))
                        .rounded(ui_px(3.))
                        .border_1()
                        .border_color(color("info-border"))
                        .text_color(color("accent-blue"))
                        .text_size(scale::text(11.))
                        .aria_label("Update available")
                        .child("Update available")
                        .test_support(),
                )
                .children(edited)
                .into_any_element(),
        )
    }

    /// `prefix` names the rows; `added` marks what the right side added.
    fn diff_rows(
        &self,
        lines: &[Line],
        keep: &[bool],
        prefix: &str,
        added: &'static str,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let mut folded = 0;
        for (i, line) in lines.iter().enumerate() {
            if !keep[i] {
                folded += 1;
                continue;
            }
            if folded > 0 {
                rows.push(fold_row(folded));
                folded = 0;
            }
            let (mark, text, token) = match line {
                Line::Same(t) => (" ", t, None),
                Line::Added(t) if added == "~" => (added, t, Some(("warning", "warning-subtle"))),
                Line::Added(t) => (added, t, Some(("success", "success-subtle"))),
                Line::Removed(t) => ("−", t, Some(("danger", "danger-border"))),
            };
            let id = format!("{prefix}-{}", i + 1);
            let delay = stagger(rows.len(), LINE_STEP, 12);
            let row = div()
                .id(SharedString::from(id.clone()))
                .flex()
                .gap(ui_px(8.))
                .px(ui_px(10.))
                .when_some(token, |row, (fg, bg)| {
                    row.text_color(color(fg)).bg(color(bg).opacity(0.25))
                })
                .aria_label(format!("{mark}{text}"))
                .child(div().w(ui_px(10.)).flex_none().child(mark))
                .child(div().flex_1().min_w_0().child(text.clone()))
                .test_support();
            rows.push(
                after(
                    SharedString::from(format!("{id}-fade")),
                    id,
                    row,
                    delay,
                    LINE_FADE,
                    |row, t| row.opacity(t),
                )
                .into_any_element(),
            );
        }
        if folded > 0 {
            rows.push(fold_row(folded));
        }
        rows
    }

    pub(crate) fn render_update_notice(
        &self,
        agent: AgentId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let collapsing = self.update_collapse.as_ref().filter(|u| u.agent == agent);
        let u = self.library_update(agent).or(collapsing)?;
        let d = self
            .update_diffs
            .iter()
            .find(|d| d.of == *u)
            .cloned()
            .unwrap_or_else(|| std::rc::Rc::new(UpdateDiff::of(u)));
        let (plus, minus) = d.counts;
        let busy = self.update_busy == Some(agent);
        let panel_head = |title: &'static str, sub: &'static str, right: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .px(ui_px(14.))
                .py(scale::row(8.))
                .border_b_1()
                .border_color(color("border-100"))
                .text_size(scale::text(11.))
                .child(
                    div()
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .text_color(color("text-secondary"))
                        .child(title),
                )
                .child(div().flex_1().text_color(color("text-tertiary")).child(sub))
                .child(right)
        };
        let counts = div()
            .flex()
            .gap(ui_px(6.))
            .font_family(code_family())
            .child(
                div()
                    .id("update-added-count")
                    .text_color(color("success"))
                    .aria_label(format!("+{plus}"))
                    .child(format!("+{plus}"))
                    .test_support(),
            )
            .child(
                div()
                    .id("update-removed-count")
                    .text_color(color("danger"))
                    .aria_label(format!("−{minus}"))
                    .child(format!("−{minus}"))
                    .test_support(),
            )
            .into_any_element();
        let theirs = div()
            .id("update-theirs")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .aria_label(u.new_text.clone())
            .child(panel_head("LIBRARY TEXT, NEW", "", counts))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .py(scale::row(8.))
                    .font_family(code_family())
                    .text_size(scale::mono(12.))
                    .children(self.diff_rows(&d.theirs, &d.theirs_shown, "update-line", "+")),
            )
            .test_support();
        let body: AnyElement = if u.edited {
            div()
                .flex()
                .child(
                    div()
                        .id("update-mine")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .border_r_1()
                        .border_color(color("border-100"))
                        .aria_label(u.mine_text.clone())
                        .child(panel_head(
                            "YOUR TEXT",
                            "Replaced if you update",
                            div().into_any_element(),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .py(scale::row(8.))
                                .font_family(code_family())
                                .text_size(scale::mono(12.))
                                .children(self.diff_rows(
                                    &d.mine,
                                    &d.mine_shown,
                                    "update-mine-line",
                                    "~",
                                )),
                        )
                        .test_support(),
                )
                .child(theirs)
                .into_any_element()
        } else {
            theirs.into_any_element()
        };
        let keep = Button::new("update-keep")
            .outline()
            .small()
            .label("Keep mine")
            .disabled(busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.answer_update(agent, true, window, cx);
            }));
        let apply = if u.edited {
            Button::new("update-apply-replace")
                .primary()
                .small()
                .label("Update and replace my edits")
        } else {
            Button::new("update-apply")
                .primary()
                .small()
                .label("Update")
        }
        .disabled(busy)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.answer_update(agent, false, window, cx);
        }));
        #[cfg(target_os = "macos")]
        let added = format!("Added from the library on {}", added_on(u.added_at_ms));
        #[cfg(not(target_os = "macos"))]
        let added = String::from("Added from the library");
        Some(
            div()
                .flex()
                .flex_col()
                .gap(ui_px(8.))
                .pb(scale::row(16.))
                .child(
                    div()
                        .id("update-added-on")
                        .text_size(scale::text(12.))
                        .text_color(color("text-secondary"))
                        .aria_label(added.clone())
                        .child(added)
                        .test_support(),
                )
                .child(
                    div()
                        .id("update-notice")
                        .flex()
                        .flex_col()
                        .rounded(ui_px(8.))
                        .border_1()
                        .border_color(color("accent-blue"))
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .gap(ui_px(12.))
                                .px(ui_px(16.))
                                .py(scale::row(12.))
                                .bg(color("info-subtle"))
                                .border_b_1()
                                .border_color(color("border-100"))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .gap(ui_px(2.))
                                        .child(
                                            div()
                                                .id("update-title")
                                                .font_weight(weight(FontWeight::SEMIBOLD))
                                                .aria_label(TITLE)
                                                .child(TITLE)
                                                .test_support(),
                                        )
                                        .child({
                                            let body =
                                                if u.edited { EDITED_BODY } else { UNEDITED_BODY };
                                            div()
                                                .id(if u.edited {
                                                    "update-edited-note"
                                                } else {
                                                    "update-body"
                                                })
                                                .text_size(scale::text(12.))
                                                .text_color(color("text-secondary"))
                                                .aria_label(body)
                                                .child(body)
                                                .test_support()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_end()
                                        .text_size(scale::text(11.))
                                        .child(
                                            div().text_color(color("text-secondary")).child("Size"),
                                        )
                                        .child({
                                            let text = sizes(u);
                                            div()
                                                .id("update-sizes")
                                                .font_family(code_family())
                                                .aria_label(text.clone())
                                                .child(text)
                                                .test_support()
                                        }),
                                ),
                        )
                        .child(body)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_px(8.))
                                .px(ui_px(16.))
                                .py(scale::row(10.))
                                .border_t_1()
                                .border_color(color("border-100"))
                                .child(
                                    div()
                                        .id("update-stays")
                                        .flex_1()
                                        .text_size(scale::text(12.))
                                        .text_color(color("text-secondary"))
                                        .aria_label(STAYS)
                                        .child(STAYS)
                                        .test_support(),
                                )
                                .child(keep)
                                .child(apply),
                        )
                        .test_support(),
                )
                .when_some(self.update_error.clone(), |col, e| {
                    col.child(
                        div()
                            .id("update-error")
                            .text_size(scale::text(12.))
                            .text_color(color("danger"))
                            .aria_label(e.clone())
                            .child(e)
                            .test_support(),
                    )
                })
                .child(
                    div()
                        .id("update-help")
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .aria_label(HELP)
                        .child(HELP)
                        .test_support(),
                )
                .into_any_element(),
        )
        .map(|notice| {
            let height = self.update_height.clone();
            let measured = div().relative().child(notice).child(
                canvas(
                    move |bounds, _, _| height.set(bounds.size.height.as_f32()),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
            match collapsing {
                None => measured.into_any_element(),
                Some(_) => {
                    let from = self.update_height.get();
                    record_slide("update-collapse", from);
                    div()
                        .id("update-collapse")
                        .overflow_hidden()
                        .child(measured)
                        .test_support()
                        .with_animation(
                            "update-collapse-run",
                            Animation::new(COLLAPSE).with_easing(ease_out_cubic),
                            move |d, t| {
                                record_phase("update-collapse", t);
                                d.h(px(from * (1. - t))).opacity(1. - t)
                            },
                        )
                        .into_any_element()
                }
            }
        })
    }
}

#[cfg(test)]
fn record_phase(key: &str, t: f32) {
    crate::ui::common::test_motion::PHASES.with(|p| p.borrow_mut().insert(key.to_string(), t));
}

#[cfg(not(test))]
fn record_phase(_: &str, _: f32) {}

#[cfg(test)]
fn record_slide(key: &str, from: f32) {
    crate::ui::common::test_motion::SLIDES
        .with(|s| s.borrow_mut().insert(key.to_string(), (from, 0.)));
}

#[cfg(not(test))]
fn record_slide(_: &str, _: f32) {}

fn fold_row(n: usize) -> AnyElement {
    div()
        .px(ui_px(10.))
        .text_color(color("text-tertiary"))
        .child(match n {
            1 => "⋯ 1 unchanged line".to_string(),
            n => format!("⋯ {n} unchanged lines"),
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use crew_library::line_diff;

    #[test]
    fn only_changes_and_their_context_show() {
        let old = (1..=20).map(|i| format!("l{i}\n")).collect::<String>();
        let new = old.replace("l10\n", "ten\n");
        let shown = super::shown(&line_diff(&old, &new));
        let at: Vec<usize> = (0..shown.len()).filter(|&i| shown[i]).collect();
        assert_eq!(at, (6..=13).collect::<Vec<_>>());
    }
}
