//! Board 5: the new channel dialog's "Start from" templates.

use std::collections::HashMap;

use crew_core::agent::{PermissionMode, Runtime};
use crew_core::ids::{AgentId, ChannelId, ProjectId};
use crew_library::Kind;
use crew_proto::{LibraryIndexInfo, MemberChoice, Request, TeamMember, TeamTemplateInfo};
use gpui_kit::component::button::Button;
use gpui_kit::component::{Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::cli_ready;
use super::preview::{CHECKING, NO_CLI, ORDER, choice_for, suggested_runtime};
use super::{Tab, decode};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::common::monogram;
use crate::ui::dialogs::DialogKind;
use crate::ui::motion::slide_between;
use crate::ui::settings::Page;
use crate::ui::settings::agents::{auto_allowed, default_model};
use crate::ui::workspace::Workspace;

pub const EMPTY_TITLE: &str = "Start empty";
pub const EMPTY_BODY: &str = "No agents yet. Mention any agent in a thread to bring them in.";
const LIFT: f32 = 2.;
const LIFT_TIME: std::time::Duration = std::time::Duration::from_millis(140);
pub const MORE: &str = "Browse more teams in the library";

pub struct TeamJoin {
    pub channel: ChannelId,
    pub slug: String,
    pub error: Option<String>,
    _task: Task<()>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePick {
    /// The first template, once they are known.
    Default,
    /// Every agent in the crew: a new project's #general, as before teams.
    Everyone,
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
    /// The CLIs that can run agents, in the library's order of preference.
    pub installed: Vec<Runtime>,
    /// A missing member's CLI, by slug, when the library suggests one other than Claude Code.
    pub suggested: HashMap<String, Runtime>,
    /// crewd hasn't said yet which CLIs are installed.
    pub checking: bool,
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
            if self.checking {
                lines.push(CHECKING.into());
                return lines;
            }
            match self.installed.first() {
                None => lines.push(NO_CLI.into()),
                Some(to) => {
                    for want in ORDER.iter().filter(|r| !self.installed.contains(r)) {
                        let moved: Vec<&str> = self
                            .missing
                            .iter()
                            .filter(|(slug, _)| {
                                self.suggested.get(slug).unwrap_or(&Runtime::ClaudeCode) == want
                            })
                            .map(|(_, n)| n.as_str())
                            .collect();
                        if moved.is_empty() {
                            continue;
                        }
                        let run = if moved.len() == 1 { "runs" } else { "run" };
                        lines.push(format!(
                            "{} isn't installed, so {} {run} on {}.",
                            want.label(),
                            names(&moved),
                            to.label()
                        ));
                    }
                }
            }
        } else if self.checking {
            lines.push(CHECKING.into());
            return lines;
        }
        for (name, runtime, _) in &self.left_out {
            let then = if self.installed.is_empty() {
                ". Pick an installed CLI for it in Settings › Agents."
            } else {
                " unless you move it."
            };
            lines.push(format!(
                "{name} runs on {}, which isn't installed, so it isn't added{then}",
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

    /// A missing member can only be added when some CLI can run it.
    pub fn can_add(&self) -> bool {
        !self.checking && (self.missing.is_empty() || !self.installed.is_empty())
    }

    /// One "Run <name> on <CLI>" offer per left-out member.
    pub fn switches(&self) -> Vec<(AgentId, String)> {
        let Some(to) = self.installed.first() else {
            return Vec::new();
        };
        self.left_out
            .iter()
            .map(|(name, _, id)| (*id, format!("Run {name} on {}", to.label())))
            .collect()
    }

    pub fn confirm_label(&self) -> String {
        if self.missing.is_empty() {
            return "Create channel".into();
        }
        let missing: Vec<&str> = self.missing.iter().map(|(_, n)| n.as_str()).collect();
        format!("Create channel and add {}", names(&missing))
    }
}

pub(crate) fn choice_card(
    id: SharedString,
    avatars: &[String],
    on: bool,
    title: String,
    description: String,
    members: Div,
) -> Stateful<Div> {
    let avatars: Vec<_> = avatars
        .iter()
        .enumerate()
        .map(|(i, n)| {
            div()
                .id(SharedString::from(format!("{id}-avatar-{i}")))
                .when(i > 0, |d| d.ml(ui_px(-8.)))
                .child(monogram(n, 22.).rounded_full())
                .test_support()
        })
        .collect();
    div()
        .id(id)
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
            format!("{title} (selected)")
        } else {
            title.clone()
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
        .child(div().font_weight(weight(FontWeight::SEMIBOLD)).child(title))
        .child(
            div()
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .child(description),
        )
        .child(
            members
                .text_size(scale::text(12.))
                .text_color(color("text-secondary")),
        )
}

pub(crate) fn two_per_row(cards: Vec<AnyElement>) -> Div {
    let mut grid = div().flex().flex_col().gap(ui_px(10.));
    let mut cards = cards.into_iter();
    while let Some(first) = cards.next() {
        let second = cards.next();
        let filler = second.is_none().then(|| div().flex_1());
        grid = grid.child(
            div()
                .flex()
                .gap(ui_px(10.))
                .child(div().flex_1().min_w_0().child(first))
                .children(second.map(|c| div().flex_1().min_w_0().child(c)))
                .children(filler),
        );
    }
    grid
}

pub(crate) fn link(
    id: &'static str,
    text: &'static str,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(ui_px(4.))
        .text_size(scale::text(12.))
        .text_color(color("text-secondary"))
        .cursor_pointer()
        .role(Role::Link)
        .aria_label(text)
        .child(text)
        .child("›")
        .on_click(move |_, window, cx| on_click(window, cx))
}

/// Gets a template's missing members from the library, all or none, and answers with the
/// members that can run, in the team's order.
pub(crate) async fn team_agents(
    client: crate::client::ClientHandle,
    template: TeamTemplateInfo,
    plan: TemplatePlan,
    runtimes: Vec<crew_proto::RuntimeInfo>,
    taken: Vec<String>,
) -> Result<Vec<AgentId>, String> {
    if !plan.can_add() {
        return Err(if plan.checking { CHECKING } else { NO_CLI }.to_string());
    }
    if plan.missing.is_empty() {
        return Ok(plan.present.iter().map(|(_, id)| *id).collect());
    }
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
                slug: template.slug.clone(),
                members,
            })
            .await,
    )?;
    Ok(team
        .into_iter()
        .filter(|id| !plan.left_out.iter().any(|(_, _, a)| a == id))
        .collect())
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
            TemplatePick::Everyone | TemplatePick::Empty => None,
            TemplatePick::Team(slug) => self.team_templates.iter().find(|t| t.slug == *slug),
        }
    }

    pub(crate) fn template_plan(&self, template: &TeamTemplateInfo) -> TemplatePlan {
        let mut plan = TemplatePlan {
            installed: ORDER
                .iter()
                .filter(|r| cli_ready(r, &self.runtimes))
                .cloned()
                .collect(),
            checking: self.runtimes.is_empty(),
            ..Default::default()
        };
        for slug in &template.agents {
            let member = self.team_members.get(slug);
            let agent = member
                .and_then(|m| m.agent)
                .and_then(|id| self.state().agent(id));
            match agent {
                Some(a) if plan.checking || cli_ready(&a.spec.runtime, &self.runtimes) => {
                    plan.present.push((a.spec.name.clone(), a.id));
                }
                Some(a) => plan
                    .left_out
                    .push((a.spec.name.clone(), a.spec.runtime.clone(), a.id)),
                None => {
                    if let Some(want) = member.and_then(|m| m.runtime) {
                        plan.suggested.insert(slug.clone(), suggested_runtime(want));
                    }
                    plan.missing.push((
                        slug.clone(),
                        member.map_or_else(|| title_case(slug), known_name),
                    ));
                }
            }
        }
        plan
    }

    /// Moves a left-out member to the first installed CLI and its default model.
    fn move_to_installed(&mut self, agent: AgentId, cx: &mut Context<Self>) {
        let Some(to) = ORDER.iter().find(|r| cli_ready(r, &self.runtimes)).cloned() else {
            return;
        };
        let Some(mut spec) = self.state().agent(agent).map(|a| a.spec.clone()) else {
            return;
        };
        spec.model = default_model(&to, &self.runtimes);
        spec.runtime = to;
        if spec.permission_mode == PermissionMode::Auto && !auto_allowed(&spec.runtime, &spec.model)
        {
            spec.permission_mode = PermissionMode::EditFiles;
        }
        let answer = self.client.request(Request::UpdateAgent { agent, spec });
        cx.spawn(async move |this, cx| {
            if let Err(e) = answer.await {
                this.update(cx, |this, cx| {
                    if let Some(open) = this.dialog.as_mut() {
                        open.error = Some(e);
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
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
        let Some(open) = self.dialog.as_mut() else {
            return;
        };
        let template = match &mut open.kind {
            DialogKind::NewChannel { template, .. } => template,
            DialogKind::AddProject(add) => &mut add.team,
            _ => return,
        };
        *template = pick;
        open.error = None;
        cx.notify();
    }

    pub(crate) fn new_channel_confirm_label(&self, pick: &TemplatePick) -> String {
        self.picked_template(pick).map_or_else(
            || "Create channel".into(),
            |t| self.template_plan(t).confirm_label(),
        )
    }

    pub(crate) fn template_card(
        &self,
        t: &TeamTemplateInfo,
        on: bool,
        this: WeakEntity<Self>,
    ) -> AnyElement {
        let member_names: Vec<String> = t.agents.iter().map(|a| self.member_name(a)).collect();
        let slug = t.slug.clone();
        let card = choice_card(
            SharedString::from(format!("template-{slug}")),
            &member_names,
            on,
            t.name.clone(),
            t.description.clone(),
            div()
                .flex()
                .gap(ui_px(6.))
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
    }

    pub(crate) fn template_notes(
        &self,
        pick: &TemplatePick,
        this: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        let plan = self.template_plan(self.picked_template(pick)?);
        let lines = plan.status();
        let switches: Vec<AnyElement> = plan
            .switches()
            .into_iter()
            .map(|(agent, label)| {
                let this = this.clone();
                Button::new(SharedString::from(format!("template-switch-{agent}")))
                    .outline()
                    .small()
                    .label(label)
                    .on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| this.move_to_installed(agent, cx))
                            .ok();
                    })
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(ui_px(10.))
                .child(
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
                .when(!switches.is_empty(), |col| {
                    col.child(div().flex().flex_wrap().gap(ui_px(8.)).children(switches))
                })
                .into_any_element(),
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
                self.template_card(t, on, this.clone())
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
        let notes = self.template_notes(pick, this.clone());
        let more = link("template-more", MORE, move |window, cx| {
            this.update(cx, |this, cx| this.browse_more_teams(window, cx))
                .ok();
        })
        .test_support();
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
            .child(two_per_row(cards))
            .child(empty)
            .children(notes)
            .child(more)
            .test_support()
            .into_any_element()
    }

    pub(crate) fn browse_more_teams(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(DialogKind::AddProject(add)) = self.dialog.take().map(|d| d.kind) {
            self.parked_add_project = Some(add);
        }
        window.close_dialog(cx);
        self.open_settings(Page::Agents, window, cx);
        self.open_library(window, cx);
        self.library_tab(Tab::Teams, cx);
    }

    /// The agent each of a template's members is, while all of them are in the crew.
    fn team_ids(&self, template: &TeamTemplateInfo) -> Option<Vec<AgentId>> {
        template
            .agents
            .iter()
            .map(|slug| {
                self.team_members.get(slug)?.agent.filter(|id| {
                    self.state()
                        .agent(*id)
                        .is_some_and(|a| a.deleted_at.is_none())
                })
            })
            .collect()
    }

    fn channel_is_open(&self, channel: ChannelId) -> bool {
        self.state()
            .channel(channel)
            .is_some_and(|c| c.archived_at.is_none())
    }

    /// The template a channel's agents are exactly, if any.
    pub(crate) fn channel_team(&self, channel: ChannelId) -> Option<&TeamTemplateInfo> {
        let own: std::collections::HashSet<AgentId> =
            self.state().channel_agents(channel).into_iter().collect();
        if own.is_empty() {
            return None;
        }
        self.team_templates.iter().find(|t| {
            self.team_ids(t)
                .is_some_and(|ids| ids.into_iter().collect::<std::collections::HashSet<_>>() == own)
        })
    }

    pub(crate) fn teams_to_add(&self, channel: ChannelId) -> Vec<&TeamTemplateInfo> {
        if !self.channel_is_open(channel) {
            return Vec::new();
        }
        let own = self.state().channel_members(channel);
        self.team_templates
            .iter()
            .filter(|t| {
                // Members whose CLI isn't installed aren't added, so they don't count.
                let plan = self.template_plan(t);
                !plan.missing.is_empty() || plan.present.iter().any(|(_, id)| !own.contains(id))
            })
            .collect()
    }

    /// Gets the team's missing members from the library, then adds the team to the channel.
    pub(crate) fn add_team_to_channel(
        &mut self,
        channel: ChannelId,
        slug: String,
        cx: &mut Context<Self>,
    ) {
        if self.team_join.as_ref().is_some_and(|j| j.error.is_none())
            || !self.channel_is_open(channel)
        {
            return;
        }
        let Some(joining) = self.joining(&TemplatePick::Team(slug.clone())) else {
            return;
        };
        let client = self.client.clone();
        let task = cx.spawn(async move |this, cx| {
            let added: Result<Vec<AgentId>, String> = async {
                let agents = joining.await?;
                decode(
                    client
                        .request(Request::AddChannelAgents { channel, agents })
                        .await,
                )
            }
            .await;
            this.update(cx, |this, cx| {
                match added {
                    Ok(all) => {
                        this.team_join = None;
                        this.channel_agents_changed(channel, all, cx);
                    }
                    Err(error) => {
                        if let Some(join) = this.team_join.as_mut() {
                            join.error = Some(error);
                        }
                    }
                }
                this.load_channel_templates(cx);
                cx.notify();
            })
            .ok();
        });
        self.team_join = Some(TeamJoin {
            channel,
            slug,
            error: None,
            _task: task,
        });
        cx.notify();
    }

    /// What joining the picked template takes, or `None` when no template is picked.
    pub(crate) fn joining(
        &self,
        pick: &TemplatePick,
    ) -> Option<impl std::future::Future<Output = Result<Vec<AgentId>, String>> + 'static> {
        let template = self.picked_template(pick)?.clone();
        let plan = self.template_plan(&template);
        let taken = self
            .state()
            .agents()
            .iter()
            .map(|a| a.spec.name.clone())
            .collect();
        Some(team_agents(
            self.client.clone(),
            template,
            plan,
            self.runtimes.clone(),
            taken,
        ))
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
        let joining = self.joining(&pick);
        let client = self.client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let made: Result<ChannelId, String> = async {
                let agents = match joining {
                    Some(joining) => joining.await?,
                    None => Vec::new(),
                };
                let channel: ChannelId = decode(
                    client
                        .request(Request::CreateChannel {
                            project,
                            name: name.clone(),
                            agents,
                            own_agents: true,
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
            installed: vec![Runtime::ClaudeCode],
            ..Default::default()
        };
        assert_eq!(
            plan.status(),
            [
                "Adds Security Engineer from the library",
                "Sentinel runs on Codex, which isn't installed, so it isn't added unless you move it."
            ]
        );
        assert_eq!(
            plan.confirm_label(),
            "Create channel and add Security Engineer"
        );
        assert_eq!(names(&["A", "B", "C"]), "A, B and C");
    }

    #[test]
    fn status_says_which_installed_cli_new_and_left_out_agents_get() {
        let sentinel = AgentId::new();
        let plan = TemplatePlan {
            missing: vec![("security-engineer".into(), "Security Engineer".into())],
            left_out: vec![("Sentinel".into(), Runtime::ClaudeCode, sentinel)],
            installed: vec![Runtime::Codex, Runtime::Grok],
            ..Default::default()
        };
        assert_eq!(
            plan.status(),
            [
                "Adds Security Engineer from the library",
                "Claude Code isn't installed, so Security Engineer runs on Codex.",
                "Sentinel runs on Claude Code, which isn't installed, so it isn't added unless you move it."
            ]
        );
        assert_eq!(
            plan.switches(),
            [(sentinel, "Run Sentinel on Codex".to_string())]
        );
        let plan = TemplatePlan {
            missing: vec![("security-engineer".into(), "Security Engineer".into())],
            ..Default::default()
        };
        assert!(!plan.can_add());
        assert_eq!(plan.status()[1], super::super::preview::NO_CLI);
    }

    #[test]
    fn status_names_each_missing_cli_not_just_claude() {
        let plan = TemplatePlan {
            missing: vec![
                ("security-engineer".into(), "Security Engineer".into()),
                ("backend-architect".into(), "Backend Architect".into()),
                ("api-tester".into(), "API Tester".into()),
            ],
            suggested: [
                ("backend-architect".to_string(), Runtime::Codex),
                ("api-tester".to_string(), Runtime::Codex),
            ]
            .into(),
            installed: vec![Runtime::ClaudeCode],
            ..Default::default()
        };
        assert_eq!(
            plan.status(),
            [
                "Adds Security Engineer, Backend Architect and API Tester from the library",
                "Codex isn't installed, so Backend Architect and API Tester run on Claude Code."
            ]
        );
        let plan = TemplatePlan {
            installed: vec![Runtime::Gemini],
            ..plan
        };
        assert_eq!(
            &plan.status()[1..],
            [
                "Claude Code isn't installed, so Security Engineer runs on Gemini.",
                "Codex isn't installed, so Backend Architect and API Tester run on Gemini."
            ]
        );
    }

    #[test]
    fn nothing_is_added_while_crewd_checks_the_clis() {
        let plan = TemplatePlan {
            missing: vec![("security-engineer".into(), "Security Engineer".into())],
            checking: true,
            ..Default::default()
        };
        assert!(!plan.can_add());
        assert_eq!(
            plan.status(),
            [
                "Adds Security Engineer from the library",
                super::super::preview::CHECKING
            ]
        );
        assert!(plan.switches().is_empty());
    }
}
