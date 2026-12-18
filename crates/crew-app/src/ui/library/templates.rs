//! Board 5: the new channel dialog's "Start from" templates.

use std::collections::HashMap;

use crew_core::agent::Runtime;
use crew_core::ids::{AgentId, ChannelId, ProjectId};
use crew_library::Kind;
use crew_proto::{LibraryIndexInfo, MemberChoice, Request, TeamMember, TeamTemplateInfo};
use gpui_kit::component::{Icon, IconName, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::preview::choice_for;
use super::{Tab, decode};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::common::monogram;
use crate::ui::dialogs::DialogKind;
use crate::ui::motion::{after, slide_between, stagger};
use crate::ui::settings::Page;
use crate::ui::settings::agents::runtime_usable;
use crate::ui::workspace::Workspace;

pub const EMPTY_TITLE: &str = "Start empty";
pub const EMPTY_BODY: &str = "No agents yet. Mention any agent in a thread to bring them in.";
const LIFT: f32 = 2.;
const LIFT_TIME: std::time::Duration = std::time::Duration::from_millis(140);
const FAN: std::time::Duration = std::time::Duration::from_millis(160);
const FAN_STEP: std::time::Duration = std::time::Duration::from_millis(40);
pub const MORE: &str = "Browse more teams in the library";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePick {
    /// The first template, once they are known.
    Default,
    Empty,
    Team(String),
}

/// What picking a template does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TemplatePlan {
    /// Members in the crew that can run, in the team's order.
    pub present: Vec<(String, AgentId)>,
    /// Members the library adds, by slug and name.
    pub missing: Vec<(String, String)>,
    /// Members in the crew whose CLI isn't installed.
    pub left_out: Vec<(String, Runtime, AgentId)>,
}

/// `security-engineer` reads as "Security Engineer" until the library is read.
pub fn title_case(slug: &str) -> String {
    slug.split('-')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// crewd names a member it has no library copy for by its slug.
fn known_name(m: &TeamMember) -> String {
    if m.name == m.slug {
        title_case(&m.slug)
    } else {
        m.name.clone()
    }
}

/// "A", "A and B", "A, B and C".
pub fn names(list: &[&str]) -> String {
    match list {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

impl TemplatePlan {
    pub fn status(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.missing.is_empty() {
            let missing: Vec<&str> = self.missing.iter().map(|(_, n)| n.as_str()).collect();
            lines.push(format!("Adds {} from the library", names(&missing)));
        }
        for (name, runtime, _) in &self.left_out {
            lines.push(format!(
                "{name} runs on {}, which isn't installed, so it isn't added. Pick an installed CLI for it in Settings › Agents.",
                runtime.label()
            ));
        }
        if lines.is_empty() {
            let present: Vec<&str> = self.present.iter().map(|(n, _)| n.as_str()).collect();
            let are = if present.len() == 1 { "is" } else { "are" };
            lines.push(format!(
                "{} {are} already in your crew. Nothing new to add.",
                names(&present)
            ));
        }
        lines
    }

    pub fn confirm_label(&self) -> String {
        if self.missing.is_empty() {
            return "Create channel".into();
        }
        let missing: Vec<&str> = self.missing.iter().map(|(_, n)| n.as_str()).collect();
        format!("Create channel and add {}", names(&missing))
    }
}

impl Workspace {
    pub(crate) fn load_channel_templates(&mut self, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::TeamTemplates);
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let Ok(templates) = decode::<Vec<TeamTemplateInfo>>(answer.await) else {
                return;
            };
            let mut agents: Vec<String> = Vec::new();
            for t in &templates {
                for a in &t.agents {
                    if !agents.contains(a) {
                        agents.push(a.clone());
                    }
                }
            }
            let members =
                decode::<Vec<TeamMember>>(client.request(Request::ResolveTeam { agents }).await)
                    .unwrap_or_default();
            this.update(cx, |this, cx| {
                this.team_templates = templates;
                this.team_members = members.into_iter().map(|m| (m.slug.clone(), m)).collect();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn picked_template(&self, pick: &TemplatePick) -> Option<&TeamTemplateInfo> {
        match pick {
            TemplatePick::Default => self
                .team_templates
                .iter()
                .find(|t| self.template_plan(t).missing.is_empty()),
            TemplatePick::Empty => None,
            TemplatePick::Team(slug) => self.team_templates.iter().find(|t| t.slug == *slug),
        }
    }

    pub(crate) fn template_plan(&self, template: &TeamTemplateInfo) -> TemplatePlan {
        let mut plan = TemplatePlan::default();
        for slug in &template.agents {
            let member = self.team_members.get(slug);
            let agent = member
                .and_then(|m| m.agent)
                .and_then(|id| self.state().agent(id));
            match agent {
                Some(a) if runtime_usable(&a.spec.runtime, &self.runtimes) => {
                    plan.present.push((a.spec.name.clone(), a.id));
                }
                Some(a) => plan
                    .left_out
                    .push((a.spec.name.clone(), a.spec.runtime.clone(), a.id)),
                None => plan.missing.push((
                    slug.clone(),
                    member.map_or_else(|| title_case(slug), known_name),
                )),
            }
        }
        plan
    }

    fn member_name(&self, slug: &str) -> String {
        let member = self.team_members.get(slug);
        member
            .and_then(|m| m.agent)
            .and_then(|id| self.state().agent(id))
            .map(|a| a.spec.name.clone())
            .or_else(|| member.map(known_name))
            .unwrap_or_else(|| title_case(slug))
    }

    pub(crate) fn pick_template(&mut self, pick: TemplatePick, cx: &mut Context<Self>) {
        if let Some(open) = self.dialog.as_mut()
            && let DialogKind::NewChannel { template, .. } = &mut open.kind
        {
            *template = pick;
            open.error = None;
            cx.notify();
        }
    }

    pub(crate) fn new_channel_confirm_label(&self, pick: &TemplatePick) -> String {
        self.picked_template(pick).map_or_else(
            || "Create channel".into(),
            |t| self.template_plan(t).confirm_label(),
        )
    }

    pub(crate) fn render_templates(
        &self,
        pick: &TemplatePick,
        this: WeakEntity<Self>,
    ) -> AnyElement {
        let picked = self.picked_template(pick).map(|t| t.slug.clone());
        let cards: Vec<AnyElement> = self
            .team_templates
            .iter()
            .map(|t| {
                let on = picked.as_deref() == Some(t.slug.as_str());
                let member_names: Vec<String> =
                    t.agents.iter().map(|a| self.member_name(a)).collect();
                let slug = t.slug.clone();
                let this = this.clone();
                let avatars = member_names.iter().enumerate().map(|(i, n)| {
                    let avatar = div()
                        .id(SharedString::from(format!("template-{slug}-avatar-{i}")))
                        .when(i > 0, |d| d.ml(ui_px(-8.)))
                        .child(monogram(n, 22.).rounded_full())
                        .test_support();
                    let key = format!("template-{slug}-avatar-{i}");
                    if on {
                        after(
                            SharedString::from(format!("{key}-fan")),
                            key,
                            avatar,
                            stagger(i, FAN_STEP, usize::MAX),
                            FAN,
                            move |d, t| d.relative().left(px(-14. * i as f32 * (1. - t))),
                        )
                        .into_any_element()
                    } else {
                        avatar.into_any_element()
                    }
                });
                let card = div()
                    .id(SharedString::from(format!("template-{slug}")))
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .p(ui_px(14.))
                    .rounded(ui_px(8.))
                    .border_1()
                    .border_color(color(if on { "accent-blue" } else { "border-200" }))
                    .cursor_pointer()
                    .role(Role::RadioButton)
                    .aria_label(if on {
                        format!("{} (selected)", t.name)
                    } else {
                        t.name.clone()
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(div().flex().flex_1().children(avatars))
                            .when(on, |row| {
                                row.child(
                                    Icon::new(IconName::CircleCheck)
                                        .size(ui_px(16.))
                                        .text_color(color("text-primary")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .child(t.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child(t.description.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(ui_px(6.))
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child(member_names.join(" + "))
                            .when(!t.builtin, |row| {
                                row.child(
                                    div()
                                        .text_color(color("text-tertiary"))
                                        .child("· From library"),
                                )
                            }),
                    )
                    .on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.pick_template(TemplatePick::Team(slug.clone()), cx);
                        })
                        .ok();
                    })
                    .test_support();
                if on {
                    slide_between(
                        SharedString::from(format!("template-{}-lift-run", t.slug)),
                        format!("template-{}-lift", t.slug),
                        card.relative(),
                        0.,
                        -LIFT,
                        LIFT_TIME,
                    )
                    .into_any_element()
                } else {
                    card.into_any_element()
                }
            })
            .collect();
        let empty_on = picked.is_none();
        let empty = {
            let this = this.clone();
            div()
                .id("template-empty")
                .flex()
                .flex_col()
                .gap(ui_px(4.))
                .p(ui_px(14.))
                .rounded(ui_px(8.))
                .border_1()
                .border_dashed()
                .border_color(color(if empty_on {
                    "accent-blue"
                } else {
                    "border-200"
                }))
                .cursor_pointer()
                .role(Role::RadioButton)
                .aria_label(if empty_on {
                    format!("{EMPTY_TITLE} (selected)")
                } else {
                    EMPTY_TITLE.to_string()
                })
                .child(
                    div()
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .child(EMPTY_TITLE),
                )
                .child(
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-secondary"))
                        .child(EMPTY_BODY),
                )
                .on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| this.pick_template(TemplatePick::Empty, cx))
                        .ok();
                })
                .test_support()
        };
        let status = self
            .picked_template(pick)
            .map(|t| self.template_plan(t).status());
        let more = {
            let this = this.clone();
            div()
                .id("template-more")
                .flex()
                .items_center()
                .gap(ui_px(4.))
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .cursor_pointer()
                .role(Role::Link)
                .aria_label(MORE)
                .child(MORE)
                .child("›")
                .on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.browse_more_teams(window, cx))
                        .ok();
                })
                .test_support()
        };
        let mut grid = div().flex().flex_col().gap(ui_px(10.));
        for pair in cards.into_iter().collect::<Vec<_>>().chunks_mut(2) {
            let mut row = div().flex().gap(ui_px(10.));
            for card in pair.iter_mut() {
                let card = std::mem::replace(card, div().into_any_element());
                row = row.child(div().flex_1().min_w_0().child(card));
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1());
            }
            grid = grid.child(row);
        }
        div()
            .id("new-channel-templates")
            .flex()
            .flex_col()
            .gap(ui_px(10.))
            .child(
                div()
                    .flex()
                    .child(
                        div()
                            .flex_1()
                            .text_size(scale::text(12.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .child("Start from"),
                    )
                    .child(
                        div()
                            .text_size(scale::text(12.))
                            .text_color(color("text-tertiary"))
                            .child("Teams you added from the library show up here"),
                    ),
            )
            .child(grid)
            .child(empty)
            .when_some(status, |col, lines| {
                col.child(
                    div()
                        .id("template-status")
                        .flex()
                        .gap(ui_px(8.))
                        .px(ui_px(12.))
                        .py(scale::row(8.))
                        .rounded(ui_px(6.))
                        .border_1()
                        .border_color(color("border-100"))
                        .text_size(scale::text(12.))
                        .aria_label(lines.join(" "))
                        .child(
                            Icon::new(IconName::Check)
                                .size(ui_px(12.))
                                .text_color(color("success")),
                        )
                        .child(div().flex().flex_col().children(lines))
                        .test_support(),
                )
            })
            .child(more)
            .test_support()
            .into_any_element()
    }

    fn browse_more_teams(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        window.close_dialog(cx);
        self.open_settings(Page::Agents, window, cx);
        self.open_library(window, cx);
        self.library_tab(Tab::Teams, cx);
    }

    /// Adds the template's missing agents, all or none, then creates the channel with its agents.
    pub(crate) fn confirm_new_channel(
        &mut self,
        project: ProjectId,
        name: String,
        description: String,
        pick: TemplatePick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let template = self.picked_template(&pick).cloned();
        let plan = template.as_ref().map(|t| self.template_plan(t));
        let taken: Vec<String> = self
            .state()
            .agents()
            .iter()
            .map(|a| a.spec.name.clone())
            .collect();
        let runtimes = self.runtimes.clone();
        let client = self.client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let made: Result<ChannelId, String> = async {
                let mut agents: Vec<AgentId> = Vec::new();
                if let (Some(t), Some(plan)) = (&template, &plan) {
                    if plan.missing.is_empty() {
                        agents = plan.present.iter().map(|(_, id)| *id).collect();
                    } else {
                        let index: LibraryIndexInfo = decode(
                            client
                                .request(Request::LibraryIndex { refresh: false })
                                .await,
                        )?;
                        let by_slug: HashMap<&str, &crew_library::IndexEntry> = index
                            .items
                            .iter()
                            .filter(|e| e.kind == Kind::Agent)
                            .map(|e| (e.slug.as_str(), e))
                            .collect();
                        let mut members = Vec::new();
                        for (slug, member) in &plan.missing {
                            let entry = by_slug
                                .get(slug.as_str())
                                .ok_or_else(|| crew_proto::library_download_failed(member))?;
                            let c = choice_for(entry, &runtimes, &taken);
                            members.push(MemberChoice {
                                slug: slug.clone(),
                                hash: entry.hash.clone(),
                                runtime: c.runtime,
                                model: c.model,
                                permission_mode: c.permission,
                            });
                        }
                        let team: Vec<AgentId> = decode(
                            client
                                .request(Request::AddLibraryTeam {
                                    slug: t.slug.clone(),
                                    members,
                                })
                                .await,
                        )?;
                        agents = team
                            .into_iter()
                            .filter(|id| !plan.left_out.iter().any(|(_, _, a)| a == id))
                            .collect();
                    }
                }
                let channel: ChannelId = decode(
                    client
                        .request(Request::CreateChannel {
                            project,
                            name: name.clone(),
                            agents,
                        })
                        .await,
                )?;
                if !description.is_empty() {
                    client
                        .request(Request::UpdateChannel {
                            channel,
                            name: name.clone(),
                            description,
                        })
                        .await?;
                }
                Ok(channel)
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                match made {
                    Ok(channel) => {
                        this.dialog = None;
                        window.close_dialog(cx);
                        this.leave_pages(cx);
                        this.select_channel(channel, window, cx);
                    }
                    Err(error) => {
                        if let Some(open) = &mut this.dialog {
                            open.busy = false;
                            open.error = Some(error);
                            open.task = None;
                        }
                    }
                }
                this.load_channel_templates(cx);
                cx.notify();
            })
            .ok();
        });
        if let Some(open) = &mut self.dialog {
            open.busy = true;
            open.error = None;
            open.task = Some(task);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{TemplatePlan, names};
    use crew_core::agent::Runtime;
    use crew_core::ids::AgentId;

    #[test]
    fn status_reads_like_board_five() {
        let plan = TemplatePlan {
            present: vec![
                ("Forge".into(), AgentId::new()),
                ("Sentinel".into(), AgentId::new()),
            ],
            ..Default::default()
        };
        assert_eq!(
            plan.status(),
            ["Forge and Sentinel are already in your crew. Nothing new to add."]
        );
        assert_eq!(plan.confirm_label(), "Create channel");
        let plan = TemplatePlan {
            missing: vec![("security-engineer".into(), "Security Engineer".into())],
            left_out: vec![("Sentinel".into(), Runtime::Codex, AgentId::new())],
            ..Default::default()
        };
        assert_eq!(
            plan.status(),
            [
                "Adds Security Engineer from the library",
                "Sentinel runs on Codex, which isn't installed, so it isn't added. Pick an installed CLI for it in Settings › Agents."
            ]
        );
        assert_eq!(
            plan.confirm_label(),
            "Create channel and add Security Engineer"
        );
        assert_eq!(names(&["A", "B", "C"]), "A, B and C");
    }
}
