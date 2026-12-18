//! Lean checks: a project's tests, builds and lint, run by Crew so agents
//! read a short summary instead of the whole output.

mod detect;
mod read;
mod summary;

use serde::{Deserialize, Serialize};

use crate::ids::{ProjectId, RunId, ThreadId};

pub use detect::{Change, Detected, Server, detect, detect_in, reconcile};
pub use summary::{Counts, MAX_CHARS, Outcome, Summary, duration, group, summarize, tokens};

/// Stands in for the report file's path in `report_flags`. crewd swaps it for
/// a file in the thread's scratch folder.
pub const REPORT: &str = "{report}";

/// Ids of checks the person added start with this, so detection never removes them.
pub const CUSTOM_PREFIX: &str = "custom.";

pub const DEFAULT_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Tests,
    Build,
    Lint,
    Typecheck,
    Other,
}

impl CheckKind {
    pub fn tool(&self) -> &'static str {
        match self {
            CheckKind::Tests => "run_tests",
            CheckKind::Build => "run_build",
            _ => "run_check",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            CheckKind::Tests => "Tests",
            CheckKind::Build => "Build",
            CheckKind::Lint => "Lint",
            CheckKind::Typecheck => "Typecheck",
            CheckKind::Other => "Other",
        }
    }
}

/// How exactly Crew reads a check's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reading {
    /// A built-in JSON or JUnit report.
    Structured,
    /// A known text format.
    Text,
    /// Error-looking lines plus the last 40 lines.
    Basic,
}

impl Reading {
    pub fn label(&self) -> &'static str {
        match self {
            Reading::Structured => "Structured",
            Reading::Text => "Text",
            Reading::Basic => "Basic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    Jest,
    Vitest,
    Pytest,
    CargoTest,
    CargoNextest,
    CargoBuild,
    CargoClippy,
    GoTest,
    GoBuild,
    Tsc,
    Eslint,
    Playwright,
    Gradle,
    Maven,
    Unknown,
}

impl Runner {
    pub fn label(&self) -> &'static str {
        match self {
            Runner::Jest => "jest",
            Runner::Vitest => "vitest",
            Runner::Pytest => "pytest",
            Runner::CargoTest => "cargo test",
            Runner::CargoNextest => "cargo nextest",
            Runner::CargoBuild => "cargo build",
            Runner::CargoClippy => "cargo clippy",
            Runner::GoTest => "go test",
            Runner::GoBuild => "go build",
            Runner::Tsc => "tsc",
            Runner::Eslint => "eslint",
            Runner::Playwright => "playwright",
            Runner::Gradle => "gradle",
            Runner::Maven => "maven",
            Runner::Unknown => "unknown runner",
        }
    }

    /// Arguments put before an agent's filter, so it lands where the runner
    /// reads a test name. The filter itself is always one argv element.
    pub fn filter_flag(&self) -> Option<&'static str> {
        match self {
            Runner::Pytest => Some("-k"),
            Runner::GoTest => Some("-run"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    pub name: String,
    pub kind: CheckKind,
    pub command: Vec<String>,
    /// Folder relative to the project root the check runs in, for workspaces.
    #[serde(default)]
    pub package: Option<String>,
    #[serde(default)]
    pub runner: Option<Runner>,
    /// Report flags the runner already has, added after `command`.
    #[serde(default)]
    pub report_flags: Vec<String>,
    pub reading: Reading,
    #[serde(default)]
    pub allow_filter: bool,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "yes")]
    pub cache: bool,
    #[serde(default = "yes")]
    pub on: bool,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn yes() -> bool {
    true
}

impl Check {
    /// What an agent passes to `run_check`: the id without its package.
    pub fn call_name(&self) -> &str {
        self.id.rsplit('.').next().unwrap_or(&self.id)
    }

    pub fn is_custom(&self) -> bool {
        self.id.starts_with(CUSTOM_PREFIX)
    }

    pub fn runner(&self) -> Runner {
        self.runner.unwrap_or(Runner::Unknown)
    }

    /// The full argv: command, report flags with `report` in place of
    /// [`REPORT`], then the filter as one element. npm gets `--` before the
    /// extras so they reach the script.
    pub fn argv(&self, report: &str, filter: Option<&str>) -> Vec<String> {
        let mut argv = self.command.clone();
        let mut extra: Vec<String> = self
            .report_flags
            .iter()
            .map(|f| f.replace(REPORT, report))
            .collect();
        if let Some(filter) = filter {
            extra.extend(self.runner().filter_flag().map(str::to_string));
            extra.push(filter.to_string());
        }
        let npm_run = self.command.first().is_some_and(|c| c == "npm")
            && self.command.get(1).is_some_and(|c| c == "run");
        if npm_run && !extra.is_empty() && !self.command.iter().any(|c| c == "--") {
            argv.push("--".into());
        }
        argv.extend(extra);
        argv
    }

    /// What an agent passes as `package`: a Cargo member's crate name, else
    /// the folder.
    pub fn package_name(&self) -> Option<&str> {
        let folder = self.package.as_deref()?;
        let krate = self
            .command
            .windows(2)
            .find(|w| w[0] == "-p")
            .map(|w| w[1].as_str());
        Some(krate.unwrap_or(folder))
    }

    /// The commands Block denies: the check's own, and for a package
    /// manager's `run <script>` the short form too, like `pnpm test`.
    pub fn block_forms(&self) -> Vec<String> {
        let mut forms = vec![self.command.join(" ")];
        if let [pm, run, script, rest @ ..] = self.command.as_slice()
            && run == "run"
            && matches!(pm.as_str(), "pnpm" | "npm" | "yarn" | "bun")
            && (pm != "npm" || matches!(script.as_str(), "test" | "start" | "stop" | "restart"))
        {
            let mut short = vec![pm.as_str(), script.as_str()];
            short.extend(rest.iter().map(String::as_str));
            forms.push(short.join(" "));
        }
        forms
    }

    /// Whether the check writes a report file Crew should read.
    pub fn writes_report(&self) -> bool {
        self.report_flags.iter().any(|f| f.contains(REPORT))
            || (self.runner() == Runner::Jest && self.reading == Reading::Structured)
    }
}

/// Something optional that would make a check's results smaller or more
/// exact. It only ever runs when the person clicks Install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub id: String,
    pub check_id: String,
    pub text: String,
    pub command: Vec<String>,
    /// Files the command is expected to change, relative to the project root.
    pub changes: Vec<String>,
    pub reading_after: Reading,
    /// The runner the check needs and can't find; the check is off until then.
    #[serde(default)]
    pub missing: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Running,
    Passed,
    Failed,
    /// Stopped by its time limit, by the run stopping, or from Activity.
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunKind {
    /// Run by Crew through a tool.
    Check,
    /// Run by the agent in its own shell.
    Shell,
    /// A picture the agent looked at through view_image.
    Image,
}

impl CheckRunKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckRunKind::Check => "check",
            CheckRunKind::Shell => "shell",
            CheckRunKind::Image => "image",
        }
    }
}

/// One check, as Activity and Usage see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// Unique in its thread, such as `test-3`; names the log too.
    pub key: String,
    pub run: RunId,
    pub thread: ThreadId,
    pub project: ProjectId,
    pub check_id: String,
    pub name: String,
    pub tool: String,
    pub kind: CheckRunKind,
    pub started_at_ms: i64,
    pub secs: u64,
    pub state: CheckState,
    pub cached: bool,
    pub timed_out: bool,
    pub reading: Reading,
    pub tokens_full: u64,
    pub tokens_summary: u64,
    #[serde(default)]
    pub log: Option<String>,
    /// What the agent got back. Empty while running.
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub failures: usize,
    /// Tests or problems counted, when the runner said.
    #[serde(default)]
    pub total: u64,
    /// Why the check couldn't start, such as a missing script.
    #[serde(default)]
    pub cant_start: Option<String>,
    /// A shell run the agent was reminded about.
    #[serde(default)]
    pub reminded: bool,
    /// The command as run, with the agent's filter.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default)]
    pub log_lines: u64,
    #[serde(default)]
    pub warnings: u64,
}

/// How an agent treats test runs in its own shell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellChecks {
    /// Let them run.
    Let,
    /// Let them run, and remind the agent to use the tools next time.
    #[default]
    Remind,
    /// Deny them where the CLI can.
    Block,
}

impl ShellChecks {
    /// What Crew can do on `runtime`: Codex has no deny rules, so Block reminds there.
    pub fn on(self, runtime: &crate::agent::Runtime) -> ShellChecks {
        match (self, runtime) {
            (ShellChecks::Block, crate::agent::Runtime::Codex) => ShellChecks::Remind,
            (mode, _) => mode,
        }
    }
}

pub const CODEX_CANT_BLOCK: &str = "Codex can't block shell commands, so Crew reminds instead";

/// The Activity note under a shell run Crew reminded the agent about.
pub fn reminded_note(tool: &str) -> String {
    format!("Crew reminded the agent to use {tool} next time.")
}

/// The line the agent's next prompt starts with after a shell run.
pub fn reminder_line(shell: &str, tool: &str) -> String {
    format!(
        "Last turn you ran {shell} in the shell. Use {tool} instead; it returns a short summary."
    )
}

/// The words of a command, with `run` dropped after a package manager, so
/// `pnpm test` and `pnpm run test` read the same.
fn command_words(command: &str) -> Vec<&str> {
    let mut words: Vec<&str> = command.split_whitespace().collect();
    if words.len() > 2 && matches!(words[0], "pnpm" | "npm" | "yarn" | "bun") && words[1] == "run" {
        words.remove(1);
    }
    words
}

/// Whether `shell`, one command line the agent ran, runs `check`'s command.
/// Each part between `&&`, `||`, `;` and `|` is compared on its own.
pub fn shell_runs(check: &str, shell: &str) -> bool {
    let want = command_words(check);
    if want.is_empty() {
        return false;
    }
    shell
        .split(['&', '|', ';', '\n'])
        .map(command_words)
        .any(|words| words.len() >= want.len() && words[..want.len()] == want[..])
}

pub const DEFAULT_SCREENSHOT_PX: u32 = 1280;

/// An agent's check settings, kept beside its spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentChecks {
    pub on: bool,
    pub shell: ShellChecks,
    /// The longest side of pictures the agent looks at through view_image.
    pub screenshot_px: u32,
    pub jpeg: bool,
    /// view_image may crop to an area.
    pub crop: bool,
}

impl Default for AgentChecks {
    fn default() -> Self {
        AgentChecks {
            on: true,
            shell: ShellChecks::Remind,
            screenshot_px: DEFAULT_SCREENSHOT_PX,
            jpeg: true,
            crop: true,
        }
    }
}

/// Roughly what a picture costs a model: fitted in 1568 px, a token per 750 pixels.
pub fn image_tokens(width: u32, height: u32) -> u64 {
    let long = width.max(height).max(1) as f64;
    let scale = (1568.0 / long).min(1.0);
    let (w, h) = (width as f64 * scale, height as f64 * scale);
    (w * h / 750.0).round() as u64
}
