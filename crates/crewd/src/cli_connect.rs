//! Connects a CLI to Crew: Crew's control MCP server in the CLI's own config,
//! written only by the CLI's own `mcp add` and `mcp remove`.

use std::path::{Path, PathBuf};

use crew_core::agent::Runtime;
use crew_proto::{ConnectScopes, CrewMcp};

use crate::runtimes::{run_cmd, run_cmd_all, spec};

/// The name of Crew's entry in every CLI's config.
pub const NAME: &str = "crew";

/// The exact command shown in the Connect dialog.
pub fn connect_command(r: &Runtime, crew_mcp: &Path, scopes: &ConnectScopes) -> Vec<String> {
    connect_argv(r, crew_mcp, None, scopes)
}

/// With `crew_home`, the server is told where Crew keeps its data, for a
/// Crew that doesn't use `~/.crew`.
pub fn connect_argv(
    r: &Runtime,
    crew_mcp: &Path,
    crew_home: Option<&Path>,
    scopes: &ConnectScopes,
) -> Vec<String> {
    let spec = spec(r);
    let mcp = &spec.mcp;
    let env = crew_home.map(|home| {
        [
            mcp.env_flag.to_string(),
            format!("CREW_HOME={}", home.display()),
        ]
    });
    let mut argv = vec![spec.bin.to_string()];
    argv.extend(mcp.add.iter().map(|s| s.to_string()));
    if !mcp.env_after_name {
        argv.extend(env.clone().into_iter().flatten());
    }
    argv.push(NAME.into());
    if mcp.env_after_name {
        argv.extend(env.into_iter().flatten());
    }
    if mcp.dash_dash {
        argv.push("--".into());
    }
    argv.push(crew_mcp.to_string_lossy().into_owned());
    argv.push("--control".into());
    argv.push("--tools".into());
    argv.push(tools(scopes));
    argv
}

fn tools(scopes: &ConnectScopes) -> String {
    [
        (scopes.read, "read"),
        (scopes.work, "work"),
        (scopes.window, "window"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, name)| *name)
    .collect::<Vec<_>>()
    .join(",")
}

pub fn disconnect_command(r: &Runtime) -> Vec<String> {
    let spec = spec(r);
    let mut argv = vec![spec.bin.to_string()];
    argv.extend(spec.mcp.remove.iter().map(|s| s.to_string()));
    argv.push(NAME.into());
    argv
}

/// What `mcp list` says of the `crew` entry: `Some(None)` when there is
/// none, `None` when it can't tell.
async fn listed(r: &Runtime, bin: &Path) -> Option<Option<PathBuf>> {
    let (ok, out) = run_cmd_listing(bin, spec(r).mcp.list).await?;
    parse_listed(r, ok, &out)
}

/// `claude mcp get` health-checks the entry in a trusted folder, so it runs
/// where nothing is trusted.
async fn run_cmd_listing(bin: &Path, args: &[&str]) -> Option<(bool, String)> {
    run_cmd_all(bin, args, Some(&std::env::temp_dir())).await
}

fn parse_listed(r: &Runtime, ok: bool, out: &str) -> Option<Option<PathBuf>> {
    let path = |s: &str| Some(Some(PathBuf::from(s)));
    match r {
        Runtime::ClaudeCode => {
            if out.contains("No MCP server named") {
                return Some(None);
            }
            if !ok {
                return None;
            }
            let line = out
                .lines()
                .find_map(|l| l.trim().strip_prefix("Command:"))?;
            path(line.trim())
        }
        Runtime::Codex | Runtime::Grok => {
            if !ok {
                return None;
            }
            let list: Vec<serde_json::Value> = serde_json::from_str(out.trim()).ok()?;
            let Some(entry) = list.iter().find(|e| e["name"] == NAME) else {
                return Some(None);
            };
            let command = entry["command"]
                .as_str()
                .or_else(|| entry["transport"]["command"].as_str())
                .unwrap_or_default();
            path(command)
        }
        Runtime::Gemini => {
            if !ok {
                return None;
            }
            // `crew  stdio  enabled  <command> <args…>`
            let line = out
                .lines()
                .find(|l| l.split_whitespace().next() == Some(NAME));
            let Some(line) = line else {
                return Some(None);
            };
            // The first three columns have no spaces; a path may, so the
            // command runs to its first flag.
            let mut rest = line.trim_start();
            for _ in 0..3 {
                rest = rest
                    .split_once(char::is_whitespace)
                    .map_or("", |(_, r)| r)
                    .trim_start();
            }
            path(rest.split(" -").next().unwrap_or_default().trim_end())
        }
    }
}

/// `ours` is the crew-mcp this Crew would add. Without it, any entry
/// whose command exists counts as connected.
pub async fn crew_mcp_state(r: &Runtime, bin: &Path, ours: Option<&Path>) -> CrewMcp {
    match listed(r, bin).await {
        None => CrewMcp::Unknown,
        Some(None) => CrewMcp::NotConnected,
        Some(Some(command)) => {
            let same = ours.is_none_or(|ours| same_file(&command, ours));
            if same && command.is_file() {
                CrewMcp::Connected
            } else {
                CrewMcp::Stale
            }
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// Replaces any `crew` entry, so there is never a second one.
pub async fn connect(
    r: &Runtime,
    bin: &Path,
    crew_mcp: &Path,
    crew_home: Option<&Path>,
    scopes: &ConnectScopes,
) -> Result<(), String> {
    if scopes
        == &(ConnectScopes {
            read: false,
            work: false,
            window: false,
        })
    {
        return Err("Pick at least one kind of tool.".into());
    }
    if let Some(Some(_)) = listed(r, bin).await {
        disconnect(r, bin).await?;
    }
    let argv = connect_argv(r, crew_mcp, crew_home, scopes);
    exec(bin, &argv[1..]).await
}

pub async fn disconnect(r: &Runtime, bin: &Path) -> Result<(), String> {
    exec(bin, &disconnect_command(r)[1..]).await
}

async fn exec(bin: &Path, args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match run_cmd(bin, &args).await {
        Some((true, _)) => Ok(()),
        Some((false, out)) => Err(format!(
            "`{} {}` failed. {}",
            bin.display(),
            args.join(" "),
            out.trim()
        )),
        None => Err(format!("`{}` didn't answer in time.", bin.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agy_command_path_may_have_spaces() {
        let list = "NAME  TYPE   STATUS   COMMAND/URL\ncrew  stdio  enabled  /Applications/My Apps/Crew.app/Contents/MacOS/crew-mcp --control --tools read,work\n";
        assert_eq!(
            parse_listed(&Runtime::Gemini, true, list),
            Some(Some(PathBuf::from(
                "/Applications/My Apps/Crew.app/Contents/MacOS/crew-mcp"
            )))
        );
    }

    #[test]
    fn listings_are_read() {
        let claude = "crew:\n  Scope: User config\n  Type: stdio\n  Command: /a/crew-mcp\n  Args: --control\n";
        assert_eq!(
            parse_listed(&Runtime::ClaudeCode, true, claude),
            Some(Some(PathBuf::from("/a/crew-mcp")))
        );
        assert_eq!(
            parse_listed(
                &Runtime::ClaudeCode,
                true,
                "No MCP server named \"crew\". Configured servers: x"
            ),
            Some(None)
        );
        let codex = r#"[{"name":"crew","transport":{"type":"stdio","command":"/a/crew-mcp"}}]"#;
        assert_eq!(
            parse_listed(&Runtime::Codex, true, codex),
            Some(Some(PathBuf::from("/a/crew-mcp")))
        );
        assert_eq!(parse_listed(&Runtime::Grok, true, "[]"), Some(None));
        assert_eq!(
            parse_listed(&Runtime::Gemini, true, "No MCP servers configured."),
            Some(None)
        );
        assert_eq!(parse_listed(&Runtime::Grok, false, ""), None);
    }

    #[test]
    fn a_crew_home_goes_where_each_cli_takes_it() {
        let home = Some(Path::new("/tmp/crew"));
        let s = ConnectScopes::default();
        let claude = connect_argv(&Runtime::ClaudeCode, Path::new("/m"), home, &s);
        assert_eq!(claude[5..8], ["crew", "-e", "CREW_HOME=/tmp/crew"]);
        let agy = connect_argv(&Runtime::Gemini, Path::new("/m"), home, &s);
        assert_eq!(agy[3..6], ["-e", "CREW_HOME=/tmp/crew", "crew"]);
        let codex = connect_argv(&Runtime::Codex, Path::new("/m"), home, &s);
        assert_eq!(codex[3], "--env");
    }
}
