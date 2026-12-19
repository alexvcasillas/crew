//! Projects › Checks: what agents run through Crew, how Crew reads each, and
//! what detection found or changed. Crew only reads files to find them.

use crew_core::checks::{Check, CheckKind, CheckRun, CheckState, Reading, Suggestion, duration};
use crew_core::ids::ProjectId;
use crew_proto::{CheckChange, ProjectChecks, Request};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::help;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::common::{ago, now_ms, switch};
use crate::ui::workspace::Workspace;

pub const INTRO: &str = "Agents run these through Crew and get a short summary instead of the whole output. Commands run in the thread's worktree, at your agents' priority.";
pub const BASIC_NOTE: &str =
    "Crew doesn't recognise this output, so agents get the error lines and the last 40 lines.";
pub const NO_CHECKS: &str = "Crew didn't find a test, build or lint command here. Agents can still run commands in their shell, and read the full output.";
pub const SERVER_OFF: &str = "Looks like a server that keeps running, so it's off";
pub const BROKEN_NOTE: &str =
    "The agent was told the check is broken and to ask you. Nothing else ran.";
pub const COLUMNS: [&str; 6] = [
    "Check",
    "Command",
    "How Crew reads it",
    "Last run",
    "Summary size",
    "Actions",
];
const LEGEND: [(Reading, &str); 3] = [
    (Reading::Structured, "a built-in JSON or JUnit report"),
    (Reading::Text, "a known text format"),
    (Reading::Basic, "error lines plus the last 40 lines"),
];

/// Projects › Checks, while the project's form is open.
#[derive(Default)]
pub struct ChecksPanel {
    pub loaded: Option<ProjectChecks>,
    pub error: Option<String>,
    /// A suggestion just dismissed, shown with Undo.
    pub just_dismissed: Option<String>,
    pub first_look_hidden: bool,
    pub changes_hidden: bool,
    pub reviewing: bool,
    pub(crate) load: Option<Task<()>>,
}

pub fn reading_name(r: Reading) -> &'static str {
    match r {
        Reading::Structured => "Structured",
        Reading::Text => "Text",
        Reading::Basic => "Basic",
    }
}

/// Text and fill: the success, info and warning tokens.
fn reading_tokens(r: Reading) -> (&'static str, &'static str) {
    match r {
        Reading::Structured => ("success", "success-subtle"),
        Reading::Text => ("accent-blue", "info-subtle"),
        Reading::Basic => ("warning", "warning-subtle"),
    }
}

pub fn reading_pill(id: impl Into<SharedString>, r: Reading) -> Stateful<Div> {
    let (fg, bg) = reading_tokens(r);
    div()
        .id(ElementId::Name(id.into()))
        .flex_none()
        .px(ui_px(6.))
        .rounded(ui_px(4.))
        .bg(color(bg))
        .text_color(color(fg))
        .text_size(scale::text(11.))
        .font_weight(weight(FontWeight::MEDIUM))
        .aria_label(reading_name(r))
        .child(reading_name(r))
}

pub fn runner_label(check: &Check) -> String {
    match check.runner {
        Some(r) => r.label().to_string(),
        None => "unknown runner".into(),
    }
}

pub fn command_text(check: &Check) -> String {
    check.command.join(" ")
}

/// The script a `pnpm run test` check runs, else its whole command.
pub fn script_of(check: &Check) -> String {
    match check.command.as_slice() {
        [pm, run, script]
            if run == "run" && matches!(pm.as_str(), "pnpm" | "npm" | "yarn" | "bun") =>
        {
            script.clone()
        }
        _ => command_text(check),
    }
}

/// `~310`, `~18k`, `~2.1M`.
pub fn approx(n: u64) -> String {
    match n {
        0..1000 => {
            let step = if n < 100 { 1 } else { 10 };
            format!("~{}", (n + step / 2) / step * step)
        }
        1000..1_000_000 => format!("~{}k", (n + 500) / 1000),
        _ => {
            let tenths = (n + 50_000) / 100_000;
            match tenths % 10 {
                0 => format!("~{}M", tenths / 10),
                d => format!("~{}.{d}M", tenths / 10),
            }
        }
    }
}

/// "Failed · 2 of 314", "Passed · 1m 12s" or "Never run", and when.
pub fn last_run_text(run: Option<&CheckRun>, now: i64) -> (String, String) {
    let Some(run) = run else {
        return ("Never run".into(), "–".into());
    };
    let dur = duration(run.secs);
    let what = match run.state {
        CheckState::Failed if run.cant_start.is_some() => "Couldn't start".to_string(),
        CheckState::Failed if run.total > 0 => {
            format!("Failed · {} of {}", run.failures, run.total)
        }
        CheckState::Failed => format!("Failed · {dur}"),
        CheckState::Passed => format!("Passed · {dur}"),
        CheckState::Stopped => format!("Stopped after {dur}"),
        CheckState::Running => "Running".into(),
    };
    let when = if (now - run.started_at_ms) >= 24 * 3600 * 1000
        && (now - run.started_at_ms) < 48 * 3600 * 1000
    {
        "yesterday".into()
    } else {
        ago(run.started_at_ms, now)
    };
    (what, when)
}

pub fn size_text(run: Option<&CheckRun>) -> String {
    match run {
        Some(r) if r.tokens_full > 0 => format!(
            "{} instead of {}",
            approx(r.tokens_summary),
            approx(r.tokens_full)
        ),
        _ => "–".into(),
    }
}

/// One line of the "package.json changed" notice: text pieces, `true` in code.
pub fn change_line(
    change: &CheckChange,
    stored: &[Check],
    detected: &[Check],
) -> Vec<(String, bool)> {
    match change {
        CheckChange::Added { check } => {
            let runs = match check.runner {
                Some(r) => format!(" runs {}. Add it as a check?", r.label()),
                None => ". Add it as a check?".into(),
            };
            vec![
                ("New script ".into(), false),
                (script_of(check), true),
                (runs, false),
            ]
        }
        CheckChange::RunnerChanged { id, from, to } => {
            let new = detected.iter().find(|c| &c.id == id);
            let name = new.map(|c| c.name.clone()).unwrap_or_else(|| id.clone());
            let script = new.map(script_of).unwrap_or_else(|| id.clone());
            let mut line = vec![
                (script, true),
                (
                    format!(" now runs {} instead of {}.", to.label(), from.label()),
                    false,
                ),
            ];
            if let Some(new) = new {
                line.push((
                    format!(" {name} will read as {}", reading_name(new.reading)),
                    false,
                ));
                match new.report_flags.first() {
                    Some(flag) => {
                        line.push((" with ".into(), false));
                        line.push((flag.clone(), true));
                        line.push((".".into(), false));
                    }
                    None => line.push((".".into(), false)),
                }
            }
            line
        }
        CheckChange::Removed { id } => {
            let old = stored.iter().find(|c| &c.id == id);
            let name = old.map(|c| c.name.clone()).unwrap_or_else(|| id.clone());
            vec![
                ("Script ".into(), false),
                (old.map(script_of).unwrap_or_else(|| id.clone()), true),
                (
                    format!(" was removed. The {name} check can't run anymore."),
                    false,
                ),
            ]
        }
    }
}

/// `list` with `change` made, taking new and changed checks from `detected`.
pub fn apply_change(list: &mut Vec<Check>, change: &CheckChange, detected: &[Check]) {
    match change {
        CheckChange::Added { check } => {
            if !list.iter().any(|c| c.id == check.id) {
                list.push(check.clone());
            }
        }
        CheckChange::RunnerChanged { id, .. } => {
            if let (Some(old), Some(new)) = (
                list.iter_mut().find(|c| &c.id == id),
                detected.iter().find(|c| &c.id == id),
            ) {
                old.command = new.command.clone();
                old.runner = new.runner;
                old.report_flags = new.report_flags.clone();
                old.reading = new.reading;
                old.allow_filter = new.allow_filter;
            }
        }
        CheckChange::Removed { id } => list.retain(|c| &c.id != id),
    }
}

/// The package a suggestion installs: the last word of its command.
pub fn package_of(s: &Suggestion) -> String {
    s.command
        .iter()
        .rev()
        .find(|w| !w.starts_with('-'))
        .cloned()
        .unwrap_or_default()
}

pub fn counted(n: usize, one: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    }
}

/// A table column: a fixed width, or the rest of the row when `w` is 0.
fn column<E: Styled>(el: E, w: f32) -> E {
    if w == 0. {
        el.flex_1().min_w_0()
    } else {
        el.w(ui_px(w)).flex_none()
    }
}

fn mono(text: impl Into<SharedString>) -> Div {
    div()
        .font_family(code_family())
        .text_size(scale::mono(12.))
        .child(text.into())
}

fn card(id: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex()
        .flex_col()
        .gap(ui_px(8.))
        .p(ui_px(12.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color("border-100"))
        .bg(color("surface-100"))
}

fn card_title(title: String, sub: String) -> impl IntoElement {
    div()
        .id(ElementId::Name(format!("card-title-{title}").into()))
        .flex()
        .flex_col()
        .aria_label(format!("{title} {sub}"))
        .child(div().font_weight(weight(FontWeight::SEMIBOLD)).child(title))
        .child(help(sub))
        .test_support()
}

fn pieces(line: Vec<(String, bool)>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .children(line.into_iter().map(|(text, code)| {
            if code {
                mono(text)
                    .text_color(color("text-primary"))
                    .into_any_element()
            } else {
                div().child(text).into_any_element()
            }
        }))
}

impl Workspace {
    fn checks_panel(&mut self, project: ProjectId) -> Option<&mut ChecksPanel> {
        self.settings
            .as_mut()
            .and_then(|s| s.projects.form.as_mut())
            .filter(|f| f.project == project)
            .map(|f| &mut f.checks)
    }

    pub(crate) fn load_checks(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::ProjectChecks { project });
        let task = cx.spawn(async move |this, cx| {
            let got = answer.await.and_then(|v| {
                serde_json::from_value::<ProjectChecks>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                if let Some(panel) = this.checks_panel(project) {
                    match got {
                        Ok(loaded) => {
                            panel.loaded = Some(loaded);
                            panel.error = None;
                        }
                        Err(e) => panel.error = Some(e),
                    }
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(panel) = self.checks_panel(project) {
            panel.load = Some(task);
        }
    }

    /// Saves `checks`, `None` to follow detection again, then reads them back.
    pub(crate) fn save_checks(
        &mut self,
        project: ProjectId,
        checks: Option<Vec<Check>>,
        cx: &mut Context<Self>,
    ) {
        let answer = self
            .client
            .request(Request::SetProjectChecks { project, checks });
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(_) => this.load_checks(project, cx),
                    Err(e) => {
                        if let Some(panel) = this.checks_panel(project) {
                            panel.error = Some(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn shown_checks(&self, project: ProjectId) -> Option<&ProjectChecks> {
        self.settings
            .as_ref()?
            .projects
            .form
            .as_ref()
            .filter(|f| f.project == project)?
            .checks
            .loaded
            .as_ref()
    }

    fn edit_check_list(
        &mut self,
        project: ProjectId,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Vec<Check>, &ProjectChecks),
    ) {
        let Some(loaded) = self.shown_checks(project) else {
            return;
        };
        let mut list = loaded.checks.clone();
        edit(&mut list, loaded);
        self.save_checks(project, Some(list), cx);
    }

    fn toggle_check(&mut self, project: ProjectId, id: String, cx: &mut Context<Self>) {
        self.edit_check_list(project, cx, |list, _| {
            if let Some(c) = list.iter_mut().find(|c| c.id == id) {
                c.on = !c.on;
            }
        });
    }

    pub(crate) fn remove_check(&mut self, project: ProjectId, id: String, cx: &mut Context<Self>) {
        self.edit_check_list(project, cx, |list, _| list.retain(|c| c.id != id));
    }

    fn apply_check_changes(
        &mut self,
        project: ProjectId,
        only: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.edit_check_list(project, cx, |list, loaded| {
            for (i, change) in loaded.changes.iter().enumerate() {
                if only.is_none_or(|o| o == i) {
                    apply_change(list, change, &loaded.detected);
                }
            }
        });
    }

    fn dismiss_check_suggestion(
        &mut self,
        project: ProjectId,
        id: String,
        dismissed: bool,
        cx: &mut Context<Self>,
    ) {
        let req = if dismissed {
            Request::DismissSuggestion {
                project,
                id: id.clone(),
            }
        } else {
            Request::UndismissSuggestion {
                project,
                id: id.clone(),
            }
        };
        if let Some(panel) = self.checks_panel(project) {
            panel.just_dismissed = dismissed.then_some(id);
        }
        let answer = self.client.request(req);
        cx.spawn(async move |this, cx| {
            let _ = answer.await;
            this.update(cx, |this, cx| this.load_checks(project, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    fn checks_panel_flag(
        &mut self,
        project: ProjectId,
        cx: &mut Context<Self>,
        set: impl FnOnce(&mut ChecksPanel),
    ) {
        if let Some(panel) = self.checks_panel(project) {
            set(panel);
        }
        cx.notify();
    }

    pub(super) fn render_checks_tab(
        &self,
        project: ProjectId,
        panel: &ChecksPanel,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state();
        let name = state
            .project(project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let Some(loaded) = &panel.loaded else {
            return div()
                .id("checks-tab")
                .child(match &panel.error {
                    Some(e) => help(e.clone()).into_any_element(),
                    None => help("Looking for checks…").into_any_element(),
                })
                .test_support()
                .into_any_element();
        };
        let now = now_ms();
        let mut col = div()
            .id("checks-tab")
            .flex()
            .flex_col()
            .gap(ui_px(16.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(ui_px(12.))
                    .child(div().flex_1().min_w_0().child(help(INTRO)))
                    .child(
                        Button::new("checks-rescan")
                            .outline()
                            .small()
                            .label("Rescan")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.load_checks(project, cx);
                            })),
                    )
                    .child(
                        Button::new("checks-add")
                            .outline()
                            .small()
                            .icon(IconName::Plus)
                            .label("Add a check")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_check_edit(project, None, window, cx);
                            })),
                    ),
            );
        if let Some(e) = &panel.error {
            col = col.child(super::form_error("checks-error", e.clone()));
        }
        if !loaded.stored && !panel.first_look_hidden && !loaded.checks.is_empty() {
            col = col.child(self.render_checks_first_look(project, &name, loaded, cx));
        }
        if !loaded.changes.is_empty() && !panel.changes_hidden {
            col = col.child(self.render_check_changes(project, &name, loaded, panel.reviewing, cx));
        }
        for run in &loaded.last_runs {
            if let Some(why) = &run.cant_start
                && loaded.checks.iter().any(|c| c.id == run.check_id)
            {
                col = col.child(self.render_check_broken(project, &name, run, why, now, cx));
            }
        }
        for s in loaded.suggestions.iter().filter(|s| s.missing.is_some()) {
            col = col.child(self.render_check_missing(project, &name, s, loaded, cx));
        }
        if loaded.checks.is_empty() {
            col = col.child(
                card("checks-none")
                    .child(card_title(
                        "No checks yet".into(),
                        format!("{name} · a folder with no manifest"),
                    ))
                    .child(div().text_color(color("text-secondary")).child(NO_CHECKS))
                    .child(
                        div().child(
                            Button::new("checks-none-add")
                                .outline()
                                .small()
                                .label("Add a check")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_check_edit(project, None, window, cx);
                                })),
                        ),
                    )
                    .test_support(),
            );
            return col.test_support().into_any_element();
        }
        let week = &loaded.week;
        let stat =
            |id: &'static str, label: &'static str, value: String, note: Option<&'static str>| {
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .p(ui_px(10.))
                    .rounded(ui_px(6.))
                    .bg(color("surface-200"))
                    .aria_label(format!("{label} {value}"))
                    .child(help(label))
                    .child(
                        div()
                            .text_size(scale::text(18.))
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .child(value),
                    )
                    .children(note.map(help))
                    .test_support()
            };
        col = col.child(
            div()
                .flex()
                .gap(ui_px(8.))
                .child(stat(
                    "checks-week",
                    "Checks this week",
                    week.checks.to_string(),
                    None,
                ))
                .child(stat(
                    "checks-cached",
                    "Answered from cache",
                    week.cached.to_string(),
                    Some("nothing had changed"),
                ))
                .child(stat(
                    "checks-kept",
                    "Kept out of agents' context",
                    format!(
                        "{} tokens",
                        approx(week.tokens_full.saturating_sub(week.tokens_summary))
                    ),
                    None,
                )),
        );
        let widths = [110., 0., 110., 130., 140., 56.];
        let header = div()
            .flex()
            .gap(ui_px(8.))
            .text_size(scale::text(11.))
            .text_color(color("text-tertiary"))
            .children(
                COLUMNS
                    .iter()
                    .zip(widths)
                    .map(|(c, w)| column(div(), w).child(*c)),
            );
        let mut table = div()
            .id("checks-table")
            .flex()
            .flex_col()
            .gap(ui_px(6.))
            .child(header);
        for check in &loaded.checks {
            let run = loaded.last_runs.iter().find(|r| r.check_id == check.id);
            table = table.child(self.render_check_row(project, check, run, widths, now, cx));
            for s in loaded
                .suggestions
                .iter()
                .filter(|s| s.check_id == check.id && s.missing.is_none())
            {
                table = table.child(self.render_check_suggestion(project, s, cx));
            }
            if panel.just_dismissed.as_ref().is_some_and(|id| {
                loaded.dismissed.contains(id) && id.starts_with(&format!("{}:", check.id))
            }) {
                let id = panel.just_dismissed.clone().unwrap_or_default();
                table = table.child(self.render_check_dismissed(project, &name, check, &id, cx));
            }
            if check.reading == Reading::Basic {
                table = table.child(self.render_check_basic_note(project, check, cx));
            }
        }
        col = col.child(table.test_support());
        col = col.child(
            div()
                .flex()
                .flex_wrap()
                .gap(ui_px(12.))
                .children(LEGEND.iter().map(|(r, text)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(6.))
                        .child(
                            reading_pill(format!("checks-legend-{}", reading_name(*r)), *r)
                                .test_support(),
                        )
                        .child(help(*text))
                })),
        );
        let manifest = loaded
            .manifest
            .clone()
            .unwrap_or_else(|| "the project".into());
        col.child(help(format!(
            "Found in {manifest} when you added the project. Crew looks again when package.json, Cargo.toml, pyproject.toml, go.mod or a Makefile changes. It never runs anything to find them."
        )))
        .test_support()
        .into_any_element()
    }

    fn render_check_row(
        &self,
        project: ProjectId,
        check: &Check,
        run: Option<&CheckRun>,
        widths: [f32; 6],
        now: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = check.id.clone();
        let (last, when) = last_run_text(run, now);
        let on = check.on;
        let toggle_id = id.clone();
        let edit_id = id.clone();
        div()
            .id(SharedString::from(format!("check-row-{id}")))
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .py(ui_px(6.))
            .border_t_1()
            .border_color(color("border-100"))
            .aria_label(format!("{} {}", check.name, command_text(check)))
            .child(
                div()
                    .w(ui_px(widths[0]))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(ui_px(2.))
                    .child(
                        div()
                            .font_weight(weight(FontWeight::MEDIUM))
                            .child(check.name.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("check-on-{id}")))
                            .flex()
                            .items_center()
                            .gap(ui_px(4.))
                            .cursor_pointer()
                            .role(Role::Switch)
                            .aria_label(if on { "On" } else { "Off" })
                            .child(switch(on))
                            .child(help(if on { "On" } else { "Off" }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_check(project, toggle_id.clone(), cx);
                            }))
                            .test_support(),
                    ),
            )
            .child(
                column(div(), widths[1])
                    .flex()
                    .flex_col()
                    .child(mono(command_text(check)).truncate())
                    .child(help(runner_label(check))),
            )
            .child(
                div()
                    .w(ui_px(widths[2]))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(
                        reading_pill(format!("check-reading-{id}"), check.reading).test_support(),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("check-last-{id}")))
                    .w(ui_px(widths[3]))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .aria_label(last.clone())
                    .child(last)
                    .child(help(when))
                    .test_support(),
            )
            .child(
                div()
                    .id(SharedString::from(format!("check-size-{id}")))
                    .w(ui_px(widths[4]))
                    .flex_none()
                    .aria_label(size_text(run))
                    .child(size_text(run))
                    .test_support(),
            )
            .child(
                div().w(ui_px(widths[5])).flex_none().child(
                    Button::new(SharedString::from(format!("check-edit-{id}")))
                        .ghost()
                        .xsmall()
                        .label("Edit")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_check_edit(project, Some(edit_id.clone()), window, cx);
                        })),
                ),
            )
            .test_support()
    }

    fn render_check_suggestion(
        &self,
        project: ProjectId,
        s: &Suggestion,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let install = s.id.clone();
        let dismiss = s.id.clone();
        // The text names the package in backticks; it shows in code.
        let line: Vec<(String, bool)> = s
            .text
            .split('`')
            .enumerate()
            .map(|(i, part)| (part.to_string(), i % 2 == 1))
            .collect();
        div()
            .id(SharedString::from(format!("check-suggestion-{}", s.id)))
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .p(ui_px(8.))
            .rounded(ui_px(6.))
            .bg(color("info-subtle"))
            .aria_label(s.text.replace('`', ""))
            .child(div().flex_1().child(pieces(line)))
            .child(
                Button::new(SharedString::from(format!("check-install-{}", s.id)))
                    .outline()
                    .xsmall()
                    .label("Install…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_check_install(project, install.clone(), window, cx);
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("check-dismiss-{}", s.id)))
                    .ghost()
                    .xsmall()
                    .label("Dismiss")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dismiss_check_suggestion(project, dismiss.clone(), true, cx);
                    })),
            )
            .test_support()
    }

    fn render_check_dismissed(
        &self,
        project: ProjectId,
        name: &str,
        check: &Check,
        id: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let package = id.split_once(':').map(|(_, p)| p).unwrap_or(id).to_string();
        let undo = id.to_string();
        div()
            .id("check-dismissed")
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .p(ui_px(8.))
            .rounded(ui_px(6.))
            .bg(color("surface-200"))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(card_title("Suggestion dismissed".into(), format!("{name} · {}", check.name)))
                    .child(div().text_color(color("text-secondary")).child(format!(
                        "Crew won't suggest {package} for this project again. It comes back only if you clear dismissed suggestions."
                    ))),
            )
            .child(
                Button::new("check-dismissed-undo")
                    .ghost()
                    .xsmall()
                    .label("Undo")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dismiss_check_suggestion(project, undo.clone(), false, cx);
                    })),
            )
            .test_support()
    }

    fn render_check_basic_note(
        &self,
        project: ProjectId,
        check: &Check,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = check.id.clone();
        let command = command_text(check);
        let playwright = command.contains("e2e") || command.contains("playwright");
        let mut line = vec![(BASIC_NOTE.to_string(), false)];
        if playwright {
            line.extend([
                (" If ".into(), false),
                (command.clone(), true),
                (" runs Playwright, add ".into(), false),
                ("--reporter=junit".into(), true),
                (" to read it as Structured.".into(), false),
            ]);
        }
        div()
            .id(SharedString::from(format!("check-basic-{id}")))
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .p(ui_px(8.))
            .rounded(ui_px(6.))
            .bg(color("warning-subtle"))
            .child(div().flex_1().child(pieces(line)))
            .child(
                Button::new(SharedString::from(format!("check-basic-edit-{id}")))
                    .ghost()
                    .xsmall()
                    .label("Edit")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_check_edit(project, Some(id.clone()), window, cx);
                    })),
            )
            .test_support()
    }

    fn render_checks_first_look(
        &self,
        project: ProjectId,
        name: &str,
        loaded: &ProjectChecks,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let packages: Vec<String> = {
            let mut p: Vec<String> = loaded
                .checks
                .iter()
                .filter_map(|c| c.package.clone())
                .collect();
            p.dedup();
            p
        };
        let mut card = card("checks-first-look");
        if packages.is_empty() {
            card = card.child(card_title(
                format!("Crew found {}", counted(loaded.checks.len(), "check")),
                format!("{name} · when you add the project"),
            ));
            for c in &loaded.checks {
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(8.))
                        .child(div().w(ui_px(100.)).child(c.name.clone()))
                        .child(mono(command_text(c)).flex_1())
                        .child(reading_pill(format!("first-look-{}", c.id), c.reading)),
                );
            }
        } else {
            card = card
                .child(card_title(
                    "Several packages".into(),
                    format!("{name} · a pnpm workspace"),
                ))
                .child(div().text_color(color("text-secondary")).child(format!(
                    "Crew found checks in {} packages. Agents pick one by name, or run them all.",
                    packages.len()
                )));
            for p in &packages {
                let names: Vec<String> = loaded
                    .checks
                    .iter()
                    .filter(|c| c.package.as_deref() == Some(p))
                    .map(|c| c.name.clone())
                    .collect();
                card = card.child(
                    div()
                        .flex()
                        .gap(ui_px(8.))
                        .child(mono(p.clone()).w(ui_px(140.)))
                        .child(names.join(", ")),
                );
            }
            for c in loaded.checks.iter().filter(|c| c.package.is_none()) {
                card = card.child(
                    div()
                        .flex()
                        .gap(ui_px(8.))
                        .child(div().w(ui_px(140.)).child("Whole repo"))
                        .child(mono(command_text(c))),
                );
            }
        }
        for s in &loaded.servers {
            card = card.child(
                div()
                    .id(SharedString::from(format!("first-look-server-{}", s.name)))
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .text_color(color("text-tertiary"))
                    .aria_label(format!("{} {} {SERVER_OFF}", s.name, s.command))
                    .child(div().w(ui_px(100.)).child(s.name.clone()))
                    .child(mono(s.command.clone()))
                    .child(help(SERVER_OFF))
                    .test_support(),
            );
        }
        card.child(
            div()
                .flex()
                .justify_end()
                .gap(ui_px(8.))
                .child(
                    Button::new("checks-first-look-later")
                        .ghost()
                        .small()
                        .label("Not now")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.checks_panel_flag(project, cx, |p| p.first_look_hidden = true);
                        })),
                )
                .child(
                    Button::new("checks-first-look-use")
                        .primary()
                        .small()
                        .label("Use these")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_check_list(project, cx, |_, _| {});
                        })),
                ),
        )
        .test_support()
    }

    fn render_check_changes(
        &self,
        project: ProjectId,
        name: &str,
        loaded: &ProjectChecks,
        reviewing: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let manifest = loaded
            .manifest
            .clone()
            .unwrap_or_else(|| "A manifest".into());
        let mut card = card("checks-changes")
            .child(card_title(format!("{manifest} changed"), name.to_string()));
        for (i, change) in loaded.changes.iter().enumerate() {
            let line = change_line(change, &loaded.checks, &loaded.detected);
            card = card.child(
                div()
                    .id(SharedString::from(format!("checks-change-{i}")))
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .aria_label(line.iter().map(|(t, _)| t.as_str()).collect::<String>())
                    .child(div().flex_1().child(pieces(line)))
                    .when(reviewing, |row| {
                        row.child(
                            Button::new(SharedString::from(format!("checks-change-apply-{i}")))
                                .outline()
                                .xsmall()
                                .label("Apply")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.apply_check_changes(project, Some(i), cx);
                                })),
                        )
                    })
                    .test_support(),
            );
        }
        card.child(
            div()
                .flex()
                .justify_end()
                .gap(ui_px(8.))
                .child(
                    Button::new("checks-changes-ignore")
                        .ghost()
                        .small()
                        .label("Ignore")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.checks_panel_flag(project, cx, |p| p.changes_hidden = true);
                        })),
                )
                .child(
                    Button::new("checks-changes-review")
                        .outline()
                        .small()
                        .label("Review each")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.checks_panel_flag(project, cx, |p| p.reviewing = true);
                        })),
                )
                .child(
                    Button::new("checks-changes-apply")
                        .primary()
                        .small()
                        .label("Apply all")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_check_changes(project, None, cx);
                        })),
                ),
        )
        .test_support()
    }

    fn render_check_broken(
        &self,
        project: ProjectId,
        name: &str,
        run: &CheckRun,
        why: &str,
        now: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let remove = run.check_id.clone();
        let edit = run.check_id.clone();
        card(format!("checks-broken-{}", run.check_id))
            .border_color(color("danger-border"))
            .child(card_title(
                format!("{} can't start", run.name),
                format!(
                    "{name} · last tried by an agent {}",
                    ago(run.started_at_ms, now)
                ),
            ))
            .child(mono(why.to_string()).text_color(color("danger")))
            .child(div().text_color(color("text-secondary")).child(BROKEN_NOTE))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(ui_px(8.))
                    .child(
                        Button::new(SharedString::from(format!(
                            "checks-broken-remove-{}",
                            run.check_id
                        )))
                        .ghost()
                        .small()
                        .label("Remove check")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_check(project, remove.clone(), cx);
                        })),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "checks-broken-edit-{}",
                            run.check_id
                        )))
                        .outline()
                        .small()
                        .label("Edit")
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_check_edit(project, Some(edit.clone()), window, cx);
                            },
                        )),
                    ),
            )
            .test_support()
    }

    fn render_check_missing(
        &self,
        project: ProjectId,
        name: &str,
        s: &Suggestion,
        loaded: &ProjectChecks,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let runner = s.missing.clone().unwrap_or_default();
        let check = loaded.checks.iter().find(|c| c.id == s.check_id);
        let label = check.map(|c| c.name.clone()).unwrap_or_default();
        let command = s.command.join(" ");
        let copy = command.clone();
        let install = s.id.clone();
        let edit = s.check_id.clone();
        card(format!("checks-missing-{}", s.id))
            .border_color(color("warning-border"))
            .child(card_title(
                "A runner isn't installed".into(),
                format!("{name} · {label}: {runner}"),
            ))
            .child(pieces(vec![
                (runner.clone(), true),
                (
                    " isn't on this Mac's PATH or in the project's ".into(),
                    false,
                ),
                (".venv".into(), true),
                (". The check stays off until it's found.".into(), false),
            ]))
            .child(mono(command.clone()).text_color(color("text-primary")))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(ui_px(8.))
                    .child(
                        Button::new("checks-missing-path")
                            .ghost()
                            .small()
                            .label("Set a path")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_check_edit(project, Some(edit.clone()), window, cx);
                            })),
                    )
                    .child(
                        Button::new("checks-missing-copy")
                            .outline()
                            .small()
                            .label("Copy command")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            })),
                    )
                    .child(
                        Button::new("checks-missing-install")
                            .primary()
                            .small()
                            .label("Install…")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_check_install(project, install.clone(), window, cx);
                            })),
                    ),
            )
            .test_support()
    }
}

/// The kinds in the order the Edit dialog offers them.
pub const KINDS: [CheckKind; 5] = [
    CheckKind::Tests,
    CheckKind::Build,
    CheckKind::Lint,
    CheckKind::Typecheck,
    CheckKind::Other,
];

#[cfg(test)]
mod tests {
    use super::{approx, counted};

    #[test]
    fn sizes_read_short() {
        assert_eq!(approx(7), "~7");
        assert_eq!(approx(312), "~310");
        assert_eq!(approx(18_200), "~18k");
        assert_eq!(approx(2_100_000), "~2.1M");
        assert_eq!(approx(3_000_000), "~3M");
    }

    #[test]
    fn counted_says_one_or_many() {
        assert_eq!(counted(1, "check"), "1 check");
        assert_eq!(counted(4, "check"), "4 checks");
    }
}
