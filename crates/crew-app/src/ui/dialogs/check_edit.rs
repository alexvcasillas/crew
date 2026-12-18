//! Edit check: name, kind, command and how agents may call it, with a try on
//! the project folder that shows what an agent would get.

use crew_core::checks::{CUSTOM_PREFIX, Check, CheckKind, DEFAULT_TIMEOUT_SECS, Reading};
use crew_core::ids::ProjectId;
use crew_proto::{Request, TriedCheck};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::common::switch;
use super::super::settings::checks::{KINDS, command_text, reading_pill, runner_label};
use super::super::workspace::Workspace;
use super::{DialogKind, heading};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

pub const STOP_AFTER: [u64; 4] = [2, 5, 10, 30];

pub(crate) struct CheckEdit {
    pub project: ProjectId,
    /// The check's id when editing one; `None` adds a check.
    pub original: Option<String>,
    /// Kind, filter, limit, cache and reading as picked.
    pub check: Check,
    pub name: Entity<InputState>,
    pub command: Entity<InputState>,
    pub tried: Option<Result<TriedCheck, String>>,
    pub trying: bool,
    pub task: Option<Task<()>>,
}

pub fn kind_label(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Tests => "Tests",
        CheckKind::Build => "Build",
        CheckKind::Lint => "Lint",
        CheckKind::Typecheck => "Typecheck",
        CheckKind::Other => "Other",
    }
}

/// How agents call `check`: `run_tests`, or `run_check("lint")`.
pub fn agent_call(check: &Check) -> String {
    match check.kind {
        CheckKind::Tests => "run_tests".into(),
        CheckKind::Build => "run_build".into(),
        _ => format!("run_check(\"{}\")", check.call_name()),
    }
}

/// Why the check reads as it does, in the Reading row.
pub fn reading_note(check: &Check) -> String {
    let runner = runner_label(check);
    match check.reading {
        Reading::Structured if !check.report_flags.is_empty() => format!(
            "Crew adds {} to read {runner}'s own report.",
            check.report_flags.join(" ")
        ),
        Reading::Structured => format!("Crew reads {runner}'s own report."),
        Reading::Text => format!(
            "{runner} has no built-in report Crew can read, so this check reads {runner}'s text output. Crew adds nothing to the command."
        ),
        Reading::Basic => "Crew doesn't recognise this output, so agents get the error lines and the last 40 lines.".into(),
    }
}

/// "Passed in 38s · agents would get 1 line instead of 4,812".
pub fn tried_line(t: &TriedCheck) -> String {
    let lines = t.text.lines().count();
    let verb = if t.passed { "Passed" } else { "Failed" };
    let line_word = if lines == 1 { "line" } else { "lines" };
    format!(
        "{verb} in {} · agents would get {lines} {line_word} instead of {}",
        crew_core::checks::duration(t.secs),
        thousands(t.log_lines)
    )
}

pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn row(label: &'static str, note: Option<&str>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(ui_px(4.))
        .child(
            div()
                .text_size(scale::text(12.))
                .font_weight(weight(FontWeight::MEDIUM))
                .child(label),
        )
        .child(control)
        .children(note.map(|n| {
            div()
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .child(n.to_string())
        }))
}

fn seg(id: String, label: &str, on: bool) -> Stateful<Div> {
    super::super::settings::segment(id, label, on)
}

impl CheckEdit {
    /// The check as the fields say now.
    pub fn built(&self, cx: &App) -> Result<Check, String> {
        let name = self.name.read(cx).value().trim().to_string();
        let command: Vec<String> = self
            .command
            .read(cx)
            .value()
            .split_whitespace()
            .map(str::to_string)
            .collect();
        if name.is_empty() || command.is_empty() {
            return Err("A check needs a name and a command.".into());
        }
        let id = match &self.original {
            Some(id) => id.clone(),
            None => {
                let slug = crew_core::slug::slugify(&name, &|_| false);
                format!("{CUSTOM_PREFIX}{slug}")
            }
        };
        Ok(Check {
            id,
            name,
            command,
            ..self.check.clone()
        })
    }
}

impl Workspace {
    pub(crate) fn open_check_edit(
        &mut self,
        project: ProjectId,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loaded = self
            .settings
            .as_ref()
            .and_then(|s| s.projects.form.as_ref())
            .and_then(|f| f.checks.loaded.as_ref());
        let existing = id
            .as_ref()
            .and_then(|id| loaded?.checks.iter().find(|c| &c.id == id).cloned());
        let check = existing.clone().unwrap_or(Check {
            id: String::new(),
            name: String::new(),
            kind: CheckKind::Other,
            command: Vec::new(),
            package: None,
            runner: None,
            report_flags: Vec::new(),
            reading: Reading::Basic,
            allow_filter: false,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            cache: true,
            on: true,
        });
        let name = cx.new(|cx| InputState::new(window, cx).default_value(check.name.clone()));
        let command = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. make test")
                .default_value(command_text(&check))
        });
        self.show_dialog(
            DialogKind::CheckEdit(Box::new(CheckEdit {
                project,
                original: existing.map(|c| c.id),
                check,
                name,
                command,
                tried: None,
                trying: false,
                task: None,
            })),
            window,
            cx,
        );
    }

    fn check_edit(&mut self) -> Option<&mut CheckEdit> {
        match self.dialog.as_mut().map(|d| &mut d.kind) {
            Some(DialogKind::CheckEdit(e)) => Some(e),
            _ => None,
        }
    }

    fn change_check_edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Check)) {
        if let Some(e) = self.check_edit() {
            f(&mut e.check);
            e.tried = None;
        }
        cx.notify();
    }

    fn try_check_edit(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.check_edit() else { return };
        let built = e.built(cx);
        let project = e.project;
        let check = match built {
            Ok(c) => c,
            Err(err) => {
                e.tried = Some(Err(err));
                cx.notify();
                return;
            }
        };
        e.trying = true;
        e.tried = None;
        let answer = self.client.request(Request::TryCheck { project, check });
        let task = cx.spawn(async move |this, cx| {
            let tried = answer
                .await
                .and_then(|v| serde_json::from_value::<TriedCheck>(v).map_err(|e| e.to_string()));
            this.update(cx, |this, cx| {
                if let Some(e) = this.check_edit() {
                    e.trying = false;
                    e.tried = Some(tried);
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(e) = self.check_edit() {
            e.task = Some(task);
        }
        cx.notify();
    }

    pub(super) fn confirm_check_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.check_edit() else { return };
        let (project, original) = (e.project, e.original.clone());
        let built = e.built(cx);
        let check = match built {
            Ok(c) => c,
            Err(err) => {
                if let Some(open) = self.dialog.as_mut() {
                    open.error = Some(err);
                }
                cx.notify();
                return;
            }
        };
        let Some(loaded) = self
            .settings
            .as_ref()
            .and_then(|s| s.projects.form.as_ref())
            .and_then(|f| f.checks.loaded.as_ref())
        else {
            return;
        };
        let mut list = loaded.checks.clone();
        match original.and_then(|id| list.iter().position(|c| c.id == id)) {
            Some(i) => list[i] = check,
            None => {
                if list.iter().any(|c| c.id == check.id) {
                    if let Some(open) = self.dialog.as_mut() {
                        open.error = Some("A check with that name exists already.".into());
                    }
                    cx.notify();
                    return;
                }
                list.push(check);
            }
        }
        self.save_checks(project, Some(list), cx);
        self.dialog = None;
        window.close_dialog(cx);
    }

    pub(super) fn remove_check_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.check_edit() else { return };
        let project = e.project;
        let Some(id) = e.original.clone() else { return };
        self.remove_check(project, id, cx);
        self.dialog = None;
        window.close_dialog(cx);
    }

    pub(super) fn check_edit_body(
        &self,
        e: &CheckEdit,
        this: WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let state = self.state();
        let project = state
            .project(e.project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let shown = e.built(cx).unwrap_or_else(|_| e.check.clone());
        let title = if e.original.is_some() {
            "Edit check"
        } else {
            "Add a check"
        };
        let sub = format!("{project} · {}", e.check.name);
        let kinds: Vec<AnyElement> = KINDS
            .iter()
            .map(|k| {
                let k = *k;
                let this = this.clone();
                seg(
                    format!("check-edit-kind-{}", kind_label(k).to_lowercase()),
                    kind_label(k),
                    e.check.kind == k,
                )
                .on_click(move |_, _, cx| {
                    this.update(cx, |ws, cx| ws.change_check_edit(cx, |c| c.kind = k))
                        .ok();
                })
                .test_support()
                .into_any_element()
            })
            .collect();
        let filters: Vec<AnyElement> = [(false, "Nothing"), (true, "A test filter")]
            .into_iter()
            .map(|(on, label)| {
                let this = this.clone();
                seg(
                    format!("check-edit-filter-{on}"),
                    label,
                    e.check.allow_filter == on,
                )
                .on_click(move |_, _, cx| {
                    this.update(cx, |ws, cx| {
                        ws.change_check_edit(cx, |c| c.allow_filter = on)
                    })
                    .ok();
                })
                .test_support()
                .into_any_element()
            })
            .collect();
        let limits: Vec<AnyElement> = STOP_AFTER
            .iter()
            .map(|m| {
                let secs = m * 60;
                let this = this.clone();
                seg(
                    format!("check-edit-limit-{m}"),
                    &format!("{m} min"),
                    e.check.timeout_secs == secs,
                )
                .on_click(move |_, _, cx| {
                    this.update(cx, |ws, cx| {
                        ws.change_check_edit(cx, |c| c.timeout_secs = secs)
                    })
                    .ok();
                })
                .test_support()
                .into_any_element()
            })
            .collect();
        let example = {
            let mut c = shown.clone();
            c.report_flags.clear();
            c.argv("", Some("auth")).join(" ")
        };
        let call = agent_call(&shown);
        let detected = match e.check.runner {
            Some(_) => format!(
                "Runs in the thread's worktree. Detected runner: {}",
                runner_label(&e.check)
            ),
            None => "Runs in the thread's worktree.".into(),
        };
        let cache = e.check.cache;
        let cache_this = this.clone();
        let try_this = this.clone();
        let mono = |t: String| {
            div()
                .font_family(code_family())
                .text_size(scale::mono(12.))
                .child(t)
        };
        div()
            .flex()
            .flex_col()
            .gap(ui_px(12.))
            .child(heading(
                "check-edit-dialog",
                title.into(),
                Some(sub.clone().into_any_element()),
                format!("{title} {sub}"),
            ))
            .child(row(
                "Name",
                None,
                super::super::settings::control("check-edit-name", Input::new(&e.name)),
            ))
            .child(row(
                "Kind",
                Some("Picks the tool agents call"),
                super::super::settings::segmented(kinds),
            ))
            .child(
                div()
                    .id("check-edit-call")
                    .flex()
                    .gap(ui_px(6.))
                    .aria_label(format!("Agents call {call}"))
                    .child("Agents call")
                    .child(mono(call.clone()))
                    .test_support(),
            )
            .child(row(
                "Command",
                Some(&detected),
                div()
                    .font_family(code_family())
                    .child(super::super::settings::control(
                        "check-edit-command",
                        Input::new(&e.command),
                    )),
            ))
            .child(row(
                "Reading",
                Some("Use the runner's own report when it has one"),
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(4.))
                    .child(
                        div().child(
                            reading_pill("check-edit-reading", e.check.reading).test_support(),
                        ),
                    )
                    .child(
                        div()
                            .id("check-edit-reading-note")
                            .text_color(color("text-secondary"))
                            .aria_label(reading_note(&e.check))
                            .child(reading_note(&e.check))
                            .test_support(),
                    ),
            ))
            .child(row(
                "Agents can add",
                None,
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(4.))
                    .child(super::super::settings::segmented(filters))
                    .when(e.check.allow_filter, |col| {
                        col.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(ui_px(4.))
                                .text_color(color("text-tertiary"))
                                .child("For example")
                                .child(mono(format!("{call}(\"auth\")")))
                                .child("runs")
                                .child(mono(example))
                                .child(". Agents can't change the command."),
                        )
                    }),
            ))
            .child(row(
                "Stop after",
                None,
                super::super::settings::segmented(limits),
            ))
            .child(
                div()
                    .id("check-edit-cache")
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .cursor_pointer()
                    .role(Role::Switch)
                    .aria_label(format!(
                        "Answer from cache when nothing changed {}",
                        if cache { "on" } else { "off" }
                    ))
                    .child(switch(cache))
                    .child("Answer from cache when nothing changed")
                    .on_click(move |_, _, cx| {
                        cache_this
                            .update(cx, |ws, cx| {
                                ws.change_check_edit(cx, |c| c.cache = !c.cache)
                            })
                            .ok();
                    })
                    .test_support(),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .p(ui_px(10.))
                    .rounded(ui_px(6.))
                    .bg(color("surface-200"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .font_weight(weight(FontWeight::MEDIUM))
                                            .child("Try it"),
                                    )
                                    .child(
                                        div()
                                            .text_size(scale::text(12.))
                                            .text_color(color("text-tertiary"))
                                            .child("Runs once on the project folder"),
                                    ),
                            )
                            .child(
                                Button::new("check-edit-try")
                                    .outline()
                                    .small()
                                    .label("Run now")
                                    .loading(e.trying)
                                    .disabled(e.trying)
                                    .on_click(move |_, _, cx| {
                                        try_this.update(cx, |ws, cx| ws.try_check_edit(cx)).ok();
                                    }),
                            ),
                    )
                    .children(e.tried.as_ref().map(|t| {
                        match t {
                            Ok(t) => div()
                                .id("check-edit-tried")
                                .flex()
                                .flex_col()
                                .gap(ui_px(4.))
                                .aria_label(format!("{} {}", tried_line(t), t.text))
                                .child(
                                    div()
                                        .text_color(color(if t.passed {
                                            "success"
                                        } else {
                                            "danger"
                                        }))
                                        .child(tried_line(t)),
                                )
                                .child(mono(t.text.clone()).text_color(color("text-secondary")))
                                .test_support()
                                .into_any_element(),
                            Err(err) => div()
                                .id("check-edit-tried")
                                .text_color(color("danger"))
                                .aria_label(err.clone())
                                .child(err.clone())
                                .test_support()
                                .into_any_element(),
                        }
                    })),
            )
            .into_any_element()
    }
}
