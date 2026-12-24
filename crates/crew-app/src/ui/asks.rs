//! What agents ask other projects: the card, the wait, the answer, and where a question came from.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crew_core::ask::{AskState, StoredAsk};
use crew_core::ids::{AgentId, ApprovalId, ProjectId, ThreadId};
use crew_core::store::{ApprovalKind, StoredApproval, StoredMessage, StoredProject, StoredThread};
use crew_proto::{Request, ServerMsg};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::approval_card::{card_footer, decline, needs_you_card};
use super::common::{RING, clock, elapsed, link, now_ms};
use super::counting;
use super::markdown_view::{DocKey, render_doc};
use super::settings::{Jump, editor_field, help, segment, segmented};
use super::thread_view::{indented, styled_body};
use super::workspace::{Place, Workspace};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

const SWAP_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 5.5h11M10.5 2.5l3 3M13.5 10.5h-11M5.5 13.5l-3-3"/></svg>"#;

/// Who you picked on a card, in any window.
pub(super) type Picks = Rc<RefCell<HashMap<ApprovalId, AgentId>>>;

/// `ask supakit` or `give supakit work`.
pub(super) fn asks_for(project: &str, work: bool) -> String {
    if work {
        format!("give {project} work")
    } else {
        format!("ask {project}")
    }
}

pub(super) fn swap_icon(token: &'static str) -> Icon {
    Icon::default()
        .data(SWAP_SVG)
        .size(ui_px(12.))
        .text_color(color(token))
}

/// A line under a message, with an icon that stays at its first line.
fn line(id: String, icon: &'static str, label: String) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_start()
        .gap(ui_px(8.))
        .line_height(scale::line(20.))
        .aria_label(label)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(scale::line(20.))
                .child(swap_icon(icon)),
        )
}

fn blue_link(id: String, label: String) -> base::Button {
    link(id)
        .flex_none()
        .text_color(color("accent-blue"))
        .hover(|s| s.underline())
        .accessibility_label(label)
}

impl Workspace {
    fn model_of(&self, agent: AgentId) -> String {
        self.state().agent(agent).map_or_else(String::new, |a| {
            let models = super::settings::agents::models_of(&self.runtimes, &a.spec.runtime);
            super::runs_with::model_name(&a.spec.runtime, &a.spec.model, models)
        })
    }

    /// A picker that shows an agent and its model. `label` says what the agent is picked for.
    fn agent_picker(
        &self,
        id: String,
        label: &str,
        picked: Option<AgentId>,
        agents: &[AgentId],
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, AgentId, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let shown = picked.map(|a| (self.name_of(a), self.model_of(a)));
        let label = match &shown {
            Some((name, model)) => format!("{label}: {name}, {model}"),
            None => format!("{label}: nobody"),
        };
        let offered: Vec<(AgentId, String)> = agents
            .iter()
            .filter_map(|a| Some((*a, self.state().agent(*a)?.spec.name.clone())))
            .collect();
        let this = cx.entity().downgrade();
        let pick = Rc::new(pick);
        Button::new(id)
            .outline()
            .small()
            .accessibility_label(label)
            .child(match shown {
                Some((name, model)) => div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .child(div().font_weight(weight(FontWeight::MEDIUM)).child(name))
                    .child(
                        div()
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child(model),
                    ),
                None => div().child("Nobody"),
            })
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                offered.iter().fold(menu, |menu, (agent, name)| {
                    let (this, pick, agent) = (this.clone(), pick.clone(), *agent);
                    menu.item(
                        PopupMenuItem::new(name.clone()).on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| pick(this, agent, window, cx))
                                .ok();
                        }),
                    )
                })
            })
            .into_any_element()
    }

    /// What answers a card that asks another project; `None` for any other card.
    pub(super) fn ask_answer(
        &self,
        approval: ApprovalId,
        allow: bool,
        always: bool,
        text: Option<String>,
    ) -> Option<Request> {
        let stored = self.state().approval(approval)?;
        matches!(stored.kind, ApprovalKind::Ask { .. }).then(|| Request::AnswerAsk {
            approval,
            allow,
            always,
            text,
            agent: self.ask_picks.borrow().get(&approval).copied(),
        })
    }

    fn always_allow(&mut self, id: ApprovalId, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.edited_brief(id, cx);
        if let Some(req) = self.ask_answer(id, true, true, text.clone()) {
            self.send_decision(id, req, text, window, cx);
        }
    }

    pub(super) fn render_ask_card(
        &self,
        approval: &StoredApproval,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ApprovalKind::Ask {
            from,
            to,
            project,
            body,
            work,
            asked,
            agents,
            ..
        } = &approval.kind
        else {
            return div().into_any_element();
        };
        let (id, thread, work) = (approval.id, approval.thread, *work);
        let wants = if *asked > 0 {
            let askers: HashSet<AgentId> = self
                .state()
                .messages(thread)
                .iter()
                .filter(|m| m.author == crew_core::store::Author::System)
                .filter_map(|m| Some(self.state().ask(m.ask?)?.from_agent))
                .collect();
            if askers.len() > 1 {
                format!("Agents have asked other projects {asked} times here")
            } else {
                format!(
                    "{} has asked other projects {asked} times here",
                    self.name_of(*from)
                )
            }
        } else {
            format!(
                "{} wants to {}",
                self.name_of(*from),
                asks_for(project, work)
            )
        };
        let picked = self.ask_picks.borrow().get(&id).copied().unwrap_or(*to);
        let deciding = self.deciding.contains(&id);
        let editing = self.editing.as_ref().filter(|e| e.approval == id);
        let text_box = match editing {
            Some(editor) => div()
                .id(format!("approval-brief-editor-{id}"))
                .p(ui_px(4.))
                .child(Textarea::new(&editor.input).appearance(false)),
            None => div()
                .id(format!("approval-text-{id}"))
                .px(ui_px(10.))
                .py(scale::row(8.))
                .aria_label(body.clone())
                .child(styled_body(body, &[])),
        };
        let (does, may, allow) = match (work, *asked > 0) {
            (true, _) => ("Works on it", "Can change files", "Allow"),
            (false, true) => ("Answers", "Read only", "Allow one more"),
            (false, false) => ("Answers", "Read only", "Allow once"),
        };
        let picker = self.agent_picker(
            format!("approval-agent-{id}"),
            does,
            Some(picked),
            agents,
            cx,
            move |this, agent, _, cx| {
                this.ask_picks.borrow_mut().insert(id, agent);
                this.windows.redraw(thread, cx);
            },
        );
        let muted = |text: &'static str| {
            div()
                .id(text)
                .flex_none()
                .text_color(color("text-secondary"))
                .aria_label(text)
                .child(text)
                .test_support()
        };
        let mut buttons = vec![
            Button::new(format!("approval-allow-{id}"))
                .primary()
                .small()
                .label(allow)
                .disabled(deciding)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let text = this.edited_brief(id, cx);
                    this.decide(id, true, text, window, cx);
                }))
                .into_any_element(),
        ];
        if !work && *asked == 0 {
            buttons.push(
                Button::new(format!("approval-always-{id}"))
                    .outline()
                    .small()
                    .label("Always allow")
                    .disabled(deciding)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.always_allow(id, window, cx);
                    }))
                    .into_any_element(),
            );
        }
        if editing.is_none() {
            let body = body.clone();
            buttons.push(
                Button::new(format!("approval-edit-{id}"))
                    .outline()
                    .small()
                    .label("Edit")
                    .disabled(deciding)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_brief(id, body.clone(), window, cx);
                    }))
                    .into_any_element(),
            );
        }
        buttons.push(
            decline(id, "Deny", cx)
                .disabled(deciding)
                .into_any_element(),
        );
        let card = needs_you_card(id, &wants, &wants)
            .child(
                text_box
                    .rounded(ui_px(6.))
                    .border_1()
                    .border_color(color("border-200"))
                    .bg(color("bg-100"))
                    .test_support(),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(ui_px(8.))
                    .child(muted(does))
                    .child(picker)
                    .child(muted(may)),
            )
            .child(card_footer(buttons, false))
            .test_support();
        indented(card).into_any_element()
    }

    /// A question Always allow let through.
    pub(super) fn render_ask_sent(&self, ask: &StoredAsk) -> AnyElement {
        let text = format!(
            "{} asked {} · {}",
            self.name_of(ask.from_agent),
            ask.to_name,
            clock(ask.created_at)
        );
        indented(
            line(
                format!("ask-sent-{}", ask.id),
                "text-tertiary",
                text.clone(),
            )
            .text_size(scale::text(12.))
            .text_color(color("text-tertiary"))
            .child(text)
            .test_support(),
        )
        .into_any_element()
    }

    fn open_answering(&self, ask: &StoredAsk, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread = ask
            .to_thread
            .filter(|t| self.state().thread(*t).is_some())?;
        Some(
            blue_link(format!("ask-open-{}", ask.id), "Open thread".into())
                .child("Open thread")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_place(Place::Thread(thread), window, cx);
                }))
                .into_any_element(),
        )
    }

    pub(super) fn render_ask_wait(
        &self,
        ask: &StoredAsk,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if ask.state != AskState::Waiting {
            return None;
        }
        let id = ask.id;
        let who = self.name_of(ask.to_agent);
        let does = if ask.work { "working" } else { "looking" };
        let text = format!("{who} is {does} in {}", ask.to_name);
        let took = counting::running(now_ms() - ask.sent_at.unwrap_or(ask.created_at));
        let stop = ask.to_run.map(|run| {
            blue_link(
                format!("ask-stop-{id}"),
                format!("Stop {who} in {}", ask.to_name),
            )
            .child("Stop")
            .on_click(cx.listener(move |this, _, window, cx| {
                this.stop_run(run, window, cx);
            }))
        });
        Some(
            indented(
                line(format!("ask-wait-{id}"), "accent-blue", text.clone())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .min_w_0()
                            .gap_x(ui_px(10.))
                            .child(
                                div().flex().min_w_0().child(text).child(
                                    div()
                                        .id(format!("ask-time-{id}"))
                                        .flex_none()
                                        .aria_label(took.clone())
                                        .child(format!("\u{a0}· {took}"))
                                        .test_support(),
                                ),
                            )
                            .children(self.open_answering(ask, cx))
                            .children(stop),
                    )
                    .test_support(),
            )
            .into_any_element(),
        )
    }

    /// `message` is what the asker was told.
    pub(super) fn render_ask_outcome(
        &self,
        ask: &StoredAsk,
        message: &StoredMessage,
        names: &[String],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match ask.state {
            AskState::Answered => Some(self.render_ask_reply(ask, message, names, cx)),
            AskState::Failed => Some(self.render_ask_failed(ask, message, cx)),
            // The card's own line says it.
            AskState::Denied if ask.approval.is_none() => Some(
                indented(
                    line(
                        format!("ask-denied-{}", ask.id),
                        "text-tertiary",
                        message.body.clone(),
                    )
                    .text_color(color("text-tertiary"))
                    .child(div().min_w_0().child(message.body.clone()))
                    .test_support(),
                )
                .into_any_element(),
            ),
            _ => None,
        }
    }

    fn render_ask_reply(
        &self,
        ask: &StoredAsk,
        message: &StoredMessage,
        names: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let who = self.name_of(ask.to_agent);
        let mut rest = format!("in {}", ask.to_name);
        if let Some(took) = ask.took_ms {
            rest.push_str(&format!(" · {}", elapsed(took)));
        }
        if let Some(cost) = ask.cost_micros.filter(|cost| *cost > 0) {
            rest.push_str(&format!(" · {}", super::usage::money(cost)));
        }
        let doc = self.docs.get(DocKey::Message(message.id), &message.body);
        indented(
            div()
                .flex()
                .flex_col()
                .gap(scale::row(4.))
                .px(ui_px(16.))
                .py(scale::row(10.))
                .border_1()
                .border_color(color("border-200"))
                .rounded(ui_px(8.))
                .child(
                    line(
                        format!("ask-answer-{}", ask.id),
                        "text-tertiary",
                        format!("{who} {rest}"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .flex_wrap()
                            .min_w_0()
                            .gap_x(ui_px(5.))
                            .child(div().font_weight(weight(FontWeight::SEMIBOLD)).child(who))
                            .child(div().text_color(color("text-secondary")).child(rest)),
                    )
                    .children(self.open_answering(ask, cx))
                    .test_support(),
                )
                .child(
                    div()
                        .id(format!("message-body-{}", message.id))
                        .aria_label(message.body.clone())
                        .child(render_doc(&doc, names, &format!("md-{}", message.id)))
                        .test_support(),
                ),
        )
        .into_any_element()
    }

    fn render_ask_failed(
        &self,
        ask: &StoredAsk,
        message: &StoredMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = ask.id;
        let retry = (!ask.retried).then(|| {
            blue_link(format!("ask-retry-{id}"), "Try again".into())
                .child("Try again")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.request(Request::RetryAsk { ask: id }, window, cx);
                }))
        });
        indented(
            line(format!("ask-failed-{id}"), "warning", message.body.clone())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .min_w_0()
                        .gap_x(ui_px(5.))
                        .child(
                            div()
                                .min_w_0()
                                .text_color(color("warning"))
                                .child(message.body.clone()),
                        )
                        .children(retry),
                )
                .test_support(),
        )
        .into_any_element()
    }

    /// At the top of a thread another project's agent opened.
    pub(super) fn render_asked_from(
        &self,
        thread: &StoredThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.state();
        let ask = state.ask(thread.ask?)?;
        let from: ThreadId = ask.from_thread;
        let original = state.thread(from);
        let title = original.map_or(&ask.from_title, |t| &t.title).clone();
        let who = self.name_of(ask.from_agent);
        let label = format!("{who} asked from {title} in {}", ask.from_name);
        let shown = match original {
            Some(_) => link("ask-from-thread")
                .text_color(color("accent-blue"))
                .hover(|s| s.underline())
                .accessibility_label(title.clone())
                .child(div().truncate().child(title))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_place(Place::Thread(from), window, cx);
                }))
                .into_any_element(),
            None => div().min_w_0().truncate().child(title).into_any_element(),
        };
        Some(
            line("ask-from".into(), "text-tertiary", label)
                .flex_none()
                .mx(scale::chrome(24.))
                .px(ui_px(16.))
                .py(scale::row(12.))
                .border_1()
                .border_color(color("border-200"))
                .rounded(ui_px(8.))
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(div().flex_none().child(format!("{who} asked from\u{a0}")))
                        .child(shown)
                        .child(
                            div()
                                .flex_none()
                                .child(format!("\u{a0}in {}", ask.from_name)),
                        ),
                )
                .test_support()
                .into_any_element(),
        )
    }

    pub(super) fn load_project_asks(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = self.client.request(Request::ProjectAsks { project });
        self.spawn_request(window, cx, async move |this, cx| {
            let asks = answer
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
                .map_err(|e| (e, None))?;
            this.update(cx, |this, cx| {
                this.change_state(cx, |s| {
                    s.apply(ServerMsg::ProjectAsksChanged { project, asks });
                });
                cx.notify();
            })
            .ok();
            Ok(())
        });
    }

    pub(super) fn render_ask_fields(
        &self,
        project: &StoredProject,
        jump: &Jump,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let id = project.id;
        let Some(asks) = self.state().project_asks(id) else {
            return Vec::new();
        };
        let switch = [(false, "Off"), (true, "On")]
            .into_iter()
            .map(|(on, label)| {
                segment(
                    format!("asks-{}", label.to_lowercase()),
                    label,
                    asks.on == on,
                )
                .tab_index(0)
                .focus_visible(|s| {
                    s.shadow(vec![BoxShadow {
                        color: color("accent-blue"),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: ui_px(RING),
                        inset: false,
                    }])
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.request(Request::SetAsksOn { project: id, on }, window, cx);
                }))
                .test_support()
                .into_any_element()
            })
            .collect();
        let allowed: Vec<AnyElement> = asks
            .allowed
            .iter()
            .filter_map(|to| self.state().project(*to))
            .map(|to| {
                let (to, name) = (to.id, to.name.clone());
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(12.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .px(ui_px(6.))
                            .py(scale::row(2.))
                            .rounded(ui_px(4.))
                            .bg(color("surface-300"))
                            .font_family(code_family())
                            .text_size(scale::mono(12.))
                            .child(name.clone()),
                    )
                    .child(
                        Button::new(format!("asks-forget-{to}"))
                            .outline()
                            .small()
                            .label("Remove")
                            .accessibility_label(format!("Remove {name}"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.request(
                                    Request::ForgetAllowed { project: id, to },
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let none = allowed.is_empty();
        let answerer = if asks.agents.is_empty() {
            help("No agent here can answer.").into_any_element()
        } else {
            div()
                .flex()
                .child(self.agent_picker(
                    "asks-answerer".into(),
                    "Who answers questions here",
                    asks.answerer,
                    &asks.agents,
                    cx,
                    move |this, agent, window, cx| {
                        this.request(Request::SetAnswerer { project: id, agent }, window, cx);
                    },
                ))
                .into_any_element()
        };
        let whose = format!("For questions other projects ask {}.", project.name);
        vec![
            editor_field(
                jump,
                "field-project-asks",
                "Agents can ask other projects",
                Some("Questions only read. Work that changes files always needs your OK."),
                segmented(switch).w(ui_px(120.)),
            )
            .into_any_element(),
            editor_field(
                jump,
                "field-project-asks-allowed",
                "Always allowed",
                Some("Crew doesn't ask you first for these projects."),
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(8.))
                    .children(allowed)
                    .when(none, |col| col.child(help("None"))),
            )
            .into_any_element(),
            editor_field(
                jump,
                "field-project-answerer",
                "Who answers questions here",
                Some(&whose),
                answerer,
            )
            .into_any_element(),
        ]
    }
}
