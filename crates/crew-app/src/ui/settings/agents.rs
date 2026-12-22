use crew_core::agent::{
    AgentSpec, AgentTools, CompactAt, DEFAULT_MAX_RUN_MINUTES, PermissionMode, Runtime,
    auto_supported, effort_levels,
};
use std::collections::HashMap;
use std::time::Duration;

use crew_core::ids::AgentId;
use crew_core::policy::HandoffPolicy;
use crew_core::store::StartingContext;
use crew_proto::{McpServerInfo, McpSource, ModelInfo, Request, RuntimeInfo};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::compact_at::{self, Pick};
use super::runtimes::runtime_state;
use super::{control, editor_field, form_error, help, segment, segmented};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::common::{monogram, provider_icon, runtime_badge, runtime_chip, switch};
use crate::ui::context::{bar, rounded};
use crate::ui::workspace::Workspace;

pub const MODELS: [(&str, &str); 3] = [("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku")];
const INSTRUCTIONS_HELP: &str =
    "Added on top of the project's own CLAUDE.md or AGENTS.md, which still load.";
pub const CREDENTIALS: &str = "Your sign-ins stay with each CLI. Crew never reads, stores or sends a login token, and never calls a provider's API itself. It starts the CLI and reads what it prints.";
pub const INSTALL_CLAUDE: &str = "Install Claude Code and run `claude auth login`.";
pub const CODEX_LOGIN: &str = "Run `codex login` in a terminal.";
pub const INSTALL_CODEX: &str = "Install Codex to run agents with it.";
pub const GROK_LOGIN: &str = "Run `grok login` in a terminal.";
pub const INSTALL_GROK: &str = "Install Grok to run agents with it.";
pub const GROK_MID_RUN: &str =
    "Grok can't take new messages mid-run. They wait for the run to end.";
pub const AGY_LOGIN: &str = "Run `agy login` in a terminal.";
pub const INSTALL_AGY: &str = "Install Antigravity's `agy` to run agents with Gemini.";
pub const GEMINI_MID_RUN: &str =
    "Gemini can't take new messages mid-run. They wait for the run to end.";
pub const GEMINI_EFFORT: &str = "Gemini's effort is part of its model, so pick it under Model.";
const COMING_SOON: &str = "Coming soon.";
const MODEL_SEGMENTS: usize = 4;
/// Longer labels than this, all told, don't fit in one row of segments.
const SEGMENT_CHARS: usize = 64;
pub const COMING_RUNTIMES: [(&str, &str); 2] = [("cursor", "Cursor"), ("acp", "Other ACP")];
const PERMISSIONS: [(PermissionMode, &str, &str); 3] = [
    (
        PermissionMode::EditFiles,
        "permission-edit",
        "Edit files, ask before commands",
    ),
    (
        PermissionMode::Auto,
        "permission-auto",
        "Auto: edit files, ask only before risky commands",
    ),
    (
        PermissionMode::ReadOnly,
        "permission-read",
        "Read only (plan)",
    ),
];
pub fn permission_label(mode: PermissionMode) -> &'static str {
    PERMISSIONS
        .iter()
        .find(|(m, ..)| *m == mode)
        .map_or("", |(_, _, label)| label)
}

/// In minutes. 0 is no limit.
pub const RUN_LIMITS: [u32; 5] = [0, 30, 60, 120, 240];

/// How a run limit reads: `No limit`, `30 min`, `1 h`.
pub fn run_limit_label(minutes: u32) -> String {
    match minutes {
        0 => "No limit".into(),
        m if m % 60 == 0 => format!("{} h", m / 60),
        m => format!("{m} min"),
    }
}

/// `None` leaves it to the channel.
const AGENT_POLICIES: [(Option<HandoffPolicy>, &str, &str); 3] = [
    (None, "agent-policy-channel", "Channel default"),
    (
        Some(HandoffPolicy::AskFirst),
        "agent-policy-ask",
        "Ask first",
    ),
    (
        Some(HandoffPolicy::Budget),
        "agent-policy-budget",
        "Run with budget",
    ),
];

pub const AUTOSAVE_PAUSE: Duration = Duration::from_millis(600);

/// Saves of existing agents go one at a time, so the last edit lands last.
#[derive(Default)]
pub struct AgentSaves {
    busy: bool,
    /// At most one per agent: a newer edit replaces its agent's older one.
    queued: Vec<AgentSave>,
    /// The newest spec sent or queued per agent, until crewd's copy matches it.
    latest: HashMap<AgentId, AgentSpec>,
    task: Option<Task<()>>,
    idle_waiters: Vec<futures::channel::oneshot::Sender<()>>,
}

impl AgentSaves {
    pub fn idle(&self) -> bool {
        !self.busy && self.queued.is_empty()
    }

    pub fn queued(&self) -> usize {
        self.queued.len()
    }

    /// Answers once every save sent so far has landed; `None` when that's already so.
    pub fn when_idle(&mut self) -> Option<futures::channel::oneshot::Receiver<()>> {
        if self.idle() {
            return None;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        self.idle_waiters.push(tx);
        Some(rx)
    }

    fn queue(&mut self, save: AgentSave) {
        match self.queued.iter_mut().find(|q| q.agent == save.agent) {
            Some(older) => *older = save,
            None => self.queued.push(save),
        }
    }
}

struct AgentSave {
    agent: AgentId,
    spec: AgentSpec,
    form: EntityId,
}

#[derive(Default)]
pub struct AgentsPage {
    pub form: Option<AgentForm>,
}

pub struct AgentForm {
    pub editing: Option<AgentId>,
    pub name: Entity<InputState>,
    pub role: Entity<InputState>,
    pub runtime: Runtime,
    /// Empty for a Codex agent before crewd listed its models: the default is then used.
    pub model: String,
    pub other_model: Entity<InputState>,
    pub instructions: Entity<TextareaState>,
    pub permission: PermissionMode,
    pub allowed_tools: Entity<InputState>,
    pub policy: Option<HandoffPolicy>,
    pub budget: Entity<InputState>,
    /// In minutes. 0 is no limit.
    pub max_minutes: u32,
    pub effort: Option<String>,
    pub compact: Pick,
    pub compact_custom: Entity<InputState>,
    pub error: Option<String>,
    pub saving: bool,
    pub saved: bool,
    sent: Option<AgentSpec>,
    debounce: Option<Task<()>>,
    _edits: Vec<Subscription>,
    /// What a lean run loads. `None` until crewd answers.
    pub tools: Option<AgentTools>,
    pub servers: Vec<McpServerInfo>,
    tools_task: Option<Task<()>>,
    /// `None` until crewd answers.
    pub starting: Option<Vec<StartingContext>>,
    pub checks: Option<crew_core::checks::AgentChecks>,
}

pub const NOT_FOUND: &str = "Not found on this Mac";
const USER_PLUGINS: &str = "Plugins, skills and hooks";
pub const CONNECTOR_NOTE: &str = "Turning on one also loads the names of the others";
pub const NO_SESSIONS: &str = "No sessions yet";

/// How connectors are named in tool names.
const CONNECTOR: &str = "claude_ai_";

pub const AUTO_NEEDS: &str = "Auto needs Opus 4.6, Sonnet 4.6, Haiku 5.5 or newer.";

pub fn auto_allowed(runtime: &Runtime, model: &str) -> bool {
    matches!(runtime, Runtime::Codex | Runtime::Grok | Runtime::Gemini) || auto_supported(model)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortChoice {
    Levels(&'static [&'static str]),
    /// No control of its own, and why.
    Reason(&'static str),
}

pub fn effort_choice(runtime: &Runtime) -> EffortChoice {
    match effort_levels(runtime) {
        [] => EffortChoice::Reason(GEMINI_EFFORT),
        levels => EffortChoice::Levels(levels),
    }
}

fn effort_label(level: &str) -> String {
    match level {
        "xhigh" => "XHigh".into(),
        _ => {
            let mut c = level.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

fn effort_help(runtime: &Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCode => "Passed to claude as --effort.",
        Runtime::Codex => "Sets Codex's model_reasoning_effort for each turn.",
        Runtime::Grok => "Passed to grok as --reasoning-effort.",
        Runtime::Gemini => "",
    }
}

/// What a message sent mid-run does, for a CLI that can't take it then.
pub fn steering_line(runtime: &Runtime) -> Option<&'static str> {
    match runtime {
        _ if runtime.steers_mid_turn() => None,
        Runtime::Grok => Some(GROK_MID_RUN),
        _ => Some(GEMINI_MID_RUN),
    }
}

pub fn blank_spec() -> AgentSpec {
    AgentSpec {
        name: String::new(),
        role: String::new(),
        runtime: Runtime::ClaudeCode,
        model: "sonnet".into(),
        instructions: String::new(),
        permission_mode: PermissionMode::EditFiles,
        allowed_tools: Vec::new(),
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: DEFAULT_MAX_RUN_MINUTES,
        effort: None,
        compact_at: None,
    }
}

pub struct Draft<'a> {
    pub name: &'a str,
    pub role: &'a str,
    pub runtime: Runtime,
    pub model: &'a str,
    pub other_model: &'a str,
    pub instructions: &'a str,
    pub permission: PermissionMode,
    pub allowed_tools: &'a str,
    pub policy: Option<HandoffPolicy>,
    pub budget: &'a str,
    pub max_minutes: u32,
    pub effort: Option<&'a str>,
    pub compact: Pick,
    pub compact_custom: &'a str,
}

pub fn build_spec(d: &Draft<'_>, taken: &[&str]) -> Result<AgentSpec, String> {
    let name = d.name.trim();
    check_name(name, taken)?;
    let budget = match d.budget.trim() {
        "" => None,
        n => Some(
            n.parse::<u32>()
                .map_err(|_| "Handoffs per thread must be a whole number.".to_string())?,
        ),
    };
    let max_run_minutes = d.max_minutes;
    let other = d.other_model.trim();
    let model = if other.is_empty() { d.model } else { other };
    if d.permission == PermissionMode::Auto && !auto_allowed(&d.runtime, model) {
        return Err(AUTO_NEEDS.into());
    }
    let compact_at = compact_at::to_save(d.compact, d.compact_custom, &d.runtime)?;
    Ok(AgentSpec {
        name: name.to_string(),
        role: d.role.trim().to_string(),
        runtime: d.runtime.clone(),
        model: model.to_string(),
        instructions: d.instructions.trim().to_string(),
        permission_mode: d.permission.clone(),
        // Only `claude` takes a list of tools to allow.
        allowed_tools: match d.runtime {
            Runtime::ClaudeCode => split_tools(d.allowed_tools),
            Runtime::Codex | Runtime::Grok | Runtime::Gemini => Vec::new(),
        },
        handoff_policy: d.policy,
        handoff_budget: budget,
        max_run_minutes,
        effort: d
            .effort
            .filter(|e| effort_levels(&d.runtime).contains(e))
            .map(str::to_string),
        compact_at,
    })
}

pub fn check_name(name: &str, taken: &[&str]) -> Result<(), String> {
    if name.is_empty() {
        return Err("Give the agent a name.".into());
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "Use only letters, digits, - and _ in the name, so you can @mention it.".into(),
        );
    }
    if taken.iter().any(|t| t.eq_ignore_ascii_case(name)) {
        return Err(format!(
            "You already have an agent called {name}. Pick another name."
        ));
    }
    Ok(())
}

/// `Bash(cargo test:*), Read` as two tools. Commas inside brackets stay.
pub fn split_tools(text: &str) -> Vec<String> {
    let mut tools = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth <= 0 => {
                tools.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    tools.push(current);
    tools
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// Grok's default model, else the first listed; empty if none, which leaves it to Grok.
pub fn default_grok_model(models: &[ModelInfo]) -> String {
    models
        .iter()
        .find(|m| m.id == "grok-4.7")
        .or_else(|| models.first())
        .map_or_else(String::new, |m| m.id.clone())
}

/// Gemini's medium effort, else the first listed; empty if none, which leaves it to agy. Each of
/// agy's models is one effort level.
pub fn default_gemini_model(models: &[ModelInfo]) -> String {
    models
        .iter()
        .find(|m| m.id.ends_with("-medium"))
        .or_else(|| models.first())
        .map_or_else(String::new, |m| m.id.clone())
}

/// What a new agent on `runtime` starts with.
pub fn default_model(runtime: &Runtime, runtimes: &[RuntimeInfo]) -> String {
    let models = models_of(runtimes, runtime);
    match runtime {
        Runtime::ClaudeCode => "sonnet".to_string(),
        Runtime::Codex => default_codex_model(models),
        Runtime::Grok => default_grok_model(models),
        Runtime::Gemini => default_gemini_model(models),
    }
}

/// The models offered for `runtime`, as the editor lists them.
pub fn models_for(runtime: &Runtime, runtimes: &[RuntimeInfo]) -> Vec<ModelInfo> {
    match runtime {
        Runtime::ClaudeCode => MODELS
            .iter()
            .map(|(id, label)| ModelInfo {
                id: (*id).into(),
                label: (*label).into(),
            })
            .collect(),
        Runtime::Codex | Runtime::Grok | Runtime::Gemini => models_of(runtimes, runtime).to_vec(),
    }
}

/// Which form a runtime or model picker changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    Agent,
    Library,
}

impl Picker {
    fn runtime_id(self, key: &str) -> String {
        match self {
            Picker::Agent => format!("runtime-{key}"),
            Picker::Library => format!("library-runtime-{key}"),
        }
    }

    fn model_id(self, model: &str) -> String {
        match self {
            Picker::Agent => format!("agent-model-{model}"),
            Picker::Library => format!("library-model-{model}"),
        }
    }
}

/// The first Luna model, else the first listed; empty if none, which leaves it to Codex.
pub fn default_codex_model(models: &[ModelInfo]) -> String {
    crew_proto::default_codex_model(models).map_or_else(String::new, |m| m.id.clone())
}

pub fn models_of<'a>(runtimes: &'a [RuntimeInfo], runtime: &Runtime) -> &'a [ModelInfo] {
    runtimes
        .iter()
        .find(|r| r.runtime == *runtime)
        .map_or(&[], |r| r.models.as_slice())
}

/// Claude Code isn't known to be missing, or Codex is installed and not known to be signed out.
pub fn runtime_usable(runtime: &Runtime, runtimes: &[RuntimeInfo]) -> bool {
    match runtime {
        Runtime::ClaudeCode => claude_check(runtimes) != ClaudeCheck::NotInstalled,
        Runtime::Codex | Runtime::Grok | Runtime::Gemini => runtimes
            .iter()
            .find(|r| r.runtime == *runtime)
            .is_some_and(|r| r.installed && r.signed_in != Some(false)),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeCheck {
    Checking,
    NotInstalled,
    Installed {
        version: Option<String>,
        path: Option<String>,
        signed_in: Option<bool>,
    },
}

pub fn claude_check(runtimes: &[RuntimeInfo]) -> ClaudeCheck {
    if runtimes.is_empty() {
        return ClaudeCheck::Checking;
    }
    match runtimes.iter().find(|r| r.runtime == Runtime::ClaudeCode) {
        Some(r) if r.installed => ClaudeCheck::Installed {
            version: r.version.clone(),
            path: r.path.clone(),
            signed_in: r.signed_in,
        },
        _ => ClaudeCheck::NotInstalled,
    }
}

#[derive(Clone)]
struct Fields {
    name: String,
    role: String,
    runtime: Runtime,
    model: String,
    other_model: String,
    instructions: String,
    permission: PermissionMode,
    allowed_tools: String,
    policy: Option<HandoffPolicy>,
    budget: String,
    max_minutes: u32,
    effort: Option<String>,
    compact: Pick,
    compact_custom: String,
}

impl Fields {
    fn of(spec: &AgentSpec, runtimes: &[RuntimeInfo]) -> Self {
        let known = match spec.runtime {
            Runtime::ClaudeCode => MODELS.iter().any(|(m, _)| *m == spec.model),
            Runtime::Codex | Runtime::Grok | Runtime::Gemini => {
                let models = models_of(runtimes, &spec.runtime);
                // Not listed yet: kept as the pick, not as another model.
                models.is_empty() || models.iter().any(|m| m.id == spec.model)
            }
        };
        let model = match (&spec.runtime, known) {
            (_, true) => spec.model.clone(),
            (Runtime::ClaudeCode, false) => "sonnet".into(),
            (Runtime::Codex, false) => default_codex_model(models_of(runtimes, &Runtime::Codex)),
            (Runtime::Grok, false) => default_grok_model(models_of(runtimes, &Runtime::Grok)),
            (Runtime::Gemini, false) => default_gemini_model(models_of(runtimes, &Runtime::Gemini)),
        };
        Self {
            name: spec.name.clone(),
            role: spec.role.clone(),
            runtime: spec.runtime.clone(),
            model,
            other_model: if known {
                String::new()
            } else {
                spec.model.clone()
            },
            instructions: spec.instructions.clone(),
            permission: spec.permission_mode.clone(),
            allowed_tools: spec.allowed_tools.join(", "),
            policy: spec.handoff_policy,
            budget: spec
                .handoff_budget
                .map(|b| b.to_string())
                .unwrap_or_default(),
            max_minutes: spec.max_run_minutes,
            effort: spec.effort.clone(),
            compact: Pick::of(spec),
            compact_custom: match spec.compact_at {
                Some(CompactAt::Tokens(n)) => compact_at::tokens_text(n),
                _ => String::new(),
            },
        }
    }
}

impl AgentForm {
    fn new(
        editing: Option<AgentId>,
        f: Fields,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let mut input = |value: String, placeholder: &'static str, cx: &mut Context<Workspace>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let name = input(f.name, "Forge", cx);
        let role = input(f.role, "Engineer", cx);
        let other_model = input(f.other_model, "Other model, as the CLI names it", cx);
        let allowed_tools = input(
            f.allowed_tools,
            "e.g. Bash(cargo test:*), Bash(git diff:*)",
            cx,
        );
        let budget = input(f.budget, "3", cx);
        let compact_custom = input(f.compact_custom, "250k", cx);
        let instructions = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(6)
                .placeholder("What this agent is for and how it should work.")
                .default_value(f.instructions)
        });
        let edited =
            |this: &mut Workspace, event: &InputEvent, cx: &mut Context<Workspace>| match event {
                InputEvent::Change => this.agent_changed(true, cx),
                InputEvent::Blur => this.flush_agent_save(cx),
                _ => {}
            };
        let mut edits: Vec<Subscription> = [&name, &role, &other_model, &allowed_tools, &budget]
            .into_iter()
            .map(|input| cx.subscribe(input, move |this, _, event, cx| edited(this, event, cx)))
            .collect();
        edits.push(
            cx.subscribe(&compact_custom, move |this, input, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(form) = this.agent_form_mut()
                    && form.compact_custom == input
                {
                    form.compact = Pick::Custom;
                }
                edited(this, event, cx)
            }),
        );
        edits.push(cx.subscribe(&instructions, move |this, _, event, cx| {
            edited(this, event, cx)
        }));
        Self {
            editing,
            name,
            role,
            runtime: f.runtime,
            model: f.model,
            other_model,
            instructions,
            permission: f.permission,
            allowed_tools,
            policy: f.policy,
            budget,
            max_minutes: f.max_minutes,
            effort: f.effort,
            compact: f.compact,
            compact_custom,
            error: None,
            saving: false,
            saved: editing.is_some(),
            sent: None,
            debounce: None,
            _edits: edits,
            tools: None,
            servers: Vec::new(),
            tools_task: None,
            starting: None,
            checks: None,
        }
    }

    fn fields(&self, cx: &App) -> Fields {
        let text = |e: &Entity<InputState>| e.read(cx).value().to_string();
        Fields {
            name: text(&self.name),
            role: text(&self.role),
            runtime: self.runtime.clone(),
            model: self.model.clone(),
            other_model: text(&self.other_model),
            instructions: self.instructions.read(cx).value().to_string(),
            permission: self.permission.clone(),
            allowed_tools: text(&self.allowed_tools),
            policy: self.policy,
            budget: text(&self.budget),
            max_minutes: self.max_minutes,
            effort: self.effort.clone(),
            compact: self.compact,
            compact_custom: text(&self.compact_custom),
        }
    }

    /// Tells one form from another, so a late answer finds its own.
    fn id(&self) -> EntityId {
        self.name.entity_id()
    }

    /// A Codex agent with no model picked yet gets the default of `models`.
    fn spec(&self, taken: &[&str], models: &[ModelInfo], cx: &App) -> Result<AgentSpec, String> {
        let f = self.fields(cx);
        let model = match (&f.runtime, f.model.is_empty()) {
            (Runtime::Codex, true) => default_codex_model(models),
            _ => f.model.clone(),
        };
        build_spec(
            &Draft {
                name: &f.name,
                role: &f.role,
                runtime: f.runtime.clone(),
                model: &model,
                other_model: &f.other_model,
                instructions: &f.instructions,
                permission: f.permission.clone(),
                allowed_tools: &f.allowed_tools,
                policy: f.policy,
                budget: &f.budget,
                max_minutes: f.max_minutes,
                effort: f.effort.as_deref(),
                compact: f.compact,
                compact_custom: &f.compact_custom,
            },
            taken,
        )
    }
}

impl Workspace {
    pub(super) fn agents_page_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_library_updates(cx);
        let has_form = self
            .settings
            .as_ref()
            .is_some_and(|s| s.agents.form.is_some());
        if has_form {
            return;
        }
        match self.state().agents().first().map(|a| a.id) {
            Some(first) => self.edit_agent(first, window, cx),
            None => self.new_agent(window, cx),
        }
    }

    pub(super) fn agent_form_mut(&mut self) -> Option<&mut AgentForm> {
        self.settings.as_mut()?.agents.form.as_mut()
    }

    pub(crate) fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = AgentForm::new(None, Fields::of(&blank_spec(), &self.runtimes), window, cx);
        self.set_agent_form(form, window, cx);
    }

    pub(crate) fn edit_agent(
        &mut self,
        agent: AgentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .is_some_and(|f| f.editing == Some(agent));
        if open {
            return;
        }
        // What you typed in the open form goes first, so a form for the same agent starts from it.
        self.flush_agent_save(cx);
        let Some(stored) = self.state().agent(agent).map(|a| a.spec.clone()) else {
            return;
        };
        // crewd may not have caught up with the newest save yet.
        let pending = match self.agent_saves.latest.get(&agent) {
            Some(latest) if *latest == stored => {
                self.agent_saves.latest.remove(&agent);
                None
            }
            latest => latest.cloned(),
        };
        let spec = pending.clone().unwrap_or(stored);
        let mut form = AgentForm::new(Some(agent), Fields::of(&spec, &self.runtimes), window, cx);
        form.sent = pending;
        self.set_agent_form(form, window, cx);
    }

    /// Runtime, Model and What it can do keep focus where it was: typing in Model's "Other
    /// model" box would replace the picked model.
    pub(super) fn focus_agent_field(
        &mut self,
        field: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.settings.as_ref().and_then(|s| s.agents.form.as_ref()) else {
            return;
        };
        let input = match field {
            "field-agent-name" => &form.name,
            "field-agent-tools" => &form.allowed_tools,
            "field-agent-handoffs" => &form.budget,
            "field-agent-instructions" => {
                let textarea = form.instructions.clone();
                textarea.update(cx, |t, cx| t.focus(window, cx));
                return;
            }
            _ => return,
        };
        input.clone().update(cx, |i, cx| i.focus(window, cx));
    }

    fn duplicate_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.settings.as_ref().and_then(|s| s.agents.form.as_ref()) else {
            return;
        };
        let mut fields = form.fields(cx);
        fields.name = format!("{}-copy", fields.name.trim());
        let copy = AgentForm::new(None, fields, window, cx);
        self.set_agent_form(copy, window, cx);
    }

    fn set_agent_form(&mut self, form: AgentForm, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_agent_save(cx);
        let name = form.name.clone();
        let load = form.editing.map(|agent| (agent, form.runtime.clone()));
        if let Some(settings) = self.settings.as_mut() {
            settings.agents.form = Some(form);
            // A jump highlights a field of the form it opened, not the next.
            settings.drop_highlight();
        }
        let new = self
            .settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .is_some_and(|f| f.editing.is_none());
        if new {
            name.update(cx, |input, cx| input.focus(window, cx));
        }
        if let Some((agent, runtime)) = load {
            self.load_agent_tools(agent, runtime, cx);
        }
        cx.notify();
    }

    fn load_agent_tools(&mut self, agent: AgentId, runtime: Runtime, cx: &mut Context<Self>) {
        let tools = self.client.request(Request::AgentTools { agent });
        let servers = self.client.request(Request::ListMcpServers {
            runtime,
            project: None,
        });
        let checks = self.client.request(Request::AgentChecks { agent });
        let starting = self.client.request(Request::StartingContext { agent });
        let task = cx.spawn(async move |this, cx| {
            let (tools, servers, checks) = (tools.await, servers.await, checks.await);
            let starting = starting.await;
            this.update(cx, |this, cx| {
                let Some(form) = this.agent_form_mut().filter(|f| f.editing == Some(agent)) else {
                    return;
                };
                form.tools = tools.ok().and_then(|v| serde_json::from_value(v).ok());
                form.checks = checks.ok().and_then(|v| serde_json::from_value(v).ok());
                form.starting = starting.ok().and_then(|v| serde_json::from_value(v).ok());
                form.servers = servers
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                cx.notify();
            })
            .ok();
        });
        if let Some(form) = self.agent_form_mut() {
            form.tools_task = Some(task);
        }
    }

    /// Saves at once: a toggle has nothing to wait for.
    fn change_agent_tools(&mut self, change: impl FnOnce(&mut AgentTools), cx: &mut Context<Self>) {
        let Some(form) = self.agent_form_mut() else {
            return;
        };
        let (Some(agent), Some(tools)) = (form.editing, form.tools.as_mut()) else {
            return;
        };
        change(tools);
        tools.migrated = true;
        let req = Request::SetAgentTools {
            agent,
            tools: tools.clone(),
        };
        let answer = self.client.request(req);
        cx.spawn(async move |this, cx| {
            if let Err(e) = answer.await {
                this.update(cx, |this, cx| {
                    if let Some(form) = this.agent_form_mut() {
                        form.error = Some(e);
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    fn toggle_mcp_server(&mut self, name: SharedString, cx: &mut Context<Self>) {
        self.change_agent_tools(
            |tools| match tools.mcp_servers.iter().position(|n| *n == *name) {
                Some(at) => {
                    tools.mcp_servers.remove(at);
                }
                None => tools.mcp_servers.push(name.to_string()),
            },
            cx,
        );
    }

    fn set_model(&mut self, model: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = self.agent_form_mut() {
            form.model = model;
            form.other_model
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.agent_changed(false, cx);
    }

    fn set_runtime(&mut self, runtime: Runtime, window: &mut Window, cx: &mut Context<Self>) {
        let model = default_model(&runtime, &self.runtimes);
        let Some(form) = self.agent_form_mut().filter(|f| f.runtime != runtime) else {
            return;
        };
        form.runtime = runtime.clone();
        if form
            .effort
            .as_deref()
            .is_some_and(|e| !effort_levels(&runtime).contains(&e))
        {
            form.effort = None;
        }
        let editing = form.editing;
        self.set_model(model, window, cx);
        if let Some(agent) = editing {
            self.load_agent_tools(agent, runtime, cx);
        }
        // The number may be too low for this CLI, and then nothing saves.
        let refused = self
            .agent_form_mut()
            .is_some_and(|form| form.compact_error(cx).is_some());
        if refused {
            self.highlight_field("field-agent-compact", cx);
        }
    }

    fn set_effort(&mut self, effort: Option<&'static str>, cx: &mut Context<Self>) {
        if let Some(form) = self.agent_form_mut() {
            form.effort = effort.map(str::to_string);
        }
        self.agent_changed(false, cx);
    }

    fn set_permission(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        if let Some(form) = self.agent_form_mut() {
            form.permission = mode;
        }
        self.agent_changed(false, cx);
    }

    fn set_max_minutes(&mut self, minutes: u32, cx: &mut Context<Self>) {
        if let Some(form) = self.agent_form_mut() {
            form.max_minutes = minutes;
        }
        self.agent_changed(false, cx);
    }

    fn set_agent_policy(&mut self, policy: Option<HandoffPolicy>, cx: &mut Context<Self>) {
        if let Some(form) = self.agent_form_mut() {
            form.policy = policy;
        }
        self.agent_changed(false, cx);
    }

    pub(crate) fn save_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.settings.as_ref().and_then(|s| s.agents.form.as_ref()) else {
            return;
        };
        if form.saving || !runtime_usable(&form.runtime, &self.runtimes) {
            return;
        }
        let editing = form.editing;
        let id = form.id();
        let taken: Vec<&str> = self
            .state()
            .agents()
            .into_iter()
            .filter(|a| Some(a.id) != editing)
            .map(|a| a.spec.name.as_str())
            .collect();
        let spec = form.spec(&taken, models_of(&self.runtimes, &Runtime::Codex), cx);
        let compact_error = form.compact_error(cx);
        let spec = match spec {
            Ok(spec) => spec,
            Err(error) => {
                if let Some(form) = self.agent_form_mut() {
                    // Compact at shows its own under the field.
                    form.error = Some(error).filter(|e| Some(e) != compact_error.as_ref());
                }
                cx.notify();
                return;
            }
        };
        if let Some(form) = self.agent_form_mut() {
            form.error = None;
            form.saving = true;
        }
        let answer = self.client.request(match editing {
            Some(agent) => Request::UpdateAgent { agent, spec },
            None => Request::CreateAgent { spec },
        });
        self.spawn_request(window, cx, async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                if let Some(form) = this.agent_form_mut().filter(|f| f.id() == id) {
                    form.saving = false;
                    match result {
                        Ok(value) => {
                            if form.editing.is_none() {
                                form.editing = serde_json::from_value(value).ok();
                            }
                            form.saved = true;
                        }
                        Err(e) => form.error = Some(e),
                    }
                }
                cx.notify();
            })
            .ok();
            Ok(())
        });
        cx.notify();
    }

    /// An existing agent saves now, or after a pause when you're `typing`; a new one waits for its button.
    pub(crate) fn agent_changed(&mut self, typing: bool, cx: &mut Context<Self>) {
        let Some(form) = self.agent_form_mut() else {
            return;
        };
        form.saved = false;
        if form.editing.is_none() {
            cx.notify();
            return;
        }
        if typing {
            form.debounce = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(AUTOSAVE_PAUSE).await;
                this.update(cx, |this, cx| this.autosave_agent(cx)).ok();
            }));
            cx.notify();
        } else {
            self.autosave_agent(cx);
        }
    }

    pub(crate) fn flush_agent_save(&mut self, cx: &mut Context<Self>) {
        let waiting = self
            .settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .is_some_and(|f| f.debounce.is_some());
        if waiting {
            self.autosave_agent(cx);
        }
    }

    fn autosave_agent(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.settings.as_ref().and_then(|s| s.agents.form.as_ref()) else {
            return;
        };
        let Some(agent) = form.editing else {
            return;
        };
        let id = form.id();
        let taken: Vec<&str> = self
            .state()
            .agents()
            .into_iter()
            .filter(|a| a.id != agent)
            .map(|a| a.spec.name.as_str())
            .collect();
        let spec = form.spec(&taken, models_of(&self.runtimes, &Runtime::Codex), cx);
        let compact_error = form.compact_error(cx);
        let Some(form) = self.agent_form_mut() else {
            return;
        };
        form.debounce = None;
        cx.notify();
        // Saved whatever the runtime's state: crewd stores the spec
        // without the CLI, and the runtime card says what it needs.
        let spec = match spec {
            Ok(spec) => spec,
            Err(error) => {
                form.error = Some(error).filter(|e| Some(e) != compact_error.as_ref());
                return;
            }
        };
        form.error = None;
        if form.sent.as_ref() == Some(&spec) {
            // Already sent; its answer says how it went.
            form.saved = !form.saving;
            return;
        }
        form.sent = Some(spec.clone());
        form.saving = true;
        self.send_agent_save(
            AgentSave {
                agent,
                spec,
                form: id,
            },
            cx,
        );
    }

    fn send_agent_save(&mut self, save: AgentSave, cx: &mut Context<Self>) {
        self.agent_saves
            .latest
            .insert(save.agent, save.spec.clone());
        if self.agent_saves.busy {
            self.agent_saves.queue(save);
            return;
        }
        self.agent_saves.busy = true;
        let answer = self.client.request(Request::UpdateAgent {
            agent: save.agent,
            spec: save.spec.clone(),
        });
        self.agent_saves.task = Some(cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| this.agent_save_answered(save, result, cx))
                .ok();
        }));
    }

    /// Once crewd's copy holds it and no save is waiting, so a later change made elsewhere isn't hidden.
    pub(crate) fn forget_landed_specs(&mut self) {
        let saves = &self.agent_saves;
        let landed: Vec<AgentId> = saves
            .latest
            .iter()
            .filter(|(agent, spec)| {
                !saves.queued.iter().any(|q| q.agent == **agent)
                    && self
                        .state()
                        .agent(**agent)
                        .is_some_and(|a| a.spec == **spec)
            })
            .map(|(agent, _)| *agent)
            .collect();
        for agent in landed {
            self.agent_saves.latest.remove(&agent);
        }
    }

    fn agent_save_answered(
        &mut self,
        save: AgentSave,
        result: Result<serde_json::Value, String>,
        cx: &mut Context<Self>,
    ) {
        self.agent_saves.busy = false;
        let more = self.agent_saves.queued.iter().any(|q| q.form == save.form);
        if result.is_err() && self.agent_saves.latest.get(&save.agent) == Some(&save.spec) {
            // Refused: crewd's copy stays the one to start from.
            self.agent_saves.latest.remove(&save.agent);
        }
        self.forget_landed_specs();
        if let Some(f) = self
            .agent_form_mut()
            .filter(|f| f.id() == save.form && !more)
        {
            f.saving = false;
            match result {
                Ok(_) => f.saved = f.debounce.is_none(),
                Err(e) => {
                    f.error = Some(e);
                    f.sent = None;
                }
            }
        }
        if !self.agent_saves.queued.is_empty() {
            let next = self.agent_saves.queued.remove(0);
            self.send_agent_save(next, cx);
        }
        if self.agent_saves.idle() {
            for waiter in self.agent_saves.idle_waiters.drain(..) {
                waiter.send(()).ok();
            }
        }
        cx.notify();
    }

    /// `agent`'s instructions once what was typed lands, including text the form couldn't save yet.
    pub(crate) fn instructions_to_be(&self, agent: AgentId, cx: &App) -> Option<String> {
        let form = self
            .settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .filter(|f| f.editing == Some(agent));
        if let Some(f) = form.filter(|f| f.error.is_some()) {
            return Some(f.instructions.read(cx).value().to_string());
        }
        self.agent_saves
            .latest
            .get(&agent)
            .map(|s| s.instructions.clone())
            .or_else(|| {
                self.state()
                    .agent(agent)
                    .map(|a| a.spec.instructions.clone())
            })
    }

    /// Puts crewd's new instructions in the open form, leaving its other fields as typed.
    pub(crate) fn show_new_instructions(
        &mut self,
        agent: AgentId,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.agent_form_mut().filter(|f| f.editing == Some(agent)) else {
            return;
        };
        if let Some(sent) = form.sent.as_mut() {
            sent.instructions = text.to_string();
        }
        let textarea = form.instructions.clone();
        textarea.update(cx, |t, cx| t.set_value(text.to_string(), window, cx));
    }

    fn confirm_delete_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self
            .settings
            .as_ref()
            .and_then(|s| s.agents.form.as_ref())
            .and_then(|f| f.editing)
        else {
            return;
        };
        let name = self
            .state()
            .agent(agent)
            .map_or_else(|| "this agent".to_string(), |a| a.spec.name.clone());
        let ask = format!("Delete {name}? Its messages and runs stay in their threads.");
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let confirm = this.clone();
            dialog
                .w(ui_px(420.))
                .title("Delete agent")
                .child(
                    div()
                        .id("delete-agent-ask")
                        .text_color(color("text-secondary"))
                        .aria_label(ask.clone())
                        .child(ask.clone())
                        .test_support(),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("delete-agent-cancel")
                                .ghost()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("delete-agent-confirm")
                                .danger()
                                .label("Delete")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    confirm
                                        .update(cx, |this, cx| this.delete_agent(agent, window, cx))
                                        .ok();
                                }),
                        ),
                )
        });
    }

    fn delete_agent(&mut self, agent: AgentId, window: &mut Window, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::DeleteAgent { agent });
        self.spawn_request(window, cx, async move |this, cx| {
            answer.await.map_err(|e| (e, None))?;
            this.update(cx, |this, cx| {
                if let Some(settings) = this.settings.as_mut()
                    && settings.agents.form.as_ref().and_then(|f| f.editing) == Some(agent)
                {
                    settings.agents.form = None;
                }
                cx.notify();
            })
            .ok();
            Ok(())
        });
    }

    pub(super) fn render_agents_page(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(lib) = &self.library {
            return self.render_library(lib, cx);
        }
        let form = self.settings.as_ref().and_then(|s| s.agents.form.as_ref());
        div()
            .flex()
            .size_full()
            .child(self.render_agent_list(form.and_then(|f| f.editing), cx))
            .child(match form {
                Some(form) => self.render_agent_form(form, cx).into_any_element(),
                None => div()
                    .flex_1()
                    .p(ui_px(32.))
                    .child(help("Pick an agent, or make a new one."))
                    .into_any_element(),
            })
            .into_any_element()
    }

    fn render_agent_list(
        &self,
        selected: Option<AgentId>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let agents = self.state().agents();
        let count = match agents.len() {
            1 => "1 agent".to_string(),
            n => format!("{n} agents"),
        };
        let rows: Vec<AnyElement> = agents
            .into_iter()
            .map(|a| {
                let id = a.id;
                div()
                    .id(SharedString::from(format!("settings-agent-{id}")))
                    .flex()
                    .items_center()
                    .gap(ui_px(10.))
                    .h(scale::row(44.))
                    .px(ui_px(8.))
                    .rounded(ui_px(6.))
                    .cursor_pointer()
                    .when(selected == Some(id), |row| row.bg(color("surface-300")))
                    .hover(|row| row.bg(color("surface-200")))
                    .aria_label(a.spec.name.clone())
                    .child(monogram(&a.spec.name, 24.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(weight(FontWeight::MEDIUM))
                                    .child(a.spec.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(scale::text(12.))
                                    .text_color(color("text-secondary"))
                                    .child(a.spec.role.clone()),
                            ),
                    )
                    .children(self.render_update_dot(id))
                    .child({
                        let text = runtime_chip(&a.spec);
                        runtime_badge(&a.spec)
                            .max_w(relative(0.5))
                            .id(SharedString::from(format!("settings-agent-chip-{id}")))
                            .aria_label(text)
                            .test_support()
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.edit_agent(id, window, cx)),
                    )
                    .test_support()
                    .into_any_element()
            })
            .collect();
        div()
            .id("settings-agent-list")
            .flex()
            .flex_col()
            .flex_none()
            .w(self.sidebar_width())
            .h_full()
            .px(ui_px(8.))
            .py(scale::row(12.))
            .border_r_1()
            .border_color(color("border-100"))
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(scale::row(28.))
                    .pl(ui_px(8.))
                    .mb(ui_px(4.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(scale::text(12.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .text_color(color("text-secondary"))
                            .child(count),
                    )
                    .child(
                        Button::new("library-open")
                            .outline()
                            .xsmall()
                            .label("Add from library")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_library(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("settings-new-agent")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("New agent")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_agent(window, cx)),
                            ),
                    ),
            )
            .children(rows)
            .test_support()
    }

    fn render_agent_form(&self, form: &AgentForm, cx: &mut Context<Self>) -> impl IntoElement {
        let jump = self.jump(cx);
        let name = form.name.read(cx).value().to_string();
        let title = if form.editing.is_none() && name.trim().is_empty() {
            "New agent".to_string()
        } else {
            name.trim().to_string()
        };
        let usable = runtime_usable(&form.runtime, &self.runtimes);
        let other_set = !form.other_model.read(cx).value().trim().is_empty();
        let sub = match form.editing.and_then(|a| self.state().agent(a)) {
            Some(a) => {
                let text = runtime_chip(&a.spec);
                runtime_badge(&a.spec)
                    .id("agent-form-chip")
                    .aria_label(text)
                    .test_support()
                    .into_any_element()
            }
            None => help("Not saved yet").into_any_element(),
        };
        let models =
            self.render_model_picker(Picker::Agent, &form.runtime, &form.model, other_set, cx);
        let permission_label = PERMISSIONS
            .iter()
            .find(|(m, ..)| *m == form.permission)
            .map_or("", |(_, _, l)| l);
        let auto_ok = auto_allowed(&form.runtime, &form.picked_model(cx));
        let compact_error = form.compact_error(cx);
        let this = cx.entity().downgrade();
        let permission = Button::new("agent-permission")
            .outline()
            .small()
            .label(permission_label)
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |menu, _, _| {
                PERMISSIONS.iter().fold(menu, |menu, (mode, _, label)| {
                    let this = this.clone();
                    let disabled = *mode == PermissionMode::Auto && !auto_ok;
                    let mode = mode.clone();
                    menu.item(PopupMenuItem::new(*label).disabled(disabled).on_click(
                        move |_, _, cx| {
                            this.update(cx, |this, cx| this.set_permission(mode.clone(), cx))
                                .ok();
                        },
                    ))
                })
            });
        // A limit set another way, such as from the CLI, is offered too.
        let mut limits = RUN_LIMITS.to_vec();
        if !limits.contains(&form.max_minutes) {
            limits.push(form.max_minutes);
            limits.sort_unstable();
        }
        let limit_label = run_limit_label(form.max_minutes);
        let this = cx.entity().downgrade();
        let max_minutes = Button::new("agent-max-minutes")
            .outline()
            .small()
            .label(limit_label.clone())
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |menu, _, _| {
                limits.iter().fold(menu, |menu, minutes| {
                    let this = this.clone();
                    let minutes = *minutes;
                    menu.item(PopupMenuItem::new(run_limit_label(minutes)).on_click(
                        move |_, _, cx| {
                            this.update(cx, |this, cx| this.set_max_minutes(minutes, cx))
                                .ok();
                        },
                    ))
                })
            });
        let policies: Vec<AnyElement> = AGENT_POLICIES
            .iter()
            .map(|(p, id, label)| {
                let p = *p;
                segment(*id, label, form.policy == p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_agent_policy(p, cx)))
                    .test_support()
                    .into_any_element()
            })
            .collect();

        div()
            .id("agent-form")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(jump.scroll())
            .px(ui_px(32.))
            .py(ui_px(24.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(12.))
                            .pb(scale::row(16.))
                            .child(monogram(if title.is_empty() { "?" } else { &title }, 40.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .id("agent-form-title")
                                            .truncate()
                                            .text_size(scale::text(24.))
                                            .line_height(scale::line(32.))
                                            .font_weight(weight(FontWeight::SEMIBOLD))
                                            .aria_label(title.clone())
                                            .child(title.clone())
                                            .test_support(),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(ui_px(8.))
                                            .child(sub)
                                            .children(
                                                form.editing
                                                    .and_then(|a| self.render_update_badge(a)),
                                            ),
                                    ),
                            )
                            .when(form.editing.is_some(), |row| {
                                row.child(
                                    Button::new("agent-duplicate")
                                        .ghost()
                                        .small()
                                        .label("Duplicate")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.duplicate_agent(window, cx);
                                        })),
                                )
                            })
                            .when(form.editing.is_none(), |row| {
                                row.child(
                                    Button::new("agent-save")
                                        .primary()
                                        .small()
                                        .label("Save agent")
                                        .disabled(!usable || form.saving || compact_error.is_some())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_agent(window, cx);
                                        })),
                                )
                            }),
                    )
                    .children(form.editing.and_then(|a| self.render_update_notice(a, cx)))
                    .when_some(form.error.clone(), |col, error| {
                        col.child(
                            div()
                                .pb(scale::row(8.))
                                .child(form_error("agent-error", error)),
                        )
                    })
                    .child(editor_field(
                        &jump,
                        "field-agent-name",
                        "Name and role",
                        Some("You @mention the agent by its name."),
                        div()
                            .flex()
                            .gap(ui_px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .child(control("agent-name", Input::new(&form.name))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(control("agent-role", Input::new(&form.role))),
                            ),
                    ))
                    .child(editor_field(
                        &jump,
                        "field-agent-runtime",
                        "Runtime",
                        Some("The CLI that runs this agent."),
                        self.render_runtime_cards(Picker::Agent, &form.runtime, cx),
                    ))
                    .child(editor_field(
                        &jump,
                        "field-agent-model",
                        "Model",
                        Some("Passed to the CLI as --model."),
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(6.))
                            .child(models)
                            .child(control("agent-other-model", Input::new(&form.other_model))),
                    ))
                    .child(editor_field(
                        &jump,
                        "field-agent-effort",
                        "Effort",
                        Some(effort_help(&form.runtime)).filter(|h| !h.is_empty()),
                        self.render_effort(form, cx),
                    ))
                    .children(self.render_compact_at(form, cx).map(|field| {
                        editor_field(
                            &jump,
                            "field-agent-compact",
                            "Compact at",
                            Some(compact_at::HELP),
                            field,
                        )
                    }))
                    .child(editor_field(
                        &jump,
                        "field-agent-instructions",
                        "Instructions",
                        Some(INSTRUCTIONS_HELP),
                        div().font_family(code_family()).child(control(
                            "agent-instructions",
                            Textarea::new(&form.instructions),
                        )),
                    ))
                    .child(editor_field(
                        &jump,
                        "field-agent-permission",
                        "What it can do",
                        Some("Edits stay in the thread's own worktree."),
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(6.))
                            .child(div().flex().child(permission))
                            .when(!auto_ok, |col| {
                                col.child(
                                    div()
                                        .id("agent-auto-needs")
                                        .aria_label(AUTO_NEEDS)
                                        .child(help(AUTO_NEEDS))
                                        .test_support(),
                                )
                            }),
                    ))
                    // Codex has no such list; it asks through its sandbox.
                    .when(form.runtime == Runtime::ClaudeCode, |col| {
                        col.child(editor_field(
                            &jump,
                            "field-agent-tools",
                            "Always allow these tools",
                            Some("A comma list, passed as --allowedTools."),
                            control("agent-tools", Input::new(&form.allowed_tools)),
                        ))
                    })
                    .when(form.editing.is_some(), |col| {
                        col.child(editor_field(
                            &jump,
                            "field-agent-checks",
                            "Checks",
                            Some("Crew's tools for tests, builds and lint"),
                            self.render_agent_checks(form, cx),
                        ))
                        .child(editor_field(
                            &jump,
                            "field-agent-screenshots",
                            "Screenshots",
                            Some("Pictures the agent attaches or reads through Crew"),
                            self.render_agent_screenshots(form, cx),
                        ))
                    })
                    .child(editor_field(
                        &jump,
                        "field-agent-context",
                        "Starting context",
                        Some(&format!(
                            "What {} reads on every call before your message. From its own threads.",
                            if name.trim().is_empty() { "the agent" } else { name.trim() }
                        )),
                        render_starting_context(form),
                    ))
                    .when(form.editing.is_some(), |col| {
                        col.child(editor_field(
                            &jump,
                            "field-agent-mcp",
                            "Tools and connectors",
                            Some("Only what's on here is loaded."),
                            self.render_agent_tools(form, cx),
                        ))
                    })
                    .child(editor_field(
                        &jump,
                        "field-agent-handoffs",
                        "Bringing in other agents",
                        Some("When this agent mentions another one."),
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(8.))
                            .child(segmented(policies))
                            .child(
                                div()
                                    .flex()
                                    .gap(ui_px(8.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .gap(ui_px(4.))
                                            .child(help("Handoffs per thread"))
                                            .child(control(
                                                "agent-budget",
                                                Input::new(&form.budget),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .gap(ui_px(4.))
                                            .child(help("Longest run"))
                                            .child(
                                                div()
                                                    .id("agent-max-minutes-value")
                                                    .flex()
                                                    .aria_label(limit_label)
                                                    .child(max_minutes)
                                                    .test_support(),
                                            ),
                                    ),
                            ),
                    ))
                    .child(
                        div()
                            .id("agent-credentials")
                            .mt(ui_px(16.))
                            .p(ui_px(12.))
                            .rounded(ui_px(8.))
                            .border_1()
                            .border_color(color("accent-blue"))
                            .bg(color("surface-100"))
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .aria_label(CREDENTIALS)
                            .child(CREDENTIALS)
                            .test_support(),
                    )
                    .when(form.editing.is_some(), |col| {
                        col.child(
                            div().mt(ui_px(24.)).child(
                                Button::new("agent-delete")
                                    .outline()
                                    .small()
                                    .text_color(color("danger"))
                                    .label("Delete agent")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_delete_agent(window, cx);
                                    })),
                            ),
                        )
                    }),
            )
            .test_support()
    }

    fn render_agent_tools(&self, form: &AgentForm, cx: &mut Context<Self>) -> impl IntoElement {
        let col = div().flex().flex_col().gap(ui_px(8.));
        let Some(tools) = &form.tools else {
            return col.child(help("Loading…"));
        };
        let row = |id: String, label: String, detail: Option<&'static str>, on: bool| {
            let from = detail.map(|detail| {
                div()
                    .id(SharedString::from(format!("{id}-from")))
                    .aria_label(detail)
                    .child(help(detail))
                    .test_support()
            });
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .cursor_pointer()
                .text_size(scale::text(13.))
                .role(Role::Switch)
                .aria_label(label.clone())
                .aria_description(if on { "on" } else { "off" })
                .child(switch(on))
                .child(label)
                .children(from)
                .test_support()
        };
        let group = |id: &'static str, label: &'static str, note: Option<&'static str>| {
            div()
                .id(id)
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(ui_px(8.))
                .when(id != "agent-tools-connectors", |g| g.mt(scale::row(6.)))
                .aria_label(label)
                .child(div().font_weight(weight(FontWeight::MEDIUM)).child(label))
                .children(note.map(help))
                .test_support()
        };
        let known = form
            .servers
            .iter()
            .filter(|s| s.source != McpSource::Project)
            .map(|s| {
                let from = match &s.source {
                    McpSource::Plugin(_) => Some("plugin"),
                    McpSource::Connector => None,
                    McpSource::Project | McpSource::User => Some("your settings"),
                };
                (s.name.clone(), from, s.source == McpSource::Connector)
            });
        let gone = tools
            .mcp_servers
            .iter()
            .filter(|kept| {
                !form
                    .servers
                    .iter()
                    .any(|s| s.name == **kept && s.source != McpSource::Project)
            })
            .map(|kept| (kept.clone(), Some(NOT_FOUND), kept.starts_with(CONNECTOR)));
        let (connectors, servers): (Vec<_>, Vec<_>) = known.chain(gone).partition(|s| s.2);
        let mut col = col;
        for (id, label, note, rows) in [
            (
                "agent-tools-connectors",
                "claude.ai connectors",
                Some(CONNECTOR_NOTE),
                connectors,
            ),
            ("agent-tools-servers", "Servers on this Mac", None, servers),
        ] {
            if rows.is_empty() {
                continue;
            }
            col = col.child(group(id, label, note));
            for (server, from, _) in rows {
                let on = tools.mcp_servers.contains(&server);
                let shown = shown_name(&server, form);
                let key = SharedString::from(server.clone());
                col = col.child(
                    row(format!("agent-mcp-{server}"), shown, from, on).on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_mcp_server(key.clone(), cx)),
                    ),
                );
            }
        }
        col.child(group("agent-tools-setup", "Your setup", None))
            .child(
                row(
                    "agent-user-plugins".into(),
                    USER_PLUGINS.into(),
                    None,
                    tools.user_plugins,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.change_agent_tools(|t| t.user_plugins = !t.user_plugins, cx)
                })),
            )
    }

    fn render_effort(&self, form: &AgentForm, cx: &mut Context<Self>) -> AnyElement {
        let levels = match effort_choice(&form.runtime) {
            EffortChoice::Reason(why) => {
                return div()
                    .id("agent-effort-reason")
                    .aria_label(why)
                    .child(help(why))
                    .test_support()
                    .into_any_element();
            }
            EffortChoice::Levels(levels) => levels,
        };
        let picked = form.effort.as_deref();
        let mut segments = vec![
            segment("agent-effort-default", "Default", picked.is_none())
                .on_click(cx.listener(|this, _, _, cx| this.set_effort(None, cx)))
                .test_support()
                .into_any_element(),
        ];
        segments.extend(levels.iter().map(|level| {
            segment(
                format!("agent-effort-{level}"),
                &effort_label(level),
                picked == Some(*level),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.set_effort(Some(level), cx)))
            .test_support()
            .into_any_element()
        }));
        segmented(segments).into_any_element()
    }

    pub(crate) fn pick_runtime(
        &mut self,
        picker: Picker,
        runtime: Runtime,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match picker {
            Picker::Agent => self.set_runtime(runtime, window, cx),
            Picker::Library => self.library_set_runtime(runtime, cx),
        }
    }

    pub(crate) fn pick_model(
        &mut self,
        picker: Picker,
        model: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match picker {
            Picker::Agent => self.set_model(model, window, cx),
            Picker::Library => self.library_set_model(model, cx),
        }
    }

    pub(crate) fn render_model_picker(
        &self,
        picker: Picker,
        runtime: &Runtime,
        model: &str,
        other_set: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let models = models_for(runtime, &self.runtimes);
        let picked = match (runtime, model.is_empty()) {
            (Runtime::Codex, true) => default_codex_model(&models),
            (Runtime::Grok, true) => default_grok_model(&models),
            (Runtime::Gemini, true) => default_gemini_model(&models),
            _ => model.to_string(),
        };
        if models.is_empty() {
            let cli = runtime.label();
            return help(format!("{cli} lists its models once you're signed in."))
                .into_any_element();
        }
        let chars: usize = models.iter().map(|m| m.label.chars().count()).sum();
        if models.len() <= MODEL_SEGMENTS && chars <= SEGMENT_CHARS {
            let segments = models
                .into_iter()
                .map(|m| {
                    let selected = !other_set && picked == m.id;
                    let id = m.id;
                    segment(picker.model_id(&id), &m.label, selected)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_model(picker, id.clone(), window, cx);
                        }))
                        .test_support()
                        .into_any_element()
                })
                .collect();
            return segmented(segments).into_any_element();
        }
        let label = models
            .iter()
            .find(|m| !other_set && m.id == picked)
            .map_or_else(|| "Other model".to_string(), |m| m.label.clone());
        let this = cx.entity().downgrade();
        div()
            .flex()
            .child(
                Button::new(SharedString::from(picker.model_id("menu")))
                    .outline()
                    .small()
                    .label(label)
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu, _, _| {
                        models.iter().fold(menu, |menu, m| {
                            let this = this.clone();
                            let id = m.id.clone();
                            menu.item(PopupMenuItem::new(m.label.clone()).on_click(
                                move |_, window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.pick_model(picker, id.clone(), window, cx);
                                    })
                                    .ok();
                                },
                            ))
                        })
                    }),
            )
            .into_any_element()
    }

    pub(crate) fn render_runtime_cards(
        &self,
        picker: Picker,
        picked: &Runtime,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let claude = self.render_runtime_card(picker, Runtime::ClaudeCode, picked, cx);
        let codex = self.render_runtime_card(picker, Runtime::Codex, picked, cx);
        let grok = self.render_runtime_card(picker, Runtime::Grok, picked, cx);
        let gemini = self.render_runtime_card(picker, Runtime::Gemini, picked, cx);
        let coming = COMING_RUNTIMES.map(|(key, name)| {
            runtime_card(SharedString::from(format!("runtime-{key}")), false, false)
                .aria_label(format!("{name} Coming soon"))
                .child(div().flex_1().child(name))
                .child(
                    div()
                        .flex_none()
                        .text_size(scale::text(12.))
                        .child(COMING_SOON),
                )
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(COMING_SOON).build(window, cx)
                })
                .test_support()
        });
        div()
            .flex()
            .flex_col()
            .gap(ui_px(6.))
            .child(claude)
            .child(codex)
            .child(grok)
            .child(gemini)
            .when_some(steering_line(picked), |col, line| {
                col.child(
                    div()
                        .id("agent-mid-run")
                        .aria_label(line)
                        .child(help(line))
                        .test_support(),
                )
            })
            .when(picker == Picker::Agent, |col| col.children(coming))
    }

    fn render_runtime_card(
        &self,
        picker: Picker,
        runtime: Runtime,
        picked: &Runtime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (key, bin, name, install, login) = match runtime {
            Runtime::ClaudeCode => ("claude", "claude", "Claude Code", INSTALL_CLAUDE, None),
            Runtime::Codex => ("codex", "codex", "Codex", INSTALL_CODEX, Some(CODEX_LOGIN)),
            Runtime::Grok => ("grok", "grok", "Grok", INSTALL_GROK, Some(GROK_LOGIN)),
            Runtime::Gemini => ("agy", "agy", "Gemini", INSTALL_AGY, Some(AGY_LOGIN)),
        };
        let info = self.runtimes.iter().find(|r| r.runtime == runtime);
        let (detail, status, token) = match (self.runtimes.is_empty(), info) {
            (true, _) => (String::new(), "Checking…", "text-tertiary"),
            (false, Some(info)) if info.installed => {
                let (word, token) = runtime_state(info);
                let detail = match login.filter(|_| info.signed_in == Some(false)) {
                    Some(login) => login.to_string(),
                    None => {
                        let version = info.version.as_deref().unwrap_or("version unknown");
                        [Some(format!("{bin} {version}")), info.path.clone()]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" · ")
                    }
                };
                (detail, word, token)
            }
            (false, info) => {
                let (word, token) = info.map_or(("Not installed", "text-tertiary"), runtime_state);
                (install.to_string(), word, token)
            }
        };
        // Claude Code stays pickable while crewd checks, as before.
        let enabled = match (picker, &runtime) {
            (Picker::Library, _) => crate::ui::library::cli_ready(&runtime, &self.runtimes),
            (Picker::Agent, Runtime::ClaudeCode) => true,
            (Picker::Agent, _) => info.is_some_and(|i| i.installed),
        };
        let selected = *picked == runtime;
        let icon = provider_icon(&runtime, 16.);
        runtime_card(
            SharedString::from(picker.runtime_id(key)),
            selected,
            enabled,
        )
        .aria_label(if selected {
            format!("{name} {status} (selected)")
        } else {
            format!("{name} {status}")
        })
        .when(enabled, |card| {
            card.cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_runtime(picker, runtime.clone(), window, cx);
                }))
        })
        .child(icon)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().font_weight(weight(FontWeight::MEDIUM)).child(name))
                .when(!detail.is_empty(), |col| {
                    col.child(
                        div()
                            .id(SharedString::from(format!(
                                "{}-detail",
                                picker.runtime_id(key)
                            )))
                            .text_size(scale::mono(12.))
                            .text_color(color("text-tertiary"))
                            .font_family(code_family())
                            .aria_label(detail.clone())
                            .child(detail.clone())
                            .test_support(),
                    )
                }),
        )
        .child(
            div()
                .flex_none()
                .text_size(scale::text(12.))
                .text_color(color(token))
                .child(status),
        )
        .test_support()
        .into_any_element()
    }
}

fn runtime_card(id: impl Into<SharedString>, selected: bool, enabled: bool) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex()
        .items_center()
        .gap(ui_px(10.))
        .min_h(scale::row(44.))
        .px(ui_px(12.))
        .py(scale::row(8.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color(if selected {
            "accent-blue"
        } else {
            "border-200"
        }))
        .role(Role::RadioButton)
        .when(!enabled, |card| card.text_color(color("text-tertiary")))
        .child(
            div()
                .flex_none()
                .size(ui_px(14.))
                .rounded_full()
                .border_1()
                .border_color(color(if selected {
                    "accent-blue"
                } else {
                    "border-200"
                }))
                .when(selected, |dot| {
                    dot.flex().items_center().justify_center().child(
                        div()
                            .size(ui_px(6.))
                            .rounded_full()
                            .bg(color("accent-blue")),
                    )
                }),
        )
}

fn render_starting_context(form: &AgentForm) -> AnyElement {
    let days = match &form.starting {
        Some(days) => days.as_slice(),
        None if form.editing.is_some() => return help("Loading…").into_any_element(),
        None => &[],
    };
    let Some(latest) = days.first() else {
        return div()
            .id("agent-starting-context")
            .aria_label(NO_SESSIONS)
            .child(help(NO_SESSIONS))
            .test_support()
            .into_any_element();
    };
    let title = format!("{} tokens", rounded(latest.tokens));
    let most = days.iter().map(|d| d.tokens).max().unwrap_or(1).max(1);
    let today = chrono::Local::now().date_naive();
    let rows = days.iter().enumerate().map(|(ix, d)| {
        let day = day_label(d.started_at, today);
        let tokens = rounded(d.tokens);
        div()
            .id(("agent-starting-day", ix))
            .flex()
            .items_center()
            .gap(ui_px(12.))
            .text_size(scale::text(12.))
            .aria_label(format!("{day}: {tokens} tokens"))
            .child(
                div()
                    .flex_none()
                    .w(ui_px(48.))
                    .text_color(color("text-secondary"))
                    .child(day),
            )
            .child(
                bar(
                    d.tokens as f32 / most as f32,
                    if ix == 0 { "success" } else { "text-tertiary" },
                )
                .w(ui_px(220.)),
            )
            .child(tokens)
            .test_support()
    });
    div()
        .id("agent-starting-context")
        .flex()
        .flex_col()
        .gap(scale::row(6.))
        .aria_label(title.clone())
        .child(
            div()
                .text_size(scale::text(20.))
                .font_weight(weight(FontWeight::MEDIUM))
                .child(title),
        )
        .children(rows)
        .test_support()
        .into_any_element()
}

/// A connector or a plugin's server without the prefix of its tool name.
fn shown_name(server: &str, form: &AgentForm) -> String {
    if let Some(name) = server.strip_prefix(CONNECTOR) {
        return name.replace('_', " ");
    }
    let source = form.servers.iter().find(|s| s.name == server);
    source
        .and_then(|s| match &s.source {
            McpSource::Plugin(id) => {
                let plugin = id.split('@').next().unwrap_or(id);
                server.strip_prefix(&format!("plugin_{plugin}_"))
            }
            _ => None,
        })
        .unwrap_or(server)
        .to_string()
}

fn day_label(at: i64, today: chrono::NaiveDate) -> String {
    use chrono::{Local, TimeZone as _};
    let Some(day) = Local.timestamp_millis_opt(at).single() else {
        return String::new();
    };
    if day.date_naive() == today {
        "Today".into()
    } else {
        day.format("%b %-d").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AUTO_NEEDS, ClaudeCheck, Draft, EffortChoice, GEMINI_EFFORT, GEMINI_MID_RUN, GROK_MID_RUN,
        build_spec, check_name, claude_check, default_codex_model, effort_choice, runtime_usable,
        split_tools, steering_line,
    };
    use crate::ui::settings::compact_at::Pick;
    use crew_core::agent::{PermissionMode, Runtime};
    use crew_proto::{ModelInfo, RuntimeInfo};

    fn draft<'a>(name: &'a str) -> Draft<'a> {
        Draft {
            name,
            role: " Engineer ",
            runtime: Runtime::ClaudeCode,
            model: "sonnet",
            other_model: "",
            instructions: "",
            permission: PermissionMode::EditFiles,
            allowed_tools: "Bash(cargo test:*), Bash(git diff:*)",
            policy: None,
            budget: "",
            max_minutes: 0,
            effort: None,
            compact: Pick::Default,
            compact_custom: "",
        }
    }

    #[test]
    fn auto_needs_a_recent_claude_model_but_not_for_codex() {
        let auto = |runtime: Runtime, model: &'static str, other: &'static str| {
            build_spec(
                &Draft {
                    runtime,
                    model,
                    other_model: other,
                    permission: PermissionMode::Auto,
                    ..draft("Forge")
                },
                &[],
            )
        };
        assert_eq!(
            auto(Runtime::ClaudeCode, "sonnet", "")
                .unwrap()
                .permission_mode,
            PermissionMode::Auto
        );
        assert_eq!(
            auto(Runtime::ClaudeCode, "sonnet", "claude-sonnet-4-5"),
            Err(AUTO_NEEDS.to_string())
        );
        assert!(auto(Runtime::ClaudeCode, "sonnet", "claude-opus-4-6").is_ok());
        assert!(auto(Runtime::Codex, "gpt-old-1", "").is_ok());
    }

    #[test]
    fn names_follow_the_mention_grammar_and_are_unique() {
        assert!(check_name("Forge", &[]).is_ok());
        assert!(check_name("code-review_2", &[]).is_ok());
        assert_eq!(check_name("", &[]).unwrap_err(), "Give the agent a name.");
        assert!(
            check_name("Forge copy", &[])
                .unwrap_err()
                .contains("letters, digits")
        );
        assert!(check_name("a@b", &[]).is_err());
        assert_eq!(
            check_name("forge", &["Forge"]).unwrap_err(),
            "You already have an agent called forge. Pick another name."
        );
    }

    #[test]
    fn a_draft_becomes_a_spec() {
        let spec = build_spec(&draft(" Forge "), &[]).unwrap();
        assert_eq!(spec.name, "Forge");
        assert_eq!(spec.role, "Engineer");
        assert_eq!(spec.model, "sonnet");
        assert_eq!(
            spec.allowed_tools,
            ["Bash(cargo test:*)", "Bash(git diff:*)"]
        );
        assert_eq!(spec.handoff_budget, None);
        assert_eq!(spec.max_run_minutes, 0, "no limit");

        let mut other = draft("Forge");
        other.other_model = " claude-opus-4-1 ";
        other.budget = "5";
        assert_eq!(build_spec(&other, &[]).unwrap().model, "claude-opus-4-1");
        assert_eq!(build_spec(&other, &[]).unwrap().handoff_budget, Some(5));

        let mut hour = draft("Forge");
        hour.max_minutes = 60;
        assert_eq!(build_spec(&hour, &[]).unwrap().max_run_minutes, 60);
        let mut bad = draft("Forge");
        bad.budget = "three";
        assert!(
            build_spec(&bad, &[])
                .unwrap_err()
                .starts_with("Handoffs per thread")
        );
    }

    #[test]
    fn tools_split_on_commas_outside_brackets() {
        assert_eq!(
            split_tools("Bash(git diff:*), Read ,, Bash(a, b)"),
            ["Bash(git diff:*)", "Read", "Bash(a, b)"]
        );
        assert!(split_tools("  ").is_empty());
    }

    #[test]
    fn claude_reads_as_checking_missing_or_installed() {
        assert_eq!(claude_check(&[]), ClaudeCheck::Checking);
        let missing = RuntimeInfo {
            runtime: Runtime::ClaudeCode,
            installed: false,
            version: None,
            signed_in: None,
            path: None,
            models: vec![],
            update: None,
            checked_at: None,
            crew_mcp: Default::default(),
            install_url: String::new(),
            checks_updates: false,
            cli: String::new(),
            upgrade_command: Vec::new(),
        };
        assert_eq!(
            claude_check(std::slice::from_ref(&missing)),
            ClaudeCheck::NotInstalled
        );
        let there = RuntimeInfo {
            installed: true,
            version: Some("2.1.0".into()),
            ..missing
        };
        assert!(matches!(
            claude_check(&[there]),
            ClaudeCheck::Installed { .. }
        ));
    }

    fn model(id: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            label: id.into(),
        }
    }

    #[test]
    fn codex_starts_on_luna_else_the_first_model() {
        let models = [
            model("gpt-6.1-sol"),
            model("gpt-6-luna"),
            model("gpt-6-astra"),
        ];
        assert_eq!(default_codex_model(&models), "gpt-6-luna");
        assert_eq!(default_codex_model(&models[..1]), "gpt-6.1-sol");
        assert_eq!(default_codex_model(&[]), "");
    }

    #[test]
    fn a_codex_draft_keeps_its_runtime() {
        let mut d = draft("Nova");
        d.runtime = Runtime::Codex;
        d.model = "gpt-6-luna";
        let spec = build_spec(&d, &[]).unwrap();
        assert_eq!(spec.runtime, Runtime::Codex);
        assert_eq!(spec.model, "gpt-6-luna");
        assert!(
            spec.allowed_tools.is_empty(),
            "Codex takes no tool list: {:?}",
            spec.allowed_tools
        );
    }

    #[test]
    fn codex_is_usable_once_installed_and_not_signed_out() {
        let codex = |installed, signed_in| RuntimeInfo {
            runtime: Runtime::Codex,
            installed,
            version: None,
            signed_in,
            path: None,
            models: vec![],
            update: None,
            checked_at: None,
            crew_mcp: Default::default(),
            install_url: String::new(),
            checks_updates: false,
            cli: String::new(),
            upgrade_command: Vec::new(),
        };
        assert!(!runtime_usable(&Runtime::Codex, &[]));
        assert!(runtime_usable(&Runtime::Codex, &[codex(true, Some(true))]));
        assert!(runtime_usable(&Runtime::Codex, &[codex(true, None)]));
        assert!(!runtime_usable(
            &Runtime::Codex,
            &[codex(true, Some(false))]
        ));
        assert!(!runtime_usable(&Runtime::Codex, &[codex(false, None)]));
        // Claude Code is judged on its own: not listed is not installed.
        assert!(!runtime_usable(
            &Runtime::ClaudeCode,
            &[codex(true, Some(true))]
        ));
    }

    #[test]
    fn effort_shows_for_each_cli_or_says_why() {
        assert_eq!(
            effort_choice(&Runtime::ClaudeCode),
            EffortChoice::Levels(&["low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(
            effort_choice(&Runtime::Codex),
            EffortChoice::Levels(&["low", "medium", "high", "xhigh"])
        );
        assert_eq!(
            effort_choice(&Runtime::Grok),
            EffortChoice::Levels(&["low", "medium", "high"])
        );
        assert_eq!(
            effort_choice(&Runtime::Gemini),
            EffortChoice::Reason(GEMINI_EFFORT)
        );
        let spec = build_spec(
            &Draft {
                runtime: Runtime::Grok,
                model: "grok-4.7",
                effort: Some("high"),
                ..draft("Forge")
            },
            &[],
        )
        .unwrap();
        assert_eq!(spec.effort.as_deref(), Some("high"));
        let spec = build_spec(
            &Draft {
                runtime: Runtime::Gemini,
                model: "gemini-4-hydrogen-low",
                effort: Some("high"),
                ..draft("Forge")
            },
            &[],
        )
        .unwrap();
        assert_eq!(spec.effort, None, "agy's effort is in its model");
    }

    #[test]
    fn steering_line_matches_caps_for_all_four() {
        for runtime in Runtime::ALL {
            assert_eq!(
                steering_line(&runtime).is_some(),
                !runtime.steers_mid_turn(),
                "{runtime:?}"
            );
        }
        assert_eq!(steering_line(&Runtime::Grok), Some(GROK_MID_RUN));
        assert_eq!(steering_line(&Runtime::Gemini), Some(GEMINI_MID_RUN));
    }
}
