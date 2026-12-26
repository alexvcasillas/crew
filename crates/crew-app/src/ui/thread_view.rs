use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ApprovalId, MessageId, RunId, ThreadId};
use crew_core::policy::HandoffPolicy;
use crew_core::store::{
    ApprovalKind, ApprovalStatus, Author, StoredApproval, StoredMessage, StoredRun, TitleSource,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::{
    GIVES_WAY_FIRST, clock, elapsed, generating_title, link, monogram, pr_chip, pr_chip_id,
    pr_ref_chip, pulsing, runtime_badge, runtime_badge_for, runtime_chip, text_width,
    thread_title_text, with_fill, with_font_probe,
};
use super::folder::{FolderMode, folder_mode, in_place_chip, mode_chip};
use super::job_thread::{Quiet, found_reply, job_message_head, quiet_plan, tag, without_skill};
use super::markdown_view::{DocKey, render_doc_read};
use super::run_card::{decided_asks, summarize, summarize_asked};
use super::thread_settings::policy_name;
use super::thread_window::{Kind, OWN_WINDOW};
use super::workspace::{Place, Workspace};
use crate::markdown::mention_spans;
use crate::model::State;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_family, ui_px, weight};

impl Workspace {
    pub(super) fn render_thread(
        &self,
        thread: ThreadId,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = self.state();
        let Some(t) = state.thread(thread) else {
            return div().into_any_element();
        };
        let channel = state.channel(t.channel);
        let channel_name = channel.map(|c| c.name.clone()).unwrap_or_default();
        let channel_id = t.channel;
        let generating = t.title_source == TitleSource::Generating;
        let policy = state
            .thread_handoff(thread)
            .0
            .or(state.channel_handoff(t.channel).0);
        let events = state.events(thread);
        let names: Vec<String> = state.agents().iter().map(|a| a.spec.name.clone()).collect();

        let mut items = self.render_origin(cx);
        items.extend(self.render_asked_from(t, cx));
        let live = state.live_runs(thread);
        let pending = state.pending_approvals(thread);
        // A pending ask of a live run stands right under the run's card.
        let under_run = |approval: &StoredApproval| {
            approval.status == ApprovalStatus::Pending && live.iter().any(|r| r.id == approval.run)
        };
        // Any other approval's card stands where it was asked; later notes
        // about it fold into the card's line.
        let mut carded: HashSet<ApprovalId> = HashSet::new();
        let messages = state.messages(thread);
        let undoable = super::restore::undoable_restore(messages);
        let plan = quiet_plan(messages);
        // The latest run's card tells of the working copy, as the review
        // does; an earlier one of what that run edited.
        let latest = state.last_worked(thread).map(|r| r.id);
        let worktree = self.thread_changed(thread);
        let is_job = state.thread_job(thread).is_some();
        let queued: Vec<RunId> = live
            .iter()
            .filter(|r| r.status == RunStatus::Queued)
            .map(|r| r.id)
            .collect();
        // The last message row and where it ends in `items`: a queued line
        // sits close only right under the message that asked for it.
        let mut last_message: Option<(MessageId, usize)> = None;
        for entry in reading_order(state, messages, &live, !is_job) {
            let ix = match entry {
                Entry::Live(run) if run.status == RunStatus::Queued => {
                    let text = queued_text(state, run, &live);
                    let close = last_message.is_some_and(|(m, end)| {
                        end == items.len() && state.run_message(run.id) == Some(m)
                    });
                    items.push(self.render_queued(run.id, text, close, cx));
                    continue;
                }
                Entry::Live(run) => {
                    items.push(self.render_live_run(run, cx).into_any_element());
                    for approval in pending.iter().filter(|a| a.run == run.id) {
                        items.push(self.render_approval(approval, cx));
                    }
                    continue;
                }
                Entry::Message(ix) => ix,
            };
            let (message, quiet) = (&messages[ix], &plan[ix]);
            match quiet {
                Quiet::Full => {}
                Quiet::OneLiner => {
                    items.push(self.render_quiet(message));
                    continue;
                }
                Quiet::Fold(fold) => {
                    items.push(self.render_fold(fold, cx));
                    if self.job_folds_open.contains(&fold.first) {
                        items.push(self.render_quiet(message));
                    }
                    continue;
                }
                Quiet::Folded(first) => {
                    if self.job_folds_open.contains(first) {
                        items.push(self.render_quiet(message));
                    }
                    continue;
                }
            }
            if let (Author::System, Some(ask)) =
                (&message.author, message.ask.and_then(|a| state.ask(a)))
            {
                let approval = message.approval.and_then(|a| state.approval(a));
                match approval {
                    _ if ask.outcome == Some(message.id) => {
                        items.extend(self.render_ask_outcome(ask, message, &names, cx));
                        continue;
                    }
                    Some(a) if !under_run(a) && carded.insert(a.id) => {
                        items.push(self.render_approval(a, cx));
                    }
                    Some(_) => {}
                    None => items.push(self.render_ask_sent(ask)),
                }
                items.extend(self.render_ask_wait(ask, cx));
                continue;
            }
            if let Some(approval) = message.approval.and_then(|a| state.approval(a)) {
                // An answered permission ask tags its run's step instead,
                // and an ask or stopped call no longer needed shows nowhere.
                let answered = match &approval.kind {
                    ApprovalKind::Permission { .. } => approval.status != ApprovalStatus::Pending,
                    ApprovalKind::Blocked { .. } => approval.status == ApprovalStatus::Cancelled,
                    ApprovalKind::Handoff { .. } | ApprovalKind::Ask { .. } => false,
                };
                if !answered && !under_run(approval) && carded.insert(approval.id) {
                    items.push(self.render_approval(approval, cx));
                }
                continue;
            }
            let editor = self
                .queued_edit
                .as_ref()
                .filter(|e| e.message == message.id)
                .and_then(|_| self.render_queued_editor(cx));
            match editor {
                Some(editor) => items.push(editor),
                None => {
                    let row = self.render_message(message, &names, cx);
                    items.push(self.with_actions(message, row, undoable, cx));
                }
            }
            last_message = Some((message.id, items.len()));
            if let (Author::Agent(_), Some(run)) = (&message.author, message.run) {
                let pictures = super::images::pictures_of(events, run);
                if !pictures.is_empty() {
                    items
                        .push(indented(self.render_pictures(run, pictures, cx)).into_any_element());
                }
                let tags = state.check_tags(thread, run);
                if !tags.is_empty() {
                    items.push(indented(self.render_check_tags(run, tags, cx)).into_any_element());
                }
            }
            if let (Author::Agent(_), Some(run)) = (&message.author, message.run)
                && state.run(run).is_some_and(|r| r.status == RunStatus::Done)
            {
                let summary = summarize(events, run);
                let skill = state.run(run).is_some_and(|r| r.skill.is_some());
                let own;
                let changed = if latest == Some(run) {
                    &worktree
                } else {
                    own = super::changes::changed(None, &[], &summary.files);
                    &own
                };
                if !changed.is_empty() || skill {
                    items.push(
                        indented(self.render_done_card(run, &summary, changed, cx))
                            .into_any_element(),
                    );
                }
            }
        }
        for approval in &pending {
            if !carded.contains(&approval.id) && !under_run(approval) {
                items.push(self.render_approval(approval, cx));
            }
        }

        let header_line = scale::line(20.);
        let label_drop = baseline_gap(cx, header_line);
        let mut bold = font(ui_family());
        bold.weight = weight(FontWeight::SEMIBOLD);
        let title_width = text_width(cx, bold, scale::text(14.), &t.title);
        let label_width = |text: &str| text_width(cx, font(ui_family()), scale::text(12.), text);
        let mut room = self.header_width() - scale::chrome(CONTROLS_ROOM);
        let talk_room = scale::chrome(TALK_ROOM) + ui_px(12.);
        let talk = self.talk_button_shown(thread, cx)
            && (self.voice.read(cx).talks_in(thread)
                || room - talk_room >= scale::chrome(TITLE_FLOOR - HANDOFFS_GIVES));
        if talk {
            room -= talk_room;
        }
        let own_window = room - scale::chrome(OWN_WINDOW_ROOM) - ui_px(10.)
            >= title_width.min(scale::chrome(TITLE_FLOOR));
        if own_window {
            room -= scale::chrome(OWN_WINDOW_ROOM);
        }
        // The run card and the sidebar show it too.
        let live_count = live_count(live.len() - queued.len(), queued.len()).filter(|count| {
            room >= label_width(count) + ui_px(10.) + title_width.min(px(TITLE_FLOOR))
        });
        // Beside the title: the channel label, which may shrink to nothing, and the status.
        let beside = ui_px(10.)
            + live_count
                .as_ref()
                .map_or(px(0.), |count| label_width(count) + ui_px(10.));
        let talk = talk.then(|| {
            let label = scale::chrome(TALK_LABEL_ROOM);
            let labelled = room - beside - label >= title_width.min(scale::chrome(TITLE_MIN));
            if labelled {
                room -= label;
            }
            labelled
        });
        let title_min = title_width
            .min(scale::chrome(TITLE_MIN))
            .min((room - beside).max(px(0.)));
        let floor_gone = title_min < title_width.min(scale::chrome(TITLE_MIN));
        let channel_label = format!("Thread in #{channel_name}");
        let channel_width = label_width(&channel_label);
        let (job_tag, run_now) = state
            .thread_job(thread)
            .map(|job| self.render_job_header(job, cx))
            .unzip();
        let header =
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(ui_px(12.))
                .h(scale::row(44.))
                .pl(scale::chrome(24.))
                .pr(scale::chrome(16.))
                .border_b_1()
                .border_color(color("border-100"))
                .child(
                    Button::new("thread-back")
                        .ghost()
                        .small()
                        .label("‹")
                        .accessibility_label(format!("Back to #{channel_name}"))
                        .tooltip(format!("Back to #{channel_name}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_place(Place::Channel(channel_id), window, cx);
                        })),
                )
                .child(
                    // Title and channel share one line, as on the board.
                    // The channel label, also in the breadcrumb, is cut
                    // before the title. Both sit in boxes of the same line
                    // height, tops aligned, and the label drops by the
                    // gap between the two baselines.
                    div()
                        .flex()
                        .items_start()
                        .gap(ui_px(10.))
                        .flex_grow(1.)
                        .flex_shrink(TITLE_ROW_GIVES_WAY)
                        // The channel label gets only what the PR chip leaves.
                        .flex_basis(match job_tag {
                            Some(_) => auto(),
                            None => (title_width + beside).into(),
                        })
                        .min_w(title_min + beside)
                        .child(
                            div()
                                .id("thread-title")
                                .min_w(title_min)
                                .truncate()
                                .text_size(scale::text(14.))
                                .line_height(header_line)
                                .font_weight(weight(FontWeight::SEMIBOLD))
                                .aria_label(t.title.clone())
                                .when(generating, |el| {
                                    generating_title(el).aria_description("Generating a title")
                                })
                                .child(thread_title_text(
                                    "thread-title",
                                    &t.title,
                                    generating,
                                    state.title_replaced(thread),
                                ))
                                .test_support(),
                        )
                        .map(|row| match job_tag {
                            // A job's thread: how it repeats, by the
                            // title.
                            Some(tag) => row.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .h(header_line)
                                    .child(tag),
                            ),
                            None => row.child(
                                link("thread-channel")
                                    .flex_shrink(GIVES_WAY_FIRST)
                                    .pt(label_drop)
                                    .text_size(scale::text(12.))
                                    .line_height(header_line)
                                    .text_color(color("text-tertiary"))
                                    .hover(|s| s.text_color(color("text-secondary")).underline())
                                    .accessibility_label(format!("Thread in #{channel_name}"))
                                    .flex_basis(channel_width + px(1.))
                                    // A few letters or none: too narrow, the
                                    // text wraps onto a hidden line.
                                    .flex_wrap()
                                    .h(label_drop + header_line)
                                    .overflow_hidden()
                                    // Taffy breaks no line after zero width.
                                    .child(div().flex_none().w(px(1.)).h(header_line))
                                    .child(
                                        div()
                                            .id("thread-channel-text")
                                            .flex_grow(1.)
                                            .flex_basis(channel_width.min(ui_px(LABEL_MIN)))
                                            .min_w_0()
                                            .truncate()
                                            .child(channel_label)
                                            .test_support(),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_place(Place::Channel(channel_id), window, cx);
                                    })),
                            ),
                        })
                        .when_some(live_count, |row, count| {
                            row.child(
                                div()
                                    .id("thread-live-count")
                                    .flex_none()
                                    .pt(label_drop)
                                    .text_size(scale::text(12.))
                                    .line_height(header_line)
                                    .text_color(color("text-secondary"))
                                    .aria_label(count.clone())
                                    .child(count)
                                    .test_support(),
                            )
                        }),
                )
                .when_some(run_now, |header, run_now| header.child(run_now))
                .map(|header| {
                    if is_job {
                        // The board is wide; narrower, the panel needs
                        // the toggle.
                        header
                            .children(own_window.then(|| render_own_window_button(thread, cx)))
                            .when(!self.wide(), |header| {
                                header.child(self.render_activity_toggle(cx))
                            })
                    } else {
                        header.children(self.render_thread_controls(
                            thread, policy, floor_gone, own_window, talk, cx,
                        ))
                    }
                });
        div()
            .id("thread-view")
            .size_full()
            .flex()
            .flex_col()
            .children((self.kind == Kind::Main).then_some(header))
            .child(
                div()
                    .id("thread-messages")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.nav.scroll)
                    .py(scale::row(12.))
                    .gap(ui_px(12.))
                    .children(items)
                    .test_support(),
            )
            .map(|view| match self.render_archived(cx) {
                Some(bar) => view.child(bar),
                None => view.child(self.render_composer_area(cx)),
            })
            .test_support()
            .into_any_element()
    }

    fn header_width(&self) -> Pixels {
        match self.inspector_shown {
            true => self.main_width() - scale::chrome(super::inspector::INSPECTOR_WIDTH),
            false => self.main_width(),
        }
    }

    fn render_thread_controls(
        &self,
        thread: ThreadId,
        policy: Option<HandoffPolicy>,
        floor_gone: bool,
        own_window: bool,
        talk: Option<bool>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let handoffs = format!(
            "Handoffs: {}",
            policy_name(policy.unwrap_or(HandoffPolicy::AskFirst))
        );
        let mut controls: Vec<AnyElement> = self
            .state()
            .thread_prs(thread)
            .iter()
            .map(|pr| pr_chip(pr_chip_id("thread-header-pr", pr), pr, cx).into_any_element())
            .collect();
        if let Some(reason) = self.state().cleanup_waiting(thread) {
            controls.push(self.render_clean_up("thread-clean-up".into(), thread, cx));
            controls.extend(reason.map(|reason| {
                div()
                    .id("thread-clean-up-reason")
                    .min_w_0()
                    .truncate()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(reason.clone())
                    .child(reason)
                    .test_support()
                    .into_any_element()
            }));
        }
        if let Some(review) = self.state().thread_review(thread) {
            controls.insert(0, review_chip(review, cx).into_any_element());
        }
        controls.extend(self.render_mode_chip(thread));
        controls.push(self.render_participants(thread).into_any_element());
        controls
            .extend(own_window.then(|| render_own_window_button(thread, cx).into_any_element()));
        controls.push(self.render_activity_toggle(cx).into_any_element());
        controls.push(
            div()
                .id("thread-handoffs")
                // The policy shows nowhere else; it goes before the title only once
                // the title's floor is gone.
                .flex_shrink(if floor_gone {
                    GIVES_WAY_BEFORE_TITLE
                } else {
                    1.
                })
                .min_w_0()
                .truncate()
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .aria_label(handoffs.clone())
                .child(handoffs)
                .test_support()
                .into_any_element(),
        );
        controls.extend(talk.map(|labelled| {
            self.render_talk_button(thread, labelled, cx)
                .into_any_element()
        }));
        controls
    }

    pub(super) fn render_activity_toggle(&self, cx: &mut Context<Self>) -> Button {
        let (label, icon) = if self.inspector_shown {
            ("Hide activity", IconName::PanelRightClose)
        } else {
            ("Show activity", IconName::PanelRightOpen)
        };
        Button::new("toggle-activity")
            .ghost()
            .small()
            .icon(icon)
            .tooltip(label)
            .accessibility_label(label)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector(cx)))
    }

    pub(super) fn render_composer_area(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (bar, instead) = self.render_talk_bar(cx).unzip();
        div()
            .flex()
            .flex_col()
            .gap(scale::row(8.))
            .flex_none()
            .px(scale::chrome(24.))
            .pb(scale::row(16.))
            .pt(scale::row(4.))
            .children(bar)
            .children((instead != Some(true)).then(|| self.composer.clone()))
    }

    pub(super) fn render_message(
        &self,
        message: &StoredMessage,
        names: &[String],
        cx: &App,
    ) -> Stateful<Div> {
        let state = self.state();
        let id = message.id;
        let mut time = clock(message.created_at);
        if let Some(took) = message.run.and_then(|r| state.run(r)?.took_ms()) {
            time = format!("{time} · {}", elapsed(took));
        }
        if message.edited {
            time = format!("{time} · edited");
        }
        if self.voice.read(cx).was_spoken(id) {
            time = format!("{time} · spoken");
        }
        if let Some(spent) = message
            .run
            .filter(|_| matches!(message.author, Author::Agent(_)))
            .and_then(|r| super::usage::spend_short(&state.run(r)?.spend))
        {
            time = format!("{time} · {spent}");
        }
        // Crew's own message that woke an agent reads as a message, not a note.
        let woke = message.author == Author::System
            && state
                .thread_runs(message.thread)
                .iter()
                .any(|r| r.message == Some(id));
        if message.author == Author::System && !woke {
            return div()
                .id(format!("message-{id}"))
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .px(scale::chrome(24.))
                .pl(scale::chrome(24.) + ui_px(32. + 12.))
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .child(
                    Icon::new(IconName::Info)
                        .size(ui_px(12.))
                        .text_color(color("text-tertiary")),
                )
                .child(
                    div()
                        .id(format!("message-body-{id}"))
                        .aria_label(message.body.clone())
                        .child(message.body.clone())
                        .test_support(),
                )
                .child(format!("· {time}"));
        }
        let (name, avatar, runtime) = match &message.author {
            Author::Agent(agent) => {
                let agent = state.agent(*agent);
                let name =
                    agent.map_or_else(|| "Deleted agent".to_string(), |a| a.spec.name.clone());
                // A run on its message's own model says so.
                let chip = message
                    .run
                    .and_then(|r| state.run(r))
                    .filter(|r| r.model_override.is_some())
                    .and_then(|r| self.run_chip(r));
                let runtime = agent.map(|a| match chip {
                    Some(text) => (runtime_badge_for(&a.spec.runtime, text.clone()), text),
                    None => (runtime_badge(&a.spec), runtime_chip(&a.spec)),
                });
                (name.clone(), monogram(&name, 32.), runtime)
            }
            Author::System => ("Crew".to_string(), monogram("Crew", 32.), None),
            _ => ("You".to_string(), you_avatar(), None),
        };
        let mut label = message.body.clone();
        let body = if matches!(message.author, Author::Agent(_)) {
            let doc = self.docs.get(DocKey::Message(id), &message.body);
            render_doc_read(
                &doc,
                names,
                &format!("md-{id}"),
                self.voice.read(cx).read_now(id),
            )
            .into_any_element()
        } else {
            let (body, skill) = self.render_your_body(message, names);
            if let Some(skill) = skill {
                label = format!("/{skill} {}", without_skill(&label, &skill))
                    .trim_end()
                    .to_string();
            }
            body
        };
        let body = if message.attachments.is_empty() {
            body
        } else {
            let blank = label.trim().is_empty();
            div()
                .when(!blank, |d| d.child(body))
                .child(super::attach::render_sent_files(&message.attachments, cx))
                .into_any_element()
        };
        // A job's setup and edits, and a job's run that found something,
        // are tagged.
        let key = id.to_string();
        let tag = if woke {
            Some(tag(
                format!("message-tag-{key}"),
                "automatic".into(),
                false,
                None,
            ))
        } else if let Some((text, head)) = job_message_head(state, message) {
            if let Some(head) = head {
                time = head;
            }
            Some(tag(format!("message-tag-{key}"), text.into(), false, None))
        } else if found_reply(state, message) {
            Some(tag(
                format!("message-tag-{key}"),
                "Found something".into(),
                true,
                None,
            ))
        } else {
            None
        };
        message_row_tagged(key, avatar, name, runtime, tag, time, label, body)
    }

    fn render_your_body(
        &self,
        message: &StoredMessage,
        names: &[String],
    ) -> (AnyElement, Option<String>) {
        let state = self.state();
        let id = message.id;
        let Some(run) = state
            .asked_by(message.thread, id)
            .into_iter()
            .find(|r| r.skill.is_some())
        else {
            return (styled_body(&message.body, names).into_any_element(), None);
        };
        let skill = run.skill.clone().unwrap_or_default();
        let agent = state
            .agent(run.agent)
            .map_or_else(|| "Deleted agent".to_string(), |a| a.spec.name.clone());
        let ran = match run.model_override.as_deref() {
            Some(model) => {
                let runtime = self.run_runtime(run);
                let models = super::settings::agents::models_of(&self.runtimes, &runtime);
                format!(
                    "Ran with {agent} · {} for this message",
                    super::runs_with::model_name(&runtime, model, models)
                )
            }
            None => format!("Ran with {agent}"),
        };
        let body = div()
            .flex()
            .flex_col()
            // The skill runs inline before the text, so long lines wrap
            // under it.
            .child(skill_body(
                &skill,
                without_skill(&message.body, &skill),
                names,
            ))
            .child(
                div()
                    .id(format!("message-ran-{id}"))
                    .mt(scale::row(4.))
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(ran.clone())
                    .child(ran)
                    .test_support(),
            )
            .into_any_element();
        (body, Some(skill))
    }

    fn render_live_run(&self, run: &StoredRun, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let state = self.state();
        let agent = state.agent(run.agent);
        let name = agent.map_or_else(|| "Agent".to_string(), |a| a.spec.name.clone());
        let chip = run
            .model_override
            .is_some()
            .then(|| self.run_chip(run))
            .flatten();
        let runtime = agent.map(|a| match chip {
            Some(text) => (runtime_badge_for(&a.spec.runtime, text.clone()), text),
            None => (runtime_badge(&a.spec), runtime_chip(&a.spec)),
        });
        let asks = decided_asks(&state.thread_approvals(run.thread), run.id);
        let summary = summarize_asked(state.events(run.thread), run.id, &asks);
        let id = run.id;
        div()
            .id(format!("live-{id}"))
            .flex()
            .gap(ui_px(12.))
            .px(scale::chrome(24.))
            .py(scale::row(8.))
            .bg(color("surface-100"))
            .child(live_avatar(
                &name,
                (run.status == RunStatus::Working).then(|| format!("live-ring-{id}")),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(8.))
                            .child(div().font_weight(weight(FontWeight::SEMIBOLD)).child(name))
                            .when_some(runtime, |row, (badge, text)| {
                                row.child(
                                    badge
                                        .id(format!("live-chip-{id}"))
                                        .aria_label(text)
                                        .test_support(),
                                )
                            }),
                    )
                    .child(self.render_live_card(run, &summary, cx)),
            )
            .test_support()
    }

    /// A queued run: one quiet line on a faint tint under the message that
    /// asked for it, `close` when nothing comes between them.
    fn render_queued(
        &self,
        id: RunId,
        text: String,
        close: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = format!("queued-{id}");
        indented(with_fill(
            div()
                .id(group.clone())
                .group(group.clone())
                .flex()
                .items_center()
                .gap(ui_px(6.))
                .h(scale::row(24.))
                .px(ui_px(8.))
                .rounded(ui_px(4.))
                .hover(|s| s.bg(color("surface-200")))
                .text_size(scale::text(12.))
                .text_color(color("text-tertiary"))
                .child(
                    Icon::default()
                        .data(CLOCK_SVG)
                        .size(ui_px(12.))
                        .text_color(color("text-tertiary")),
                )
                .child(
                    div()
                        .id(format!("queued-text-{id}"))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .aria_label(text.clone())
                        .child(text)
                        .test_support(),
                )
                .children(self.render_queued_actions(id, self.queued_actions(id), cx))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    this.hover_queued(id, *hovered, cx);
                }))
                .test_support(),
            color("surface-100"),
            || format!("queued-{id}"),
        ))
        // Up past the message's bottom padding and the list's gap.
        .when(close, |el| el.mt(ui_px(2. - 12.) - scale::row(8.)))
        .into_any_element()
    }

    /// "in place" for a thread writing in the project folder, "{n}
    /// worktrees" for one with a worktree per repo.
    fn render_mode_chip(&self, thread: ThreadId) -> Option<AnyElement> {
        let state = self.state();
        match folder_mode(state, thread)? {
            FolderMode::InPlace => Some(in_place_chip("thread-mode-chip").into_any_element()),
            FolderMode::OwnCopy => {
                let n = state
                    .thread(thread)
                    .and_then(|t| t.worktree.as_ref())
                    .map(|wt| wt.repos.len())
                    .filter(|n| *n > 0)?;
                let text = format!("{n} {}", if n == 1 { "worktree" } else { "worktrees" });
                Some(
                    mode_chip("thread-mode-chip", text, "text-secondary", "surface-300")
                        .test_support()
                        .into_any_element(),
                )
            }
        }
    }

    fn render_participants(&self, thread: ThreadId) -> impl IntoElement + use<> {
        let state = self.state();
        let mut agents: Vec<AgentId> = Vec::new();
        let authors = state
            .messages(thread)
            .iter()
            .filter_map(|m| match m.author {
                Author::Agent(a) => Some(a),
                _ => None,
            });
        let live = state.live_runs(thread).into_iter().map(|r| r.agent);
        for agent in authors.chain(live) {
            if !agents.contains(&agent) {
                agents.push(agent);
            }
        }
        div()
            .flex()
            .flex_none()
            .children(agents.into_iter().enumerate().map(|(ix, a)| {
                let name = state
                    .agent(a)
                    .map(|a| a.spec.name.clone())
                    .unwrap_or_default();
                monogram(&name, 22.)
                    .border_color(color("bg-100"))
                    .when(ix > 0, |m| m.ml(ui_px(-6.)))
            }))
    }
}

/// Lucide's clock (ISC), not in gpui-kit's default icon set.
const CLOCK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/></svg>"#;

enum Entry<'a> {
    Message(usize),
    Live(&'a StoredRun),
}

/// The thread as it reads: whatever answers a message (its runs' replies,
/// asks and cards) sits right under it, rather than where it landed in
/// time. What a run asked another project comes after its reply. `nest` off
/// keeps the messages in time order, for a job's thread whose folds need it.
fn reading_order<'a>(
    state: &'a State,
    messages: &[StoredMessage],
    live: &[&'a StoredRun],
    nest: bool,
) -> Vec<Entry<'a>> {
    let index: HashMap<MessageId, usize> = messages
        .iter()
        .enumerate()
        .map(|(ix, m)| (m.id, ix))
        .collect();
    let asked_by = |run: RunId| index.get(&state.run_message(run)?).copied();
    let mut under: Vec<Vec<usize>> = vec![Vec::new(); messages.len()];
    let mut roots: Vec<usize> = Vec::new();
    for (ix, m) in messages.iter().enumerate() {
        let run = m
            .run
            .or_else(|| m.approval.and_then(|a| state.approval(a)).map(|a| a.run));
        match run.and_then(asked_by).filter(|p| nest && *p < ix) {
            Some(parent) => under[parent].push(ix),
            None => roots.push(ix),
        }
    }
    if nest {
        let replies: HashMap<RunId, usize> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(m.author, Author::Agent(_)))
            .filter_map(|(ix, m)| Some((m.run?, ix)))
            .collect();
        for group in under.iter_mut().chain([&mut roots]) {
            group.sort_by_key(|&ix| {
                let ask = messages[ix].ask.and_then(|a| state.ask(a));
                let reply = ask.and_then(|a| replies.get(&a.from_run));
                (reply.map_or(ix, |&reply| reply.max(ix)), ask.is_some())
            });
        }
    }
    let mut cards: Vec<Vec<&StoredRun>> = vec![Vec::new(); messages.len()];
    let mut unplaced: Vec<&StoredRun> = Vec::new();
    for run in live {
        match asked_by(run.id) {
            Some(ix) => cards[ix].push(run),
            None => unplaced.push(run),
        }
    }
    let mut order = Vec::with_capacity(messages.len() + live.len());
    let mut stack: Vec<Entry> = roots.into_iter().rev().map(Entry::Message).collect();
    while let Some(entry) = stack.pop() {
        if let Entry::Message(ix) = entry {
            stack.extend(cards[ix].iter().rev().map(|r| Entry::Live(r)));
            stack.extend(under[ix].iter().rev().map(|c| Entry::Message(*c)));
        }
        order.push(entry);
    }
    order.extend(unplaced.into_iter().map(Entry::Live));
    order
}

/// What queued `run` waits for. "next for Forge" only follows the run
/// Forge picks up after its current one.
fn queued_text(state: &State, run: &StoredRun, live: &[&StoredRun]) -> String {
    let name = |r: &StoredRun| {
        state
            .agent(r.agent)
            .map_or_else(|| "Agent".to_string(), |a| a.spec.name.clone())
    };
    let me = name(run);
    if let Some(other) = run.waiting_for.and_then(|w| state.run(w)) {
        return format!("Queued · {me} starts when {} finishes writing", name(other));
    }
    let working = live.iter().find(|r| r.status == RunStatus::Working);
    match (state.queue_place(run), working) {
        (0, Some(w)) if w.agent == run.agent => {
            format!("Queued · {me} picks this up after its current run")
        }
        (0, Some(w)) => format!("Queued · {me} starts after {}'s run", name(w)),
        (0, None) => format!("Queued · {me} starts next"),
        (1, _) => format!("Queued · next for {me}"),
        (ahead, _) => format!("Queued · {ahead} ahead of this for {me}"),
    }
}

/// "1 working · 2 queued", `None` with nothing live.
fn live_count(working: usize, queued: usize) -> Option<String> {
    let parts: Vec<String> = [(working, "working"), (queued, "queued")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, word)| format!("{n} {word}"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

const AVATAR: f32 = 32.;
/// Narrower, the header's controls give way instead of the title.
const TITLE_MIN: f32 = 160.;
/// What the back button and the controls need at least; under big text
/// and zoom, the title gives way to them.
const CONTROLS_ROOM: f32 = 420.;
/// With its gap. Under big text and zoom it goes: the menus and ⌥⌘O do the same.
const OWN_WINDOW_ROOM: f32 = 36.;

fn render_own_window_button(thread: ThreadId, cx: &mut Context<Workspace>) -> Button {
    Button::new("thread-own-window")
        .ghost()
        .small()
        .icon(IconName::ExternalLink)
        .tooltip(OWN_WINDOW)
        .accessibility_label(OWN_WINDOW)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_in_window(thread, window, cx);
        }))
}
/// What Handoffs can give up to keep the Talk button.
const HANDOFFS_GIVES: f32 = 100.;
/// The Talk button with only its icon, and what its name adds.
const TALK_ROOM: f32 = 24.;
const TALK_LABEL_ROOM: f32 = 40.;
/// Narrower, the status leaves the header.
const TITLE_FLOOR: f32 = 40.;
const LABEL_MIN: f32 = 40.;
/// After the channel label and the PR chip, before Handoffs.
const TITLE_ROW_GIVES_WAY: f32 = 1_000.;
/// After the PR chip, before the title row.
const GIVES_WAY_BEFORE_TITLE: f32 = 10_000.;

/// How far the 12 px channel label's baseline sits above the 14 px semibold title's. GPUI gives a
/// text box no baseline, so Taffy aligns at each box's bottom edge; this lines them up.
fn baseline_gap(cx: &App, line: Pixels) -> Pixels {
    let text = cx.text_system();
    let mut title = font(ui_family());
    title.weight = weight(FontWeight::SEMIBOLD);
    let title = text.resolve_font(&title);
    let label = text.resolve_font(&font(ui_family()));
    let title = text.baseline_offset(title, scale::text(14.), line);
    let label = text.baseline_offset(label, scale::text(12.), line);
    (title - label).max(px(0.))
}

const RING_GAP: f32 = 2.;
const RING_WIDTH: f32 = 2.;

/// A 32 px monogram in a slot of its own size; the ring is drawn outside it so the row doesn't grow.
fn live_avatar(name: &str, ring: Option<String>) -> impl IntoElement {
    let out = RING_GAP + RING_WIDTH;
    div()
        .relative()
        .flex_none()
        .self_start()
        .size(ui_px(AVATAR))
        .child(monogram(name, AVATAR))
        .when_some(ring, |slot, ring| {
            let blue = color("accent-blue");
            // The monogram's 6 px corner plus the gap, at the ring's inner edge.
            let corner = ui_px(6. + RING_GAP + RING_WIDTH);
            let pulse = SharedString::from(format!("{ring}-pulse"));
            slot.child(
                div()
                    .id(SharedString::from(ring))
                    .absolute()
                    .top(ui_px(-out))
                    .left(ui_px(-out))
                    .size(ui_px(AVATAR + 2. * out))
                    .child(pulsing(pulse, move |bounds, opacity| {
                        outline(bounds, blue.opacity(opacity), BorderStyle::Solid)
                            .corner_radii(corner)
                            .border_widths(px(2.))
                    }))
                    .test_support(),
            )
        })
}

/// `key` names its elements (`message-{key}`, `message-body-{key}`); `label` is the body's accessible text.
pub(super) fn message_row(
    key: String,
    avatar: Div,
    name: String,
    runtime: Option<(Div, String)>,
    time: String,
    label: String,
    body: AnyElement,
) -> Stateful<Div> {
    message_row_tagged(key, avatar, name, runtime, None, time, label, body)
}

#[allow(clippy::too_many_arguments)]
fn message_row_tagged(
    key: String,
    avatar: Div,
    name: String,
    runtime: Option<(Div, String)>,
    tag: Option<Stateful<Div>>,
    time: String,
    label: String,
    body: AnyElement,
) -> Stateful<Div> {
    div()
        .id(format!("message-{key}"))
        .flex()
        .gap(ui_px(12.))
        .px(scale::chrome(24.))
        .py(scale::row(8.))
        .child(avatar)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(ui_px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(8.))
                        .child(div().font_weight(weight(FontWeight::SEMIBOLD)).child(name))
                        .when_some(runtime, |row, (badge, text)| {
                            row.child(
                                badge
                                    .id(format!("message-chip-{key}"))
                                    .aria_label(text)
                                    .test_support(),
                            )
                        })
                        .when_some(tag, |row, tag| row.child(tag.test_support()))
                        .child(
                            div()
                                .id(format!("message-time-{key}"))
                                .text_size(scale::text(12.))
                                .text_color(color("text-tertiary"))
                                .aria_label(time.clone())
                                .child(time)
                                .test_support(),
                        ),
                )
                .child(
                    div()
                        .id(format!("message-body-{key}"))
                        .line_height(scale::line(20.))
                        .aria_label(label)
                        .child(body)
                        .map(|body| with_font_probe(body, || format!("message-body-{key}")))
                        .test_support(),
                ),
        )
}

pub(super) fn indented(child: impl IntoElement) -> Div {
    div()
        .pl(scale::chrome(24.) + ui_px(32. + 12.))
        .pr(scale::chrome(24.))
        .child(child)
}

fn you_avatar() -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(ui_px(32.))
        .rounded_full()
        .bg(color("border-200"))
        .text_size(scale::text(13.))
        .font_weight(weight(FontWeight::SEMIBOLD))
        .child("Y")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    Plain,
    Mention,
    Code,
}

/// Stretches covering all of the body, in order: `code` first, then known `@Agent` mentions outside code.
fn body_spans(body: &str, names: &[String]) -> Vec<(Range<usize>, Span)> {
    let mut marked: Vec<(Range<usize>, Span)> = code_spans(body)
        .into_iter()
        .map(|r| (r, Span::Code))
        .collect();
    for range in mention_spans(body, names) {
        if !marked
            .iter()
            .any(|(r, _)| r.start < range.end && range.start < r.end)
        {
            marked.push((range, Span::Mention));
        }
    }
    marked.sort_by_key(|(r, _)| r.start);
    let mut spans = Vec::new();
    let mut at = 0;
    for (range, span) in marked {
        if at < range.start {
            spans.push((at..range.start, Span::Plain));
        }
        at = range.end;
        spans.push((range, span));
    }
    if at < body.len() {
        spans.push((at..body.len(), Span::Plain));
    }
    spans
}

/// Text runs share one size and have no corner radius.
pub(super) fn styled_body(body: &str, names: &[String]) -> StyledText {
    StyledText::new(body.to_string()).with_runs(body_runs(body, names))
}

fn body_runs(body: &str, names: &[String]) -> Vec<TextRun> {
    body_spans(body, names)
        .into_iter()
        .map(|(range, span)| {
            let (mut font, text, background) = match span {
                Span::Plain => (font(ui_family()), "text-primary", None),
                Span::Mention => (font(ui_family()), "accent-blue", None),
                Span::Code => (
                    font(code_family()),
                    "text-primary",
                    Some(color("surface-300")),
                ),
            };
            font.weight = scale::weight(if span == Span::Mention {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            });
            TextRun {
                len: range.len(),
                font,
                color: color(text),
                background_color: background,
                underline: None,
                strikethrough: None,
            }
        })
        .collect()
}

fn skill_body(skill: &str, body: &str, names: &[String]) -> StyledText {
    // Thin spaces pad the chip inside its background.
    let chip = format!("\u{2009}/{skill}\u{2009}");
    let mut runs = vec![
        TextRun {
            len: chip.len(),
            font: font(code_family()),
            color: color("text-primary"),
            background_color: Some(color("surface-300")),
            underline: None,
            strikethrough: None,
        },
        TextRun {
            len: 1,
            font: font(ui_family()),
            color: color("text-primary"),
            background_color: None,
            underline: None,
            strikethrough: None,
        },
    ];
    let text = format!("{chip} {body}");
    runs.extend(body_runs(body, names));
    StyledText::new(text).with_runs(runs)
}

/// Byte ranges of `code` spans, backticks included.
fn code_spans(body: &str) -> Vec<Range<usize>> {
    let ticks: Vec<usize> = body.match_indices('`').map(|(i, _)| i).collect();
    ticks
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[open, close]| *open..*close + 1)
        .collect()
}

/// The header's chip of a review thread: `#1766 ← nick/fix-sync`, purple,
/// opening the pull request.
fn review_chip(review: &crew_core::store::ThreadReview, cx: &App) -> impl IntoElement + use<> {
    let label = format!("#{} ← {}", review.number, review.head_ref);
    let url = review.url.clone();
    let frame = div()
        .px(ui_px(6.))
        .rounded(ui_px(4.))
        .border_1()
        .border_color(color("accent-purple"))
        .font_family(code_family())
        .text_size(scale::mono(11.))
        .line_height(scale::mono(16.))
        .text_color(color("accent-purple"));
    pr_ref_chip(
        frame,
        "thread-header-review".into(),
        review.number,
        format!("← {}", review.head_ref),
        label.clone(),
        cx,
    )
    .h(scale::mono(16.) + px(2.))
    .cursor_pointer()
    .aria_label(label)
    .aria_description("reviewing")
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        if url.starts_with("https://") {
            cx.open_url(&url);
        }
    })
    .test_support()
}

#[cfg(test)]
mod tests {
    use super::{Span, body_spans, code_spans};
    use crate::markdown::mention_spans;

    #[test]
    fn known_mentions_and_code_are_found() {
        let names = ["Forge".to_string()];
        let body = "@forge read `a.txt`, not @nobody or me@forge";
        assert_eq!(mention_spans(body, &names), vec![0..6_usize]);
        assert_eq!(&body[code_spans(body)[0].clone()], "`a.txt`");
        assert!(code_spans("one ` tick").is_empty());
    }

    #[test]
    fn spans_cover_the_whole_body() {
        let names = ["Forge".to_string()];
        let body = "hi @Forge, see `@Forge x` ok";
        let spans = body_spans(body, &names);
        let kinds: Vec<(&str, Span)> = spans.iter().map(|(r, k)| (&body[r.clone()], *k)).collect();
        assert_eq!(
            kinds,
            [
                ("hi ", Span::Plain),
                ("@Forge", Span::Mention),
                (", see ", Span::Plain),
                ("`@Forge x`", Span::Code),
                (" ok", Span::Plain),
            ]
        );
        assert!(body_spans("", &names).is_empty());
    }
}
