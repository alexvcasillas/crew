//! Talk in a thread: its button, the bar in place of the message box, and ⌃V.

use crew_core::agent::Runtime;
use crew_core::event::RunStatus;
use crew_core::ids::{ApprovalId, RunId, ThreadId};
use crew_core::store::{Author, StoredApproval};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::composer::Outgoing;
use super::dictate::{GETTING_READY, lit, mic_icon, trouble_says};
use super::notify::{ask_body, quiet_job_run};
use super::thread_window::Kind;
use super::voice::{Bar, News, Voice, VoiceEvent, level_bars};
use super::workspace::{DraftKey, Workspace};
use crate::model::State;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::voice::names::{self, Known};
use crate::voice::say::{self, Sentence};
use crate::voice::talk::{Input, Phase, Say, Trouble};

actions!(
    talk,
    [
        /// Stop reading, or take what you said into the message box.
        TalkEscape,
    ]
);

const CHAT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a8 8 0 0 1-8 8H4l2-3.2A8 8 0 1 1 21 12z"/></svg>"#;
const SPEAKER: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5 6 9H3v6h3l5 4z"/><path d="M15.5 8.5a5 5 0 0 1 0 7"/><path d="M18.5 5.5a9 9 0 0 1 0 13"/></svg>"#;

pub(crate) fn bindings() -> Vec<KeyBinding> {
    vec![KeyBinding::new("escape", TalkEscape, Some("Talking"))]
}

/// What the workspace last saw of voice.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Seen {
    speak: bool,
    talks: bool,
    /// The bar is in place of the message box.
    bar: bool,
    reads: bool,
}

fn icon(svg: &'static [u8]) -> Icon {
    Icon::default().data(svg).size(ui_px(14.))
}

impl Workspace {
    pub(super) fn voice_event(
        &mut self,
        _: &Entity<Voice>,
        event: &VoiceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let here = self.composer.entity_id();
        match event {
            VoiceEvent::Heard { place, text } if *place == here => {
                let known = self.known_names();
                self.composer.update(cx, |composer, cx| {
                    composer.heard(text, &known, window, cx);
                });
            }
            // Its window may be gone.
            VoiceEvent::Kept { thread, text } if self.kind == Kind::Main => {
                self.put_back(*thread, text.clone(), vec![], window, cx);
            }
            VoiceEvent::Send {
                place,
                thread,
                text,
            } if *place == here => {
                let text = names::to_send(text, &self.known_names());
                if text.is_empty() {
                    return;
                }
                let out = Outgoing {
                    text,
                    skill: None,
                    model_override: None,
                    skill_key: None,
                    picked: None,
                    files: vec![],
                    spoken: true,
                };
                self.send_from(DraftKey::Thread(*thread), out, window, cx);
            }
            _ => {}
        }
    }

    pub(super) fn voice_changed(
        &mut self,
        voice: &Entity<Voice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let voice = voice.read(cx);
        let bar = self
            .nav
            .thread
            .and_then(|t| voice.bar(self.composer.entity_id(), t));
        let seen = Seen {
            speak: voice.prefs().speak,
            talks: self.nav.thread.is_some_and(|t| voice.talks_in(t)),
            bar: bar.as_ref().is_some_and(|b| b.listens),
            reads: bar.is_some(),
        };
        let was = std::mem::replace(&mut self.voice_seen, seen);
        if seen == was && !seen.talks && !seen.reads {
            return;
        }
        if seen.bar && !was.bar && self.composer.read(cx).focused(window, cx) {
            self.talk_focus.focus(window, cx);
        } else if was.bar && !seen.bar && self.talk_focus.contains_focused(window, cx) {
            self.composer.update(cx, |c, cx| c.focus(window, cx));
        }
        cx.notify();
    }

    fn known_names(&self) -> Known {
        let state = self.state();
        let projects = state.projects();
        let channels = projects.iter().flat_map(|p| state.channels(p.id));
        let mut others: Vec<String> = projects.iter().map(|p| p.name.clone()).collect();
        others.extend(channels.map(|c| c.name.clone()));
        Known {
            agents: state.agents().iter().map(|a| a.spec.name.clone()).collect(),
            others,
        }
    }

    /// Whether something else is where the message box would be.
    fn composer_covered(&self) -> bool {
        self.settings.is_some()
            || self.running.is_some()
            || self.review.is_some()
            || self.scheduled.is_some()
            || self.first_launch.is_some()
            || self.terminal.is_some()
            || self.page.is_some()
            || !self.inspector_connected()
            || self.draft_key().is_none()
            || self
                .nav
                .thread
                .is_some_and(|t| self.archived(t) != Some(false))
    }

    pub(super) fn tell_voice_what_shows(&self, cx: &mut Context<Self>) {
        let (place, covered) = (self.composer.entity_id(), self.composer_covered());
        if self.voice.read(cx).is_covered(place) != covered {
            let voice = self.voice.clone();
            cx.defer(move |cx| voice.update(cx, |v, cx| v.cover(place, covered, cx)));
        }
    }

    // ⌃V.

    pub(super) fn speak(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The key repeats while it's down.
        if self.speak_key {
            return;
        }
        if self.composer_covered()
            || self.palette.is_some()
            || window.has_active_dialog(cx)
            || !self.composer.read(cx).can_dictate(cx)
        {
            cx.propagate();
            return;
        }
        self.speak_key = true;
        self.composer
            .update(cx, |composer, cx| composer.dictate(true, window, cx));
    }

    pub(super) fn speak_key_up(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.speak_key) {
            self.composer.update(cx, |composer, cx| composer.let_go(cx));
        }
    }

    // What Talk is told.

    fn ask_to_say(&self, ask: &StoredApproval) -> Say {
        let run = self.state().run(ask.run);
        let name = |agent| {
            self.state()
                .agent(agent)
                .map_or_else(|| "An agent".to_string(), |a| a.spec.name.clone())
        };
        let who = run.map_or_else(|| "An agent".to_string(), |r| name(r.agent));
        let runtime = run.map_or(Runtime::ClaudeCode, |r| r.runtime.clone());
        let asks = say::question(&ask_body(&ask.kind, &runtime, name));
        Say {
            sentences: vec![Sentence::plain(format!("{who} needs you: {asks}"))],
            question: true,
            message: None,
            who,
        }
    }

    fn asks_to_say(&self, thread: ThreadId) -> Vec<(ApprovalId, Say)> {
        let open = self.state().needs_you().into_iter().map(|n| n.approval);
        open.filter(|a| a.thread == thread)
            .map(|a| (a.id, self.ask_to_say(a)))
            .collect()
    }

    /// `None` for what stays quiet elsewhere too.
    fn reply_to_say(&self, run: RunId) -> Option<Say> {
        let state = self.state();
        let r = state.run(run)?;
        let job = r.job.and_then(|j| state.job(j));
        if (r.compact && r.status == RunStatus::Done)
            || job.is_some_and(|job| quiet_job_run(State::job_run_found(job, r), &r.status))
        {
            return None;
        }
        let of_run = |m: &&crew_core::store::StoredMessage| {
            m.run == Some(run) && matches!(m.author, Author::Agent(_))
        };
        let reply = state.messages(r.thread).iter().rev().find(of_run);
        if reply.is_some_and(|m| m.quiet) {
            return None;
        }
        Some(Say {
            who: state
                .agent(r.agent)
                .map_or_else(|| "An agent".to_string(), |a| a.spec.name.clone()),
            question: false,
            message: reply.map(|m| m.id),
            sentences: reply
                .map(|m| say::first_sentences(&crate::markdown::parse(&m.body)))
                .unwrap_or_default(),
        })
    }

    /// Before the notifications, which remember what isn't news anymore.
    pub(super) fn tell_voice(&self, ended: &[RunId], window: &Window, cx: &mut Context<Self>) {
        let own = self.nav.thread.map(|t| {
            let window = window.window_handle().window_id();
            (t, self.composer.entity_id(), window)
        });
        let others = self
            .windows
            .threads()
            .into_iter()
            .filter_map(|(t, (window, ws))| {
                let ws = ws.upgrade()?;
                Some((t, ws.read(cx).composer.entity_id(), window.window_id()))
            });
        let shown: Vec<_> = own.into_iter().chain(others).collect();
        for (thread, place, window) in shown {
            if !self.voice.read(cx).wants(thread) {
                continue;
            }
            let asks = self.asks_to_say(thread);
            let is_new =
                |id: &ApprovalId| self.notify_seeded && !self.notified.contains(&(*id, thread));
            let news = News {
                place,
                window,
                thread,
                new_asks: asks.iter().map(|(id, _)| *id).filter(is_new).collect(),
                asks,
                replies: ended
                    .iter()
                    .filter(|run| !self.notified_runs.contains(run))
                    .filter(|run| self.state().run(**run).is_some_and(|r| r.thread == thread))
                    .filter_map(|run| self.reply_to_say(*run))
                    .collect(),
            };
            self.voice.update(cx, |v, cx| v.tell(news, cx));
        }
    }

    fn toggle_talk(&mut self, thread: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        if self.voice.read(cx).talks_in(thread) {
            self.voice.update(cx, |v, cx| v.end_talk(cx));
            return;
        }
        let news = News {
            place: self.composer.entity_id(),
            window: window.window_handle().window_id(),
            thread,
            asks: self.asks_to_say(thread),
            new_asks: Vec::new(),
            replies: Vec::new(),
        };
        let working = !self.state().live_runs(thread).is_empty();
        self.voice.update(cx, |v, cx| v.talk(news, working, cx));
        self.composer.update(cx, |c, cx| c.focus(window, cx));
    }

    // What it looks like.

    pub(super) fn talk_button_shown(&self, thread: ThreadId, cx: &App) -> bool {
        self.voice.read(cx).prefs().speak
            && self.archived(thread) == Some(false)
            && self.state().thread_job(thread).is_none()
    }

    /// Without its name where the header is narrow.
    pub(super) fn render_talk_button(
        &self,
        thread: ThreadId,
        labelled: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let on = self.voice.read(cx).talks_in(thread);
        let label = if on {
            "End talk"
        } else {
            "Talk in this thread"
        };
        Button::new("thread-talk")
            .outline()
            .small()
            .flex_none()
            .icon(icon(CHAT))
            .when(labelled, |b| b.label("Talk"))
            .when(on, |b| b.custom(lit(cx)).border_color(color("info-border")))
            .tooltip(label)
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_talk(thread, window, cx);
            }))
    }

    /// Who a message said in Talk goes to.
    fn talks_to(&self, said: &str, cx: &App) -> Option<String> {
        let text = names::draft(said, &self.known_names(), true).text;
        let named = self.composer.read(cx).names_in(&text);
        if named.is_empty() {
            return self.last_agent();
        }
        Some(named.join(", "))
    }

    fn talk_step(&mut self, input: Input, cx: &mut Context<Self>) {
        self.voice.update(cx, |v, cx| v.step(input, cx));
    }

    fn talk_button(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        Button::new(id)
            .outline()
            .small()
            .flex_none()
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| run(this, cx)))
            .into_any_element()
    }

    /// What Talk does now. `true` when it's in place of the message box.
    pub(super) fn render_talk_bar(&self, cx: &mut Context<Self>) -> Option<(AnyElement, bool)> {
        let voice = self.voice.read(cx);
        let Bar {
            phase,
            listens,
            reading,
            heard,
            seconds_left,
        } = voice.bar(self.composer.entity_id(), self.nav.thread?)?;
        let (opening, hears, meter) = (voice.opening(), voice.hears(), voice.meter());
        let said = (!heard.is_empty()).then(|| format!("“{heard}”"));
        let to = |goes: &str| self.talks_to(heard, cx).map(|who| format!("{goes} {who}"));
        let blue = |i: Icon| i.text_color(color("accent-blue")).into_any_element();
        let (sign, title, more) = match phase {
            Phase::Waiting => return None,
            Phase::Reading => {
                let say = reading?;
                let what = if say.question { "question" } else { "reply" };
                (
                    blue(icon(SPEAKER)),
                    format!("Reading {}'s {what}", say.who),
                    (listens && !say.question)
                        .then(|| "Listens for your answer after this".to_string()),
                )
            }
            Phase::Listening if !hears => (
                blue(mic_icon()),
                GETTING_READY.into(),
                said.or_else(|| to("Goes to")),
            ),
            Phase::Listening => (
                level_bars(meter).into_any_element(),
                "Listening".into(),
                said.or_else(|| to("Goes to")),
            ),
            Phase::Transcribing => (blue(mic_icon()), "Writing it down".into(), said),
            Phase::Ready => {
                let sends = seconds_left.map(|s| format!("sends in {s} s"));
                let parts: Vec<String> = to("To").into_iter().chain(sends).collect();
                (
                    blue(icon(CHAT)),
                    said.unwrap_or_default(),
                    (!parts.is_empty()).then(|| parts.join(" · ")),
                )
            }
            Phase::Stuck(why) => (
                mic_icon().text_color(color("warning")).into_any_element(),
                trouble_says(why, opening).0.into(),
                None,
            ),
        };
        let mut buttons = Vec::new();
        match phase {
            Phase::Reading => buttons.push(self.talk_button("talk-skip", "Skip", cx, |t, cx| {
                t.talk_step(Input::Skip, cx)
            })),
            Phase::Ready => {
                buttons.push(self.talk_button("talk-send", "Send now", cx, |t, cx| {
                    t.talk_step(Input::SendNow, cx)
                }));
                buttons.push(self.talk_button("talk-edit", "Edit", cx, |t, cx| {
                    t.talk_step(Input::Edit, cx)
                }));
            }
            Phase::Stuck(why) => {
                let label = trouble_says(why, opening).1;
                buttons.push(
                    self.talk_button("talk-help", label, cx, move |t, cx| t.help_talk(why, cx)),
                );
            }
            _ => {}
        }
        if listens {
            buttons.push(self.talk_button("talk-end", "End talk", cx, |t, cx| {
                t.voice.update(cx, |v, cx| v.end_talk(cx))
            }));
        }
        let label = match &more {
            Some(more) => format!("{title}. {more}"),
            None => title.clone(),
        };
        let stuck = matches!(phase, Phase::Stuck(_));
        let bar = div()
            .id("talk-bar")
            .key_context("Talking")
            .track_focus(&self.talk_focus)
            .on_action(cx.listener(|this, _: &TalkEscape, _, cx| this.talk_escape(cx)))
            .flex()
            .items_center()
            .gap(ui_px(12.))
            .min_h(scale::row(if listens { 56. } else { 44. }))
            .px(ui_px(14.))
            .py(scale::row(8.))
            .rounded(ui_px(10.))
            .border_1()
            .map(|bar| match stuck {
                true => bar.border_color(color("border-200")),
                false => bar
                    .border_color(color("info-border"))
                    .bg(color("info-subtle")),
            })
            .role(Role::Status)
            .aria_label(label)
            .child(div().flex_none().child(sign))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .line_clamp(3)
                            .font_weight(weight(FontWeight::MEDIUM))
                            .child(title),
                    )
                    .children(more.map(|more| {
                        div()
                            .line_clamp(2)
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child(more)
                    })),
            )
            .child(div().flex().flex_none().gap(ui_px(8.)).children(buttons))
            .test_support()
            .into_any_element();
        Some((bar, listens))
    }

    fn talk_escape(&mut self, cx: &mut Context<Self>) {
        let reads = self.voice_seen.reads
            && self.nav.thread.is_some_and(|t| {
                let voice = self.voice.read(cx);
                let bar = voice.bar(self.composer.entity_id(), t);
                bar.is_some_and(|b| b.phase == Phase::Reading)
            });
        self.talk_step(if reads { Input::Skip } else { Input::Edit }, cx);
    }

    fn help_talk(&mut self, why: Trouble, cx: &mut Context<Self>) {
        if self.voice.update(cx, |v, cx| v.help(why, cx)) {
            self.talk_step(Input::Again, cx);
        }
    }
}
