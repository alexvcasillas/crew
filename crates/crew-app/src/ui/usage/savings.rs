//! Usage › Savings: what checks and smaller pictures kept out of agents'
//! context this week, from one query over check_runs.

use crew_proto::{Request, Savings};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::common::now_ms;
use super::super::running_view::Section;
use super::super::settings::checks::approx;
use super::super::settings::projects::ProjectTab;
use super::super::settings::{Page, segment, segmented};
use super::super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

pub const ESTIMATES: &str = "Estimates: Crew counts the full log's tokens with the same rough rule it uses elsewhere (about 4 characters a token), and the summary's exactly.";
const WEEK_MS: i64 = 7 * 24 * 3_600_000;

fn stat(id: &'static str, label: &str, value: String, sub: String) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .min_w(ui_px(160.))
        .flex()
        .flex_col()
        .gap(ui_px(2.))
        .p(ui_px(14.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color("border-100"))
        .bg(color("surface-100"))
        .aria_label(format!("{label} {value} {sub}"))
        .child(
            div()
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(scale::text(20.))
                .font_weight(weight(FontWeight::SEMIBOLD))
                .child(value),
        )
        .child(
            div()
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .child(sub),
        )
        .test_support()
}

fn heading(text: &str) -> impl IntoElement {
    div()
        .mt(scale::row(20.))
        .mb(ui_px(8.))
        .text_size(scale::text(13.))
        .font_weight(weight(FontWeight::SEMIBOLD))
        .child(text.to_string())
}

fn row(id: SharedString, cells: Vec<(String, bool)>) -> impl IntoElement {
    let label = cells
        .iter()
        .map(|(c, _)| c.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    div()
        .id(id)
        .flex()
        .py(scale::row(6.))
        .border_b_1()
        .border_color(color("border-100"))
        .text_size(scale::text(13.))
        .aria_label(label)
        .children(cells.into_iter().enumerate().map(|(i, (text, dim))| {
            div()
                .when(i == 0, |c| c.flex_1())
                .when(i > 0, |c| c.w(ui_px(90.)).flex().justify_end())
                .text_color(color(if dim { "text-tertiary" } else { "text-primary" }))
                .child(text)
        }))
        .test_support()
}

impl Workspace {
    pub(super) fn set_usage_savings(&mut self, open: bool, cx: &mut Context<Self>) {
        let Some(view) = self.running.as_mut() else {
            return;
        };
        view.usage_tab.savings_open = open;
        if open {
            self.load_savings(cx);
        }
        cx.notify();
    }

    pub(super) fn load_savings(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.running.as_mut() else {
            return;
        };
        if view.section != Section::Usage || !view.usage_tab.savings_open {
            return;
        }
        let now = now_ms();
        let answer = self.client.request(Request::Savings {
            from_ms: now - WEEK_MS,
            to_ms: now + 1,
        });
        view.usage_tab.savings_task = Some(cx.spawn(async move |this, cx| {
            let got = answer
                .await
                .and_then(|v| serde_json::from_value::<Savings>(v).map_err(|e| e.to_string()));
            this.update(cx, |this, cx| {
                if let Some(view) = this.running.as_mut() {
                    let tab = &mut view.usage_tab;
                    tab.savings_task = None;
                    match got {
                        Ok(s) => tab.savings = Some(s),
                        Err(e) => tab.error = Some(e),
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn see_suggestion(
        &mut self,
        project: crew_core::ids::ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(Page::Projects, window, cx);
        self.select_project(project, window, cx);
        self.show_project_tab(ProjectTab::Checks, cx);
    }

    pub(super) fn render_usage_switch(&self, savings: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .mb(ui_px(16.))
            .w(ui_px(240.))
            .child(segmented(vec![
                segment("usage-tab-overview", "Overview", !savings)
                    .on_click(cx.listener(|this, _, _, cx| this.set_usage_savings(false, cx)))
                    .test_support()
                    .into_any_element(),
                segment("usage-tab-savings", "Savings", savings)
                    .on_click(cx.listener(|this, _, _, cx| this.set_usage_savings(true, cx)))
                    .test_support()
                    .into_any_element(),
            ]))
            .into_any_element()
    }

    pub(super) fn render_savings(&self, s: Option<&Savings>, cx: &mut Context<Self>) -> AnyElement {
        let Some(s) = s else {
            return div()
                .text_size(scale::text(13.))
                .text_color(color("text-tertiary"))
                .child("Loading…")
                .into_any_element();
        };
        let state = self.state();
        let t = &s.totals;
        let name = |p| {
            state
                .project(p)
                .map_or_else(|| "Removed project".to_string(), |p| p.name.clone())
        };
        let projects = s.by_project.iter().enumerate().map(|(i, p)| {
            row(
                format!("savings-project-{i}").into(),
                vec![(name(p.project), false), (approx(p.saved), false)],
            )
        });
        let checks = s.by_check.iter().enumerate().map(|(i, c)| {
            row(
                format!("savings-check-{i}").into(),
                vec![
                    (c.name.clone(), false),
                    (c.runs.to_string(), false),
                    (approx(c.saved), false),
                ],
            )
        });
        let hint = s.hint.clone().map(|h| {
            let project = h.project;
            div()
                .id("savings-hint")
                .mt(scale::row(16.))
                .flex()
                .items_center()
                .gap(ui_px(12.))
                .p(ui_px(12.))
                .rounded(ui_px(8.))
                .border_1()
                .border_color(color("accent-blue"))
                .bg(color("info-subtle"))
                .text_size(scale::text(13.))
                .aria_label(h.text.clone())
                .child(div().flex_1().child(h.text))
                .child(
                    div()
                        .id("savings-see-suggestion")
                        .flex_none()
                        .text_color(color("accent-blue"))
                        .cursor_pointer()
                        .aria_label("See suggestion")
                        .child("See suggestion")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.see_suggestion(project, window, cx)
                        }))
                        .test_support(),
                )
                .test_support()
        });
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(ui_px(12.))
                    .child(stat(
                        "savings-kept",
                        "Kept out of context this week",
                        format!("{} tokens", approx(t.kept)),
                        "full logs minus summaries".into(),
                    ))
                    .child(stat(
                        "savings-checks",
                        "Checks run",
                        t.checks.to_string(),
                        format!("{} from cache", t.cached),
                    ))
                    .child(stat(
                        "savings-images",
                        "Screenshots made smaller",
                        t.images.to_string(),
                        format!("{} tokens saved", approx(t.image_tokens_saved)),
                    ))
                    .child(stat(
                        "savings-shell",
                        "Shell test runs",
                        t.shell_runs.to_string(),
                        format!(
                            "agents skipped the check, {} tokens",
                            approx(t.shell_tokens)
                        ),
                    )),
            )
            .child(heading("By project"))
            .children(projects)
            .child(heading("By check"))
            .child(row(
                "savings-check-head".into(),
                vec![
                    ("Check".into(), true),
                    ("Runs".into(), true),
                    ("Saved".into(), true),
                ],
            ))
            .children(checks)
            .children(hint)
            .child(
                div()
                    .id("savings-estimates")
                    .mt(scale::row(24.))
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(ESTIMATES)
                    .child(ESTIMATES)
                    .test_support(),
            )
            .into_any_element()
    }
}
