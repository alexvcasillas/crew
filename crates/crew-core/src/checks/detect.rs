//! Finding a project's checks. Only reads manifest files: never runs a CLI.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{Check, CheckKind, DEFAULT_TIMEOUT_SECS, REPORT, Reading, Runner, Suggestion};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detected {
    pub checks: Vec<Check>,
    pub suggestions: Vec<Suggestion>,
    /// Scripts that look like servers that keep running, never made checks.
    pub servers: Vec<Server>,
    /// Files detection read, so a change to one can trigger another look.
    pub manifests: Vec<(PathBuf, SystemTime)>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Server {
    pub name: String,
    pub command: String,
}

/// Scripts that start something that keeps running.
const SERVER_SCRIPTS: [&str; 5] = ["dev", "start", "serve", "watch", "preview"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(Check),
    Removed(String),
    RunnerChanged {
        id: String,
        from: Runner,
        to: Runner,
    },
}

pub fn detect(root: &Path) -> Detected {
    let path = std::env::var_os("PATH").unwrap_or_default();
    detect_in(root, &path)
}

/// `path` is searched like `$PATH` for optional tools, by looking at files.
pub fn detect_in(root: &Path, path: &OsStr) -> Detected {
    let mut found = Detected::default();
    node(root, &mut found);
    cargo(root, path, &mut found);
    python(root, path, &mut found);
    go(root, &mut found);
    make(root, &mut found);
    found
}

pub fn reconcile(stored: &[Check], fresh: &Detected) -> Vec<Change> {
    let mut changes = Vec::new();
    for check in &fresh.checks {
        match stored.iter().find(|s| s.id == check.id) {
            None => changes.push(Change::Added(check.clone())),
            Some(old) if old.runner() != check.runner() => changes.push(Change::RunnerChanged {
                id: check.id.clone(),
                from: old.runner(),
                to: check.runner(),
            }),
            Some(_) => {}
        }
    }
    for old in stored {
        if !old.is_custom() && !fresh.checks.iter().any(|c| c.id == old.id) {
            changes.push(Change::Removed(old.id.clone()));
        }
    }
    changes
}

fn read(path: &Path, found: &mut Detected) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    found.manifests.push((path.to_path_buf(), mtime));
    Some(text)
}

fn check(id: String, name: &str, kind: CheckKind, command: Vec<String>) -> Check {
    Check {
        id,
        name: name.to_string(),
        kind,
        command,
        package: None,
        runner: None,
        report_flags: Vec::new(),
        reading: Reading::Basic,
        allow_filter: false,
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        cache: true,
        on: true,
    }
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn id_for(package: Option<&str>, name: &str) -> String {
    match package {
        Some(pkg) => {
            let slug = crate::slug::slugify(pkg, &|_| false);
            format!("{slug}.{name}")
        }
        None => name.to_string(),
    }
}

fn taken(found: &Detected, kind: CheckKind, package: Option<&str>) -> bool {
    found
        .checks
        .iter()
        .any(|c| c.kind == kind && c.package.as_deref() == package && kind != CheckKind::Other)
}

// --- JavaScript ---

#[derive(Clone, Copy, PartialEq)]
enum Pm {
    Pnpm,
    Yarn,
    Bun,
    Npm,
}

impl Pm {
    fn find(root: &Path) -> (Pm, Option<&'static str>) {
        for (file, pm) in [
            ("pnpm-lock.yaml", Pm::Pnpm),
            ("yarn.lock", Pm::Yarn),
            ("bun.lockb", Pm::Bun),
            ("bun.lock", Pm::Bun),
            ("package-lock.json", Pm::Npm),
        ] {
            if root.join(file).is_file() {
                return (pm, Some(file));
            }
        }
        (Pm::Npm, None)
    }

    fn bin(self) -> &'static str {
        match self {
            Pm::Pnpm => "pnpm",
            Pm::Yarn => "yarn",
            Pm::Bun => "bun",
            Pm::Npm => "npm",
        }
    }

    fn add_dev(self, package: Option<&str>, dep: &str) -> Vec<String> {
        let mut argv = vec![self.bin().to_string()];
        match (self, package) {
            (Pm::Pnpm, Some(pkg)) => argv.extend(strings(&["--dir", pkg])),
            (Pm::Yarn, Some(pkg)) => argv.extend(strings(&["--cwd", pkg])),
            (Pm::Bun, Some(pkg)) => argv.extend(strings(&["--cwd", pkg])),
            _ => {}
        }
        match self {
            Pm::Npm => argv.extend(strings(&["install", "--save-dev", dep])),
            Pm::Bun => argv.extend(strings(&["add", "-d", dep])),
            _ => argv.extend(strings(&["add", "-D", dep])),
        }
        if let (Pm::Npm, Some(pkg)) = (self, package) {
            argv.extend(strings(&["--workspace", pkg]));
        }
        argv
    }
}

const SCRIPTS: [(&str, &str, &str, CheckKind); 6] = [
    ("test", "tests", "Tests", CheckKind::Tests),
    ("build", "build", "Build", CheckKind::Build),
    ("lint", "lint", "Lint", CheckKind::Lint),
    ("typecheck", "typecheck", "Typecheck", CheckKind::Typecheck),
    ("e2e", "e2e", "E2E tests", CheckKind::Tests),
    ("test:e2e", "e2e", "E2E tests", CheckKind::Tests),
];

fn node(root: &Path, found: &mut Detected) {
    let Some(text) = read(&root.join("package.json"), found) else {
        return;
    };
    let Ok(manifest) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let (pm, lock) = Pm::find(root);
    scripts(&manifest, None, pm, lock, found);

    let mut packages = workspace_packages(root, &manifest, found);
    packages.sort();
    for pkg in packages {
        let Some(text) = read(&root.join(&pkg).join("package.json"), found) else {
            continue;
        };
        if let Ok(manifest) = serde_json::from_str::<Value>(&text) {
            scripts(&manifest, Some(&pkg), pm, lock, found);
        }
    }
}

fn scripts(
    manifest: &Value,
    package: Option<&str>,
    pm: Pm,
    lock: Option<&str>,
    found: &mut Detected,
) {
    let Some(scripts) = manifest.get("scripts").and_then(Value::as_object) else {
        return;
    };
    let has_dep = |dep: &str| {
        ["devDependencies", "dependencies"]
            .iter()
            .any(|k| manifest.get(k).and_then(|d| d.get(dep)).is_some())
    };
    if package.is_none() {
        for name in SERVER_SCRIPTS {
            if scripts.contains_key(name) {
                found.servers.push(Server {
                    name: name.to_string(),
                    command: format!("{} run {name}", pm.bin()),
                });
            }
        }
    }
    let mut seen = HashSet::new();
    for (script, name, label, kind) in SCRIPTS {
        let Some(body) = scripts.get(script).and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(name) {
            continue;
        }
        let id = id_for(package, name);
        let mut c = check(id, label, kind, strings(&[pm.bin(), "run", script]));
        c.package = package.map(str::to_string);
        let runner = js_runner(body, kind, &has_dep);
        c.runner = Some(runner);
        let single = !body.contains("&&") && !body.contains(';') && !body.contains('|');
        match runner {
            Runner::Jest => {
                c.allow_filter = true;
                if !single {
                    c.reading = Reading::Text;
                } else if has_dep("jest-junit") {
                    c.reading = Reading::Structured;
                    c.report_flags = strings(&["--reporters=default", "--reporters=jest-junit"]);
                } else {
                    c.reading = Reading::Text;
                    found.suggestions.push(jest_junit(&c, package, pm, lock));
                }
            }
            Runner::Vitest => {
                c.allow_filter = true;
                c.reading = if single {
                    Reading::Structured
                } else {
                    Reading::Text
                };
                if single {
                    c.report_flags =
                        vec!["--reporter=junit".into(), format!("--outputFile={REPORT}")];
                }
            }
            Runner::Playwright => {
                c.allow_filter = true;
                c.reading = Reading::Basic;
            }
            Runner::Tsc => c.reading = Reading::Structured,
            Runner::Eslint if single => {
                c.reading = Reading::Structured;
                c.report_flags = vec![
                    "--format".into(),
                    "json".into(),
                    "--output-file".into(),
                    REPORT.into(),
                ];
            }
            Runner::Eslint => c.reading = Reading::Text,
            _ => c.reading = Reading::Basic,
        }
        found.checks.push(c);
    }
}

fn js_runner(body: &str, kind: CheckKind, has_dep: &dyn Fn(&str) -> bool) -> Runner {
    let words: Vec<&str> = body
        .split(|c: char| c.is_whitespace() || c == '&' || c == ';' || c == '|')
        .filter(|w| !w.is_empty())
        .collect();
    let has = |w: &str| {
        words
            .iter()
            .any(|x| *x == w || x.ends_with(&format!("/{w}")))
    };
    match kind {
        CheckKind::Tests => {
            if has("vitest") {
                Runner::Vitest
            } else if has("jest") {
                Runner::Jest
            } else if has("playwright") {
                Runner::Playwright
            } else if has_dep("vitest") {
                Runner::Vitest
            } else if has_dep("jest") {
                Runner::Jest
            } else {
                Runner::Unknown
            }
        }
        _ => {
            if has("eslint") || (has("next") && has("lint")) {
                Runner::Eslint
            } else if has("tsc") || has("vue-tsc") {
                Runner::Tsc
            } else {
                Runner::Unknown
            }
        }
    }
}

fn jest_junit(c: &Check, package: Option<&str>, pm: Pm, lock: Option<&str>) -> Suggestion {
    let manifest = match package {
        Some(pkg) => format!("{pkg}/package.json"),
        None => "package.json".to_string(),
    };
    let mut changes = vec![manifest];
    changes.extend(lock.map(str::to_string));
    Suggestion {
        id: format!("{}:jest-junit", c.id),
        check_id: c.id.clone(),
        text: "Install `jest-junit` to get exact test names and summaries about 40% smaller. It's a dev dependency, about 30 KB.".into(),
        command: pm.add_dev(package, "jest-junit"),
        changes,
        reading_after: Reading::Structured,
        missing: None,
    }
}

fn workspace_packages(root: &Path, manifest: &Value, found: &mut Detected) -> Vec<String> {
    let mut globs: Vec<String> = Vec::new();
    if let Some(text) = read(&root.join("pnpm-workspace.yaml"), found) {
        let mut in_packages = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if !line.starts_with(' ') && !line.starts_with('-') && !trimmed.is_empty() {
                in_packages = trimmed.starts_with("packages:");
                continue;
            }
            if in_packages && let Some(item) = trimmed.strip_prefix('-') {
                let item = item.trim().trim_matches(|c| c == '\'' || c == '"');
                globs.push(item.to_string());
            }
        }
    }
    let ws = manifest.get("workspaces");
    let list = ws
        .and_then(Value::as_array)
        .or_else(|| ws.and_then(|w| w.get("packages")).and_then(Value::as_array));
    if let Some(list) = list {
        globs.extend(list.iter().filter_map(Value::as_str).map(str::to_string));
    }

    let mut out = Vec::new();
    for glob in globs {
        if glob.starts_with('!') {
            continue;
        }
        let glob = glob.trim_end_matches('/');
        match glob.strip_suffix("/*").or_else(|| glob.strip_suffix("/**")) {
            Some(parent) => {
                let Ok(entries) = fs::read_dir(root.join(parent)) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with('.') || name == "node_modules" {
                        continue;
                    }
                    if entry.path().join("package.json").is_file() {
                        out.push(format!("{parent}/{name}"));
                    }
                }
            }
            None if !glob.contains('*') && root.join(glob).join("package.json").is_file() => {
                out.push(glob.to_string());
            }
            None => {}
        }
    }
    out.dedup();
    out
}

// --- Rust ---

fn on_path(path: &OsStr, bin: &str) -> bool {
    std::env::split_paths(path).any(|dir| !dir.as_os_str().is_empty() && dir.join(bin).is_file())
}

fn cargo(root: &Path, path: &OsStr, found: &mut Detected) {
    let Some(manifest) = read(&root.join("Cargo.toml"), found) else {
        return;
    };
    let before = found.checks.len();
    let mut tests = if on_path(path, "cargo-nextest") {
        let mut c = check(
            "tests".into(),
            "Tests",
            CheckKind::Tests,
            strings(&["cargo", "nextest", "run"]),
        );
        c.runner = Some(Runner::CargoNextest);
        c.report_flags = strings(&["--message-format", "libtest-json"]);
        c.reading = Reading::Structured;
        c
    } else {
        let mut c = check(
            "tests".into(),
            "Tests",
            CheckKind::Tests,
            strings(&["cargo", "test"]),
        );
        c.runner = Some(Runner::CargoTest);
        c.reading = Reading::Text;
        found.suggestions.push(Suggestion {
            id: "tests:cargo-nextest".into(),
            check_id: "tests".into(),
            text: "Use `cargo nextest` for structured results.".into(),
            command: strings(&["cargo", "install", "cargo-nextest", "--locked"]),
            changes: Vec::new(),
            reading_after: Reading::Structured,
            missing: None,
        });
        c
    };
    tests.allow_filter = true;
    if !taken(found, CheckKind::Tests, None) {
        found.checks.push(tests);
    }
    if !taken(found, CheckKind::Build, None) {
        let mut build = check(
            "build".into(),
            "Build",
            CheckKind::Build,
            strings(&["cargo", "build"]),
        );
        build.runner = Some(Runner::CargoBuild);
        build.report_flags = strings(&["--message-format=json"]);
        build.reading = Reading::Structured;
        found.checks.push(build);
    }
    let mut clippy = check(
        "clippy".into(),
        "Clippy",
        CheckKind::Lint,
        strings(&["cargo", "clippy"]),
    );
    clippy.runner = Some(Runner::CargoClippy);
    clippy.report_flags = strings(&["--message-format=json"]);
    clippy.reading = Reading::Structured;
    if !found.checks.iter().any(|c| c.id == "clippy") {
        found.checks.push(clippy);
    }

    let ours: Vec<Check> = found.checks[before..].to_vec();
    for (folder, name) in cargo_members(root, &manifest, found) {
        for base in &ours {
            let mut c = base.clone();
            c.id = id_for(Some(&folder), &base.id);
            c.package = Some(folder.clone());
            c.command.extend(strings(&["-p", &name]));
            found.checks.push(c);
        }
    }
}

/// `(folder, crate name)` for each member of a Cargo workspace, by folder.
fn cargo_members(root: &Path, manifest: &str, found: &mut Detected) -> Vec<(String, String)> {
    let workspace = toml_section(manifest, "workspace");
    let excluded = toml_list(&workspace, "exclude");
    let mut folders = Vec::new();
    for glob in toml_list(&workspace, "members") {
        let glob = glob.trim_end_matches('/');
        match glob.strip_suffix("/*") {
            Some(parent) => {
                let Ok(entries) = fs::read_dir(root.join(parent)) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.starts_with('.') {
                        folders.push(format!("{parent}/{name}"));
                    }
                }
            }
            None if !glob.contains('*') && !glob.is_empty() && glob != "." => {
                folders.push(glob.to_string())
            }
            None => {}
        }
    }
    folders.sort();
    folders.dedup();
    folders
        .into_iter()
        .filter(|f| !excluded.contains(f))
        .filter_map(|folder| {
            let text = read(&root.join(&folder).join("Cargo.toml"), found)?;
            let package = toml_section(&text, "package");
            let name = package.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "name").then(|| value.trim().trim_matches('"').to_string())
            })?;
            Some((folder, name))
        })
        .collect()
}

/// The lines of one `[table]`, without its header.
fn toml_section(text: &str, table: &str) -> String {
    let mut inside = false;
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            inside = trimmed == format!("[{table}]");
            continue;
        }
        if inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The strings of `key = [...]`, which may span lines.
fn toml_list(section: &str, key: &str) -> Vec<String> {
    let Some(start) = section.lines().position(|l| {
        l.split_once('=')
            .is_some_and(|(k, v)| k.trim() == key && v.trim_start().starts_with('['))
    }) else {
        return Vec::new();
    };
    let rest: String = section
        .lines()
        .skip(start)
        .map(|l| l.split('#').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let open = rest.find('[').unwrap_or(0);
    let close = rest[open..].find(']').map_or(rest.len(), |i| open + i);
    rest[open + 1..close]
        .split(',')
        .map(|item| item.trim().trim_matches('"').to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

// --- Python ---

fn python(root: &Path, path: &OsStr, found: &mut Detected) {
    let Some(text) = read(&root.join("pyproject.toml"), found) else {
        return;
    };
    if !text.contains("pytest") || taken(found, CheckKind::Tests, None) {
        return;
    }
    let command = if root.join("uv.lock").is_file() {
        strings(&["uv", "run", "pytest"])
    } else if root.join("poetry.lock").is_file() {
        strings(&["poetry", "run", "pytest"])
    } else {
        strings(&["pytest"])
    };
    let mut c = check("tests".into(), "Tests", CheckKind::Tests, command);
    c.runner = Some(Runner::Pytest);
    c.report_flags = vec![format!("--junitxml={REPORT}")];
    c.reading = Reading::Structured;
    c.allow_filter = true;
    let bare = c.command.len() == 1;
    if bare && !root.join(".venv/bin/pytest").is_file() && !on_path(path, "pytest") {
        // Off until pytest is found, so agents aren't handed a check that can't start.
        c.on = false;
        // Only through the project's own tool, never pip into the Mac's Python.
        let add = if text.contains("[tool.poetry") && on_path(path, "poetry") {
            Some((
                strings(&["poetry", "add", "--group", "dev", "pytest"]),
                strings(&["pyproject.toml", "poetry.lock"]),
            ))
        } else if text.contains("[tool.uv") && on_path(path, "uv") {
            Some((
                strings(&["uv", "add", "--dev", "pytest"]),
                strings(&["pyproject.toml", "uv.lock"]),
            ))
        } else {
            None
        };
        if let Some((command, changes)) = add {
            found.suggestions.push(Suggestion {
            id: "tests:pytest".into(),
            check_id: c.id.clone(),
            text: "pytest isn't on this Mac's PATH or in the project's .venv. The check stays off until it's found.".into(),
            command,
            changes,
            reading_after: Reading::Structured,
            missing: Some("pytest".into()),
            });
        }
    }
    found.checks.push(c);
}

// --- Go ---

fn go(root: &Path, found: &mut Detected) {
    if read(&root.join("go.mod"), found).is_none() {
        return;
    }
    if !taken(found, CheckKind::Tests, None) {
        let mut c = check(
            "tests".into(),
            "Tests",
            CheckKind::Tests,
            strings(&["go", "test", "./..."]),
        );
        c.runner = Some(Runner::GoTest);
        c.report_flags = strings(&["-json"]);
        c.reading = Reading::Structured;
        c.allow_filter = true;
        found.checks.push(c);
    }
    if !taken(found, CheckKind::Build, None) {
        let mut c = check(
            "build".into(),
            "Build",
            CheckKind::Build,
            strings(&["go", "build", "./..."]),
        );
        c.runner = Some(Runner::GoBuild);
        c.reading = Reading::Text;
        found.checks.push(c);
    }
}

// --- Make ---

fn make(root: &Path, found: &mut Detected) {
    let Some(text) = ["Makefile", "makefile", "GNUmakefile"]
        .iter()
        .find_map(|f| read(&root.join(f), found))
    else {
        return;
    };
    for line in text.lines() {
        if line.starts_with(['\t', ' ', '.', '#']) {
            continue;
        }
        let Some((target, rest)) = line.split_once(':') else {
            continue;
        };
        // `VAR := value` and `VAR ::= value` are assignments, not targets.
        if rest.starts_with('=') || rest.starts_with(":=") {
            continue;
        }
        let target = target.trim();
        if target.is_empty() || target.contains(['%', '$', ' ', '=']) {
            continue;
        }
        let (id, name, kind) = match target {
            "test" | "tests" => ("tests", "Tests", CheckKind::Tests),
            "build" => ("build", "Build", CheckKind::Build),
            "lint" => ("lint", "Lint", CheckKind::Lint),
            "typecheck" => ("typecheck", "Typecheck", CheckKind::Typecheck),
            "check" => ("check", "Check", CheckKind::Other),
            "e2e" | "test-e2e" => ("e2e", "E2E tests", CheckKind::Tests),
            _ => continue,
        };
        let primary = matches!(id, "tests" | "build" | "lint" | "typecheck");
        if found.checks.iter().any(|c| c.id == id) || (primary && taken(found, kind, None)) {
            continue;
        }
        let mut c = check(id.into(), name, kind, strings(&["make", target]));
        c.runner = Some(Runner::Unknown);
        c.reading = Reading::Basic;
        found.checks.push(c);
    }
}
