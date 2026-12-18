//! Never reads a CLI's credentials or config: only runs its version, sign-in status, models,
//! update and mcp commands, and for Codex `model/list` on a short-lived `codex app-server`.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crew_core::agent::Runtime;
use crew_core::codex::CodexConn;
use crew_core::codex::proto::{InitializeParams, ModelListResponse, method};
use crew_proto::{ModelInfo, RuntimeInfo};
use nix::unistd::Pid;
use tokio::process::Command;

use crate::runner::Group;
use crate::service::{CliBins, log};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Claude Code takes these aliases and maps them to the latest model of each family.
const CLAUDE_MODELS: [(&str, &str); 3] =
    [("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku")];

/// How Crew asks a CLI whether it's signed in. Never by reading its credentials.
#[derive(Debug, Clone, Copy)]
pub enum SignInProbe {
    /// `claude auth status`: exit code, and `"loggedIn": false` when out.
    ClaudeAuthStatus,
    /// `codex login status`: exit code only.
    CodexLoginStatus,
    /// Exit code of this command.
    ExitCode(&'static [&'static str]),
    /// The models command says "not authenticated" when signed out.
    FromModels,
}

#[derive(Debug, Clone, Copy)]
pub enum ModelsProbe {
    /// Claude Code's aliases, known without asking.
    Fixed,
    /// `model/list` on a short-lived `codex app-server`.
    CodexAppServer,
    /// Lines such as `  * grok-4.7 (default)` or `  - grok-4.6`.
    Bulleted(&'static [&'static str]),
    /// Lines of `<id>\t<label>`.
    Tabbed(&'static [&'static str]),
}

/// The CLI's own MCP commands. Crew's server is always named `crew`.
#[derive(Debug, Clone, Copy)]
pub struct McpCmds {
    /// Up to the name.
    pub add: &'static [&'static str],
    /// Its flag for an environment variable of the server.
    pub env_flag: &'static str,
    /// Claude's `-e` takes several values, so it goes after the name.
    pub env_after_name: bool,
    /// Whether the server's command goes after `--`.
    pub dash_dash: bool,
    /// Up to the name.
    pub remove: &'static [&'static str],
    /// Lists the entries, or shows the `crew` one.
    pub list: &'static [&'static str],
}

/// Where a CLI's newest version can be read without installing anything.
#[derive(Debug, Clone, Copy)]
pub enum UpdateCheck {
    /// A command of the CLI's own that only checks.
    Command(&'static [&'static str]),
    /// The public address the CLI's own updater reads, compared with
    /// its `--version`.
    Feed {
        url: &'static str,
        read: FeedVersion,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum FeedVersion {
    /// The body is the version.
    Text,
    /// The version is the string at this path in a JSON body.
    Json(&'static [&'static str]),
}

#[derive(Debug, Clone)]
pub struct CliSpec {
    pub runtime: Runtime,
    pub bin: &'static str,
    pub env_override: &'static str,
    pub version: &'static [&'static str],
    pub signed_in: SignInProbe,
    pub models: ModelsProbe,
    /// How to learn the newest version without installing it.
    pub update_check: Option<UpdateCheck>,
    pub upgrade: &'static [&'static str],
    pub mcp: McpCmds,
    pub install_url: &'static str,
}

const SPECS: [CliSpec; 4] = [
    CliSpec {
        runtime: Runtime::ClaudeCode,
        bin: "claude",
        env_override: "CREW_CLAUDE_BIN",
        version: &["--version"],
        signed_in: SignInProbe::ClaudeAuthStatus,
        models: ModelsProbe::Fixed,
        update_check: Some(UpdateCheck::Feed {
            url: "https://downloads.claude.ai/claude-code-releases/latest",
            read: FeedVersion::Text,
        }),
        upgrade: &["update"],
        mcp: McpCmds {
            add: &["mcp", "add", "-s", "user"],
            env_flag: "-e",
            env_after_name: true,
            dash_dash: true,
            remove: &["mcp", "remove", "-s", "user"],
            list: &["mcp", "get", "crew"],
        },
        install_url: "https://docs.claude.com/en/docs/claude-code/setup",
    },
    CliSpec {
        runtime: Runtime::Codex,
        bin: "codex",
        env_override: "CREW_CODEX_BIN",
        version: &["--version"],
        signed_in: SignInProbe::CodexLoginStatus,
        models: ModelsProbe::CodexAppServer,
        update_check: Some(UpdateCheck::Feed {
            url: "https://registry.npmjs.org/@openai%2fcodex/latest",
            read: FeedVersion::Json(&["version"]),
        }),
        upgrade: &["update"],
        mcp: McpCmds {
            add: &["mcp", "add"],
            env_flag: "--env",
            env_after_name: false,
            dash_dash: true,
            remove: &["mcp", "remove"],
            list: &["mcp", "list", "--json"],
        },
        install_url: "https://github.com/openai/codex",
    },
    CliSpec {
        runtime: Runtime::Grok,
        bin: "grok",
        env_override: "CREW_GROK_BIN",
        version: &["--version"],
        signed_in: SignInProbe::FromModels,
        models: ModelsProbe::Bulleted(&["models"]),
        update_check: Some(UpdateCheck::Command(&["update", "--check", "--json"])),
        upgrade: &["update"],
        mcp: McpCmds {
            add: &["mcp", "add"],
            env_flag: "-e",
            env_after_name: false,
            dash_dash: true,
            remove: &["mcp", "remove"],
            list: &["mcp", "list", "--json"],
        },
        install_url: "https://x.ai/cli",
    },
    CliSpec {
        runtime: Runtime::Gemini,
        bin: "agy",
        env_override: "CREW_AGY_BIN",
        version: &["--version"],
        signed_in: SignInProbe::ExitCode(&["login", "--status"]),
        models: ModelsProbe::Tabbed(&["models"]),
        update_check: Some(UpdateCheck::Feed {
            url: "https://antigravity.google/api/releases.json",
            read: FeedVersion::Json(&["latest", "cli", "version"]),
        }),
        upgrade: &["update"],
        mcp: McpCmds {
            add: &["mcp", "add"],
            env_flag: "-e",
            env_after_name: false,
            dash_dash: true,
            remove: &["mcp", "remove"],
            list: &["mcp", "list"],
        },
        install_url: "https://antigravity.google/docs/cli/install",
    },
];

impl CliSpec {
    /// `args` after the command name, as shown to people.
    pub fn command(&self, args: &[&str]) -> Vec<String> {
        std::iter::once(self.bin)
            .chain(args.iter().copied())
            .map(String::from)
            .collect()
    }
}

pub fn spec(r: &Runtime) -> &'static CliSpec {
    match r {
        Runtime::ClaudeCode => &SPECS[0],
        Runtime::Codex => &SPECS[1],
        Runtime::Grok => &SPECS[2],
        Runtime::Gemini => &SPECS[3],
    }
}

/// Claude Code, Codex, Grok, then Gemini, probed at once. A binary that
/// is found counts as installed, even if `--version` fails.
pub async fn detect(bins: &CliBins) -> Vec<RuntimeInfo> {
    let probes = Runtime::ALL.map(|r| {
        let bin = bin_of(&r, bins);
        async move { probe(spec(&r), &bin).await }
    });
    let [a, b, c, d] = probes;
    let (a, b, c, d) = tokio::join!(a, b, c, d);
    vec![a, b, c, d]
}

/// The binary runs and probes use: the override, its env var, or its name on `PATH`.
pub fn bin_of(r: &Runtime, bins: &CliBins) -> PathBuf {
    let set = match r {
        Runtime::ClaudeCode => &bins.claude,
        Runtime::Codex => &bins.codex,
        Runtime::Grok => &bins.grok,
        Runtime::Gemini => &bins.agy,
    };
    let spec = spec(r);
    set.clone()
        .unwrap_or_else(|| match std::env::var_os(spec.env_override) {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => PathBuf::from(spec.bin),
        })
}

fn names(bins: &CliBins) -> (PathBuf, PathBuf) {
    (
        bin_of(&Runtime::ClaudeCode, bins),
        bin_of(&Runtime::Codex, bins),
    )
}

pub(crate) fn claude_bin(bins: &CliBins) -> PathBuf {
    names(bins).0
}

/// `None` if it couldn't tell.
pub(crate) async fn claude_signed_in(bin: &Path) -> Option<bool> {
    run(bin, &["auth", "status"], false)
        .await
        .and_then(signed_in)
}

pub(crate) fn codex_bin(bins: &CliBins) -> PathBuf {
    bin_of(&Runtime::Codex, bins)
}

fn claude_models() -> Vec<ModelInfo> {
    CLAUDE_MODELS
        .iter()
        .map(|(id, label)| ModelInfo {
            id: id.to_string(),
            label: label.to_string(),
        })
        .collect()
}

/// Without running them: no version, sign-in or listed models.
pub fn found(bins: &CliBins) -> Vec<RuntimeInfo> {
    Runtime::ALL
        .into_iter()
        .map(|runtime| {
            let spec = spec(&runtime);
            let path = find(&bin_of(&runtime, bins));
            let mut info = RuntimeInfo::missing(runtime);
            info.installed = path.is_some();
            info.path = path.map(|p| p.to_string_lossy().into_owned());
            info.install_url = spec.install_url.into();
            info.checks_updates = spec.update_check.is_some();
            info.cli = spec.bin.into();
            info.upgrade_command = spec.command(spec.upgrade);
            if let ModelsProbe::Fixed = spec.models {
                info.models = claude_models();
            }
            info
        })
        .collect()
}

/// Whether Codex is signed in, from the exit code of `codex login status`.
/// Its output is never read. `None` if it didn't answer in time; an error
/// if it couldn't start.
pub(crate) async fn codex_signed_in(bin: &Path) -> io::Result<Option<bool>> {
    let status = Command::new(bin)
        .args(["login", "status"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(TIMEOUT, status).await {
        Ok(status) => Ok(Some(status?.success())),
        Err(_) => Ok(None),
    }
}

/// The models a short-lived `codex app-server` lists, minus hidden ones.
/// Empty if it fails or takes too long. Its process group is killed after.
pub(crate) async fn codex_models(bin: &Path) -> Vec<ModelInfo> {
    let mut cmd = Command::new(bin);
    cmd.arg("app-server").stderr(Stdio::null()).process_group(0);
    let (conn, _incoming) = match CodexConn::spawn(cmd) {
        Ok(spawned) => spawned,
        Err(e) => {
            log(format!("couldn't start `codex app-server`: {e}"));
            return vec![];
        }
    };
    let mut group = Group(conn.pid().map(|p| Pid::from_raw(p as i32)));
    let list = async {
        conn.initialize(&InitializeParams::crew(env!("CARGO_PKG_VERSION")))
            .await?;
        conn.call::<_, ModelListResponse>(method::MODEL_LIST, &serde_json::json!({}))
            .await
    };
    let listed = tokio::time::timeout(TIMEOUT, list).await;
    group.kill();
    match listed {
        Ok(Ok(list)) => list
            .data
            .into_iter()
            .filter(|m| !m.hidden && !m.id.is_empty())
            .map(|m| ModelInfo {
                label: if m.display_name.trim().is_empty() {
                    m.id.clone()
                } else {
                    m.display_name
                },
                id: m.id,
            })
            .collect(),
        Ok(Err(e)) => {
            log(format!("couldn't list the Codex models: {e}"));
            vec![]
        }
        Err(_) => {
            log(format!(
                "Codex didn't list its models within {} s",
                TIMEOUT.as_secs()
            ));
            vec![]
        }
    }
}

struct Ran {
    ok: bool,
    stdout: String,
    /// Kept only when stdout is.
    stderr: String,
}

/// Runs `bin args` with a time limit. With `keep_success` false, the
/// output of a command that succeeds is dropped unread.
async fn run(bin: &Path, args: &[&str], keep_success: bool) -> Option<Ran> {
    run_in(bin, args, keep_success, None).await
}

async fn run_in(bin: &Path, args: &[&str], keep_success: bool, cwd: Option<&Path>) -> Option<Ran> {
    let mut cmd = Command::new(bin);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(TIMEOUT, child).await.ok()?.ok()?;
    let ok = out.status.success();
    let text = |b: &[u8]| {
        if ok && !keep_success {
            String::new()
        } else {
            String::from_utf8_lossy(b).into_owned()
        }
    };
    Some(Ran {
        ok,
        stdout: text(&out.stdout),
        stderr: text(&out.stderr),
    })
}

/// Exit status and stdout of `bin args`, within the time limit.
pub(crate) async fn run_cmd(bin: &Path, args: &[&str]) -> Option<(bool, String)> {
    run(bin, args, true).await.map(|r| (r.ok, r.stdout))
}

/// Like [`run_cmd`] with stderr after stdout, run in `cwd` if given.
pub(crate) async fn run_cmd_all(
    bin: &Path,
    args: &[&str],
    cwd: Option<&Path>,
) -> Option<(bool, String)> {
    run_in(bin, args, true, cwd)
        .await
        .map(|r| (r.ok, format!("{}{}", r.stdout, r.stderr)))
}

/// The CLI's `--version`, and nothing else.
pub(crate) async fn version_of(spec: &CliSpec, bin: &Path) -> Option<String> {
    match run_cmd(bin, spec.version).await {
        Some((true, out)) => parse_version(&out),
        _ => None,
    }
}

pub(crate) async fn probe_one(r: &Runtime, bins: &CliBins) -> RuntimeInfo {
    probe(spec(r), &bin_of(r, bins)).await
}

async fn probe(spec: &CliSpec, bin: &Path) -> RuntimeInfo {
    let mut info = RuntimeInfo::missing(spec.runtime.clone());
    info.install_url = spec.install_url.into();
    info.checks_updates = spec.update_check.is_some();
    info.cli = spec.bin.into();
    info.upgrade_command = spec.command(spec.upgrade);
    // Claude Code's are known without asking it.
    if let ModelsProbe::Fixed = spec.models {
        info.models = claude_models();
    }
    let Some(path) = find(bin) else {
        return info;
    };
    // The version alongside the rest, so a slow CLI takes at most two
    // time limits: models are listed only once it's signed in.
    let (version, (signed_in, models)) = tokio::join!(
        run(&path, spec.version, true),
        sign_in_and_models(spec, &path)
    );
    // The binary is there even if it won't say its version, as a stuck or
    // stubbed CLI may not.
    info.version = match version {
        Some(ran) if ran.ok => parse_version(&ran.stdout),
        Some(_) => {
            log(format!("`{} --version` failed", path.display()));
            None
        }
        None => {
            log(format!(
                "`{} --version` didn't answer within {} s",
                path.display(),
                TIMEOUT.as_secs()
            ));
            None
        }
    };
    info.installed = true;
    info.signed_in = signed_in;
    info.path = Some(path.to_string_lossy().into_owned());
    info.models = models;
    info
}

async fn sign_in_and_models(spec: &CliSpec, path: &Path) -> (Option<bool>, Vec<ModelInfo>) {
    let signed_in = match spec.signed_in {
        SignInProbe::ClaudeAuthStatus => claude_signed_in(path).await,
        SignInProbe::CodexLoginStatus => codex_signed_in(path).await.ok().flatten(),
        SignInProbe::ExitCode(args) => run(path, args, false).await.map(|r| r.ok),
        SignInProbe::FromModels => {
            let (ModelsProbe::Bulleted(args) | ModelsProbe::Tabbed(args)) = spec.models else {
                return (None, Vec::new());
            };
            let Some(ran) = run(path, args, true).await else {
                return (None, Vec::new());
            };
            let said = format!("{}{}", ran.stdout, ran.stderr).to_ascii_lowercase();
            if said.contains("not authenticated") || said.contains("not logged in") {
                return (Some(false), Vec::new());
            }
            let models = parse_models(spec.models, &ran.stdout);
            return (ran.ok.then_some(true), models);
        }
    };
    let models = match (signed_in, spec.models) {
        (_, ModelsProbe::Fixed) => claude_models(),
        (Some(false), _) => Vec::new(),
        (_, ModelsProbe::CodexAppServer) => codex_models(path).await,
        (_, ModelsProbe::Bulleted(args) | ModelsProbe::Tabbed(args)) => {
            match run(path, args, true).await {
                Some(ran) if ran.ok => parse_models(spec.models, &ran.stdout),
                _ => Vec::new(),
            }
        }
    };
    (signed_in, models)
}

fn parse_models(how: ModelsProbe, stdout: &str) -> Vec<ModelInfo> {
    let model = |id: &str, label: &str| ModelInfo {
        id: id.to_string(),
        label: label.to_string(),
    };
    match how {
        ModelsProbe::Bulleted(_) => stdout
            .lines()
            .filter_map(|l| {
                let l = l.trim_start();
                let rest = l.strip_prefix("* ").or_else(|| l.strip_prefix("- "))?;
                let id = rest.split_whitespace().next()?;
                Some(model(id, id))
            })
            .collect(),
        ModelsProbe::Tabbed(_) => stdout
            .lines()
            .filter_map(|l| {
                let (id, label) = l.split_once('\t')?;
                let id = id.trim();
                (!id.is_empty()).then(|| model(id, label.trim()))
            })
            .collect(),
        ModelsProbe::Fixed | ModelsProbe::CodexAppServer => Vec::new(),
    }
}

/// `claude auth status` exits 0 when signed in. When signed out it exits
/// 1 and prints `"loggedIn": false`. Anything else, such as a CLI without
/// the command, is unknown.
fn signed_in(ran: Ran) -> Option<bool> {
    if ran.ok {
        return Some(true);
    }
    let json: serde_json::Value = serde_json::from_str(&ran.stdout).ok()?;
    (json.get("loggedIn")? == false).then_some(false)
}

/// The first version number in the output, such as `2.1.0` in `2.1.0 (Claude Code)`, `codex-cli
/// 0.1.0` or `{"version":"1.0.104"}`, with any `-beta.1` after it. A CLI that prints none has no
/// version shown, rather than its raw output.
/// A version printed as its own word, or as a JSON line's `version`. Numbers inside other
/// output, like a turn's `"total_cost_usd":0.12`, are not versions.
fn parse_version(stdout: &str) -> Option<String> {
    stdout.lines().map(str::trim).find_map(|line| {
        if line.starts_with('{') {
            let json: serde_json::Value = serde_json::from_str(line).ok()?;
            return json["version"].as_str().and_then(version_word);
        }
        line.split_whitespace()
            .map(|w| w.trim_matches(|c| matches!(c, '(' | ')' | ',' | ';')))
            .find_map(version_word)
    })
}

fn version_word(w: &str) -> Option<String> {
    let w = w.strip_prefix('v').unwrap_or(w);
    let core = w.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    let ok = parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    ok.then(|| w.trim_end_matches(['.', '-', '+']).to_string())
}

fn find(bin: &Path) -> Option<PathBuf> {
    if bin.components().count() > 1 {
        return bin.is_file().then(|| bin.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(bin))
        .find(|p| is_executable(p))
}

pub(crate) fn find_bin(bin: &Path) -> Option<PathBuf> {
    find(bin)
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_parsed() {
        assert_eq!(
            parse_version("2.1.330 (Claude Code)\n").as_deref(),
            Some("2.1.330")
        );
        assert_eq!(
            parse_version("codex-cli 0.165.0\n").as_deref(),
            Some("0.165.0")
        );
        assert_eq!(parse_version("dev build\n").as_deref(), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn version_line_never_shows_raw_json() {
        assert_eq!(
            parse_version("{\"version\":\"1.0.104\",\"commit\":\"abc\"}\n").as_deref(),
            Some("1.0.104")
        );
        assert_eq!(
            parse_version("Antigravity CLI\nversion: 1.5.22-beta.1\n").as_deref(),
            Some("1.5.22-beta.1")
        );
        assert_eq!(parse_version("{\"ok\":true}\n"), None);
        assert_eq!(parse_version("grok v1.0.104\n").as_deref(), Some("1.0.104"));
    }

    /// A CLI that ignores `--version` and runs a turn has no version, not its cost.
    #[test]
    fn a_number_inside_other_output_is_no_version() {
        let turn = "{\"type\":\"result\",\"total_cost_usd\":0.12,\"usage\":{}}\n";
        assert_eq!(parse_version(turn), None);
        assert_eq!(parse_version("cost=0.12\n"), None);
        assert_eq!(parse_version("took 1.5s\n"), None);
    }

    #[tokio::test]
    async fn output_of_a_success_is_kept_only_when_asked() {
        let echo = Path::new("/bin/echo");
        let kept = run(echo, &["hi"], true).await.unwrap();
        assert!(kept.ok);
        assert_eq!(kept.stdout, "hi\n");
        let dropped = run(echo, &["hi"], false).await.unwrap();
        assert!(dropped.ok);
        assert_eq!(dropped.stdout, "");
        let failed = run(Path::new("/bin/sh"), &["-c", "echo no; exit 1"], false)
            .await
            .unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.stdout, "no\n");
    }

    #[test]
    fn sign_in_comes_from_the_exit_code() {
        let ran = |ok: bool, stdout: &str| Ran {
            ok,
            stdout: stdout.into(),
            stderr: String::new(),
        };
        assert_eq!(signed_in(ran(true, "")), Some(true));
        assert_eq!(signed_in(ran(false, r#"{"loggedIn":false}"#)), Some(false));
        assert_eq!(signed_in(ran(false, "error: unknown command 'auth'")), None);
        assert_eq!(signed_in(ran(false, r#"{"loggedIn":true}"#)), None);
    }
}
