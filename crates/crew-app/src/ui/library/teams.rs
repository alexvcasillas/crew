//! The Teams tab's preview: who is in the team, who it adds, and adding it.

use crew_core::ids::AgentId;
use crew_library::{IndexEntry, Kind, format_tokens};
use crew_proto::{MemberChoice, Request};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::browser::{added_badge, tile};
use super::preview::choice_for;
use super::{LibraryState, decode};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::common::spinner;
use crate::ui::settings::help;
use crate::ui::workspace::Workspace;

pub fn adds_line(name: &str) -> String {
    format!("Adds {name} from the library")
}

pub fn add_team_label(missing: usize) -> String {
    match missing {
        0 => "Add team".into(),
        1 => "Add team and 1 agent".into(),
        n => format!("Add team and {n} agents"),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TeamState {
    Idle,
    Adding,
    Failed(String),
}

impl LibraryState {
    /// The team's members as index entries, in its order.
    pub fn members(&self, team: &IndexEntry) -> Vec<&IndexEntry> {
        team.members
            .iter()
            .filter_map(|slug| self.entry(Kind::Agent, slug))
            .collect()
    }

    pub fn missing(&self, team: &IndexEntry) -> Vec<&IndexEntry> {
        self.members(team)
            .into_iter()
            .filter(|m| !self.added.contains_key(&m.slug))
            .collect()
    }

    pub fn team_added(&self, team: &IndexEntry) -> bool {
        !team.members.is_empty() && team.members.iter().all(|m| self.added.contains_key(m))
    }
}

impl Workspace {
    pub(crate) fn add_library_team(&mut self, cx: &mut Context<Self>) {
        let taken: Vec<String> = self
            .state()
            .agents()
            .iter()
            .map(|a| a.spec.name.clone())
            .collect();
        let runtimes = self.runtimes.clone();
        let Some(lib) = self.library.as_ref() else {
            return;
        };
        let Some(team) = lib.selected_entry().filter(|e| e.kind == Kind::Team) else {
            return;
        };
        if lib.team_state == TeamState::Adding {
            return;
        }
        let choices: Vec<_> = lib
            .missing(team)
            .into_iter()
            .map(|m| (m, choice_for(m, &runtimes, &taken)))
            .collect();
        if choices.iter().any(|(_, c)| !c.runnable) {
            return;
        }
        let members: Vec<MemberChoice> = choices
            .into_iter()
            .map(|(m, c)| MemberChoice {
                slug: m.slug.clone(),
                hash: m.hash.clone(),
                runtime: c.runtime,
                model: c.model,
                permission_mode: c.permission,
            })
            .collect();
        let answer = self.client.request(Request::AddLibraryTeam {
            slug: team.slug.clone(),
            members,
        });
        if let Some(lib) = self.library.as_mut() {
            lib.team_state = TeamState::Adding;
        }
        cx.spawn(async move |this, cx| {
            let result: Result<Vec<AgentId>, String> = decode(answer.await);
            this.update(cx, |this, cx| {
                let joined = result.as_ref().cloned().unwrap_or_default();
                if let Some(lib) = this.library.as_mut() {
                    lib.team_state = match result {
                        Ok(_) => TeamState::Idle,
                        Err(e) => TeamState::Failed(e),
                    };
                }
                this.join_library_channel(joined, cx);
                this.resolve_added(cx);
                this.load_team_templates(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn render_team_preview(
        &self,
        lib: &LibraryState,
        team: &IndexEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let missing = lib.missing(team);
        let added = lib.team_added(team);
        let adding = lib.team_state == TeamState::Adding;
        let members = lib.members(team).into_iter().map(|m| {
            let have = lib.added.contains_key(&m.slug);
            div()
                .id(SharedString::from(format!(
                    "library-team-member-{}",
                    m.slug
                )))
                .flex()
                .items_center()
                .gap(ui_px(10.))
                .py(scale::row(6.))
                .aria_label(m.name.clone())
                .child(tile(m, 32.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .child(
                            div()
                                .font_weight(weight(FontWeight::MEDIUM))
                                .child(m.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(scale::text(12.))
                                .text_color(color("text-secondary"))
                                .child(m.role.clone().unwrap_or_default()),
                        ),
                )
                .child(if have {
                    added_badge(format!("library-team-member-{}-in", m.slug), "In your crew")
                        .test_support()
                        .into_any_element()
                } else {
                    div()
                        .text_size(scale::text(11.))
                        .text_color(color("text-tertiary"))
                        .child(format_tokens(m.tokens))
                        .into_any_element()
                })
                .test_support()
        });
        let error = match &lib.team_state {
            TeamState::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let mut runnable = true;
        let status: Vec<String> = if missing.is_empty() {
            vec!["Everyone in this team is in your crew. Nothing new to add.".into()]
        } else {
            let mut lines = Vec::new();
            for m in &missing {
                let c = choice_for(m, &self.runtimes, &[]);
                runnable &= c.runnable;
                lines.push(adds_line(&m.name));
                lines.extend(c.notes.into_iter().map(|n| format!("{}: {n}", m.name)));
            }
            lines
        };
        let label = if added && !adding {
            "Added".to_string()
        } else {
            add_team_label(missing.len())
        };
        div()
            .id("library-preview")
            .flex()
            .flex_col()
            .gap(ui_px(16.))
            .px(ui_px(32.))
            .py(scale::row(24.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(14.))
                    .child(tile(team, 48.))
                    .child(
                        div()
                            .id("library-preview-title")
                            .text_size(scale::text(22.))
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .aria_label(team.name.clone())
                            .child(team.name.clone())
                            .test_support(),
                    ),
            )
            .child(div().child(team.description.clone()))
            .child(
                div()
                    .id("library-team-members")
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(scale::text(11.))
                            .text_color(color("text-secondary"))
                            .child("MEMBERS"),
                    )
                    .children(members)
                    .test_support(),
            )
            .child(
                div()
                    .id("library-team-status")
                    .flex()
                    .flex_col()
                    .gap(ui_px(4.))
                    .aria_label(status.join(" "))
                    .children(status.into_iter().map(help))
                    .test_support(),
            )
            .when_some(error, |col, e| {
                col.child(
                    div()
                        .id("library-team-error")
                        .text_size(scale::text(12.))
                        .text_color(color("danger"))
                        .aria_label(e.clone())
                        .child(e)
                        .test_support(),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .when(adding, |row| {
                        row.child(spinner("library-team-spinner", 14., "text-secondary"))
                    })
                    .child(
                        Button::new("library-team-add")
                            .primary()
                            .label(label)
                            .disabled(adding || added || !runnable)
                            .on_click(cx.listener(|this, _, _, cx| this.add_library_team(cx))),
                    ),
            )
            .test_support()
            .into_any_element()
    }
}
