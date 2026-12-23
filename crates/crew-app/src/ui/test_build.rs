//! A project's test build: the PRs tried together on main, on the
//! Running page and in the status bar.

use std::time::Duration;

use crew_core::ids::{ProjectId, ThreadId};
use crew_proto::{Request, StepState, TestBuild, TestBuildState, TestBuildStep};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::*;

use super::common::{now_ms, spinner};
use super::counting::{counts_minutes, counts_seconds};
use super::overlay::{Plays, moving};
use super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

pub(crate) const NOTHING_BUILT: &str = "Nothing was built, and the folder is gone.";

fn numbers(build: &TestBuild, sep: &str) -> String {
    build
        .prs
        .iter()
        .map(|p| format!("#{}", p.number))
        .collect::<Vec<_>>()
        .join(sep)
}

/// "3 PRs on main · #46 · #47 · #48".
pub(crate) fn card_title(build: &TestBuild) -> String {
    let n = match build.prs.len() {
        1 => "1 PR".to_string(),
        n => format!("{n} PRs"),
    };
    format!("{n} on {} · {}", build.base, numbers(build, " · "))
}

/// "Test build running · #46 #47 #48 · 14m".
pub(crate) fn status_line(build: &TestBuild, now: i64) -> String {
    counts_minutes(now - build.started_at);
    let minutes = (now - build.started_at).max(0) / 60_000;
    format!("Test build running · {} · {minutes}m", numbers(build, " "))
}

/// Whom the clashing PR clashes with: the PRs before it, or the base.
fn clashed_with(build: &TestBuild, with: &[u64]) -> String {
    match with {
        [] => build.base.clone(),
        _ => with
            .iter()
            .map(|n| format!("#{n}"))
            .collect::<Vec<_>>()
            .join(" and "),
    }
}

pub(crate) fn clash_line(build: &TestBuild) -> Option<String> {
    let clash = build.clash.as_ref()?;
    Some(format!(
        "Couldn't merge #{}: it clashes with {}",
        clash.pr,
        clashed_with(build, &clash.with)
    ))
}

pub(crate) fn rebase_label(build: &TestBuild) -> Option<String> {
    let clash = build.clash.as_ref()?;
    Some(format!(
        "Ask Forge to rebase #{} on {}",
        clash.pr,
        clashed_with(build, &clash.with)
    ))
}

pub(crate) fn rebase_message(build: &TestBuild) -> Option<String> {
    let clash = build.clash.as_ref()?;
    let order = numbers(build, ", ");
    Some(format!(
        "@Forge please rebase #{} on {} and push it. Tried together on {} in the order {order}, they clash in {}.",
        clash.pr,
        clashed_with(build, &clash.with),
        build.base,
        clash.files.join(", ")
    ))
}

/// "0.4s", "12s", "3m 05s".
pub(crate) fn step_time(ms: i64) -> String {
    let ms = ms.max(0);
    match ms {
        _ if ms < 10_000 => format!("{:.1}s", ms as f64 / 1000.),
        _ if ms < 60_000 => format!("{}s", ms / 1000),
        _ => format!("{}m {:02}s", ms / 60_000, (ms / 1000) % 60),
    }
}

fn state_line(build: &TestBuild) -> Option<(String, &'static str)> {
    Some(match build.state {
        TestBuildState::Building => ("Building".into(), "text-secondary"),
        TestBuildState::Running => ("Running".into(), "accent-blue"),
        TestBuildState::Passed => ("The command passed.".into(), "success"),
        TestBuildState::Failed => (
            build
                .error
                .clone()
                .unwrap_or_else(|| "The command failed.".into()),
            "danger",
        ),
        TestBuildState::Stopped => ("Stopped. The folder is gone.".into(), "text-secondary"),
        TestBuildState::Clashed => return None,
    })
}

impl Workspace {
    pub(super) fn load_test_builds(&mut self, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::TestBuilds);
        cx.spawn(async move |this, cx| {
            let Ok(builds) = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<TestBuild>>(v).map_err(|e| e.to_string())
            }) else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.replace_test_builds(builds));
                cx.notify();
            });
        })
        .detach();
    }

    /// For the project on screen, else the only repo project; with several, the dialog asks.
    pub(super) fn try_prs_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main(cx, move |ws, window, cx| ws.try_prs_here(window, cx)) {
            return;
        }
        let state = self.state();
        let repos: Vec<ProjectId> = state
            .projects()
            .into_iter()
            .filter(|p| matches!(p.kind, crew_proto::ProjectKind::Repo))
            .map(|p| p.id)
            .collect();
        let project = self
            .page_project()
            .or_else(|| self.current_project())
            .or_else(|| (repos.len() == 1).then(|| repos[0]));
        if project.is_none() && repos.is_empty() {
            return self.show_error("Add a project with a git repo first.".into(), window, cx);
        }
        self.open_try_prs(project, window, cx);
    }

    fn stop_test_build(&mut self, project: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::StopTestBuild { project });
        self.spawn_request(window, cx, async move |this, cx| {
            let said = answer.await.map_err(|e| (e, None))?;
            this.update_in(cx, |this, window, cx| this.show_notice(&said, window, cx))
                .ok();
            Ok(())
        });
    }

    fn try_without(&mut self, project: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(build) = self.state().test_build(project) else {
            return;
        };
        let Some(clash) = &build.clash else {
            return;
        };
        let prs: Vec<u64> = build
            .prs
            .iter()
            .map(|p| p.number)
            .filter(|n| *n != clash.pr)
            .collect();
        let command = build.command.clone();
        if prs.is_empty() {
            return self.stop_test_build(project, window, cx);
        }
        self.request(
            Request::StartTestBuild {
                project,
                prs,
                command,
            },
            window,
            cx,
        );
    }

    /// In the thread that opened the clashing PR, else in a new thread of the project.
    fn ask_forge_to_rebase(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state();
        let Some(build) = state.test_build(project) else {
            return;
        };
        let (Some(clash), Some(body)) = (&build.clash, rebase_message(build)) else {
            return;
        };
        let pr = clash.pr;
        let thread = state.pr_thread(project, pr);
        let channel = state.channels(project).first().map(|c| c.id);
        let client = self.client.clone();
        let post = move |thread: ThreadId| Request::PostMessage {
            thread,
            body: body.clone(),
            skill: None,
            model_override: None,
            attachments: vec![],
        };
        if let Some(thread) = thread {
            self.request(post(thread), window, cx);
            self.open_thread(thread, window, cx);
            return;
        }
        let Some(channel) = channel else {
            return self.show_error(
                "This project has no channel to ask Forge in.".into(),
                window,
                cx,
            );
        };
        cx.spawn_in(window, async move |this, cx| {
            let made = client
                .request(Request::CreateThread {
                    channel,
                    title: format!("Rebase #{pr}"),
                    first_line: false,
                })
                .await
                .and_then(|v| serde_json::from_value::<ThreadId>(v).map_err(|e| e.to_string()));
            let posted = match made {
                Ok(thread) => client.request(post(thread)).await.map(|_| thread),
                Err(e) => Err(e),
            };
            this.update_in(cx, |this, window, cx| match posted {
                Ok(thread) => this.open_thread(thread, window, cx),
                Err(e) => this.show_error(e, window, cx),
            })
            .ok();
        })
        .detach();
    }

    fn reveal_test_build(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self.state().test_build(project).map(|b| b.folder.clone()) else {
            return;
        };
        let failed = "Finder couldn't show the folder. Check that it still exists.".to_string();
        self.run_open(vec![folder.into_os_string()], failed, window, cx);
    }

    pub(super) fn render_test_builds(
        &self,
        shown: Option<ProjectId>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let builds: Vec<&TestBuild> = self
            .state()
            .test_builds()
            .iter()
            .filter(|b| shown.is_none_or(|p| p == b.project))
            .collect();
        if builds.is_empty() {
            return None;
        }
        let now = now_ms();
        Some(
            div()
                .id("test-builds")
                .flex()
                .flex_col()
                .gap(ui_px(8.))
                .mb(ui_px(16.))
                .child(
                    div()
                        .text_size(scale::text(11.))
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .text_color(color("text-tertiary"))
                        .child("TEST BUILDS"),
                )
                .children(builds.into_iter().map(|b| render_card(b, now, cx)))
                .into_any_element(),
        )
    }

    pub(super) fn test_build_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let build = self
            .state()
            .test_builds()
            .iter()
            .find(|b| b.state.is_live())?;
        let project = build.project;
        let text = status_line(build, now_ms());
        let link = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .text_color(color("accent-blue"))
                .hover(|l| l.underline())
                .aria_label(label)
                .child(label)
        };
        Some(
            div()
                .id("status-test-build")
                .flex()
                .flex_none()
                .items_center()
                .gap(ui_px(8.))
                .aria_label(text.clone())
                .child(spinner("status-test-build-spinner", 12., "accent-blue"))
                .child(text)
                .child(
                    link("status-test-build-open", "Open folder")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reveal_test_build(project, window, cx)
                        }))
                        .test_support(),
                )
                .child(
                    link("status-test-build-stop", "Stop and remove")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.stop_test_build(project, window, cx)
                        }))
                        .test_support(),
                )
                .test_support()
                .into_any_element(),
        )
    }
}

/// A working step's time while it shows tenths, painted over a hidden copy with what moves.
fn live_step_time(i: usize, started: i64, took: String) -> impl IntoElement {
    let id = format!("test-step-time-{i}");
    #[cfg(test)]
    let key = id.clone();
    div()
        .relative()
        .child(div().opacity(0.).child(took))
        .child(moving(
            SharedString::from(id),
            Plays::Forever(Duration::from_secs(1)),
            move |bounds, _, style, window, cx| {
                let ms = now_ms() - started;
                #[cfg(test)]
                super::common::test_motion::PHASES
                    .with(|p| p.borrow_mut().insert(key.clone(), ms as f32 / 1000.));
                let text = SharedString::from(step_time(ms));
                let size = style.font_size.to_pixels(window.rem_size());
                let run = style.to_run(text.len());
                let line = window.text_system().shape_line(text, size, &[run], None);
                let at = point(bounds.right() - line.width, bounds.top());
                line.paint(at, bounds.size.height, TextAlign::Left, None, window, cx)
                    .ok();
            },
        ))
}

fn render_step(i: usize, step: &TestBuildStep, now: i64, still: bool) -> AnyElement {
    let mark = match step.state {
        StepState::Working => {
            spinner(format!("test-step-spinner-{i}"), 12., "accent-blue").into_any_element()
        }
        StepState::Done => div()
            .text_color(color("success"))
            .child("✓")
            .into_any_element(),
        StepState::Failed => div()
            .text_color(color("danger"))
            .child("✕")
            .into_any_element(),
    };
    let ms = step.ended_at.unwrap_or(now) - step.started_at;
    let took = step_time(ms);
    let live = step.state == StepState::Working;
    if live {
        counts_seconds(ms);
    }
    let mark_word = match step.state {
        StepState::Working => "…",
        StepState::Done => "✓",
        StepState::Failed => "✕",
    };
    div()
        .id(SharedString::from(format!("test-step-{i}")))
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .aria_label(format!("{mark_word} {} {took}", step.text))
        .child(div().flex_none().w(ui_px(14.)).child(mark))
        .child(div().flex_1().min_w_0().truncate().child(step.text.clone()))
        .child(
            div()
                .flex_none()
                .text_color(color("text-tertiary"))
                .font_family(code_family())
                .text_size(scale::mono(11.))
                .child(if live && ms < 10_000 && !still {
                    live_step_time(i, step.started_at, took).into_any_element()
                } else {
                    took.into_any_element()
                }),
        )
        .test_support()
        .into_any_element()
}

fn render_card(build: &TestBuild, now: i64, cx: &mut Context<Workspace>) -> AnyElement {
    let project = build.project;
    let title = card_title(build);
    let close = match build.state {
        s if s.is_live() => "Stop",
        TestBuildState::Passed | TestBuildState::Failed => "Remove",
        _ => "Dismiss",
    };
    let mut card = div()
        .id(SharedString::from(format!("test-build-{project}")))
        .flex()
        .flex_col()
        .gap(ui_px(10.))
        .p(ui_px(14.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color(if build.clash.is_some() {
            "danger-card-border"
        } else {
            "border-100"
        }))
        .bg(color("bg-100"))
        .child(
            div()
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .child(
                    div()
                        .id("test-build-title")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .aria_label(title.clone())
                        .child(title)
                        .test_support(),
                )
                .child(
                    Button::new("test-build-stop")
                        .outline()
                        .xsmall()
                        .label(close)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.stop_test_build(project, window, cx)
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(ui_px(4.))
                .text_size(scale::text(12.))
                .children(
                    build
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(i, s)| render_step(i, s, now, cx.reduce_motion())),
                ),
        );
    if let Some((line, token)) = state_line(build) {
        card = card.child(
            div()
                .id("test-build-state")
                .text_size(scale::text(12.))
                .text_color(color(token))
                .aria_label(line.clone())
                .child(line)
                .test_support(),
        );
    }
    if let (Some(clash), Some(line), Some(rebase)) =
        (&build.clash, clash_line(build), rebase_label(build))
    {
        let without = format!("Try without #{}", clash.pr);
        card = card
            .child(
                div()
                    .id("test-build-clash")
                    .flex()
                    .flex_col()
                    .gap(ui_px(4.))
                    .aria_label(line.clone())
                    .child(
                        div()
                            .text_color(color("danger"))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .child(line),
                    )
                    .child(
                        div()
                            .id("test-build-clash-files")
                            .font_family(code_family())
                            .text_size(scale::mono(12.))
                            .aria_label(clash.files.join(", "))
                            .children(clash.files.iter().map(|f| div().child(f.clone())))
                            .test_support(),
                    )
                    .child(
                        div()
                            .id("test-build-nothing-built")
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .aria_label(NOTHING_BUILT)
                            .child(NOTHING_BUILT)
                            .test_support(),
                    )
                    .test_support(),
            )
            .child(
                div()
                    .flex()
                    .gap(ui_px(8.))
                    .child(
                        Button::new("test-build-rebase")
                            .primary()
                            .small()
                            .label(rebase)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_forge_to_rebase(project, window, cx)
                            })),
                    )
                    .child(
                        Button::new("test-build-without")
                            .outline()
                            .small()
                            .label(without)
                            .disabled(build.prs.len() < 2)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.try_without(project, window, cx)
                            })),
                    ),
            );
    }
    if !build.output.is_empty() {
        card = card.child(
            div()
                .id("test-build-output")
                .max_h(ui_px(240.))
                .overflow_y_scroll()
                .p(ui_px(10.))
                .rounded(ui_px(6.))
                .bg(color("surface-200"))
                .font_family(code_family())
                .text_size(scale::mono(11.))
                .line_height(scale::line(16.))
                .aria_label(build.output.join("\n"))
                .children(build.output.iter().map(|l| div().child(l.clone())))
                .test_support(),
        );
    }
    card.test_support().into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{card_title, clash_line, rebase_label, rebase_message, status_line, step_time};
    use crew_core::ids::ProjectId;
    use crew_proto::{Clash, TestBuild, TestBuildPr, TestBuildState};

    fn build(prs: &[u64]) -> TestBuild {
        TestBuild {
            project: ProjectId::new(),
            base: "main".into(),
            prs: prs
                .iter()
                .map(|&number| TestBuildPr {
                    number,
                    title: String::new(),
                })
                .collect(),
            command: "make".into(),
            folder: "/tmp/x".into(),
            state: TestBuildState::Running,
            steps: vec![],
            output: vec![],
            started_at: 0,
            clash: None,
            error: None,
        }
    }

    #[test]
    fn a_build_reads_as_its_prs_on_main() {
        let b = build(&[46, 47, 48]);
        assert_eq!(card_title(&b), "3 PRs on main · #46 · #47 · #48");
        assert_eq!(card_title(&build(&[46])), "1 PR on main · #46");
        assert_eq!(
            status_line(&b, 14 * 60_000 + 59_000),
            "Test build running · #46 #47 #48 · 14m"
        );
        assert_eq!(step_time(420), "0.4s");
        assert_eq!(step_time(12_300), "12s");
        assert_eq!(step_time(185_000), "3m 05s");
    }

    #[test]
    fn a_clash_names_what_it_clashed_with() {
        let mut b = build(&[46, 47]);
        b.clash = Some(Clash {
            pr: 47,
            with: vec![46],
            files: vec!["src/a.rs".into()],
        });
        assert_eq!(
            clash_line(&b).as_deref(),
            Some("Couldn't merge #47: it clashes with #46")
        );
        assert_eq!(
            rebase_label(&b).as_deref(),
            Some("Ask Forge to rebase #47 on #46")
        );
        assert_eq!(
            rebase_message(&b).as_deref(),
            Some(
                "@Forge please rebase #47 on #46 and push it. Tried together on main in the order #46, #47, they clash in src/a.rs."
            )
        );
        b.clash.as_mut().unwrap().with.clear();
        assert_eq!(
            clash_line(&b).as_deref(),
            Some("Couldn't merge #47: it clashes with main")
        );
    }
}
