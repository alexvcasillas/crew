use crew_core::agent::Runtime;
use crew_core::ids::ProjectId;
use crew_core::mention::parse_mentions;
use crew_core::slug::slugify;
use crew_proto::{ModelInfo, PrLookup, SkillInfo, SkillRef};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    InlineToken, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::attach::{AttachedFile, Files, Incoming};
use super::common::{monogram, provider_icon};
use super::dictate::{CancelDictation, DICTATING_CONTEXT, Speech};
use super::mention_menu::{MentionAgent, matching, mention_at};
use super::runs_with::{
    RunsMenu, RunsWith, Target, model_name, resolve, skill_chip, wrong_runtime_note,
};
use super::slash_menu::{SkillEntry, entries, first_selected, flat, menu_rows, slash_at};
use super::workspace::{joined, thread_title};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px};

actions!(
    composer,
    [
        /// Highlight the agent above in the mention menu.
        MentionUp,
        /// Highlight the agent below in the mention menu.
        MentionDown,
        /// Close the mention menu.
        MentionClose,
        /// Close the new thread composer.
        CancelNewThread,
        /// Start the thread written in the new thread composer.
        StartThread,
        /// Edit your latest queued message in the thread.
        EditLastQueued,
    ]
);

const MENU_CONTEXT: &str = "Mentioning";
const COMPOSER_CONTEXT: &str = "Composer";
const NEW_THREAD_CONTEXT: &str = "NewThread";
const PAPERCLIP: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M16 8v8.5a4 4 0 0 1-8 0V6.5a2.5 2.5 0 0 1 5 0V16a1 1 0 0 1-2 0V8"/></svg>"#;
pub(super) const FOOTER_BUTTON: f32 = 28.;
const REPLY_PLACEHOLDER: &str = "Reply in thread";
const FIRST_PLACEHOLDER: &str = "Describe the task. The first line becomes the title.";
const EMPTY_PLACEHOLDER: &str = "Start a thread. Type @ to bring in an agent, / for a skill.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ComposerMode {
    #[default]
    Reply,
    NewThread,
    Empty,
    /// A thread not sent yet, started from an agent's reply.
    FromReply,
}

impl ComposerMode {
    fn placeholder(self) -> &'static str {
        match self {
            Self::Reply => REPLY_PLACEHOLDER,
            Self::NewThread | Self::FromReply => FIRST_PLACEHOLDER,
            Self::Empty => EMPTY_PLACEHOLDER,
        }
    }
}

/// The branch crewd would name a new thread whose first message is `text`: `crew/fix-the-login`.
pub fn branch_preview(text: &str) -> String {
    format!("crew/{}", slugify(&thread_title(text), &|_| false))
}

fn token_ranges(
    tokens: &[gpui_kit::component::input::InlineTokenSpan],
) -> Vec<std::ops::Range<usize>> {
    tokens.iter().map(|t| t.range()).collect()
}

pub fn body_of(text: &str, ranges: &[std::ops::Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for range in ranges {
        out.push_str(&text[at..range.start]);
        at = range.end;
        if text[at..].starts_with(' ') {
            at += 1;
        }
    }
    out.push_str(&text[at..]);
    out
}

pub fn mentioned<'a>(agents: &'a [MentionAgent], text: &str) -> Vec<&'a MentionAgent> {
    let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
    let (known, _) = parse_mentions(text, &names);
    known
        .iter()
        .filter_map(|name| agents.iter().find(|a| a.name == *name))
        .collect()
}

/// The model part of a runtime chip: `opus` from `claude · opus`.
pub fn model_short(chip: &str) -> &str {
    chip.split_once(" · ").map_or(chip, |(_, model)| model)
}

pub fn bindings() -> Vec<KeyBinding> {
    let menu = Some("Mentioning > Input");
    vec![
        KeyBinding::new("up", MentionUp, menu),
        KeyBinding::new("down", MentionDown, menu),
        KeyBinding::new("escape", MentionClose, menu),
        KeyBinding::new("escape", CancelNewThread, Some("NewThread > Input")),
        // Bound after the app's ⌘↵, so it wins while you write a thread.
        KeyBinding::new("cmd-enter", StartThread, Some("NewThread > Input")),
        KeyBinding::new("alt-up", EditLastQueued, Some("Composer > Input")),
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub text: String,
    pub skill: Option<SkillRef>,
    pub model_override: Option<String>,
    pub skill_key: Option<String>,
    /// The skill and choices as picked, to put back if the send fails.
    pub picked: Option<Box<Picked>>,
    pub files: Vec<AttachedFile>,
    /// Said in Talk.
    pub spoken: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Picked {
    pub skill: SkillEntry,
    pub runtime_choice: Option<Runtime>,
    pub picked_agent: Option<String>,
    pub model_choice: Option<String>,
}

pub enum ComposerEvent {
    Send(Outgoing),
    SkillsWanted,
    ManageSkills,
    Cancel,
    OpenAgentSettings,
    EditLastQueued,
    Attach(Vec<Incoming>),
    /// The pull request field holds this: look it up.
    LookUpPr(String),
    /// Start a review of the pull request `pr`, with `message` as your
    /// first message.
    StartReview {
        pr: String,
        message: String,
    },
}

/// What a new thread is: a task, or a review of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThreadKind {
    #[default]
    Task,
    Review,
}

/// What is known of the pull request the field names.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Lookup {
    #[default]
    Empty,
    /// Asked about what the field held.
    Looking(String),
    Found(Box<PrLookup>),
    /// Why it can't be reviewed.
    Refused(String),
}

/// How long the pull request field waits after a key before asking.
const LOOKUP_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// An open mention menu.
#[derive(Debug, Clone, PartialEq)]
struct Mention {
    /// Byte offset of the `@`.
    at: usize,
    query: String,
    selected: usize,
}

#[derive(Debug, Clone, PartialEq)]
struct Slash {
    /// Byte offset of the `/`.
    at: usize,
    query: String,
    selected: usize,
}

pub struct Composer {
    pub(super) input: Entity<TextareaState>,
    pub(super) agents: Vec<MentionAgent>,
    pub(super) project: String,
    hint: Option<String>,
    mode: ComposerMode,
    base: String,
    mention: Option<Mention>,
    /// The `@` whose menu you closed; it stays closed until you type another.
    dismissed: Option<usize>,
    busy: bool,
    slash: Option<Slash>,
    slash_dismissed: Option<usize>,
    pub(super) slash_scroll: ScrollHandle,
    pub(super) skills: Vec<SkillEntry>,
    /// The project and version of the list `skills` came from. `None`
    /// until crewd answered.
    skills_from: Option<(ProjectId, u64)>,
    /// Newest first.
    pub(super) recent_skills: Vec<String>,
    skill: Option<SkillEntry>,
    runtime_choice: Option<Runtime>,
    picked_agent: Option<String>,
    pub(super) model_choice: Option<String>,
    pub(super) runs_menu: Option<RunsMenu>,
    pub(super) models: Vec<(Runtime, Vec<ModelInfo>)>,
    reply_to: Option<String>,
    /// For undo to bring back.
    dropped: Option<Picked>,
    /// Where the composer's top was last drawn, in window px, so the
    /// mention menu knows if it fits above.
    pub(super) top: std::rc::Rc<std::cell::Cell<Option<f32>>>,
    _input_events: Subscription,
    /// A task, or a review of a pull request.
    kind: ThreadKind,
    /// The pull request a review is of: a link or `#number`.
    pr_field: Entity<InputState>,
    _pr_events: Subscription,
    lookup: Lookup,
    /// Waits a moment after the last key, then asks.
    lookup_wait: Option<Task<()>>,
    /// The agent a review's first message names.
    review_agent: Option<String>,
    /// Start was asked for while the lookup ran: it starts once found.
    start_when_found: bool,
    pub(super) files: Files,
    placeholder: &'static str,
    pub(super) speech: Speech,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Composer {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(true)
                .placeholder(REPLY_PLACEHOLDER)
        });
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Change => this.text_changed(cx),
            InputEvent::PressEnter {
                shift: false,
                secondary: false,
            } => this.enter(window, cx),
            _ => {}
        });
        let pr_field = cx.new(|cx| InputState::new(window, cx).placeholder("Link or #number"));
        let pr_events = cx.subscribe(&pr_field, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.pr_changed(cx),
            InputEvent::PressEnter { .. } => this.start_review(cx),
            _ => {}
        });
        let speech = Speech::new(&input, window, cx);
        Self {
            speech,
            kind: ThreadKind::Task,
            pr_field,
            _pr_events: pr_events,
            lookup: Lookup::Empty,
            lookup_wait: None,
            review_agent: None,
            start_when_found: false,
            files: Files::default(),
            placeholder: REPLY_PLACEHOLDER,
            input,
            agents: Vec::new(),
            project: String::new(),
            hint: None,
            mode: ComposerMode::Reply,
            base: String::new(),
            mention: None,
            dismissed: None,
            busy: false,
            slash: None,
            slash_dismissed: None,
            slash_scroll: ScrollHandle::new(),
            skills: Vec::new(),
            skills_from: None,
            recent_skills: Vec::new(),
            skill: None,
            runtime_choice: None,
            picked_agent: None,
            model_choice: None,
            runs_menu: None,
            models: Vec::new(),
            reply_to: None,
            dropped: None,
            top: Default::default(),
            _input_events: events,
        }
    }

    pub fn text(&self, cx: &App) -> String {
        let input = self.input.read(cx);
        body_of(&input.value(), &token_ranges(input.tokens()))
    }

    /// Waiting for a new thread: Send and ↵ do nothing meanwhile.
    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    pub fn menu_open(&self) -> bool {
        self.mention.is_some() || self.slash_menu_shown()
    }

    /// Whether the `/` menu is drawn: open, with the skills known.
    pub fn slash_menu_shown(&self) -> bool {
        self.slash.is_some() && self.skills_from.is_some()
    }

    pub fn skill(&self) -> Option<&str> {
        self.skill.as_ref().map(|s| s.name.as_str())
    }

    pub fn picked(&self) -> Option<Picked> {
        self.skill.as_ref().map(|skill| Picked {
            skill: skill.clone(),
            runtime_choice: self.runtime_choice.clone(),
            picked_agent: self.picked_agent.clone(),
            model_choice: self.model_choice.clone(),
        })
    }

    pub fn skills_from(&self) -> Option<(ProjectId, u64)> {
        self.skills_from
    }

    /// The project's skills, version `rev`; `None` while unknown.
    pub fn set_skills(
        &mut self,
        from: Option<(ProjectId, u64)>,
        list: &[SkillInfo],
        cx: &mut Context<Self>,
    ) {
        if self.skills_from == from {
            return;
        }
        self.skills_from = from;
        self.skills = entries(list);
        if let Some(slash) = &mut self.slash {
            let n = flat(&menu_rows(&self.skills, &slash.query, &self.recent_skills)).len();
            if slash.selected >= n {
                slash.selected = 0;
            }
        }
        cx.notify();
    }

    pub fn set_skill_context(
        &mut self,
        recent: Vec<String>,
        models: Vec<(Runtime, Vec<ModelInfo>)>,
        reply_to: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.recent_skills != recent || self.models != models || self.reply_to != reply_to {
            self.recent_skills = recent;
            self.models = models;
            self.reply_to = reply_to;
            cx.notify();
        }
    }

    fn runs_with(&self, cx: &App) -> Option<(&SkillEntry, RunsWith<'_>)> {
        let skill = self.skill.as_ref()?;
        let text = self.text(cx);
        let runs = resolve(
            skill,
            &self.agents,
            &text,
            self.runtime_choice.as_ref(),
            self.picked_agent.as_deref(),
            self.reply_to.as_deref(),
        );
        Some((skill, runs))
    }

    pub fn set_context(
        &mut self,
        agents: Vec<MentionAgent>,
        project: String,
        hint: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.agents != agents || self.project != project || self.hint != hint {
            self.agents = agents;
            self.project = project;
            self.hint = hint;
            cx.notify();
        }
    }

    pub fn mode(&self) -> ComposerMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ComposerMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    fn sync_placeholder(&mut self, dropping: bool, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = if dropping {
            "Drop to attach"
        } else {
            self.mode.placeholder()
        };
        if self.placeholder != wanted {
            self.placeholder = wanted;
            self.input
                .update(cx, |input, cx| input.set_placeholder(wanted, window, cx));
        }
    }

    pub fn set_base(&mut self, base: String, cx: &mut Context<Self>) {
        if self.base != base {
            self.base = base;
            cx.notify();
        }
    }

    pub fn add_mention(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Typed at the end, so the skill's chip stays.
        self.input.update(cx, |input, cx| {
            let text = input.value();
            let spaced = text.chars().next_back().is_none_or(char::is_whitespace);
            let end = text.len();
            input.set_selected_range(end..end, cx);
            input.replace(
                format!("{}@{name} ", if spaced { "" } else { " " }),
                window,
                cx,
            );
        });
        self.mention = None;
        self.dismissed = None;
        self.slash = None;
        cx.notify();
        self.focus(window, cx);
    }

    pub fn focused(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// A skill picked is dropped.
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_value(text.to_string(), window, cx);
            input.set_selected_range(text.len()..text.len(), cx);
        });
        self.mention = None;
        self.dismissed = None;
        self.slash = None;
        self.slash_dismissed = None;
        self.clear_skill();
        self.speech.forget();
        cx.notify();
    }

    /// Adds what comes back after what is there. A skill picked since stays; otherwise `picked`
    /// comes back too.
    pub(super) fn add_back(
        &mut self,
        text: &str,
        files: Vec<AttachedFile>,
        picked: Option<Picked>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = self.picked().or(picked);
        self.set_text(&joined(&self.text(cx), text), window, cx);
        self.add_files(files, cx);
        if let Some(picked) = picked {
            self.restore_pick(picked, window, cx);
        }
    }

    fn clear_skill(&mut self) {
        self.skill = None;
        self.runtime_choice = None;
        self.picked_agent = None;
        self.model_choice = None;
        self.runs_menu = None;
    }

    fn text_changed(&mut self, cx: &mut Context<Self>) {
        self.set_file_error(None, cx);
        self.follow_marks(cx);
        self.forget_trouble(cx);
        let input = self.input.read(cx);
        // Deleting the chip drops the skill; undo bringing the chip back
        // brings the skill back, with who and what was picked for it.
        let chip = input.tokens().first().map(|t| t.token().id().to_string());
        match (&self.skill, chip) {
            (Some(_), None) => {
                self.dropped = self.picked();
                self.clear_skill();
                cx.notify();
            }
            (None, Some(key)) => {
                let picked = match self.dropped.take() {
                    Some(p) if p.skill.key() == key => Some(p),
                    _ => self
                        .skills
                        .iter()
                        .find(|e| e.key() == key)
                        .map(|skill| Picked {
                            skill: skill.clone(),
                            runtime_choice: None,
                            picked_agent: None,
                            model_choice: None,
                        }),
                };
                if let Some(p) = picked {
                    self.skill = Some(p.skill);
                    self.runtime_choice = p.runtime_choice;
                    self.picked_agent = p.picked_agent;
                    self.model_choice = p.model_choice;
                    self.slash = None;
                    cx.notify();
                }
            }
            _ => {}
        }
        let input = self.input.read(cx);
        let text = input.value();
        let found = mention_at(&text, input.cursor()).map(|(at, q)| (at, q.to_string()));
        if self.dismissed.is_some() && found.as_ref().map(|f| f.0) != self.dismissed {
            self.dismissed = None;
        }
        let slash_found = (self.skill.is_none() && found.is_none())
            .then(|| slash_at(&text, input.cursor()).map(|(at, q)| (at, q.to_string())))
            .flatten();
        let mention = match found {
            Some((at, _)) if self.dismissed == Some(at) => None,
            Some((at, query)) => {
                let selected = match &self.mention {
                    Some(m) if m.at == at && m.query == query => m.selected,
                    _ => 0,
                };
                Some(Mention {
                    at,
                    query,
                    selected,
                })
            }
            None => None,
        };
        if mention != self.mention {
            self.mention = mention;
            cx.notify();
        }
        if self.slash_dismissed.is_some()
            && slash_found.as_ref().map(|f| f.0) != self.slash_dismissed
        {
            self.slash_dismissed = None;
        }
        let slash = match slash_found {
            Some((at, _)) if self.slash_dismissed == Some(at) => None,
            Some((at, query)) => {
                let selected = match &self.slash {
                    Some(s) if s.at == at && s.query == query => s.selected,
                    _ => {
                        let sections = menu_rows(&self.skills, &query, &self.recent_skills);
                        first_selected(&self.skills, &flat(&sections), &self.recent_skills)
                    }
                };
                Some(Slash {
                    at,
                    query,
                    selected,
                })
            }
            None => None,
        };
        if slash != self.slash {
            let opened = self.slash.is_none() && slash.is_some();
            self.slash = slash;
            if opened {
                cx.emit(ComposerEvent::SkillsWanted);
            }
            self.scroll_to_selected();
            cx.notify();
        }
    }

    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settle_mark(window, cx) {
            return;
        }
        if let Some(slash) = &self.slash {
            let picked = self.skills_from.and_then(|_| {
                let sections = menu_rows(&self.skills, &slash.query, &self.recent_skills);
                flat(&sections).get(slash.selected).map(|r| r.entry)
            });
            match picked {
                Some(entry) => self.pick_skill(entry, window, cx),
                None => self.close_menu(cx),
            }
            return;
        }
        let picked = self.mention.as_ref().and_then(|m| {
            matching(&self.agents, &m.query)
                .get(m.selected)
                .map(|a| a.name.clone())
        });
        match picked {
            Some(name) => self.insert_mention(&name, window, cx),
            None if self.mention.is_some() => self.close_menu(cx),
            None => self.send(window, cx),
        }
    }

    /// Sends what you wrote and empties the field. With a skill, only once an agent on its runtime can run it.
    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx).trim().to_string();
        if self.busy {
            return;
        }
        if self.reviewing() {
            return self.start_review(cx);
        }
        if self.files.checking > 0 {
            self.files.send_when_checked = true;
            return;
        }
        if self.too_many_files(cx) {
            return;
        }
        let mut outgoing = match self.runs_with(cx) {
            None if text.is_empty() && self.files().is_empty() => return,
            None => Outgoing {
                text,
                skill: None,
                model_override: None,
                skill_key: None,
                picked: None,
                files: vec![],
                spoken: false,
            },
            Some((skill, runs)) => {
                let Some(agent) = runs.agent() else {
                    return;
                };
                let models = self.models_of_runtime(&runs.runtime);
                let default = model_name(&runs.runtime, &agent.model, &models);
                let model_override = self
                    .model_choice
                    .clone()
                    .filter(|m| model_name(&runs.runtime, m, &models) != default);
                Outgoing {
                    text,
                    skill: Some(SkillRef {
                        runtime: runs.runtime.clone(),
                        name: skill.name.clone(),
                        path: skill.path(&runs.runtime).unwrap_or_default().to_string(),
                        agent: Some(agent.id),
                    }),
                    model_override,
                    skill_key: Some(skill.key()),
                    picked: self.picked().map(Box::new),
                    files: vec![],
                    spoken: false,
                }
            }
        };
        outgoing.files = self.take_files();
        cx.emit(ComposerEvent::Send(outgoing));
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.mention = None;
        self.dismissed = None;
        self.slash = None;
        self.slash_dismissed = None;
        self.clear_skill();
        self.speech.forget();
        cx.notify();
    }

    fn models_of_runtime(&self, runtime: &Runtime) -> Vec<ModelInfo> {
        self.models
            .iter()
            .find(|(r, _)| r == runtime)
            .map(|(_, m)| m.clone())
            .unwrap_or_default()
    }

    pub(super) fn pick_skill(&mut self, entry: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slash) = self.slash.take() else {
            return;
        };
        let Some(skill) = self.skills.get(entry).cloned() else {
            return;
        };
        let end = self.input.read(cx).cursor();
        self.clear_skill();
        if self.insert_chip(&skill, slash.at..end, window, cx) {
            self.skill = Some(skill);
        }
        cx.notify();
    }

    /// Returns whether it went in.
    fn insert_chip(
        &mut self,
        skill: &SkillEntry,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.input.update(cx, |input, cx| {
            let chip = format!("/{}", skill.name);
            let token = InlineToken::new(skill.key(), chip.clone());
            let start = range.start;
            if input
                .replace_range_with_token(range, token, window, cx)
                .is_err()
            {
                return false;
            }
            let after = start + chip.len();
            input.set_selected_range(after..after, cx);
            if !input.value()[after..].starts_with(' ') {
                input.replace(" ", window, cx);
            } else {
                input.set_selected_range(after + 1..after + 1, cx);
            }
            input.focus(window, cx);
            true
        })
    }

    /// Puts back a skill picked for a message that failed to send.
    pub fn restore_pick(&mut self, picked: Picked, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_skill();
        if !self.insert_chip(&picked.skill, 0..0, window, cx) {
            return;
        }
        self.skill = Some(picked.skill);
        self.runtime_choice = picked.runtime_choice;
        self.picked_agent = picked.picked_agent;
        self.model_choice = picked.model_choice;
        cx.notify();
    }

    pub(super) fn choose_runtime(&mut self, runtime: Runtime, cx: &mut Context<Self>) {
        if self.runtime_choice.as_ref() != Some(&runtime) {
            self.runtime_choice = Some(runtime);
            self.picked_agent = None;
            self.model_choice = None;
            self.runs_menu = None;
            cx.notify();
        }
    }

    pub(super) fn pick_agent(&mut self, name: String, cx: &mut Context<Self>) {
        self.picked_agent = Some(name);
        self.runs_menu = None;
        cx.notify();
    }

    pub(super) fn pick_model(&mut self, model: String, cx: &mut Context<Self>) {
        self.model_choice = Some(model);
        self.runs_menu = None;
        cx.notify();
    }

    pub(super) fn toggle_runs_menu(&mut self, menu: RunsMenu, cx: &mut Context<Self>) {
        self.runs_menu = if self.runs_menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
        cx.notify();
    }

    pub(super) fn close_runs_menu(&mut self, cx: &mut Context<Self>) {
        if self.runs_menu.take().is_some() {
            cx.notify();
        }
    }

    fn scroll_to_selected(&self) {
        let Some(slash) = &self.slash else {
            return;
        };
        let sections = menu_rows(&self.skills, &slash.query, &self.recent_skills);
        let mut item = 0;
        let mut row = 0;
        for (_, rows) in &sections {
            item += 1;
            if slash.selected < row + rows.len() {
                item += slash.selected - row;
                self.slash_scroll.scroll_to_item(item);
                return;
            }
            row += rows.len();
            item += rows.len();
        }
    }

    pub(super) fn insert_mention(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mention) = self.mention.take() else {
            return;
        };
        self.input.update(cx, |input, cx| {
            let end = input.cursor();
            input.set_selected_range(mention.at..end, cx);
            input.replace(format!("@{name} "), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Whether this is a new thread set to review a pull request.
    pub(super) fn reviewing(&self) -> bool {
        self.kind == ThreadKind::Review
            && matches!(self.mode, ComposerMode::NewThread | ComposerMode::Empty)
    }

    /// Switches a new thread between a task and a review. A review's
    /// message starts out naming the agent who reviews.
    pub fn set_kind(&mut self, kind: ThreadKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        if kind == ThreadKind::Review && self.text(cx).trim().is_empty() {
            let text = match &self.review_agent {
                Some(agent) => format!("@{agent} review this PR"),
                None => String::new(),
            };
            self.set_text(&text, window, cx);
            let field = self.pr_field.clone();
            field.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// The agent a review's first message names.
    pub fn set_review_agent(&mut self, agent: Option<String>) {
        self.review_agent = agent;
    }

    /// The pull request field changed: ask about it once typing stops.
    fn pr_changed(&mut self, cx: &mut Context<Self>) {
        let named = self.pr_field.read(cx).value().trim().to_string();
        self.start_when_found = false;
        if named.is_empty() {
            self.lookup = Lookup::Empty;
            self.lookup_wait = None;
        } else {
            self.lookup = Lookup::Looking(named.clone());
            self.lookup_wait = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LOOKUP_DELAY).await;
                this.update(cx, |_, cx| cx.emit(ComposerEvent::LookUpPr(named)))
                    .ok();
            }));
        }
        cx.notify();
    }

    /// What crewd said of `named`, unless the field holds something else
    /// by now.
    pub fn set_lookup(
        &mut self,
        named: &str,
        found: Result<PrLookup, String>,
        cx: &mut Context<Self>,
    ) {
        if self.pr_field.read(cx).value().trim() != named {
            return;
        }
        self.lookup = match found {
            Ok(found) => Lookup::Found(Box::new(found)),
            Err(why) => Lookup::Refused(why),
        };
        if std::mem::take(&mut self.start_when_found) {
            self.start_review(cx);
        }
        cx.notify();
    }

    /// Whether Start would start now.
    pub fn can_start(&self, cx: &App) -> bool {
        if self.busy {
            return false;
        }
        if self.reviewing() {
            return matches!(self.lookup, Lookup::Found(_));
        }
        !self.text(cx).trim().is_empty() || self.skill.is_some() || !self.files().is_empty()
    }

    fn start_review(&mut self, cx: &mut Context<Self>) {
        if !self.reviewing() || self.busy {
            return;
        }
        if !self.files().is_empty() || self.files.checking > 0 {
            let why = "A review can't take files. Remove them first.";
            return self.set_file_error(Some(why.into()), cx);
        }
        // Still looking it up: it starts as soon as it is found.
        if matches!(self.lookup, Lookup::Looking(_)) {
            self.start_when_found = true;
            cx.notify();
            return;
        }
        if !self.can_start(cx) {
            return;
        }
        let pr = self.pr_field.read(cx).value().trim().to_string();
        let message = self.text(cx).trim().to_string();
        cx.emit(ComposerEvent::StartReview { pr, message });
    }

    /// Back to a task, the pull request field emptied. The message is
    /// left as it is.
    pub fn forget_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == ThreadKind::Task && self.lookup == Lookup::Empty {
            return;
        }
        self.kind = ThreadKind::Task;
        self.lookup = Lookup::Empty;
        self.lookup_wait = None;
        self.pr_field
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Empties the review part, back to a task, once a review started.
    pub fn reset_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.kind = ThreadKind::Task;
        self.lookup = Lookup::Empty;
        self.lookup_wait = None;
        self.start_when_found = false;
        self.pr_field
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.set_text("", window, cx);
        cx.notify();
    }

    /// "Task | Review PR".
    fn render_kind_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let kinds: Vec<AnyElement> = [
            (ThreadKind::Task, "task", "Task"),
            (ThreadKind::Review, "review", "Review PR"),
        ]
        .into_iter()
        .map(|(kind, key, label)| {
            super::settings::segment(format!("new-thread-kind-{key}"), label, self.kind == kind)
                .flex_none()
                .h(scale::row(22.))
                .text_size(scale::text(12.))
                .on_click(cx.listener(move |this, _, window, cx| this.set_kind(kind, window, cx)))
                .test_support()
                .into_any_element()
        })
        .collect();
        super::settings::segmented(kinds).into_any_element()
    }

    /// The pull request field and what is known of what it names.
    fn render_review_field(&self) -> AnyElement {
        let (text, token) = match &self.lookup {
            Lookup::Empty => (None, "text-tertiary"),
            Lookup::Looking(named) => (Some(format!("Looking up {named}…")), "text-tertiary"),
            Lookup::Found(pr) => (Some(lookup_line(pr)), "text-secondary"),
            Lookup::Refused(why) if why.starts_with("GitLab") => (Some(why.clone()), "warning"),
            Lookup::Refused(why) => (Some(why.clone()), "danger"),
        };
        div()
            .flex()
            .flex_col()
            .gap(scale::row(6.))
            .px(ui_px(12.))
            .pt(scale::row(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child("Pull request"),
                    )
                    .child(
                        div()
                            .id("review-pr-field")
                            .flex_1()
                            .min_w_0()
                            .child(
                                Input::new(&self.pr_field)
                                    .aria_label("Pull request")
                                    .h(scale::row(28.))
                                    .text_size(scale::text(13.)),
                            )
                            .test_support(),
                    ),
            )
            .children(text.map(|text| {
                let looking = matches!(self.lookup, Lookup::Looking(_));
                div()
                    .id("review-pr-card")
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .px(ui_px(10.))
                    .py(scale::row(6.))
                    .rounded(ui_px(6.))
                    .border_1()
                    .border_color(color("border-100"))
                    .text_size(scale::text(12.))
                    .text_color(color(token))
                    .aria_label(text.clone())
                    .when(looking, |card| {
                        card.child(super::common::spinner(
                            "review-pr-spinner",
                            12.,
                            "text-tertiary",
                        ))
                    })
                    .child(div().min_w_0().child(text))
                    .test_support()
            }))
            .into_any_element()
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.mode == ComposerMode::NewThread {
            self.kind = ThreadKind::Task;
            self.lookup = Lookup::Empty;
            self.lookup_wait = None;
            cx.emit(ComposerEvent::Cancel);
        } else {
            cx.propagate();
        }
    }

    fn edit_last_queued(&mut self, cx: &mut Context<Self>) {
        if self.mode == ComposerMode::Reply
            && self.skill.is_none()
            && self.text(cx).is_empty()
            && self.files().is_empty()
        {
            cx.emit(ComposerEvent::EditLastQueued);
        } else {
            cx.propagate();
        }
    }

    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(mention) = self.mention.take() {
            self.dismissed = Some(mention.at);
            cx.notify();
        }
        if let Some(slash) = self.slash.take() {
            self.slash_dismissed = Some(slash.at);
            cx.notify();
        }
    }

    fn move_selection(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.move_in_mark_menu(cx) {
            return;
        }
        if let Some(slash) = &mut self.slash {
            let n = flat(&menu_rows(&self.skills, &slash.query, &self.recent_skills)).len();
            if n > 0 {
                slash.selected = (slash.selected as isize + by).rem_euclid(n as isize) as usize;
                self.scroll_to_selected();
                cx.notify();
            }
            return;
        }
        let Some(mention) = &mut self.mention else {
            return;
        };
        let n = matching(&self.agents, &mention.query).len();
        if n == 0 {
            return;
        }
        mention.selected = (mention.selected as isize + by).rem_euclid(n as isize) as usize;
        cx.notify();
    }

    fn start_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            let text = input.value();
            let cursor = input.cursor();
            let spaced = text[..cursor]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace);
            input.replace(if spaced { "@" } else { " @" }, window, cx);
            input.focus(window, cx);
        });
        self.text_changed(cx);
    }

    /// With a skill already picked, it only puts the cursor in the text.
    fn start_slash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.skill.is_some() {
            self.focus(window, cx);
            return;
        }
        self.input.update(cx, |input, cx| {
            let text = input.value();
            let cursor = input.cursor();
            let spaced = text[..cursor]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace);
            input.replace(if spaced { "/" } else { " /" }, window, cx);
            input.focus(window, cx);
        });
        self.text_changed(cx);
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dropping = self.files.dropping && cx.has_active_drag();
        self.sync_placeholder(dropping, window, cx);
        let menu = match (&self.mention, &self.slash) {
            (Some(m), _) => Some(
                self.render_mention_menu(&m.query, m.selected, cx)
                    .into_any_element(),
            ),
            (None, Some(s)) if self.skills_from.is_some() => Some(
                self.render_slash_menu(&s.query, s.selected, cx)
                    .into_any_element(),
            ),
            _ => None,
        };
        let speaking = self.speaking();
        let context = match (&menu, self.mode) {
            _ if speaking => DICTATING_CONTEXT,
            _ if self.mark_menu_open() => MENU_CONTEXT,
            (Some(_), _) => MENU_CONTEXT,
            (None, ComposerMode::NewThread) => NEW_THREAD_CONTEXT,
            (None, _) => COMPOSER_CONTEXT,
        };
        let reply = matches!(self.mode, ComposerMode::Reply | ComposerMode::FromReply);
        let new_thread = self.mode == ComposerMode::NewThread;
        let empty = self.mode == ComposerMode::Empty;
        let review_field = self.reviewing().then(|| self.render_review_field());
        let empty_switch = empty.then(|| {
            div()
                .flex()
                .px(ui_px(12.))
                .pt(scale::row(10.))
                .child(self.render_kind_switch(cx))
        });
        // A skill adds its chip, the note when the mention is on the
        // other runtime, and the "Runs with" row: in place of a reply's
        // footer, above a new thread's.
        let mut chip_runtime = None;
        let mut note = None;
        let mut runs_row = None;
        if let Some((skill, runs)) = self.runs_with(cx) {
            chip_runtime = Some(runs.runtime.clone());
            if let Target::WrongRuntime { mentioned, .. } = runs.target {
                note = Some(self.render_runtime_note(wrong_runtime_note(
                    mentioned,
                    &skill.name,
                    &runs.runtime,
                )));
            }
            let skill = skill.clone();
            let runs = runs.clone();
            runs_row = Some(
                self.render_runs_with(&skill, &runs, reply, cx)
                    .into_any_element(),
            );
        }
        let files = self.render_files(cx);
        // The "Runs with" row stands in for the footer that has the hint.
        let file_error = (reply && runs_row.is_some())
            .then(|| self.render_file_error())
            .flatten()
            .map(|error| div().flex().px(ui_px(8.)).pb(scale::row(8.)).child(error));
        let footer = match self.mode {
            _ if speaking => Some(self.render_speaking_footer(cx)),
            _ if reply && runs_row.is_some() => None,
            ComposerMode::Reply | ComposerMode::FromReply => {
                Some(self.render_reply_footer(cx).into_any_element())
            }
            ComposerMode::NewThread => Some(self.render_new_thread_footer(cx).into_any_element()),
            ComposerMode::Empty => Some(self.render_empty_footer(cx).into_any_element()),
        };
        let listening = self.render_listening(cx);
        let bare = listening.is_some() && self.input.read(cx).value().is_empty();
        div()
            .id("composer")
            .relative()
            .when(speaking, |c| c.track_focus(self.speech_focus()))
            .flex()
            .flex_col()
            .border_1()
            .border_color(color(if new_thread || dropping || speaking {
                "accent-blue"
            } else {
                "border-200"
            }))
            .rounded(ui_px(8.))
            .bg(color(if dropping { "info-subtle" } else { "bg-100" }))
            .on_drag_move(
                cx.listener(|this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let over = e.bounds.contains(&e.event.position);
                    if this.files.dropping != over {
                        this.files.dropping = over;
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.attach(
                    paths.paths().iter().cloned().map(Incoming::Path).collect(),
                    cx,
                );
            }))
            .key_context(context)
            .on_action(cx.listener(|this, _: &MentionUp, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &MentionDown, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &MentionClose, _, cx| {
                if !this.keep_word(cx) {
                    this.close_menu(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelDictation, _, cx| this.cancel_dictation(cx)))
            .on_action(cx.listener(|this, _: &CancelNewThread, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &StartThread, window, cx| this.send(window, cx)))
            .on_action(cx.listener(|this, _: &EditLastQueued, _, cx| this.edit_last_queued(cx)))
            .child({
                let top = self.top.clone();
                canvas(
                    move |bounds, _, _| top.set(Some(bounds.origin.y.as_f32())),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full()
            })
            .when(new_thread, |c| c.child(self.render_with(cx)))
            .children(empty_switch)
            .children(review_field)
            .children(files)
            .when(!bare, |c| {
                c.child(
                    div()
                        .id("composer-input")
                        .relative()
                        .map(|area| match self.mode {
                            ComposerMode::Reply | ComposerMode::FromReply => {
                                area.px(ui_px(4.)).pt(scale::row(4.))
                            }
                            ComposerMode::NewThread => area.px(ui_px(8.)).pt(scale::row(6.)),
                            ComposerMode::Empty => area
                                .px(ui_px(12.))
                                .pt(scale::row(10.))
                                .text_size(scale::text(15.)),
                        })
                        .child({
                            let runtime = chip_runtime.unwrap_or(Runtime::ClaudeCode);
                            let this = cx.weak_entity();
                            Textarea::new(&self.input)
                                .appearance(false)
                                .on_paste(move |item, _, cx| {
                                    this.update(cx, |this, cx| this.paste(item, cx))
                                        .unwrap_or(false)
                                })
                                .token(move |token, _, _| {
                                    skill_chip(
                                        "composer-skill",
                                        &runtime,
                                        token.token().text().trim_start_matches('/'),
                                    )
                                    .h(token.line_height())
                                    .test_support()
                                })
                        })
                        .children(self.render_marks(cx))
                        .children(
                            self.render_mark_menu(cx)
                                .map(|menu| deferred(menu).with_priority(1)),
                        )
                        .test_support(),
                )
            })
            .children(listening)
            .children(self.render_voice_trouble(cx))
            .children(note)
            .children(runs_row.filter(|_| !speaking))
            .children(file_error)
            .children(footer)
            .children(menu.map(|menu| deferred(menu).with_priority(1)))
            .test_support()
    }
}

impl Composer {
    fn render_at(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("composer-at")
            .ghost()
            .small()
            .w(ui_px(FOOTER_BUTTON))
            .label("@")
            .tooltip("Mention an agent")
            .on_click(cx.listener(|this, _, window, cx| {
                this.start_mention(window, cx);
            }))
    }

    pub(super) fn render_at_slash(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.slash_menu_shown();
        div()
            .flex()
            .flex_none()
            .child(self.render_at(cx))
            .child(
                Button::new("composer-slash")
                    .ghost()
                    .small()
                    .w(ui_px(FOOTER_BUTTON))
                    .label("/")
                    .when(open, |b| {
                        b.bg(color("surface-300")).text_color(color("text-primary"))
                    })
                    .tooltip("Insert a skill")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.start_slash(window, cx);
                    })),
            )
            // A review takes no files.
            .when(!self.reviewing(), |row| {
                row.child(
                    Button::new("composer-attach")
                        .ghost()
                        .small()
                        .w(ui_px(FOOTER_BUTTON))
                        .icon(Icon::default().data(PAPERCLIP).size(ui_px(14.)))
                        .tooltip("Attach files")
                        .on_click(cx.listener(|this, _, window, cx| this.pick_files(window, cx))),
                )
                .children(self.render_mic(cx))
            })
    }

    fn render_reply_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .px(ui_px(8.))
            .pb(scale::row(8.))
            .child(self.render_at_slash(cx))
            .child(self.render_file_error().unwrap_or_else(|| {
                div()
                    .id("composer-hint")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .when_some(
                        self.goes_to(cx).or_else(|| self.hint.clone()),
                        |hint, text| hint.aria_label(text.clone()).child(text),
                    )
                    .test_support()
                    .into_any_element()
            }))
            .child(
                Button::new("composer-send")
                    .primary()
                    .small()
                    .label("Send ↵")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
            )
    }

    /// "Task | Review PR · With" and the agents the text mentions.
    fn render_with(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.text(cx);
        let agents = mentioned(&self.agents, &text);
        let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
        let label = format!("With {}", names.join(", ")).trim_end().to_string();
        let quiet = |text: &'static str| {
            div()
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .child(text)
        };
        div()
            .id("new-thread-with")
            .flex()
            .flex_wrap()
            .items_center()
            .gap(ui_px(8.))
            .px(ui_px(12.))
            .pt(scale::row(10.))
            .min_h(scale::row(36.))
            .aria_label(label)
            .child(self.render_kind_switch(cx))
            .child(div().text_color(color("border-200")).child("·"))
            .child(quiet("With"))
            .children(agents.into_iter().map(|agent| {
                div()
                    .id(SharedString::from(format!(
                        "new-thread-agent-{}",
                        agent.name
                    )))
                    .flex()
                    .items_center()
                    .gap(ui_px(6.))
                    .h(scale::row(26.))
                    .px(ui_px(6.))
                    .border_1()
                    .border_color(color("border-200"))
                    .rounded(ui_px(6.))
                    .bg(color("surface-100"))
                    .text_size(scale::text(12.))
                    .aria_label(agent.name.clone())
                    .child(monogram(&agent.name, 18.).rounded(ui_px(4.)))
                    .child(agent.name.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(4.))
                            .font_family(code_family())
                            .text_size(scale::mono(11.))
                            .text_color(color("text-secondary"))
                            .child(provider_icon(&agent.runtime, 12.))
                            .child(model_short(&agent.chip).to_string()),
                    )
                    .test_support()
            }))
            .test_support()
    }

    /// The branch line, Cancel and Start thread.
    fn render_new_thread_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.reviewing() {
            return self
                .render_review_footer("new-thread-start", cx)
                .into_any_element();
        }
        let mut text = self.text(cx);
        if text.trim().is_empty()
            && let Some(file) = self.files().first()
        {
            text = file.name.clone();
        }
        let branch = branch_preview(&text);
        let line = format!(
            "Starts in a new worktree on branch {branch} off {}",
            self.base
        );
        let mono = |text: String| {
            div()
                .font_family(code_family())
                .text_size(scale::mono(12.))
                .text_color(color("text-secondary"))
                .child(text)
        };
        div()
            .flex()
            .items_center()
            .gap(ui_px(4.))
            .px(ui_px(8.))
            .pt(scale::row(6.))
            .pb(scale::row(8.))
            .border_t_1()
            .border_color(color("border-100"))
            .child(self.render_at_slash(cx))
            .child(self.render_file_error().unwrap_or_else(|| {
                div()
                    .id("new-thread-branch")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(ui_px(4.))
                    .ml(ui_px(6.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(line)
                    .child("Starts in a new worktree on branch")
                    .child(mono(branch))
                    .child("off")
                    .child(mono(self.base.clone()))
                    .test_support()
                    .into_any_element()
            }))
            .child(
                Button::new("new-thread-cancel")
                    .ghost()
                    .small()
                    .label("Cancel")
                    .child(keys("esc"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::Cancel))),
            )
            .child(
                Button::new("new-thread-start")
                    .primary()
                    .small()
                    .label("Start thread")
                    .child(keys("↵"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
            )
            .into_any_element()
    }

    /// Where the first thread starts, and Start thread.
    /// A review's footer: what starting does, Cancel, and Start review
    /// as `id`.
    fn render_review_footer(&self, id: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let what = match &self.lookup {
            Lookup::Found(pr) => format!("#{}", pr.number),
            _ => "the pull request".to_string(),
        };
        let line = format!(
            "Checks out {what} read-only in a new worktree. Nothing is posted to GitHub without you."
        );
        let can = self.can_start(cx);
        // Waiting for the lookup to start, or starting: it says so.
        let starting = self.busy || self.start_when_found;
        div()
            .flex()
            .items_center()
            .gap(ui_px(4.))
            .px(ui_px(8.))
            .pt(scale::row(6.))
            .pb(scale::row(8.))
            .border_t_1()
            .border_color(color("border-100"))
            .child(self.render_at_slash(cx))
            .child(self.render_file_error().unwrap_or_else(|| {
                div()
                    .id("new-review-line")
                    .flex_1()
                    .min_w_0()
                    .ml(ui_px(6.))
                    .truncate()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(line.clone())
                    .child(line)
                    .test_support()
                    .into_any_element()
            }))
            .when(self.mode == ComposerMode::NewThread, |row| {
                row.child(
                    Button::new("new-thread-cancel")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .child(keys("esc"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reset_review(window, cx);
                            cx.emit(ComposerEvent::Cancel);
                        })),
                )
            })
            .child(
                Button::new(id)
                    .primary()
                    .small()
                    .label(if starting {
                        "Starting review…"
                    } else {
                        "Start review"
                    })
                    .loading(starting)
                    .when(!starting, |b| b.child(keys("↵")))
                    .disabled(!can && !starting)
                    .on_click(cx.listener(|this, _, _, cx| this.start_review(cx))),
            )
    }

    fn render_empty_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.reviewing() {
            return self
                .render_review_footer("empty-start", cx)
                .into_any_element();
        }
        let line = format!("Starts in a new worktree off {}", self.base);
        div()
            .flex()
            .items_center()
            .gap(ui_px(4.))
            .pl(ui_px(10.))
            .pr(ui_px(8.))
            .pt(scale::row(6.))
            .pb(scale::row(8.))
            .child(self.render_at_slash(cx))
            .child(self.render_file_error().unwrap_or_else(|| {
                div()
                    .id("empty-composer-base")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(ui_px(4.))
                    .ml(ui_px(4.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(line)
                    .child("Starts in a new worktree off")
                    .child(
                        div()
                            .font_family(code_family())
                            .text_size(scale::mono(12.))
                            .child(self.base.clone()),
                    )
                    .test_support()
                    .into_any_element()
            }))
            .child(
                Button::new("empty-start")
                    .primary()
                    .small()
                    .label("Start thread")
                    .child(keys("↵"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
            )
            .into_any_element()
    }
}

fn keys(text: &'static str) -> impl IntoElement {
    div()
        .font_family(code_family())
        .text_size(scale::mono(11.))
        .opacity(0.6)
        .child(text)
}

/// A found pull request in a line: `#7 Fix the login · by nick · open ·
/// nick/fix-sync → main · 1 file +3 −1 · checks 3 passed`.
pub fn lookup_line(pr: &PrLookup) -> String {
    let state = if pr.draft { "draft" } else { pr.state.as_str() };
    let files = if pr.changed_files == 1 {
        "file"
    } else {
        "files"
    };
    let mut line = format!(
        "#{} {} · by {} · {state} · {} → {} · {} {files} +{} −{}",
        pr.number,
        pr.title,
        pr.author,
        pr.head_ref,
        pr.base,
        pr.changed_files,
        pr.additions,
        pr.deletions
    );
    if !pr.checks.is_empty() {
        line.push_str(&format!(" · checks {}", pr.checks));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::{body_of, branch_preview, mentioned, model_short};
    use crate::model::ThreadStatus;
    use crate::ui::mention_menu::MentionAgent;
    use crew_core::agent::Runtime;

    fn agent(name: &str) -> MentionAgent {
        MentionAgent {
            id: crew_core::ids::AgentId::new(),
            name: name.into(),
            role: String::new(),
            chip: "claude · opus".into(),
            model: "opus".into(),
            runtime: Runtime::ClaudeCode,
            status: ThreadStatus::Idle,
        }
    }

    #[test]
    fn the_branch_preview_follows_the_first_line() {
        assert_eq!(
            branch_preview("@Forge add a --retry-jitter flag\nmore"),
            "crew/forge-add-a-retry-jitter-flag"
        );
        assert_eq!(branch_preview("\n  Fix the LOGIN!  "), "crew/fix-the-login");
        assert_eq!(branch_preview(""), "crew/untitled");
    }

    #[test]
    fn the_with_row_names_known_mentions_once() {
        let agents = [agent("Forge"), agent("Sentinel")];
        let names = |text: &str| -> Vec<String> {
            mentioned(&agents, text)
                .iter()
                .map(|a| a.name.clone())
                .collect()
        };
        assert_eq!(
            names("@sentinel look, then @Forge, @Forge, @Nobody"),
            ["Sentinel", "Forge"]
        );
        assert!(names("no one").is_empty());
        assert_eq!(model_short("claude · opus"), "opus");
        assert_eq!(model_short("opus"), "opus");
    }

    #[test]
    fn the_body_leaves_the_skill_chip_out() {
        assert_eq!(
            body_of("/unslop the README", std::slice::from_ref(&(0..7))),
            "the README"
        );
        assert_eq!(body_of("/unslop ", std::slice::from_ref(&(0..7))), "");
        assert_eq!(
            body_of("fix /lint now", std::slice::from_ref(&(4..9))),
            "fix now"
        );
        assert_eq!(body_of("plain", &[]), "plain");
    }
}
