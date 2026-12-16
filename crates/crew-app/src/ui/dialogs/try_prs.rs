use crew_core::ids::ProjectId;
use crew_proto::{CheckState, PrToTry, PrsToTry, Request, ReviewDecision};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::workspace::Workspace;
use super::{DialogKind, field_label, heading, hint};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px};

pub(super) const WIDTH: f32 = 560.;
pub(crate) const COMMAND_NOTE: &str =
    "Saved for this project. It runs in the combined folder, so it builds what you picked.";
const NOTE: &str = "Crew checks out main in a folder of its own and merges the picked PRs into it, top to bottom. Nothing is pushed, and your checkout is left alone.";

pub(crate) struct TryPrs {
    /// `None` until you say which project.
    pub(crate) project: Option<ProjectId>,
    /// `None` while crewd is asked; then the PRs in merge order, each with whether it is picked.
    pub(crate) prs: Option<Vec<(PrToTry, bool)>>,
    pub(crate) command: Entity<InputState>,
    load_error: Option<String>,
    loading: Option<Task<()>>,
}

pub(crate) const FORK_NOTE: &str = "Its code runs on your Mac as you.";

/// Drafts, forks and PRs whose checks failed aren't picked at first.
pub(crate) fn picked_at_first(pr: &PrToTry) -> bool {
    !pr.draft && !pr.from_fork && pr.ci != Some(CheckState::Failed)
}

pub(crate) fn build_label(picked: usize) -> String {
    match picked {
        1 => "Build 1 PR".to_string(),
        n => format!("Build {n} PRs"),
    }
}

fn ci_words(ci: Option<CheckState>) -> Option<(&'static str, &'static str)> {
    Some(match ci? {
        CheckState::Passed => ("CI passed", "success"),
        CheckState::Failed => ("CI failed", "danger"),
        CheckState::Running | CheckState::Queued => ("CI running", "text-secondary"),
        _ => return None,
    })
}

fn review_words(review: Option<ReviewDecision>) -> Option<(&'static str, &'static str)> {
    Some(match review? {
        ReviewDecision::Approved => ("Approved", "success"),
        ReviewDecision::ChangesRequested => ("Changes requested", "warning"),
        ReviewDecision::ReviewRequired => ("Review required", "text-secondary"),
    })
}

impl TryPrs {
    pub(crate) fn picked(&self) -> Vec<u64> {
        self.prs
            .iter()
            .flatten()
            .filter(|(_, on)| *on)
            .map(|(pr, _)| pr.number)
            .collect()
    }

    pub(super) fn ready(&self, cx: &App) -> bool {
        self.project.is_some()
            && !self.picked().is_empty()
            && !self.command.read(cx).value().trim().is_empty()
    }

    pub(super) fn request(&self, cx: &App) -> Result<Request, String> {
        Ok(Request::StartTestBuild {
            project: self.project.ok_or("Pick a project.")?,
            prs: self.picked(),
            command: self.command.read(cx).value().trim().to_string(),
        })
    }
}

impl Workspace {
    pub(crate) fn open_try_prs(
        &mut self,
        project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = cx.new(|cx| {
            InputState::new(window, cx).placeholder("cargo test, npm test, ./scripts/try-ui.sh…")
        });
        self.show_dialog(
            DialogKind::TryPrs(Box::new(TryPrs {
                project,
                prs: None,
                command,
                load_error: None,
                loading: None,
            })),
            window,
            cx,
        );
        if let Some(project) = project {
            self.load_prs_to_try(project, window, cx);
        }
    }

    fn pick_try_project(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.try_prs_mut() {
            form.project = Some(project);
            self.load_prs_to_try(project, window, cx);
            cx.notify();
        }
    }

    fn load_prs_to_try(&mut self, project: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::PrsToTry { project });
        let handle = window.window_handle();
        let task = cx.spawn(async move |this, cx| {
            let listed = answer
                .await
                .and_then(|v| serde_json::from_value::<PrsToTry>(v).map_err(|e| e.to_string()));
            cx.update_window(handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.take_prs_to_try(project, listed, window, cx)
                })
            })
            .ok();
        });
        if let Some(form) = self.try_prs_mut() {
            form.loading = Some(task);
        }
    }

    #[cfg(test)]
    pub(crate) fn try_prs(&self) -> Option<&TryPrs> {
        match self.dialog.as_ref().map(|d| &d.kind) {
            Some(DialogKind::TryPrs(form)) => Some(form),
            _ => None,
        }
    }

    fn try_prs_mut(&mut self) -> Option<&mut TryPrs> {
        match self.dialog.as_mut().map(|d| &mut d.kind) {
            Some(DialogKind::TryPrs(form)) => Some(form),
            _ => None,
        }
    }

    fn take_prs_to_try(
        &mut self,
        project: ProjectId,
        listed: Result<PrsToTry, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.try_prs_mut().filter(|f| f.project == Some(project)) else {
            return;
        };
        form.loading = None;
        match listed {
            Ok(listed) => {
                form.prs = Some(
                    listed
                        .prs
                        .into_iter()
                        .map(|pr| {
                            let on = picked_at_first(&pr);
                            (pr, on)
                        })
                        .collect(),
                );
                if !listed.command.is_empty() && form.command.read(cx).value().is_empty() {
                    form.command
                        .update(cx, |input, cx| input.set_value(listed.command, window, cx));
                }
            }
            Err(e) => {
                form.prs = Some(Vec::new());
                form.load_error = Some(e);
            }
        }
        cx.notify();
    }

    fn toggle_try_pr(&mut self, number: u64, cx: &mut Context<Self>) {
        if let Some((_, on)) = self
            .try_prs_mut()
            .and_then(|f| f.prs.as_mut())
            .and_then(|prs| prs.iter_mut().find(|(pr, _)| pr.number == number))
        {
            *on = !*on;
            cx.notify();
        }
    }

    fn move_try_pr(&mut self, number: u64, up: bool, cx: &mut Context<Self>) {
        let Some(prs) = self.try_prs_mut().and_then(|f| f.prs.as_mut()) else {
            return;
        };
        let Some(i) = prs.iter().position(|(pr, _)| pr.number == number) else {
            return;
        };
        let j = if up { i.checked_sub(1) } else { Some(i + 1) };
        if let Some(j) = j.filter(|j| *j < prs.len()) {
            prs.swap(i, j);
            cx.notify();
        }
    }

    fn try_prs_which(&self, this: WeakEntity<Self>) -> AnyElement {
        let mut projects: Vec<(ProjectId, String)> = self
            .state()
            .projects()
            .into_iter()
            .filter(|p| matches!(p.kind, crew_proto::ProjectKind::Repo))
            .map(|p| (p.id, p.name.clone()))
            .collect();
        projects.sort_by_cached_key(|(_, name)| name.to_lowercase());
        div()
            .id("try-prs-which")
            .flex()
            .flex_col()
            .gap(ui_px(8.))
            .child(field_label("Which project?"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(ui_px(8.))
                    .children(projects.into_iter().map(|(project, name)| {
                        let this = this.clone();
                        Button::new(SharedString::from(format!("try-prs-project-{project}")))
                            .outline()
                            .small()
                            .label(name)
                            .on_click(move |_, window, cx| {
                                this.update(cx, |ws, cx| ws.pick_try_project(project, window, cx))
                                    .ok();
                            })
                    })),
            )
            .test_support()
            .into_any_element()
    }

    pub(super) fn try_prs_body(
        &self,
        form: &TryPrs,
        this: WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let list = match (&form.prs, &form.load_error) {
            _ if form.project.is_none() => self.try_prs_which(this.clone()),
            (None, _) => hint()
                .child("Asking GitHub for the open PRs…")
                .into_any_element(),
            (Some(_), Some(error)) => div()
                .id("try-prs-error")
                .text_size(scale::text(12.))
                .text_color(color("danger"))
                .aria_label(error.clone())
                .child(error.clone())
                .test_support()
                .into_any_element(),
            (Some(prs), None) if prs.is_empty() => hint()
                .child("This project has no open PRs.")
                .into_any_element(),
            (Some(prs), None) => {
                let last = prs.len() - 1;
                div()
                    .id("try-prs-list")
                    .flex()
                    .flex_col()
                    .max_h(ui_px(320.))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(color("border-100"))
                    .rounded(ui_px(6.))
                    .children(
                        prs.iter()
                            .enumerate()
                            .map(|(i, (pr, on))| pr_row(pr, *on, i == 0, i == last, this.clone())),
                    )
                    .into_any_element()
            }
        };
        let command = form.command.clone();
        div()
            .id("try-prs-dialog")
            .flex()
            .flex_col()
            .gap(ui_px(14.))
            .child(heading(
                "try-prs-heading",
                "Try PRs together".into(),
                Some(NOTE.into_any_element()),
                format!("Try PRs together. {NOTE}"),
            ))
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .child(field_label("Test command"))
                    .child(
                        div()
                            .id("try-prs-command")
                            .aria_label(command.read(cx).value().to_string())
                            .child(Input::new(&command).aria_label("Test command"))
                            .test_support(),
                    )
                    .child(
                        hint()
                            .id("try-prs-command-note")
                            .aria_label(COMMAND_NOTE)
                            .child(COMMAND_NOTE)
                            .test_support(),
                    ),
            )
            .test_support()
            .into_any_element()
    }
}

fn pr_row(
    pr: &PrToTry,
    on: bool,
    first: bool,
    last: bool,
    this: WeakEntity<Workspace>,
) -> AnyElement {
    let n = pr.number;
    let tag = |(text, token): (&'static str, &'static str)| {
        div()
            .flex_none()
            .text_size(scale::text(11.))
            .text_color(color(token))
            .child(text)
    };
    let mut label = format!("#{n} {}", pr.title);
    for (words, _) in [ci_words(pr.ci), review_words(pr.review)]
        .into_iter()
        .flatten()
    {
        label.push_str(&format!(" · {words}"));
    }
    if pr.draft {
        label.push_str(" · Draft");
    }
    if pr.from_fork {
        label.push_str(" · From a fork");
    }
    let (toggle, up, down) = (this.clone(), this.clone(), this);
    div()
        .id(SharedString::from(format!("try-pr-{n}")))
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .px(ui_px(10.))
        .py(ui_px(6.))
        .when(!first, |row| {
            row.border_t_1().border_color(color("border-100"))
        })
        .aria_label(label)
        .child(
            Checkbox::new(SharedString::from(format!("try-pr-check-{n}")))
                .checked(on)
                .on_click(move |_, _, cx| {
                    toggle.update(cx, |ws, cx| ws.toggle_try_pr(n, cx)).ok();
                }),
        )
        .child(
            div()
                .flex_none()
                .font_family(code_family())
                .text_size(scale::mono(12.))
                .text_color(color("text-secondary"))
                .child(format!("#{n}")),
        )
        .child(div().flex_1().min_w_0().truncate().child(pr.title.clone()))
        .when(pr.draft, |row| row.child(tag(("Draft", "text-tertiary"))))
        .when(pr.from_fork, |row| {
            row.child(
                tag(("From a fork", "warning"))
                    .id(SharedString::from(format!("try-pr-fork-{n}")))
                    .aria_label("From a fork")
                    .aria_description(FORK_NOTE)
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(FORK_NOTE).build(window, cx)
                    })
                    .test_support(),
            )
        })
        .children(ci_words(pr.ci).map(tag))
        .children(review_words(pr.review).map(tag))
        .child(
            Button::new(SharedString::from(format!("try-pr-up-{n}")))
                .ghost()
                .xsmall()
                .label("↑")
                .disabled(first)
                .on_click(move |_, _, cx| {
                    up.update(cx, |ws, cx| ws.move_try_pr(n, true, cx)).ok();
                }),
        )
        .child(
            Button::new(SharedString::from(format!("try-pr-down-{n}")))
                .ghost()
                .xsmall()
                .label("↓")
                .disabled(last)
                .on_click(move |_, _, cx| {
                    down.update(cx, |ws, cx| ws.move_try_pr(n, false, cx)).ok();
                }),
        )
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{build_label, picked_at_first};
    use crew_proto::{CheckState, PrToTry};

    #[test]
    fn drafts_and_failed_checks_start_unpicked() {
        let pr = |draft, ci| PrToTry {
            number: 1,
            title: String::new(),
            draft,
            ci,
            review: None,
            thread: None,
            from_fork: false,
        };
        let fork = PrToTry {
            from_fork: true,
            ..pr(false, Some(CheckState::Passed))
        };
        assert!(!picked_at_first(&fork));
        assert!(picked_at_first(&pr(false, None)));
        assert!(picked_at_first(&pr(false, Some(CheckState::Running))));
        assert!(!picked_at_first(&pr(true, Some(CheckState::Passed))));
        assert!(!picked_at_first(&pr(false, Some(CheckState::Failed))));
        assert_eq!(build_label(0), "Build 0 PRs");
        assert_eq!(build_label(1), "Build 1 PR");
        assert_eq!(build_label(3), "Build 3 PRs");
    }
}
