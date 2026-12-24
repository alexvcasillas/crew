use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use crewd::{AlreadyRunning, ServeOptions, claude_home_from, serve};

fn non_empty(v: Option<OsString>) -> Option<OsString> {
    v.filter(|v| !v.is_empty())
}

fn options() -> Result<(PathBuf, ServeOptions), String> {
    let home = match non_empty(std::env::var_os("CREW_HOME")) {
        Some(home) => PathBuf::from(home),
        None => match non_empty(std::env::var_os("HOME")) {
            Some(h) => PathBuf::from(h).join(".crew"),
            None => return Err("Set CREW_HOME or HOME.".into()),
        },
    };
    let mut opts = ServeOptions {
        update_checks: true,
        latest: crewd::cli_updates::Latest::Web,
        ..ServeOptions::default()
    };
    if let Some(v) = non_empty(std::env::var_os("CREW_MAX_RUNS")) {
        opts.max_runs = v
            .to_str()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("CREW_MAX_RUNS must be a number above 0, got {v:?}."))?;
    }
    opts.claude_bin = non_empty(std::env::var_os("CREW_CLAUDE_BIN")).map(PathBuf::from);
    opts.codex_bin = non_empty(std::env::var_os("CREW_CODEX_BIN")).map(PathBuf::from);
    opts.grok_bin = non_empty(std::env::var_os("CREW_GROK_BIN")).map(PathBuf::from);
    opts.agy_bin = non_empty(std::env::var_os("CREW_AGY_BIN")).map(PathBuf::from);
    opts.claude_home = claude_home_from(
        std::env::var_os("CREW_CLAUDE_HOME"),
        std::env::var_os("CLAUDE_CONFIG_DIR"),
        std::env::var_os("HOME"),
    );
    opts.codex_home = non_empty(std::env::var_os("CODEX_HOME"))
        .map(PathBuf::from)
        .or_else(|| non_empty(std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".codex")));
    opts.grok_home = non_empty(std::env::var_os("GROK_HOME"))
        .map(PathBuf::from)
        .or_else(|| non_empty(std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".grok")));
    opts.usage = crewd::UsageOptions::from_env(&|k| std::env::var_os(k));
    opts.library.source = library_source();
    Ok((home, opts))
}

/// For end-to-end runs against a local copy of the library. Anything but a local URL is ignored.
fn library_source() -> Option<crewd::LibrarySource> {
    let var = |k: &str| {
        let v = std::env::var(k).ok().filter(|v| !v.is_empty())?;
        if crewd::local_url(&v) {
            Some(v)
        } else {
            eprintln!("crewd: ignoring {k}, it isn't a local URL");
            None
        }
    };
    let commit_url = var("CREW_LIBRARY_COMMIT_URL");
    let raw_base = var("CREW_LIBRARY_RAW_URL");
    let defaults = crewd::LibrarySource::default();
    (commit_url.is_some() || raw_base.is_some()).then(|| crewd::LibrarySource {
        commit_url: commit_url.unwrap_or(defaults.commit_url),
        raw_base: raw_base.unwrap_or(defaults.raw_base),
    })
}

/// `crewd debug-argv --db <copy> --agent <name> --scratch <dir> [--project <path>]`
fn debug_argv(args: &[String]) -> Result<String, String> {
    let flag = |name: &str| {
        args.windows(2)
            .find(|w| w[0] == name)
            .map(|w| PathBuf::from(&w[1]))
    };
    let need = |name: &str| flag(name).ok_or_else(|| format!("Pass {name}."));
    let (home, opts) = options()?;
    let argv = crewd::debug_argv::ArgvOptions {
        db: need("--db")?,
        agent: need("--agent")?.to_string_lossy().into_owned(),
        project: flag("--project"),
        scratch: need("--scratch")?,
        crew_home: home,
        crew_mcp_bin: opts.crew_mcp_bin,
        bins: crewd::service::CliBins {
            claude: opts.claude_bin,
            codex: opts.codex_bin,
            ..Default::default()
        },
        homes: crewd::mcp_sources::CliHomes {
            claude: opts.claude_home,
            codex: opts.codex_home,
            grok: opts.grok_home,
        },
    };
    crewd::debug_argv::argv(&argv).map_err(|e| format!("{e:#}"))
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("debug-argv") {
        return match debug_argv(&args) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("crewd: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let (home, opts) = match options() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("crewd: {e}");
            return ExitCode::FAILURE;
        }
    };
    match serve(&home, opts).await {
        Ok(()) => ExitCode::SUCCESS,
        // Not a crash, so launchd doesn't start it again.
        Err(e) if e.downcast_ref::<AlreadyRunning>().is_some() => {
            eprintln!("crewd: {e}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("crewd: {e:#}");
            ExitCode::FAILURE
        }
    }
}
