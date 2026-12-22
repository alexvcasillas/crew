//! Board 3's right column: an agent's full instructions, its cost and the add form.

use crew_core::agent::{PermissionMode, Runtime};
use crew_core::ids::AgentId;
use crew_library::{IndexEntry, Kind, SuggestedRuntime, format_tokens};
use crew_proto::{LIBRARY_NAME_TAKEN, Request, RuntimeInfo};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::browser::tile;
use super::{Load, cli_ready, decode};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::common::spinner;
use crate::ui::first_launch::permission_of;
use crate::ui::settings::agents::{
    MODELS, Picker, auto_allowed, check_name, default_model, models_of,
};
use crate::ui::settings::{help, segment, segmented};
use crate::ui::workspace::Workspace;

pub const SHOWN_LINES: usize = 24;
pub const NAME_TAKEN: &str = "That name is taken. Pick another.";
pub const NOTE: &str = "Suggestions come from the library. You can change all three now or later in Settings › Agents.";
pub(super) const ORDER: [Runtime; 4] = [
    Runtime::ClaudeCode,
    Runtime::Codex,
    Runtime::Grok,
    Runtime::Gemini,
];
pub const CAN_DO: [(PermissionMode, &str, &str); 3] = [
    (PermissionMode::ReadOnly, "read", "Read only"),
    (PermissionMode::EditFiles, "edit", "Edit files"),
    (PermissionMode::Auto, "auto", "Auto"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub name: String,
    pub runtime: Runtime,
    pub model: String,
    pub permission: PermissionMode,
    pub notes: Vec<String>,
    /// The library's name is taken, so `name` is a proposal.
    pub taken: bool,
    /// An installed CLI can run it.
    pub runnable: bool,
}

pub const CHECKING: &str = "Checking which CLIs are installed…";
pub const NO_CLI: &str = "Install Claude Code, Codex, Grok or Gemini first, so the agent can run.";

pub fn suggested_runtime(s: SuggestedRuntime) -> Runtime {
    match s {
        SuggestedRuntime::ClaudeCode => Runtime::ClaudeCode,
        SuggestedRuntime::Codex => Runtime::Codex,
    }
}

fn offers(runtime: &Runtime, runtimes: &[RuntimeInfo], model: &str) -> bool {
    let listed = models_of(runtimes, runtime).iter().any(|m| m.id == model);
    match runtime {
        Runtime::ClaudeCode => {
            listed || MODELS.iter().any(|(id, _)| *id == model) || model == "fable"
        }
        _ => listed,
    }
}

fn model_label(runtime: &Runtime, runtimes: &[RuntimeInfo], model: &str) -> String {
    MODELS
        .iter()
        .find(|(id, _)| *id == model)
        .map(|(_, l)| l.to_string())
        .or_else(|| {
            models_of(runtimes, runtime)
                .iter()
                .find(|m| m.id == model)
                .map(|m| m.label.clone())
        })
        .unwrap_or_else(|| {
            if model.is_empty() {
                format!("{}'s default", runtime.label())
            } else {
                model.to_string()
            }
        })
}

pub fn free_name(name: &str, taken: &[String]) -> String {
    let is_taken = |n: &str| taken.iter().any(|t| t.trim().eq_ignore_ascii_case(n));
    if !is_taken(name) {
        return name.to_string();
    }
    (2..)
        .map(|i| format!("{name}-{i}"))
        .find(|n| !is_taken(n))
        .unwrap_or_default()
}

/// Why `runtime` can't take an agent now.
pub fn not_ready(runtime: &Runtime, runtimes: &[RuntimeInfo]) -> String {
    let info = runtimes.iter().find(|r| r.runtime == *runtime);
    match info {
        Some(r) if r.installed && r.signed_in == Some(false) => format!(
            "{} is signed out. Sign in or pick another CLI.",
            runtime.label()
        ),
        _ => format!(
            "{} isn't installed anymore. Install it or pick another CLI.",
            runtime.label()
        ),
    }
}

/// The item's suggestions, kept where the installed CLIs allow, with a note for each change.
pub fn choice_for(entry: &IndexEntry, runtimes: &[RuntimeInfo], taken: &[String]) -> Choice {
    let mut notes = Vec::new();
    let wanted = entry.runtime.map_or(Runtime::ClaudeCode, suggested_runtime);
    let runtime = if runtimes.is_empty() {
        notes.push(CHECKING.into());
        wanted.clone()
    } else if cli_ready(&wanted, runtimes) {
        wanted.clone()
    } else {
        match ORDER.iter().find(|r| cli_ready(r, runtimes)) {
            Some(other) => {
                notes.push(format!(
                    "{} isn't installed, so it runs on {}.",
                    wanted.label(),
                    other.label()
                ));
                other.clone()
            }
            None => {
                notes.push(NO_CLI.into());
                wanted.clone()
            }
        }
    };
    let runnable = cli_ready(&runtime, runtimes);
    let model = match entry.model.as_deref() {
        Some(m) if offers(&runtime, runtimes, m) => m.to_string(),
        Some(m) => {
            let fallback = default_model(&runtime, runtimes);
            notes.push(format!(
                "{m} isn't offered by {}, so it uses {}.",
                runtime.label(),
                model_label(&runtime, runtimes, &fallback)
            ));
            fallback
        }
        None => default_model(&runtime, runtimes),
    };
    let mut permission = entry
        .permission
        .map_or(PermissionMode::EditFiles, permission_of);
    if permission == PermissionMode::Auto && !auto_allowed(&runtime, &model) {
        notes.push(format!(
            "Auto isn't available with {}, so it can edit files.",
            model_label(&runtime, runtimes, &model)
        ));
        permission = PermissionMode::EditFiles;
    }
    let wanted = crew_core::mention::mention_name(&entry.name);
    let name = free_name(&wanted, taken);
    Choice {
        taken: name != wanted,
        name,
        runtime,
        model,
        permission,
        notes,
        runnable,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AddState {
    Idle,
    Adding,
    Added(AgentId),
    Failed(String),
}

pub struct AddForm {
    pub slug: String,
    pub choice: Choice,
    /// Made before crewd said which CLIs are installed, so it's made again once it does.
    pub checking: bool,
    pub name: Entity<InputState>,
    pub state: AddState,
    pub read_all: bool,
}

/// "Adds about 1.6k tokens to every run".
pub fn cost_line(tokens: u32) -> String {
    format!("Adds about {} tokens to every run", format_tokens(tokens))
}

pub fn source_line(based_on: Option<&str>) -> String {
    match based_on {
        Some(url) if url.contains("agency-agents") => "Based on agency-agents (MIT)".into(),
        Some(url) => format!("Based on {url}"),
        None => "Crew library".into(),
    }
}

/// The instructions of an agent file, without its front matter.
pub fn instructions_of(slug: &str, text: &str) -> String {
    crew_library::parse_agent_text(slug, text)
        .map(|a| a.instructions)
        .unwrap_or_else(|_| text.to_string())
}

impl Workspace {
    fn taken_names(&self) -> Vec<String> {
        self.state()
            .agents()
            .iter()
            .map(|a| a.spec.name.clone())
            .collect()
    }

    /// The add form for the selected agent, made once per agent.
    pub(crate) fn ensure_add_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken = self.taken_names();
        let runtimes = self.runtimes.clone();
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        let Some(entry) = lib
            .selected_entry()
            .filter(|e| e.kind == Kind::Agent)
            .cloned()
        else {
            return;
        };
        if lib.add.as_ref().is_some_and(|f| f.slug == entry.slug) {
            return;
        }
        let choice = choice_for(&entry, &runtimes, &taken);
        let start = choice.name.clone();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(start));
        lib.add = Some(AddForm {
            slug: entry.slug.clone(),
            choice,
            checking: runtimes.is_empty(),
            name,
            state: AddState::Idle,
            read_all: false,
        });
    }

    /// Forms made before crewd said which CLIs are installed pick their CLI again now.
    pub(crate) fn library_runtimes_changed(&mut self, cx: &mut Context<Self>) {
        if self.runtimes.is_empty() {
            return;
        }
        let taken = self.taken_names();
        let runtimes = self.runtimes.clone();
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        let entry = lib.selected_entry().cloned();
        if let (Some(form), Some(entry)) = (lib.add.as_mut(), entry.as_ref())
            && form.checking
            && form.slug == entry.slug
        {
            form.choice = choice_for(entry, &runtimes, &taken);
            form.checking = false;
        }
        if let Some(form) = lib.skill.as_mut().filter(|f| f.checking) {
            form.target = super::skill::default_target(&runtimes);
            form.checking = false;
        }
        cx.notify();
    }

    fn add_form_mut(&mut self) -> Option<&mut AddForm> {
        self.library.as_mut()?.add.as_mut()
    }

    pub(crate) fn library_set_runtime(&mut self, runtime: Runtime, cx: &mut Context<Self>) {
        if !cli_ready(&runtime, &self.runtimes) {
            return;
        }
        let model = default_model(&runtime, &self.runtimes);
        if let Some(form) = self.add_form_mut() {
            form.choice.runtime = runtime;
            form.choice.model = model;
            if form.choice.permission == PermissionMode::Auto
                && !auto_allowed(&form.choice.runtime, &form.choice.model)
            {
                form.choice.permission = PermissionMode::EditFiles;
            }
            cx.notify();
        }
    }

    pub(crate) fn library_set_model(&mut self, model: String, cx: &mut Context<Self>) {
        if let Some(form) = self.add_form_mut() {
            form.choice.model = model;
            if form.choice.permission == PermissionMode::Auto
                && !auto_allowed(&form.choice.runtime, &form.choice.model)
            {
                form.choice.permission = PermissionMode::EditFiles;
            }
            cx.notify();
        }
    }

    fn library_set_permission(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        if let Some(form) = self.add_form_mut() {
            form.choice.permission = mode;
            cx.notify();
        }
    }

    pub(crate) fn add_library_agent(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.library.as_ref() else {
            return;
        };
        let (Some(form), Some(entry)) = (lib.add.as_ref(), lib.selected_entry()) else {
            return;
        };
        if form.slug != entry.slug
            || matches!(form.state, AddState::Adding | AddState::Added(_))
            || !cli_ready(&form.choice.runtime, &self.runtimes)
        {
            return;
        }
        let typed = form.name.read(cx).value().trim().to_string();
        if let Err(e) = check_name(&typed, &[]) {
            if let Some(form) = self.add_form_mut() {
                form.state = AddState::Failed(e);
            }
            cx.notify();
            return;
        }
        let name = (typed != entry.name).then_some(typed);
        let request = Request::AddLibraryAgent {
            slug: entry.slug.clone(),
            name,
            runtime: form.choice.runtime.clone(),
            model: form.choice.model.clone(),
            permission_mode: form.choice.permission.clone(),
            bundled: false,
            hash: entry.hash.clone(),
        };
        let slug = entry.slug.clone();
        let answer = self.client.request(request);
        if let Some(form) = self.add_form_mut() {
            form.state = AddState::Adding;
        }
        cx.spawn(async move |this, cx| {
            let result: Result<AgentId, String> = decode(answer.await);
            this.update(cx, |this, cx| {
                let Some(lib) = this.library.as_mut() else {
                    return;
                };
                if let Ok(agent) = &result {
                    lib.added.insert(slug.clone(), *agent);
                    lib.just_added.insert(slug.clone());
                }
                let joined = result.as_ref().map(|a| vec![*a]).unwrap_or_default();
                if let Some(form) = lib.add.as_mut().filter(|f| f.slug == slug) {
                    match result {
                        Ok(agent) => form.state = AddState::Added(agent),
                        Err(e) if e == LIBRARY_NAME_TAKEN => {
                            form.choice.taken = true;
                            form.state = AddState::Failed(NAME_TAKEN.into());
                        }
                        Err(e) => form.state = AddState::Failed(e),
                    }
                }
                this.join_library_channel(joined, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn render_agent_preview(
        &self,
        entry: &IndexEntry,
        contents: Option<&Load<crew_proto::LibraryContents>>,
        form: Option<&AddForm>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = div()
            .flex()
            .items_center()
            .gap(ui_px(14.))
            .child(tile(entry, 48.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(2.))
                    .child(
                        div()
                            .id("library-preview-title")
                            .text_size(scale::text(22.))
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .aria_label(entry.name.clone())
                            .child(entry.name.clone())
                            .test_support(),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(ui_px(8.))
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .when_some(entry.division.clone(), |row, d| row.child(d))
                            .child("·")
                            .child({
                                let source = source_line(entry.based_on.as_deref());
                                div()
                                    .id("library-source")
                                    .aria_label(source.clone())
                                    .child(source)
                                    .test_support()
                            }),
                    ),
            );
        let cost = cost_line(entry.tokens);
        let cost_box = div()
            .id("library-cost")
            .flex()
            .flex_col()
            .gap(ui_px(2.))
            .px(ui_px(14.))
            .py(ui_px(10.))
            .rounded(ui_px(8.))
            .border_1()
            .border_color(color("border-200"))
            .aria_label(cost.clone())
            .child(
                div()
                    .flex()
                    .font_weight(weight(FontWeight::MEDIUM))
                    .child("Adds about ")
                    .child(self.roll_text(
                        "library-preview-tokens",
                        &format_tokens(entry.tokens),
                        cx,
                    ))
                    .child(" tokens to every run"),
            )
            .child(help(
                "Its instructions load each time this agent works. The starter agents use about 300 to 500.",
            ))
            .test_support();
        let body: AnyElement = match contents {
            None | Some(Load::Idle | Load::Loading) => {
                help("Reading the instructions…").into_any_element()
            }
            Some(Load::Failed(e)) => div()
                .id("library-item-error")
                .text_color(color("danger"))
                .aria_label(e.clone())
                .child(e.clone())
                .test_support()
                .into_any_element(),
            Some(Load::Ready(c)) => {
                let text = c
                    .files
                    .first()
                    .map(|f| instructions_of(&entry.slug, &f.text))
                    .unwrap_or_default();
                self.render_instructions(&text, form.is_some_and(|f| f.read_all), cx)
            }
        };
        div()
            .id("library-preview")
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .id("library-preview-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(ui_px(16.))
                    .px(ui_px(32.))
                    .py(scale::row(24.))
                    .child(header)
                    .child(div().child(entry.description.clone()))
                    .child(cost_box)
                    .child(body)
                    .test_support(),
            )
            .when_some(form, |col, form| {
                col.child(self.render_add_bar(entry, form, cx))
            })
            .test_support()
            .into_any_element()
    }

    fn render_instructions(&self, text: &str, all: bool, cx: &mut Context<Self>) -> AnyElement {
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let shown = if all { total } else { total.min(SHOWN_LINES) };
        let rows = lines.iter().take(shown).enumerate().map(|(i, line)| {
            div()
                .flex()
                .gap(ui_px(12.))
                .child(
                    div()
                        .w(ui_px(24.))
                        .flex_none()
                        .text_color(color("text-gutter"))
                        .child((i + 1).to_string()),
                )
                .child(div().flex_1().min_w_0().child(line.to_string()))
        });
        let count = if shown < total {
            format!("Showing {shown} of {total} lines")
        } else {
            format!("{total} lines")
        };
        div()
            .flex()
            .flex_col()
            .gap(ui_px(8.))
            .child(
                div()
                    .flex()
                    .text_size(scale::text(11.))
                    .text_color(color("text-secondary"))
                    .child(div().flex_1().child("INSTRUCTIONS"))
                    .child(count),
            )
            .child(
                div()
                    .id("library-instructions")
                    .flex()
                    .flex_col()
                    .p(ui_px(14.))
                    .rounded(ui_px(8.))
                    .border_1()
                    .border_color(color("border-100"))
                    .font_family(code_family())
                    .text_size(scale::mono(12.))
                    .aria_label(text.to_string())
                    .children(rows)
                    .test_support(),
            )
            .when(shown < total, |col| {
                col.child(
                    crate::ui::common::link("library-read-all")
                        .text_color(color("accent-blue"))
                        .aria_label(format!("Read all {total} lines"))
                        .child(format!("Read all {total} lines"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(form) = this.add_form_mut() {
                                form.read_all = true;
                            }
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    fn render_add_bar(
        &self,
        entry: &IndexEntry,
        form: &AddForm,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let choice = &form.choice;
        let auto_ok = auto_allowed(&choice.runtime, &choice.model);
        let can_do: Vec<AnyElement> = CAN_DO
            .iter()
            .filter(|(mode, ..)| *mode != PermissionMode::Auto || auto_ok)
            .map(|(mode, key, label)| {
                let mode = mode.clone();
                segment(
                    format!("library-permission-{key}"),
                    label,
                    choice.permission == mode,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.library_set_permission(mode.clone(), cx);
                }))
                .test_support()
                .into_any_element()
            })
            .collect();
        let added = matches!(form.state, AddState::Added(_));
        let adding = form.state == AddState::Adding;
        let runnable = cli_ready(&form.choice.runtime, &self.runtimes);
        let why = (!runnable && !form.checking && !form.choice.notes.iter().any(|n| n == NO_CLI))
            .then(|| not_ready(&form.choice.runtime, &self.runtimes));
        let error = match &form.state {
            AddState::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let label = if added { "Added" } else { "Add to my crew" };
        let phase = match form.state {
            AddState::Added(_) => "added",
            AddState::Adding => "adding",
            _ => "idle",
        };
        let column = |title: &'static str, child: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(ui_px(6.))
                .child(
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-secondary"))
                        .child(title),
                )
                .child(child)
        };
        let _ = entry;
        div()
            .id("library-add-bar")
            .flex()
            .flex_col()
            .flex_none()
            .gap(ui_px(10.))
            .px(ui_px(32.))
            .py(scale::row(14.))
            .border_t_1()
            .border_color(color("border-100"))
            .test_support()
            .when(choice.taken, |col| {
                col.child(column(
                    "Name",
                    div()
                        .flex()
                        .flex_col()
                        .gap(ui_px(4.))
                        .child(
                            div()
                                .id("library-name")
                                .child(Input::new(&form.name).small())
                                .test_support(),
                        )
                        .child(
                            div()
                                .id("library-name-note")
                                .text_size(scale::text(12.))
                                .text_color(color("warning"))
                                .aria_label(NAME_TAKEN)
                                .child(NAME_TAKEN)
                                .test_support(),
                        )
                        .into_any_element(),
                ))
            })
            .child(
                div()
                    .flex()
                    .gap(ui_px(16.))
                    .items_start()
                    .child(
                        div().flex_1().min_w_0().child(column(
                            "Runtime",
                            self.render_runtime_cards(Picker::Library, &choice.runtime, cx)
                                .into_any_element(),
                        )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(12.))
                            .flex_none()
                            .w(ui_px(280.))
                            .child(column(
                                "Model",
                                self.render_model_picker(
                                    Picker::Library,
                                    &choice.runtime,
                                    &choice.model,
                                    false,
                                    cx,
                                ),
                            ))
                            .child(column(
                                "What it can do",
                                div()
                                    .id("library-permission")
                                    .child(segmented(can_do))
                                    .test_support()
                                    .into_any_element(),
                            )),
                    ),
            )
            .children(choice.notes.iter().enumerate().map(|(i, n)| {
                div()
                    .id(("library-choice-note", i))
                    .text_size(scale::text(12.))
                    .text_color(color("warning"))
                    .aria_label(n.clone())
                    .child(n.clone())
                    .test_support()
            }))
            .when_some(why, |col, why| {
                col.child(
                    div()
                        .id("library-add-why")
                        .text_size(scale::text(12.))
                        .text_color(color("warning"))
                        .aria_label(why.clone())
                        .child(why)
                        .test_support(),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(12.))
                    .child(
                        div()
                            .id("library-note")
                            .flex_1()
                            .min_w_0()
                            .aria_label(NOTE)
                            .child(help(NOTE))
                            .test_support(),
                    )
                    .when_some(error, |row, e| {
                        row.child(
                            div()
                                .id("library-add-error")
                                .text_size(scale::text(12.))
                                .text_color(color("danger"))
                                .aria_label(e.clone())
                                .child(e)
                                .test_support(),
                        )
                    })
                    .child(
                        div()
                            .id("library-add-state")
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(ui_px(6.))
                            .aria_label(phase)
                            .when(adding, |row| {
                                row.child(spinner("library-add-spinner", 14., "text-secondary"))
                            })
                            .when(added, |row| {
                                row.child(
                                    div()
                                        .id("library-add-check")
                                        .text_color(color("success"))
                                        .child(Icon::new(IconName::Check).size(ui_px(14.)))
                                        .test_support(),
                                )
                            })
                            .child(
                                Button::new("library-add")
                                    .primary()
                                    .w(ui_px(150.))
                                    .label(label)
                                    .disabled(adding || added || !runnable)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.add_library_agent(cx)),
                                    ),
                            )
                            .test_support(),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use crew_core::agent::{PermissionMode, Runtime};
    use crew_library::{IndexEntry, Kind, SuggestedPermission, SuggestedRuntime};
    use crew_proto::{ModelInfo, RuntimeInfo};

    use super::{choice_for, cost_line, free_name, source_line};

    fn entry(model: &str, permission: SuggestedPermission) -> IndexEntry {
        IndexEntry {
            kind: Kind::Agent,
            slug: "forge".into(),
            name: "Forge".into(),
            description: String::new(),
            emoji: None,
            division: None,
            tokens: 7000,
            tokens_when_used: None,
            runs_code: false,
            min_crew: None,
            based_on: None,
            hash: String::new(),
            files: Vec::new(),
            members: Vec::new(),
            runtime: Some(SuggestedRuntime::ClaudeCode),
            model: Some(model.into()),
            permission: Some(permission),
            can: None,
            role: Some("Engineer".into()),
        }
    }

    fn info(runtime: Runtime, installed: bool, models: &[&str]) -> RuntimeInfo {
        RuntimeInfo {
            installed,
            signed_in: Some(true),
            models: models
                .iter()
                .map(|m| ModelInfo {
                    id: (*m).into(),
                    label: (*m).into(),
                })
                .collect(),
            ..RuntimeInfo::missing(runtime)
        }
    }

    fn all() -> Vec<RuntimeInfo> {
        vec![
            info(Runtime::ClaudeCode, true, &[]),
            info(Runtime::Codex, true, &["gpt-6-luna"]),
            info(Runtime::Grok, false, &[]),
            info(Runtime::Gemini, false, &[]),
        ]
    }

    #[test]
    fn before_crewd_reports_the_clis_none_counts_as_installed() {
        let c = choice_for(&entry("opus", SuggestedPermission::ReadOnly), &[], &[]);
        assert!(!c.runnable);
        assert_eq!(c.notes, [super::CHECKING]);
        assert_eq!(super::CHECKING, "Checking which CLIs are installed…");
    }

    #[test]
    fn with_no_cli_installed_nothing_can_be_added() {
        let none = vec![
            info(Runtime::ClaudeCode, false, &[]),
            info(Runtime::Codex, false, &[]),
            info(Runtime::Grok, false, &[]),
            info(Runtime::Gemini, false, &[]),
        ];
        let c = choice_for(&entry("opus", SuggestedPermission::ReadOnly), &none, &[]);
        assert!(!c.runnable);
        assert_eq!(c.notes, [super::NO_CLI]);
        let c = choice_for(&entry("opus", SuggestedPermission::ReadOnly), &all(), &[]);
        assert!(c.runnable);
    }

    #[test]
    fn suggestions_are_preselected() {
        let c = choice_for(&entry("opus", SuggestedPermission::ReadOnly), &all(), &[]);
        assert_eq!(c.runtime, Runtime::ClaudeCode);
        assert_eq!(c.model, "opus");
        assert_eq!(c.permission, PermissionMode::ReadOnly);
        assert_eq!(c.name, "Forge");
        assert!(c.notes.is_empty() && !c.taken);
    }

    #[test]
    fn a_model_the_runtime_lacks_falls_back_with_a_note() {
        let c = choice_for(&entry("o9", SuggestedPermission::EditFiles), &all(), &[]);
        assert_eq!(c.model, "sonnet");
        assert_eq!(
            c.notes,
            ["o9 isn't offered by Claude Code, so it uses Sonnet."]
        );
    }

    #[test]
    fn auto_on_an_old_model_falls_back_to_edit_files_with_a_note() {
        let c = choice_for(
            &entry("claude-haiku-4-5", SuggestedPermission::Auto),
            &[info(Runtime::ClaudeCode, true, &["claude-haiku-4-5"])],
            &[],
        );
        assert_eq!(c.permission, PermissionMode::EditFiles);
        assert_eq!(
            c.notes,
            ["Auto isn't available with claude-haiku-4-5, so it can edit files."]
        );
    }

    #[test]
    fn a_taken_name_needs_a_new_one() {
        let c = choice_for(
            &entry("sonnet", SuggestedPermission::EditFiles),
            &all(),
            &["forge".into()],
        );
        assert_eq!(c.name, "Forge-2");
        assert!(c.taken);
        assert_eq!(
            free_name("Forge", &["Forge".into(), "FORGE-2".into()]),
            "Forge-3"
        );
    }

    #[test]
    fn a_name_with_spaces_becomes_one_mentionable_word() {
        let mut e = entry("sonnet", SuggestedPermission::EditFiles);
        e.name = "Security Engineer".into();
        let c = choice_for(&e, &all(), &[]);
        assert_eq!(c.name, "Security-Engineer");
        assert!(!c.taken);
    }

    #[test]
    fn a_missing_runtime_runs_on_an_installed_one() {
        let runtimes = vec![
            info(Runtime::ClaudeCode, false, &[]),
            info(Runtime::Codex, false, &[]),
            info(Runtime::Grok, true, &["grok-4.7"]),
        ];
        let c = choice_for(
            &entry("opus", SuggestedPermission::EditFiles),
            &runtimes,
            &[],
        );
        assert_eq!(c.runtime, Runtime::Grok);
        assert_eq!(c.model, "grok-4.7");
        assert_eq!(
            c.notes,
            [
                "Claude Code isn't installed, so it runs on Grok.",
                "opus isn't offered by Grok, so it uses grok-4.7."
            ]
        );
    }

    #[test]
    fn cost_and_source_read_plainly() {
        assert_eq!(cost_line(7000), "Adds about 7k tokens to every run");
        assert_eq!(
            source_line(Some("https://github.com/msitarzewski/agency-agents/x.md")),
            "Based on agency-agents (MIT)"
        );
        assert_eq!(source_line(None), "Crew library");
    }
}
