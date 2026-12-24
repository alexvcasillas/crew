//! Installing a check suggestion: every step needs the person's click, and
//! Crew never installs on its own.

use std::time::Instant;

use crew_core::checks::{Check, CheckRun, Reading, Suggestion, tokens};
use crew_core::ids::{ChannelId, ProjectId, ThreadId};
use crew_proto::{Installed, Request};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::counting::counts_seconds;
use super::super::settings::checks::{approx, package_of, reading_name, reading_pill};
use super::super::title_bar::home_relative;
use super::super::workspace::Workspace;
use super::{DialogKind, heading};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

const SHOWN_LINES: usize = 12;

#[derive(Clone, PartialEq)]
pub(crate) enum InstallStep {
    Confirm,
    Running,
    Done(Box<Installed>),
    Failed(Box<Installed>),
    HandOff,
}

pub(crate) struct CheckInstall {
    pub project: ProjectId,
    pub suggestion: Suggestion,
    pub check: Option<Check>,
    pub last: Option<CheckRun>,
    pub step: InstallStep,
    pub started: Option<Instant>,
    pub task: Option<Task<()>>,
}

impl CheckInstall {
    fn check_name(&self) -> String {
        self.check
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "The check".into())
    }

    fn reading_before(&self) -> Reading {
        self.check
            .as_ref()
            .map(|c| c.reading)
            .unwrap_or(Reading::Basic)
    }

    fn is_dev_dependency(&self) -> bool {
        self.suggestion
            .changes
            .iter()
            .any(|f| f.ends_with("package.json"))
    }

    /// What an agent is asked to do instead.
    pub fn brief(&self) -> String {
        let package = package_of(&self.suggestion);
        let name = self.check_name();
        if self.is_dev_dependency() {
            format!(
                "Add {package} as a dev dependency, point the {name} check at its report, and open a PR."
            )
        } else {
            format!(
                "Run {} so the {name} check can read its report, and open a PR.",
                self.suggestion.command.join(" ")
            )
        }
    }
}

/// "Tests read" for a plural name, "Build reads" otherwise.
fn reads(name: &str) -> &'static str {
    if name.ends_with('s') { "read" } else { "reads" }
}

fn mono(text: impl Into<SharedString>) -> Div {
    div()
        .font_family(code_family())
        .text_size(scale::mono(12.))
        .child(text.into())
}

fn lines_box(lines: &[String]) -> Div {
    let start = lines.len().saturating_sub(SHOWN_LINES);
    div()
        .flex()
        .flex_col()
        .p(ui_px(8.))
        .rounded(ui_px(6.))
        .bg(color("surface-200"))
        .font_family(code_family())
        .text_size(scale::mono(11.))
        .children(lines[start..].iter().map(|l| div().child(l.clone())))
}

fn line(label: impl Into<SharedString>, value: impl IntoElement) -> Div {
    div()
        .flex()
        .gap(ui_px(12.))
        .child(
            div()
                .w(ui_px(120.))
                .flex_none()
                .text_color(color("text-tertiary"))
                .child(label.into()),
        )
        .child(value)
}

impl Workspace {
    pub(crate) fn open_check_install(
        &mut self,
        project: ProjectId,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(loaded) = self
            .settings
            .as_ref()
            .and_then(|s| s.projects.form.as_ref())
            .and_then(|f| f.checks.loaded.as_ref())
        else {
            return;
        };
        let Some(suggestion) = loaded.suggestions.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        let check = loaded
            .checks
            .iter()
            .find(|c| c.id == suggestion.check_id)
            .cloned();
        let last = loaded
            .last_runs
            .iter()
            .find(|r| r.check_id == suggestion.check_id)
            .cloned();
        self.show_dialog(
            DialogKind::CheckInstall(Box::new(CheckInstall {
                project,
                suggestion,
                check,
                last,
                step: InstallStep::Confirm,
                started: None,
                task: None,
            })),
            window,
            cx,
        );
    }

    fn check_install(&mut self) -> Option<&mut CheckInstall> {
        match self.dialog.as_mut().map(|d| &mut d.kind) {
            Some(DialogKind::CheckInstall(i)) => Some(i),
            _ => None,
        }
    }

    fn set_install_step(&mut self, step: InstallStep, cx: &mut Context<Self>) {
        if let Some(i) = self.check_install() {
            i.step = step;
        }
        cx.notify();
    }

    fn start_install(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.check_install() else {
            return;
        };
        let (project, id, command) = (
            i.project,
            i.suggestion.id.clone(),
            i.suggestion.command.clone(),
        );
        i.step = InstallStep::Running;
        i.started = Some(Instant::now());
        self.change_state(cx, |s| s.clear_install_lines(project, &id));
        if let Some(open) = self.dialog.as_mut() {
            open.error = None;
        }
        let answer = self.client.request(Request::InstallSuggestion {
            project,
            id: id.clone(),
            command,
        });
        let task = cx.spawn(async move |this, cx| {
            let got = answer
                .await
                .and_then(|v| serde_json::from_value::<Installed>(v).map_err(|e| e.to_string()));
            this.update(cx, |this, cx| {
                match got {
                    Ok(done) if done.ok => {
                        this.set_install_step(InstallStep::Done(Box::new(done)), cx)
                    }
                    Ok(failed) => this.set_install_step(InstallStep::Failed(Box::new(failed)), cx),
                    Err(e) => {
                        this.set_install_step(InstallStep::Confirm, cx);
                        if let Some(open) = this.dialog.as_mut() {
                            open.error = Some(e);
                        }
                    }
                }
                this.load_checks(project, cx);
                cx.notify();
            })
            .ok();
        });
        if let Some(i) = self.check_install() {
            i.task = Some(task);
        }
        cx.notify();
    }

    fn stop_install(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.check_install() else {
            return;
        };
        let project = i.project;
        let answer = self.client.request(Request::StopInstall { project });
        cx.spawn(async move |_, _| {
            let _ = answer.await;
        })
        .detach();
    }

    fn undo_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.check_install() else {
            return;
        };
        let (project, id) = (i.project, i.suggestion.id.clone());
        let answer = self.client.request(Request::UndoInstall { project, id });
        cx.spawn_in(window, async move |this, cx| {
            let result = answer.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(_) => {
                        this.dialog = None;
                        window.close_dialog(cx);
                    }
                    Err(e) => {
                        if let Some(open) = this.dialog.as_mut() {
                            open.error = Some(e);
                        }
                    }
                }
                this.load_checks(project, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The first agent that edits, else the first agent.
    fn install_agent(&self) -> Option<(crew_core::ids::AgentId, String)> {
        let state = self.state();
        let agents: Vec<_> = state
            .agents()
            .into_iter()
            .filter(|a| a.deleted_at.is_none())
            .collect();
        agents
            .iter()
            .find(|a| a.spec.permission_mode.edits())
            .or(agents.first())
            .map(|a| (a.id, a.spec.name.clone()))
    }

    fn install_channel(&self, project: ProjectId) -> Option<(ChannelId, String)> {
        self.state()
            .channels(project)
            .first()
            .map(|c| (c.id, c.name.clone()))
    }

    fn hand_install_to_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.check_install() else {
            return;
        };
        let (project, brief) = (i.project, i.brief());
        let title = format!("Install {}", package_of(&i.suggestion));
        let (Some((channel, _)), Some((_, agent))) =
            (self.install_channel(project), self.install_agent())
        else {
            if let Some(open) = self.dialog.as_mut() {
                open.error = Some("This project needs a channel and an agent first.".into());
            }
            cx.notify();
            return;
        };
        let client = self.client.clone();
        let body = format!("@{agent} {brief}");
        cx.spawn_in(window, async move |this, cx| {
            let made = client
                .request(Request::CreateThread {
                    channel,
                    title,
                    first_line: false,
                })
                .await
                .and_then(|v| serde_json::from_value::<ThreadId>(v).map_err(|e| e.to_string()));
            let posted = match made {
                Ok(thread) => client
                    .request(Request::PostMessage {
                        thread,
                        body,
                        skill: None,
                        model_override: None,
                        attachments: vec![],
                    })
                    .await
                    .map(|_| thread),
                Err(e) => Err(e),
            };
            this.update_in(cx, |this, window, cx| match posted {
                Ok(thread) => {
                    this.dialog = None;
                    window.close_dialog(cx);
                    this.close_settings(window, cx);
                    this.open_thread(thread, window, cx);
                }
                Err(e) => {
                    if let Some(open) = this.dialog.as_mut() {
                        open.error = Some(e);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn confirm_check_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.check_install() else {
            return;
        };
        match i.step.clone() {
            InstallStep::Confirm | InstallStep::Failed(_) => self.start_install(cx),
            InstallStep::Running => {}
            InstallStep::Done(_) => {
                self.dialog = None;
                window.close_dialog(cx);
            }
            InstallStep::HandOff => self.hand_install_to_agent(window, cx),
        }
    }

    pub(super) fn check_install_footer(
        &self,
        i: &CheckInstall,
        this: WeakEntity<Self>,
    ) -> DialogFooter {
        let button = |id: &'static str, label: &'static str| Button::new(id).label(label);
        let act = |f: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
            let this = this.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                this.update(cx, |ws, cx| f(ws, window, cx)).ok();
            }
        };
        let close = |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            ws.dialog = None;
            window.close_dialog(cx);
        };
        let footer = DialogFooter::new();
        let spacer = div().flex_1();
        match &i.step {
            InstallStep::Confirm => footer
                .child(
                    button("check-install-hand-off", "Hand it to an agent")
                        .ghost()
                        .on_click(act(|ws, _, cx| {
                            ws.set_install_step(InstallStep::HandOff, cx)
                        })),
                )
                .child(spacer)
                .child(
                    button("dialog-cancel", "Cancel")
                        .ghost()
                        .on_click(act(close)),
                )
                .child(
                    button("dialog-confirm", "Install")
                        .primary()
                        .on_click(act(|ws, window, cx| ws.confirm_check_install(window, cx))),
                ),
            InstallStep::Running => footer.child(spacer).child(
                button("check-install-stop", "Stop")
                    .outline()
                    .on_click(act(|ws, _, cx| ws.stop_install(cx))),
            ),
            InstallStep::Done(_) => footer
                .child(
                    button("check-install-undo", "Undo install")
                        .ghost()
                        .on_click(act(|ws, window, cx| ws.undo_install(window, cx))),
                )
                .child(spacer)
                .child(
                    button("dialog-confirm", "Done")
                        .primary()
                        .on_click(act(close)),
                ),
            InstallStep::Failed(_) => {
                let command = i.suggestion.command.join(" ");
                footer
                    .child(
                        button("check-install-copy", "Copy command")
                            .ghost()
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                            }),
                    )
                    .child(spacer)
                    .child(
                        button("dialog-cancel", "Close")
                            .ghost()
                            .on_click(act(close)),
                    )
                    .child(
                        button("dialog-confirm", "Try again")
                            .primary()
                            .on_click(act(|ws, window, cx| ws.confirm_check_install(window, cx))),
                    )
            }
            InstallStep::HandOff => {
                footer
                    .child(button("check-install-back", "Back").ghost().on_click(act(
                        |ws, _, cx| ws.set_install_step(InstallStep::Confirm, cx),
                    )))
                    .child(spacer)
                    .child(
                        button("dialog-confirm", "Start thread")
                            .primary()
                            .on_click(act(|ws, window, cx| ws.confirm_check_install(window, cx))),
                    )
            }
        }
    }

    pub(super) fn check_install_body(&self, i: &CheckInstall) -> AnyElement {
        let state = self.state();
        let project = state.project(i.project);
        let project_name = project.map(|p| p.name.clone()).unwrap_or_default();
        let package = package_of(&i.suggestion);
        let name = i.check_name();
        let command = i.suggestion.command.join(" ");
        let lines = state.install_lines(i.project, &i.suggestion.id);
        let body = div().flex().flex_col().gap(ui_px(12.));
        match &i.step {
            InstallStep::Confirm => {
                let sub = format!("{project_name} · {name} · suggested by Crew");
                let why = if i.is_dev_dependency() {
                    format!(
                        "{name} would read as {}: exact test names, and summaries about 40% smaller.",
                        reading_name(i.suggestion.reading_after)
                    )
                } else {
                    format!(
                        "{name} would read as {}.",
                        reading_name(i.suggestion.reading_after)
                    )
                };
                let mut changes = div().flex().flex_col().gap(ui_px(2.));
                for f in &i.suggestion.changes {
                    let added = if f.ends_with("package.json") {
                        format!("+ {package} (dev)")
                    } else {
                        String::new()
                    };
                    changes = changes.child(line_mono(f.clone(), added));
                }
                if package == "jest-junit" {
                    changes = changes.child(line_mono(
                        format!("{name} check"),
                        "+ --reporters=jest-junit".into(),
                    ));
                }
                let place = match project {
                    Some(p) if !p.main_branch.is_empty() => {
                        format!(
                            "In {} on {}. Crew doesn't commit.",
                            home_relative(&p.root),
                            p.main_branch
                        )
                    }
                    Some(p) => format!("In {}. Crew doesn't commit.", home_relative(&p.root)),
                    None => "Crew doesn't commit.".into(),
                };
                body.child(heading(
                    "check-install-dialog",
                    format!("Install {package}?"),
                    Some(sub.clone().into_any_element()),
                    format!("Install {package}? {sub}"),
                ))
                .child(div().text_color(color("text-secondary")).child(why))
                .child(
                    div()
                        .id("check-install-command")
                        .flex()
                        .flex_col()
                        .gap(ui_px(4.))
                        .aria_label(format!("Crew will run {command}"))
                        .child("Crew will run")
                        .child(mono(command.clone()).text_color(color("text-primary")))
                        .test_support(),
                )
                .when(!i.suggestion.changes.is_empty(), |b| {
                    b.child(div().child("and change")).child(changes)
                })
                .child(
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .child(place),
                )
                .into_any_element()
            }
            InstallStep::Running => {
                let ran = i.started.map(|s| s.elapsed()).unwrap_or_default();
                counts_seconds(ran.as_millis() as i64);
                let secs = ran.as_secs();
                body.child(heading(
                    "check-install-running",
                    format!("Installing {package}"),
                    Some(mono(format!("{command} · {secs}s")).into_any_element()),
                    format!("Installing {package}"),
                ))
                .child(lines_box(lines))
                .into_any_element()
            }
            InstallStep::Done(done) => {
                let after = done.reading_after.unwrap_or(i.suggestion.reading_after);
                let installed = lines
                    .iter()
                    .find_map(|l| l.trim().strip_prefix(&format!("+ {package} ")))
                    .map(|v| format!("{package} {} installed", v.trim()))
                    .unwrap_or_else(|| format!("{package} installed"));
                let tokens_line = match (&i.last, &done.tried) {
                    (Some(last), Some(tried)) if last.tokens_summary > 0 => Some(format!(
                        "{} → {} tokens",
                        approx(last.tokens_summary),
                        approx(tokens(tried.text.len() as u64))
                    )),
                    _ => None,
                };
                let changed = if done.changed.is_empty() {
                    "None".to_string()
                } else {
                    done.changed.join(", ")
                };
                body.child(heading(
                    "check-install-done",
                    format!("{name} now {} as {}", reads(&name), reading_name(after)),
                    Some(installed.clone().into_any_element()),
                    format!(
                        "{name} now {} as {} {installed}",
                        reads(&name),
                        reading_name(after)
                    ),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(6.))
                        .child(reading_pill("check-install-before", i.reading_before()))
                        .child("→")
                        .child(reading_pill("check-install-after", after)),
                )
                .children(tokens_line.map(|t| line("Last summary", div().child(t))))
                .child(
                    div()
                        .id("check-install-changed")
                        .aria_label(format!("Changed files {changed}"))
                        .child(line("Changed files", mono(changed.clone())))
                        .test_support(),
                )
                .child(
                    div()
                        .text_color(color("text-secondary"))
                        .child("Commit these when you're ready, or undo the install from here."),
                )
                .into_any_element()
            }
            InstallStep::Failed(failed) => {
                let error = failed.error.clone().unwrap_or_else(|| "It failed".into());
                let left = i
                    .suggestion
                    .changes
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "the project".into());
                body.child(heading(
                    "check-install-failed",
                    format!("Couldn't install {package}"),
                    Some(format!("{error} · nothing changed").into_any_element()),
                    format!("Couldn't install {package} {error} · nothing changed"),
                ))
                .when(!lines.is_empty(), |b| b.child(lines_box(lines)))
                .child(div().text_color(color("text-secondary")).child(format!(
                    "{name} keep{} reading as {}. Crew left {left} as it was.",
                    if name.ends_with('s') { "" } else { "s" },
                    reading_name(i.reading_before())
                )))
                .into_any_element()
            }
            InstallStep::HandOff => {
                let channel = self
                    .install_channel(i.project)
                    .map(|(_, n)| format!("{project_name} #{n}"))
                    .unwrap_or_default();
                let agent = self.install_agent().map(|(_, n)| n).unwrap_or_default();
                body.child(heading(
                    "check-install-hand-off",
                    "Hand it to an agent".into(),
                    Some(format!("Starts a thread in {channel}").into_any_element()),
                    format!("Hand it to an agent. Starts a thread in {channel}"),
                ))
                .child(div().font_weight(weight(FontWeight::MEDIUM)).child(agent))
                .child(
                    div()
                        .id("check-install-brief")
                        .p(ui_px(8.))
                        .rounded(ui_px(6.))
                        .bg(color("surface-200"))
                        .aria_label(i.brief())
                        .child(i.brief())
                        .test_support(),
                )
                .child(
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .child("It works in its own worktree, so main stays untouched."),
                )
                .into_any_element()
            }
        }
    }
}

fn line_mono(file: String, added: String) -> Div {
    div()
        .flex()
        .gap(ui_px(12.))
        .font_family(code_family())
        .text_size(scale::mono(12.))
        .child(div().w(ui_px(160.)).flex_none().child(file))
        .child(div().text_color(color("success")).child(added))
}
