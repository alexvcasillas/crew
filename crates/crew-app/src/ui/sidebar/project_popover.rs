use crew_core::event::RunStatus;
use crew_core::ids::ProjectId;
use crew_core::project_kind::WorkMode;
use crew_proto::{ProjectOverview, Request};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::common::{ago, dot, elapsed, now_ms, rolling_text, runtime_chip, status_word};
use super::super::workspace::{Place, Workspace};
use super::thread_popover::{POPOVER_ABOVE, POPOVER_LINGER, POPOVER_WIDTH, small_button};
use crate::model::ThreadStatus;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

impl Workspace {
    pub(super) fn project_card_hovered(
        &mut self,
        project: ProjectId,
        ix: usize,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let sidebar = &mut self.sidebar;
        if hovered {
            sidebar.project_linger = None;
            if sidebar.hovered_project != Some((project, ix)) {
                let opened = sidebar.hovered_project.map(|(p, _)| p) != Some(project);
                sidebar.hovered_project = Some((project, ix));
                if opened {
                    self.ask_peek(project, cx);
                }
                cx.notify();
            }
            return;
        }
        if sidebar.hovered_project.is_some_and(|(p, _)| p == project) {
            self.close_project_popover_later(cx);
        }
    }

    /// Closes the popover now. The pointer may be on it: once it is no
    /// longer drawn no hover-out comes, so its hovered flag is cleared too.
    pub(super) fn close_project_popover(&mut self) {
        let s = &mut self.sidebar;
        s.hovered_project = None;
        s.project_popover_hovered = false;
        s.project_linger = None;
    }

    fn close_project_popover_later(&mut self, cx: &mut Context<Self>) {
        let shown = self.sidebar.hovered_project;
        self.sidebar.project_linger = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POPOVER_LINGER).await;
            this.update(cx, |this, cx| {
                let s = &mut this.sidebar;
                s.project_linger = None;
                if !s.project_popover_hovered && s.hovered_project == shown {
                    s.hovered_project = None;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// An answer that comes once another card is hovered is dropped.
    fn ask_peek(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        // The overview hovering preloads serves as well.
        if self.overviews.contains_key(&project) || self.preloading.contains(&project) {
            return;
        }
        let answer = self.client.request(Request::ProjectOverview {
            project,
            light: true,
        });
        self.sidebar.peek_task = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                let s = &mut this.sidebar;
                s.peek_task = None;
                if s.hovered_project.map(|(p, _)| p) != Some(project) {
                    return;
                }
                if let Some(overview) = answer
                    .ok()
                    .and_then(|v| serde_json::from_value::<ProjectOverview>(v).ok())
                {
                    s.peeks.insert(project, overview);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    #[cfg(test)]
    pub(crate) fn sidebar_peeking(&self) -> Option<()> {
        self.sidebar.peek_task.as_ref().map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn has_peek(&self, project: ProjectId) -> bool {
        self.sidebar.peeks.contains_key(&project)
    }

    /// `None` once the project is gone.
    pub(super) fn render_project_popover(
        &self,
        project: ProjectId,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.state();
        let stored = state.project(project)?;
        let card = self.sidebar.cards.get(&project)?;
        let row = self.sidebar.list.bounds_for_item(ix)?;
        let peek = self
            .sidebar
            .peeks
            .get(&project)
            .or_else(|| self.overviews.get(&project));
        let now = now_ms();
        let channels = state.channels(project);

        let mut working_ms = None;
        let (status, token) = if card.needs_you > 0 {
            (format!("Needs you · {}", card.needs_you), "warning")
        } else if card.working > 0 {
            let threads: Vec<_> = channels
                .iter()
                .flat_map(|c| state.threads(c.id))
                .map(|t| t.id)
                .collect();
            let working: Vec<_> = threads
                .iter()
                .flat_map(|t| state.live_runs(*t))
                .filter(|r| r.status == RunStatus::Working)
                .collect();
            let mut names: Vec<String> = working
                .iter()
                .filter_map(|r| state.agent(r.agent).map(|a| a.spec.name.clone()))
                .collect();
            names.dedup();
            let since = working.iter().map(|r| r.started_at).min().unwrap_or(now);
            let mut text = "Working".to_string();
            if !names.is_empty() {
                text.push_str(&format!(" · {}", names.join(", ")));
            }
            working_ms = Some((now - since, format!("{text} ·")));
            text.push_str(&format!(" · {}", elapsed(now - since)));
            (text, "accent-blue")
        } else {
            match card.last {
                Some(last) if card.threads > 0 => (
                    format!("Idle · last run {}", ago(last, now)),
                    "text-tertiary",
                ),
                _ => ("No threads yet".to_string(), "text-tertiary"),
            }
        };

        let mode = match stored.work_mode {
            WorkMode::OwnCopy => "worktree per thread",
            WorkMode::InPlace => "in place",
        };
        let branch = format!(
            "{} · {mode}",
            card.branch.as_deref().unwrap_or("current branch")
        );
        let channel_names = channels
            .iter()
            .map(|c| format!("#{}", c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let week: u32 = peek.map_or(0, |p| p.channels.iter().map(|c| c.stats.threads_week).sum());
        let threads = if card.threads == 0 {
            "None yet".to_string()
        } else {
            let mut parts = vec![card.threads.to_string()];
            if card.working > 0 {
                parts.push(format!("{} working", card.working));
            }
            if card.needs_you > 0 {
                parts.push(format!("{} needs you", card.needs_you));
            }
            if week > 0 {
                parts.push(format!("{week} this week"));
            }
            parts.join(" · ")
        };
        let agents: Vec<(String, String)> = peek
            .map(|p| {
                p.agents
                    .iter()
                    .filter_map(|u| state.agent(u.agent))
                    .map(|a| (a.spec.name.clone(), runtime_chip(&a.spec)))
                    .collect()
            })
            .unwrap_or_default();
        let last = card
            .last
            .map_or_else(|| "Never".to_string(), |l| ago(l, now));
        let has_channels = !channels.is_empty();

        let pop = div()
            .id("project-popover")
            .w(ui_px(POPOVER_WIDTH))
            .bg(color("surface-raised"))
            .border_1()
            .border_color(color("border-200"))
            .rounded(ui_px(8.))
            .shadow_lg()
            .occlude()
            .aria_label(stored.name.clone())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.sidebar.project_popover_hovered = *hovered;
                if *hovered {
                    this.sidebar.project_linger = None;
                } else {
                    this.close_project_popover_later(cx);
                }
            }))
            .child(
                div()
                    .px(ui_px(12.))
                    .pt(scale::row(12.))
                    .pb(scale::row(8.))
                    .border_b_1()
                    .border_color(color("border-100"))
                    .child(
                        div()
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .line_height(scale::line(20.))
                            .child(stored.name.clone()),
                    )
                    .child(
                        div()
                            .id("project-popover-status")
                            .mt(scale::row(2.))
                            .text_size(scale::text(12.))
                            .text_color(color(token))
                            .aria_label(status.clone())
                            .map(|el| match working_ms {
                                Some((ms, lead)) => el
                                    .flex()
                                    .items_center()
                                    .gap(ui_px(4.))
                                    .child(
                                        div().id("project-popover-lead").child(lead).test_support(),
                                    )
                                    .child(
                                        rolling_text(
                                            "project-popover-elapsed",
                                            &elapsed(ms - 1000),
                                            &elapsed(ms),
                                        )
                                        .font_family(code_family())
                                        .text_size(scale::mono(12.))
                                        .test_support(),
                                    ),
                                None => el.child(status),
                            })
                            .test_support(),
                    ),
            )
            .child(
                div()
                    .py(scale::row(8.))
                    .child(kv(
                        "Folder",
                        "project-popover-folder",
                        card.folder.clone(),
                        div()
                            .font_family(code_family())
                            .text_size(scale::mono(11.))
                            .truncate()
                            .child(card.folder.clone())
                            .into_any_element(),
                    ))
                    .child(kv(
                        "Branch",
                        "project-popover-branch",
                        branch.clone(),
                        branch.into_any_element(),
                    ))
                    .when(has_channels, |list| {
                        list.child(kv(
                            "Channels",
                            "project-popover-channels",
                            channel_names,
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_x(ui_px(10.))
                                .gap_y(ui_px(2.))
                                .children(channels.iter().map(|c| {
                                    let status = state.channel_status(c.id);
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(ui_px(5.))
                                        .child(format!("#{}", c.name))
                                        .when(
                                            !matches!(
                                                status,
                                                ThreadStatus::Idle | ThreadStatus::Queued
                                            ),
                                            |el| el.child(dot(status_word(status).1)),
                                        )
                                }))
                                .into_any_element(),
                        ))
                    })
                    .child(kv(
                        "Threads",
                        "project-popover-threads",
                        threads.clone(),
                        threads.into_any_element(),
                    ))
                    .when(!agents.is_empty(), |list| {
                        let label = agents
                            .iter()
                            .map(|(n, c)| format!("{n} {c}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        list.child(kv(
                            "Agents",
                            "project-popover-agents",
                            label,
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_px(6.))
                                .children(agents.into_iter().map(|(name, chip)| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(ui_px(4.))
                                        .child(name)
                                        .child(super::super::common::chip(chip))
                                }))
                                .into_any_element(),
                        ))
                    })
                    .child(kv(
                        "Last",
                        "project-popover-last",
                        last.clone(),
                        last.into_any_element(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(ui_px(6.))
                    .px(ui_px(12.))
                    .py(scale::row(8.))
                    .border_t_1()
                    .border_color(color("border-100"))
                    .child(
                        small_button("project-popover-open", "Open overview", false)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_project_popover();
                                this.open_place(Place::Project(project), window, cx);
                            }))
                            .test_support(),
                    )
                    .when(has_channels, |bar| {
                        bar.child(
                            small_button("project-popover-new-thread", "New thread", true)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_project_popover();
                                    this.new_thread_in_project(project, window, cx);
                                }))
                                .test_support(),
                        )
                    })
                    .child(
                        small_button("project-popover-terminal", "Terminal", true)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_project_popover();
                                this.open_project_in_terminal(project, window, cx);
                            }))
                            .test_support(),
                    ),
            )
            .test_support();
        let x = self.sidebar_width() + ui_px(8.);
        Some(
            deferred(
                anchored()
                    .position(point(x, row.origin.y - scale::row(POPOVER_ABOVE)))
                    .snap_to_window_with_margin(ui_px(8.))
                    .child(pop),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

fn kv(key: &'static str, id: &'static str, label: String, value: AnyElement) -> impl IntoElement {
    div()
        .flex()
        .gap(ui_px(12.))
        .px(ui_px(12.))
        .py(scale::row(4.))
        .text_size(scale::text(12.))
        .line_height(scale::line(18.))
        .child(
            div()
                .w(ui_px(72.))
                .flex_none()
                .text_color(color("text-tertiary"))
                .child(key),
        )
        .child(
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .text_color(color("text-primary"))
                .aria_label(label)
                .child(value)
                .test_support(),
        )
}
