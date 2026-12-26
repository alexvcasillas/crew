use crew_core::agent::PermissionMode;
use crew_core::ids::{AgentId, ProjectId};
use crew_core::policy::HandoffPolicy;
use crew_core::store::TitleMode;
use gpui_kit::{Action, App, OperatingSystem};

use crate::app::{
    AddProject, ApproveLatest, ArchiveThread, BackToChannel, CompactContext, NewScheduledJob,
    RenameThread, ShowScheduled, StartFresh, StopAll, TryPrsTogether, ZoomIn, ZoomOut,
    bindings as app_bindings,
};
use crate::prefs::{Density, LineHeight, SidebarMode};
use crate::theme::scale;
use crate::ui::settings::agents::MODELS;
use crate::ui::settings::runtimes::{runtime_name, runtime_state};
use crate::ui::settings::{Page, pretty_keys};
use crate::ui::workspace::Workspace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Agent,
    Project,
}

#[derive(Debug, Clone, Copy)]
pub struct SettingEntry {
    pub page: Page,
    pub scope: Scope,
    pub field: &'static str,
    pub label: &'static str,
    pub keywords: &'static [&'static str],
    pub options: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Agent(AgentId),
    Project(ProjectId),
}

const fn entry(
    page: Page,
    scope: Scope,
    field: &'static str,
    label: &'static str,
    keywords: &'static [&'static str],
    options: &'static [&'static str],
) -> SettingEntry {
    SettingEntry {
        page,
        scope,
        field,
        label,
        keywords,
        options,
    }
}

const SIZES_UI: [&str; 6] = ["12", "13", "14", "15", "16", "18"];
const SIZES_CODE: [&str; 6] = ["11", "12", "13", "14", "15", "16"];
const AT_ONCE: [&str; 8] = ["1", "2", "3", "4", "5", "6", "7", "8"];
const BUDGETS: [&str; 5] = ["1", "2", "3", "5", "10"];

static SETTINGS: &[SettingEntry] = &[
    entry(
        Page::General,
        Scope::Global,
        "field-general-thread-titles",
        "Thread titles",
        &[
            "title",
            "name",
            "naming",
            "model",
            "haiku",
            "sonnet",
            "codex",
            "cheapest",
            "comparison",
            "commit",
            "message",
            "pr",
            "pull request",
            "description",
        ],
        &[
            "Generated",
            "First line of the message",
            "Haiku",
            "Sonnet",
            "Codex, cheapest model",
        ],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-reviews",
        "Reviews",
        &[
            "review",
            "approve",
            "approval",
            "ai",
            "draft",
            "drafts",
            "github",
            "pull request",
        ],
        &["On", "Off"],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-notifications",
        "Notifications",
        &[
            "notify",
            "notification",
            "alert",
            "needs you",
            "finished",
            "macos",
        ],
        &[],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-pull-requests",
        "Pull requests",
        &[
            "pr", "github", "merge", "merged", "clean up", "cleanup", "worktree", "branch",
        ],
        &["On", "Off"],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-agent-priority",
        "Agent priority",
        &[
            "cpu",
            "fans",
            "nice",
            "background",
            "slow",
            "battery",
            "build",
            "performance",
        ],
        &["Lower", "Normal", "Background"],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-live-limits",
        "Live plan limits",
        &[
            "usage", "limit", "plan", "pace", "claude", "codex", "keychain",
        ],
        &["On", "Off"],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-ai-control",
        "AI control",
        &["mcp", "claude", "llm", "control", "tools"],
        &["On", "Off"],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-home",
        "Crew home",
        &["folder", "directory", "database", "socket", "worktrees"],
        &[],
    ),
    entry(
        Page::General,
        Scope::Global,
        "field-general-editor",
        "Editor",
        &["open in editor", "app", "vscode", "zed", "cursor", "ide"],
        &["Finder"],
    ),
    entry(
        Page::Voice,
        Scope::Global,
        "field-voice-speak",
        "Speak to your crew",
        &["voice", "microphone", "dictation", "dictate", "hex", "talk"],
        &["Off", "On"],
    ),
    entry(
        Page::Voice,
        Scope::Global,
        "field-voice-read",
        "Read aloud",
        &["voice", "speech", "sound", "listen", "talk"],
        &["Off", "In Talk", "Always"],
    ),
    entry(
        Page::Voice,
        Scope::Global,
        "field-voice-voice",
        "Voice",
        &["macos", "read aloud", "speech"],
        &[],
    ),
    entry(
        Page::Voice,
        Scope::Global,
        "field-voice-speed",
        "Speed",
        &["voice", "read aloud", "rate", "faster", "slower"],
        &["Slower", "Normal", "Faster"],
    ),
    entry(
        Page::Voice,
        Scope::Global,
        "field-voice-send",
        "In Talk, send",
        &["voice", "seconds", "click"],
        &["After 3 s", "When I click"],
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-ui-size",
        "Interface text size",
        &["font size", "text", "bigger", "smaller", "larger", "size"],
        &SIZES_UI,
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-code-size",
        "Code text size",
        &[
            "font size",
            "monospace",
            "terminal",
            "diff",
            "bigger",
            "smaller",
            "size",
        ],
        &SIZES_CODE,
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-fonts",
        "Fonts",
        &["typeface", "font family", "interface", "code", "mono"],
        &["Geist", "SF Pro", "Geist Mono", "SF Mono", "Menlo"],
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-line-height",
        "Line height",
        &["spacing", "leading", "lines"],
        &["Compact", "Comfortable", "Roomy"],
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-rendering",
        "Text rendering",
        &["bold", "weight", "heavier", "smoothing", "contrast"],
        &["Standard", "Bolder text"],
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-density",
        "Density",
        &["padding", "spacing", "rows", "tight", "compact"],
        &["Compact", "Comfortable"],
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-sidebar",
        "Sidebar",
        &["projects", "threads", "list", "layout"],
        &["Projects", "Threads"],
    ),
    entry(
        Page::Appearance,
        Scope::Global,
        "field-appearance-zoom",
        "Zoom",
        &["size", "bigger", "smaller", "scale", "magnify", "percent"],
        &[],
    ),
    entry(
        Page::Themes,
        Scope::Global,
        "field-themes-match-system",
        "Match the system",
        &["light mode", "dark mode", "macos", "system", "appearance"],
        &["On", "Off"],
    ),
    entry(
        Page::Themes,
        Scope::Global,
        "field-themes-theme",
        "Theme",
        &[
            "colour", "color", "colors", "palette", "dark", "light", "look",
        ],
        &["Dark", "Light", "Graphite", "Paper", "Dusk", "Forest"],
    ),
    entry(
        Page::Skills,
        Scope::Global,
        "field-skills-project",
        "Project skills from",
        &["skill", "commands", "slash", "project"],
        &[],
    ),
    entry(
        Page::Runtimes,
        Scope::Global,
        "field-runtimes-claude",
        "Claude Code",
        &["runtime", "cli", "claude", "sign in", "login", "installed"],
        &[],
    ),
    entry(
        Page::Runtimes,
        Scope::Global,
        "field-runtimes-codex",
        "Codex",
        &["runtime", "cli", "openai", "sign in", "login", "installed"],
        &[],
    ),
    entry(
        Page::Runtimes,
        Scope::Global,
        "field-runtimes-grok",
        "Grok",
        &[
            "runtime",
            "cli",
            "xai",
            "grok build",
            "sign in",
            "login",
            "installed",
            "update",
        ],
        &[],
    ),
    entry(
        Page::Runtimes,
        Scope::Global,
        "field-runtimes-agy",
        "Gemini",
        &[
            "runtime",
            "cli",
            "google",
            "antigravity",
            "agy",
            "sign in",
            "login",
            "installed",
            "update",
        ],
        &[],
    ),
    entry(
        Page::Disk,
        Scope::Global,
        "field-disk-folders",
        "Disk use",
        &[
            "disk", "space", "storage", "worktree", "build", "target", "clean", "free",
        ],
        &[],
    ),
    entry(
        Page::Limits,
        Scope::Global,
        "field-limits-max-runs",
        "Agents working at once",
        &["concurrent", "parallel", "runs", "queue", "limit"],
        &AT_ONCE,
    ),
    entry(
        Page::Limits,
        Scope::Global,
        "field-limits-new-runs",
        "New runs",
        &["pause", "resume", "queue", "hold", "stop"],
        &["Running", "Paused"],
    ),
    entry(
        Page::Limits,
        Scope::Global,
        "field-limits-policy",
        "Bringing in other agents",
        &["handoff", "handoffs", "mention", "ask", "budget", "approve"],
        &["Ask first", "Run with budget"],
    ),
    entry(
        Page::Limits,
        Scope::Global,
        "field-limits-budget",
        "Handoffs per thread",
        &["handoff", "handoffs", "budget", "limit", "mentions"],
        &BUDGETS,
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-name",
        "Name and role",
        &["mention", "rename", "title", "job"],
        &[],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-runtime",
        "Runtime",
        &[
            "cli", "claude", "codex", "grok", "gemini", "agy", "provider",
        ],
        &["Claude Code", "Codex", "Grok", "Gemini"],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-model",
        "Model",
        &["opus", "sonnet", "haiku", "gpt", "--model"],
        &["Opus", "Sonnet", "Haiku"],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-effort",
        "Effort",
        &["effort", "reasoning", "thinking", "--effort"],
        &["Low", "Medium", "High"],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-compact",
        "Compact at",
        &[
            "compact",
            "compaction",
            "tokens",
            "limit",
            "summary",
            "context",
        ],
        &[],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-context",
        "Starting context",
        &["context", "tokens", "per turn", "session", "window"],
        &[],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-instructions",
        "Instructions",
        &["prompt", "system", "claude.md", "agents.md", "rules"],
        &[],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-permission",
        "What it can do",
        &[
            "permission",
            "permissions",
            "mode",
            "plan",
            "auto",
            "edit",
            "read only",
            "sandbox",
        ],
        &["Edit files", "Auto", "Read only"],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-tools",
        "Always allow these tools",
        &["allowed tools", "allowedtools", "bash", "permission"],
        &[],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-checks",
        "Checks",
        &[
            "checks",
            "tests",
            "build",
            "lint",
            "run_tests",
            "shell",
            "remind",
            "block",
        ],
        &["Let it", "Remind it to use the check", "Block it"],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-screenshots",
        "Screenshots",
        &[
            "screenshots",
            "pictures",
            "images",
            "jpeg",
            "crop",
            "view_image",
            "size",
        ],
        &["1024 px", "1280 px", "1600 px", "Full size"],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-mcp",
        "Tools and connectors",
        &["mcp", "servers", "connectors", "lean", "plugins", "hooks"],
        &[],
    ),
    entry(
        Page::Agents,
        Scope::Agent,
        "field-agent-handoffs",
        "Bringing in other agents",
        &[
            "handoff",
            "handoffs",
            "budget",
            "longest run",
            "timeout",
            "minutes",
            "limit",
        ],
        &["Channel default", "Ask first", "Run with budget"],
    ),
    entry(
        Page::Projects,
        Scope::Project,
        "field-project-channels",
        "Channels",
        &["handoff", "handoffs", "policy", "budget"],
        &["Ask first", "Run with budget", "Per agent"],
    ),
    entry(
        Page::Projects,
        Scope::Project,
        "field-project-setup",
        "Setup command",
        &["install", "bootstrap", "worktree", "script", "init"],
        &[],
    ),
    entry(
        Page::Projects,
        Scope::Project,
        "field-project-files",
        "Files to copy",
        &["env", "dotenv", "secrets", "worktree", "copy", "config"],
        &[],
    ),
    entry(
        Page::Projects,
        Scope::Project,
        "field-project-build-folders",
        "Build folders to clone",
        &[
            "target",
            "node_modules",
            "cache",
            "clone",
            "worktree",
            "disk",
            "venv",
        ],
        &[],
    ),
    entry(
        Page::Projects,
        Scope::Project,
        "field-project-asks",
        "Agents can ask other projects",
        &["question", "cross", "another", "permission"],
        &["Off", "On"],
    ),
    entry(
        Page::Projects,
        Scope::Project,
        "field-project-asks-allowed",
        "Always allowed",
        &["ask", "question", "projects", "permission"],
        &[],
    ),
    entry(
        Page::Projects,
        Scope::Project,
        "field-project-answerer",
        "Who answers questions here",
        &["ask", "default", "other projects"],
        &[],
    ),
];

pub fn settings_entries() -> &'static [SettingEntry] {
    SETTINGS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    Card,
    PendingRequest,
    ActiveRun,
    OpenThread,
    Compactable,
    Context,
}

pub struct CommandEntry {
    pub label: &'static str,
    pub sub: &'static str,
    pub keys: Option<String>,
    pub action: Box<dyn Action>,
    pub needs: Needs,
}

fn needs(action: &dyn Action) -> Needs {
    if action.partial_eq(&RenameThread) || action.partial_eq(&ArchiveThread) {
        Needs::Card
    } else if action.partial_eq(&ApproveLatest) {
        Needs::PendingRequest
    } else if action.partial_eq(&StopAll) {
        Needs::ActiveRun
    } else if action.partial_eq(&BackToChannel) {
        Needs::OpenThread
    } else {
        Needs::Nothing
    }
}

fn sub(action: &dyn Action) -> &'static str {
    if action.partial_eq(&ZoomIn) {
        "Zoom in, bigger text"
    } else if action.partial_eq(&ZoomOut) {
        "Zoom out, smaller text"
    } else {
        ""
    }
}

/// An action with two shortcuts shows once, with the later one (⌘⇧R for Running now).
pub fn commands() -> Vec<CommandEntry> {
    let mut commands: Vec<CommandEntry> = Vec::new();
    for shortcut in app_bindings() {
        let keys = shortcut
            .binding
            .keystrokes()
            .iter()
            .map(|k| k.unparse(OperatingSystem::Mac))
            .collect::<Vec<_>>()
            .join(" ");
        let action = shortcut.binding.action().boxed_clone();
        let command = CommandEntry {
            label: shortcut.label,
            sub: sub(action.as_ref()),
            keys: Some(pretty_keys(&keys)),
            needs: needs(action.as_ref()),
            action,
        };
        match commands
            .iter_mut()
            .find(|c| c.action.partial_eq(command.action.as_ref()))
        {
            Some(same) => *same = command,
            None => commands.push(command),
        }
    }
    commands.push(CommandEntry {
        label: "Add project…",
        sub: "",
        keys: None,
        action: Box::new(AddProject),
        needs: Needs::Nothing,
    });
    commands.push(CommandEntry {
        label: "Try PRs together…",
        sub: "Merge open PRs onto main and run the tests",
        keys: None,
        action: Box::new(TryPrsTogether),
        needs: Needs::Nothing,
    });
    commands.push(CommandEntry {
        label: "Compact context",
        sub: "",
        keys: None,
        action: Box::new(CompactContext),
        needs: Needs::Compactable,
    });
    commands.push(CommandEntry {
        label: "Start fresh",
        sub: "",
        keys: None,
        action: Box::new(StartFresh),
        needs: Needs::Context,
    });
    commands.push(CommandEntry {
        label: "New scheduled job…",
        sub: "",
        keys: None,
        action: Box::new(NewScheduledJob),
        needs: Needs::Nothing,
    });
    // Its row says how many jobs are on, which changes; see
    // `rows::local_commands`.
    commands.push(CommandEntry {
        label: "Scheduled",
        sub: "",
        keys: None,
        action: Box::new(ShowScheduled),
        needs: Needs::Nothing,
    });
    commands
}

/// `None` for free text and for what the page can't say yet. `item` is the agent or project of a scoped entry.
pub fn current_value(
    ws: &Workspace,
    entry: &SettingEntry,
    item: Option<Item>,
    cx: &App,
) -> Option<String> {
    let look = scale::appearance(cx);
    let limits = ws.state().limits();
    let agent = match item {
        Some(Item::Agent(id)) => ws.state().agent(id).map(|a| &a.spec),
        _ => None,
    };
    let policy = |p: HandoffPolicy| match p {
        HandoffPolicy::AskFirst => "Ask first",
        HandoffPolicy::Budget => "Run with budget",
        HandoffPolicy::PerAgent => "Per agent",
    };
    let runtime = |name: &str| {
        ws.runtimes
            .iter()
            .find(|r| runtime_name(&r.runtime) == name)
            .map(|r| runtime_state(r).0.to_string())
    };
    match entry.field {
        "field-general-thread-titles" => Some(
            match ws.state().titles().mode {
                TitleMode::Generated => "Generated",
                TitleMode::FirstLine => "First line of the message",
            }
            .into(),
        ),
        "field-general-notifications" => None,
        "field-general-reviews" => Some(if ws.state().ai_approval { "On" } else { "Off" }.into()),
        "field-general-pull-requests" => Some(
            if ws.state().pr_settings().auto_cleanup {
                "On"
            } else {
                "Off"
            }
            .into(),
        ),
        "field-general-agent-priority" => Some(
            match ws.state().agent_priority() {
                crew_proto::AgentPriority::Lower => "Lower",
                crew_proto::AgentPriority::Normal => "Normal",
                crew_proto::AgentPriority::Background => "Background",
            }
            .into(),
        ),
        "field-general-live-limits" => Some(
            if ws.state().live_limits() {
                "On"
            } else {
                "Off"
            }
            .into(),
        ),
        "field-general-ai-control" => Some(if ws.state().control() { "On" } else { "Off" }.into()),
        "field-general-editor" => Some(ws.editor_app().unwrap_or_else(|| "Finder".into())),
        "field-appearance-ui-size" => Some(look.ui_size.to_string()),
        "field-appearance-code-size" => Some(look.code_size.to_string()),
        "field-appearance-line-height" => Some(
            match look.line_height {
                LineHeight::Compact => "Compact",
                LineHeight::Comfortable => "Comfortable",
                LineHeight::Roomy => "Roomy",
            }
            .into(),
        ),
        "field-appearance-rendering" => Some(
            if look.bolder {
                "Bolder text"
            } else {
                "Standard"
            }
            .into(),
        ),
        "field-appearance-density" => Some(
            match look.density {
                Density::Compact => "Compact",
                Density::Comfortable => "Comfortable",
            }
            .into(),
        ),
        "field-appearance-sidebar" => Some(
            match look.sidebar_mode {
                SidebarMode::Projects => "Projects",
                SidebarMode::Threads => "Threads",
            }
            .into(),
        ),
        "field-appearance-zoom" => Some(format!("{}%", look.zoom)),
        "field-runtimes-claude" => runtime("Claude Code"),
        "field-runtimes-codex" => runtime("Codex"),
        "field-runtimes-grok" => runtime("Grok"),
        "field-runtimes-agy" => runtime("Gemini"),
        "field-limits-max-runs" => Some(limits.max_runs.to_string()),
        "field-limits-new-runs" => Some(if limits.paused { "Paused" } else { "Running" }.into()),
        "field-limits-policy" => Some(policy(limits.handoff_policy).into()),
        "field-limits-budget" => Some(limits.handoff_budget.to_string()),
        "field-agent-runtime" => agent.map(|a| runtime_name(&a.runtime).to_string()),
        "field-agent-model" => agent.filter(|a| !a.model.is_empty()).map(|a| {
            MODELS
                .iter()
                .find(|(id, _)| *id == a.model)
                .map_or_else(|| a.model.clone(), |(_, label)| (*label).to_string())
        }),
        "field-agent-effort" => agent.map(|a| {
            let mut level = a.effort.clone().unwrap_or_else(|| "Default".into());
            if let Some(first) = level.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            level
        }),
        "field-agent-compact" => agent.and_then(crate::ui::settings::compact_at::current),
        "field-agent-permission" => agent.map(|a| {
            match a.permission_mode {
                PermissionMode::EditFiles => "Edit files",
                PermissionMode::Auto => "Auto",
                PermissionMode::ReadOnly => "Read only",
            }
            .to_string()
        }),
        "field-agent-handoffs" => agent.map(|a| {
            a.handoff_policy
                .map_or("Channel default", policy)
                .to_string()
        }),
        _ => None,
    }
}
