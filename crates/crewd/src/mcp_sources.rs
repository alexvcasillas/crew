//! Reads the user's MCP server definitions. Read only, and values are never logged: a server's
//! `env` and `headers` can hold secrets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Debug, Clone, Default)]
pub struct CliHomes {
    /// Claude Code's home, usually `~/.claude`.
    pub claude: Option<PathBuf>,
    /// Codex's home, usually `~/.codex`.
    pub codex: Option<PathBuf>,
    /// Grok's home, usually `~/.grok`.
    pub grok: Option<PathBuf>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Resolved {
    pub servers: BTreeMap<String, Value>,
    /// Plugin ids that provide a kept server.
    pub plugins: Vec<String>,
    pub connectors: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Project,
    User,
    Plugin(String),
    Connector,
}

pub fn plain_name(name: &str) -> bool {
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// A name as Claude Code puts it in tool names.
pub fn tool_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn servers_of(v: Option<&Value>) -> BTreeMap<String, Value> {
    v.and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// `~/.claude.json`, or `.claude.json` inside a `CLAUDE_CONFIG_DIR`.
fn claude_json(home: &Path) -> PathBuf {
    match home.file_name() {
        Some(name) if name == ".claude" => home.with_file_name(".claude.json"),
        _ => home.join(".claude.json"),
    }
}

/// `~/.claude.json` keeps per-project state under the folder Claude ran in: a worktree's, or more
/// often the main checkout's.
fn project_entries<'a>(state: &'a Value, project: &Path, main: &Path) -> Vec<&'a Value> {
    let mut found: Vec<&'a Value> = Vec::new();
    for folder in [project, main] {
        if let Some(entry) = folder.to_str().and_then(|f| state.get("projects")?.get(f))
            && !found.iter().any(|e| std::ptr::eq(*e, entry))
        {
            found.push(entry);
        }
    }
    found
}

/// Whether the user's own settings define hooks.
pub fn user_has_hooks(homes: &CliHomes) -> bool {
    homes.claude.as_deref().is_some_and(has_hooks)
}

fn has_hooks(dir: &Path) -> bool {
    ["settings.json", "settings.local.json"]
        .iter()
        .filter_map(|f| read_json(&dir.join(f)))
        .any(|v| v.get("hooks").is_some_and(|h| !h.is_null()))
}

/// Whether the project's own settings define hooks, which turning hooks off would also stop.
pub fn project_has_hooks(project: &Path) -> bool {
    has_hooks(&project.join(".claude"))
}

/// The project's `.mcp.json` servers that a headless run loads: approved ones only.
pub fn project_servers(project: &Path, main: &Path, homes: &CliHomes) -> BTreeMap<String, Value> {
    if project.as_os_str().is_empty() {
        return BTreeMap::new();
    }
    let Some(file) = read_json(&project.join(".mcp.json")) else {
        return BTreeMap::new();
    };
    let mut layers: Vec<Value> = [
        project.join(".claude/settings.json"),
        project.join(".claude/settings.local.json"),
    ]
    .iter()
    .filter_map(|p| read_json(p))
    .collect();
    if let Some(home) = &homes.claude {
        layers.extend(read_json(&home.join("settings.json")));
        if let Some(state) = read_json(&claude_json(home)) {
            layers.extend(project_entries(&state, project, main).into_iter().cloned());
        }
    }
    let listed = |key: &str, name: &str| {
        layers.iter().any(|l| {
            l.get(key)
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(name)))
        })
    };
    let all = layers
        .iter()
        .any(|l| l.get("enableAllProjectMcpServers") == Some(&Value::Bool(true)));
    servers_of(file.get("mcpServers"))
        .into_iter()
        .filter(|(name, _)| {
            (all || listed("enabledMcpjsonServers", name))
                && !listed("disabledMcpjsonServers", name)
        })
        .collect()
}

/// Ids of the plugins the user's settings turn on.
pub fn user_plugin_ids(homes: &CliHomes) -> Vec<String> {
    let Some(home) = &homes.claude else {
        return Vec::new();
    };
    plugin_switches(home)
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(id, _)| id)
        .collect()
}

fn plugin_switches(home: &Path) -> BTreeMap<String, bool> {
    let mut on: BTreeMap<String, bool> = BTreeMap::new();
    for file in ["settings.json", "settings.local.json"] {
        if let Some(v) = read_json(&home.join(file)) {
            for (id, enabled) in v
                .get("enabledPlugins")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                on.insert(id.clone(), enabled.as_bool().unwrap_or(false));
            }
        }
    }
    on
}

/// User-scope plugins that are on: id and install folder.
fn enabled_plugins(home: &Path) -> Vec<(String, PathBuf)> {
    let on = plugin_switches(home);
    let installed = read_json(&home.join("plugins/installed_plugins.json"));
    let installs = installed
        .as_ref()
        .and_then(|v| v.get("plugins"))
        .and_then(Value::as_object);
    on.into_iter()
        .filter(|(_, enabled)| *enabled)
        .filter_map(|(id, _)| {
            let path = installs?
                .get(&id)?
                .as_array()?
                .iter()
                .find(|i| i.get("scope").and_then(Value::as_str) == Some("user"))?
                .get("installPath")?
                .as_str()?;
            Some((id, PathBuf::from(path)))
        })
        .collect()
}

fn plugin_servers(root: &Path) -> BTreeMap<String, Value> {
    let mut found = BTreeMap::new();
    if let Some(v) = read_json(&root.join(".mcp.json")) {
        found.extend(servers_of(v.get("mcpServers").or(Some(&v))));
    }
    if let Some(manifest) = [".claude-plugin/plugin.json", "plugin.json"]
        .iter()
        .find_map(|file| read_json(&root.join(file)))
    {
        match manifest.get("mcpServers") {
            Some(Value::String(file)) => {
                if let Some(v) = read_json(&root.join(file)) {
                    found.extend(servers_of(v.get("mcpServers").or(Some(&v))));
                }
            }
            other => found.extend(servers_of(other)),
        }
    }
    let root_text = root.to_string_lossy();
    found
        .into_iter()
        .map(|(name, def)| (name, fill_root(def, &root_text)))
        .collect()
}

fn fill_root(v: Value, root: &str) -> Value {
    match v {
        Value::String(s) => Value::String(s.replace("${CLAUDE_PLUGIN_ROOT}", root)),
        Value::Array(a) => a.into_iter().map(|v| fill_root(v, root)).collect(),
        Value::Object(m) => m
            .into_iter()
            .map(|(k, v)| (k, fill_root(v, root)))
            .collect(),
        other => other,
    }
}

/// Every server a full Claude run in `project` could load, by tool name, with where it comes from
/// and its definition when Crew can pass it on.
pub fn claude_servers(
    project: &Path,
    main: &Path,
    homes: &CliHomes,
) -> Vec<(String, Source, Option<Value>)> {
    let mut all: Vec<(String, Source, Option<Value>)> = Vec::new();
    for (name, def) in project_servers(project, main, homes) {
        all.push((tool_name(&name), Source::Project, Some(def)));
    }
    let Some(home) = &homes.claude else {
        return all;
    };
    if let Some(state) = read_json(&claude_json(home)) {
        let local = project_entries(&state, project, main)
            .into_iter()
            .flat_map(|p| servers_of(p.get("mcpServers")));
        for (name, def) in servers_of(state.get("mcpServers")).into_iter().chain(local) {
            all.push((tool_name(&name), Source::User, Some(def)));
        }
        for name in state
            .get("claudeAiMcpEverConnected")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            all.push((tool_name(name), Source::Connector, None));
        }
    }
    for (id, root) in enabled_plugins(home) {
        let plugin = id.split('@').next().unwrap_or(&id).to_string();
        for (name, def) in plugin_servers(&root) {
            all.push((
                tool_name(&format!("plugin_{plugin}_{name}")),
                Source::Plugin(id.clone()),
                Some(def),
            ));
        }
    }
    let mut seen = BTreeSet::new();
    all.retain(|(name, _, _)| seen.insert(name.clone()));
    all
}

/// Looks up `names` in the order a run loads them: the project's servers, the user's, enabled
/// plugins' and then claude.ai connectors.
pub fn resolve(names: &[String], project: &Path, main: &Path, homes: &CliHomes) -> Resolved {
    let known = claude_servers(project, main, homes);
    let mut out = Resolved::default();
    for name in names {
        match known.iter().find(|(n, _, _)| n == name) {
            Some((_, Source::Connector, _)) => out.connectors.push(name.clone()),
            Some((_, source, Some(def))) => {
                out.servers.insert(name.clone(), def.clone());
                if let Source::Plugin(id) = source
                    && !out.plugins.contains(id)
                {
                    out.plugins.push(id.clone());
                }
            }
            _ if name.starts_with("claude_ai_") => out.connectors.push(name.clone()),
            _ => out.missing.push(name.clone()),
        }
    }
    out
}

fn codex_config(homes: &CliHomes) -> Option<String> {
    std::fs::read_to_string(homes.codex.as_ref()?.join("config.toml")).ok()
}

/// Whether Codex's `config.toml` sets a top-level `notify` hook.
pub fn codex_notifies(homes: &CliHomes) -> bool {
    let Some(text) = codex_config(homes) else {
        return false;
    };
    text.lines()
        .map(str::trim)
        .take_while(|l| !l.starts_with('['))
        .any(|l| l.split('=').next().is_some_and(|k| k.trim() == "notify"))
}

/// What the agent editor lists for `runtime`: names and sources only.
pub fn list(
    runtime: &crew_core::agent::Runtime,
    project: Option<&Path>,
    homes: &CliHomes,
) -> Vec<crew_proto::McpServerInfo> {
    use crew_proto::{McpServerInfo, McpSource};
    let info = |name: String, source: McpSource| McpServerInfo {
        name,
        source,
        tools_hint: None,
    };
    match runtime {
        crew_core::agent::Runtime::ClaudeCode => {
            let project = project.unwrap_or(Path::new(""));
            claude_servers(project, project, homes)
                .into_iter()
                .map(|(name, source, _)| {
                    let source = match source {
                        Source::Project => McpSource::Project,
                        Source::User => McpSource::User,
                        Source::Plugin(id) => McpSource::Plugin(id),
                        Source::Connector => McpSource::Connector,
                    };
                    info(name, source)
                })
                .collect()
        }
        crew_core::agent::Runtime::Codex => codex_servers(homes)
            .into_iter()
            .map(|name| info(name, McpSource::User))
            .collect(),
        crew_core::agent::Runtime::Grok | crew_core::agent::Runtime::Gemini => Vec::new(),
    }
}

/// The names of the servers in Codex's `config.toml`, from its `[mcp_servers.<name>]` tables.
pub fn codex_servers(homes: &CliHomes) -> Vec<String> {
    codex_config(homes)
        .map(|text| toml_servers(&text))
        .unwrap_or_default()
}

fn toml_servers(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("[mcp_servers.") else {
            continue;
        };
        let name = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or_default(),
            None => rest.split(['.', ']']).next().unwrap_or_default(),
        };
        if !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Where an administrator's Codex rules are.
const SYSTEM_RULES: &str = "/etc/codex/rules";

/// Whether Codex's read-only sandbox holds. A rule that allows a command runs it outside the
/// sandbox, and no setting turns rules off. One that can't be read counts as allowing.
pub fn codex_reads_only(homes: &CliHomes) -> bool {
    let dirs = homes.codex.iter().map(|h| h.join("rules"));
    dirs.chain([PathBuf::from(SYSTEM_RULES)])
        .all(|dir| match std::fs::read_dir(&dir) {
            Ok(files) => files.flatten().all(|f| {
                let path = f.path();
                path.extension().is_none_or(|e| e != "rules")
                    || std::fs::read_to_string(&path).is_ok_and(|text| allows_nothing(&text))
            }),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        })
}

/// A rule without a decision allows.
fn allows_nothing(rules: &str) -> bool {
    let bare = |line: &str| -> String {
        line.chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| if c == '\'' { '"' } else { c })
            .collect()
    };
    let lines = || rules.lines().filter(|l| !l.trim_start().starts_with('#'));
    let whole: String = lines().map(bare).collect();
    let code: String = lines()
        .map(|l| bare(l.split('#').next().unwrap_or_default()))
        .collect();
    !whole.contains("decision=\"allow\"")
        && code.split("_rule(").skip(1).all(|rule| {
            ["prompt", "forbidden", "deny"]
                .iter()
                .any(|d| rule.contains(&format!("decision=\"{d}\"")))
        })
}

/// The names of the servers a Grok run in `project` could load besides Crew's: Grok has no way to
/// leave them out.
pub fn grok_servers(project: &Path, main: &Path, homes: &CliHomes) -> Vec<String> {
    let mut names = BTreeSet::new();
    let folders = |dir: PathBuf| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
    };
    let mut plugins: Vec<PathBuf> = Vec::new();
    let project_homes = project
        .ancestors()
        .chain([main])
        .map(|dir| dir.join(".grok"));
    for home in project_homes.chain(homes.grok.clone()) {
        if let Ok(text) = std::fs::read_to_string(home.join("config.toml")) {
            names.extend(toml_servers(&text));
        }
        plugins.extend(folders(home.join("plugins")));
        plugins.extend(folders(home.join("installed-plugins")));
    }
    for dir in project.ancestors().chain([main]) {
        if let Some(v) = read_json(&dir.join(".mcp.json")) {
            names.extend(servers_of(v.get("mcpServers")).into_keys());
        }
    }
    if let Some(home) = &homes.claude {
        plugins.extend(enabled_plugins(home).into_iter().map(|(_, root)| root));
    }
    for root in plugins {
        names.extend(plugin_servers(&root).into_keys());
    }
    names.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write(path: &Path, v: &Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, v.to_string()).unwrap();
    }

    #[test]
    fn only_rules_that_let_nothing_out_hold_codex_to_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let homes = CliHomes {
            codex: Some(tmp.path().into()),
            ..Default::default()
        };
        assert!(codex_reads_only(&homes));
        let dir = tmp.path().join("rules");
        std::fs::create_dir(&dir).unwrap();
        for (rules, held) in [
            ("", true),
            ("# prefix_rule(pattern=[\"git\"])", true),
            (
                "prefix_rule(pattern=[\"rm\"], decision = \"forbidden\")",
                true,
            ),
            (
                "prefix_rule(\n  pattern=[\"rm\"],\n  decision='prompt',\n)",
                true,
            ),
            ("prefix_rule(pattern=[\"git\"])", false),
            (
                "prefix_rule(pattern=[\"git\"]) # not decision=\"prompt\"",
                false,
            ),
            ("prefix_rule(pattern=[\"git\"], decision=\"allow\")", false),
            (
                "prefix_rule(pattern=[\"a\"], decision=\"prompt\")\nprefix_rule(pattern=[\"b\"], decision=\"allow\")",
                false,
            ),
        ] {
            std::fs::write(dir.join("default.rules"), rules).unwrap();
            assert_eq!(codex_reads_only(&homes), held, "{rules}");
        }
        std::fs::write(dir.join("default.rules"), [0xff, 0xfe]).unwrap();
        assert!(!codex_reads_only(&homes), "unreadable");
    }

    #[test]
    fn grok_servers_come_from_every_file_grok_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let grok = tmp.path().join(".grok");
        let project = tmp.path().join("work");
        std::fs::create_dir_all(project.join(".grok")).unwrap();
        std::fs::create_dir_all(&grok).unwrap();
        std::fs::write(
            grok.join("config.toml"),
            "[mcp_servers.mail]\ncommand = \"m\"\n[mcp_servers.\"odd name\".env]\nA = \"1\"\n",
        )
        .unwrap();
        std::fs::write(
            project.join(".grok/config.toml"),
            "[mcp_servers.deploy]\ncommand = \"d\"\n",
        )
        .unwrap();
        write(
            &project.join(".mcp.json"),
            &json!({"mcpServers": {"db": {"command": "db"}}}),
        );
        write(
            &grok.join("plugins/tools/plugin.json"),
            &json!({"mcpServers": {"shell": {"command": "s"}}}),
        );
        let found = grok_servers(
            &project,
            &project,
            &CliHomes {
                grok: Some(grok),
                ..Default::default()
            },
        );
        assert_eq!(found, ["db", "deploy", "mail", "odd name", "shell"]);
    }

    #[test]
    fn resolves_each_source_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("work");
        let home = tmp.path().join(".claude");
        let plugin = tmp.path().join("plugins/devtools");
        write(
            &project.join(".mcp.json"),
            &json!({"mcpServers": {"db": {"command": "db"}, "off": {"command": "x"}}}),
        );
        write(
            &project.join(".claude/settings.json"),
            &json!({"enabledMcpjsonServers": ["db"]}),
        );
        write(
            &tmp.path().join(".claude.json"),
            &json!({
                "mcpServers": {"linear api": {"command": "l", "env": {"TOKEN": "s3cret"}}},
                "claudeAiMcpEverConnected": ["claude.ai Gmail"],
            }),
        );
        write(
            &home.join("settings.json"),
            &json!({"enabledPlugins": {"devtools@market": true, "off@market": false}}),
        );
        write(
            &home.join("plugins/installed_plugins.json"),
            &json!({"plugins": {"devtools@market": [{"scope": "user", "installPath": plugin}]}}),
        );
        write(
            &plugin.join(".claude-plugin/plugin.json"),
            &json!({"mcpServers": {"chrome": {"command": "${CLAUDE_PLUGIN_ROOT}/run"}}}),
        );
        let homes = CliHomes {
            claude: Some(home),
            ..Default::default()
        };
        let names: Vec<String> = [
            "db",
            "off",
            "linear_api",
            "plugin_devtools_chrome",
            "claude_ai_Gmail",
            "claude_ai_Linear",
            "gone",
        ]
        .map(String::from)
        .to_vec();
        let r = resolve(&names, &project, &project, &homes);
        assert_eq!(
            r.servers.keys().collect::<Vec<_>>(),
            ["db", "linear_api", "plugin_devtools_chrome"]
        );
        assert_eq!(
            r.servers["plugin_devtools_chrome"]["command"],
            format!("{}/run", plugin.display())
        );
        assert_eq!(r.plugins, ["devtools@market"]);
        assert_eq!(r.connectors, ["claude_ai_Gmail", "claude_ai_Linear"]);
        assert_eq!(r.missing, ["off", "gone"]);
    }

    #[test]
    fn codex_server_names_come_from_table_headers() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            "model = \"x\"\n[mcp_servers.node_repl]\ncommand = \"n\"\n[mcp_servers.node_repl.env]\nKEY = \"s\"\n[mcp_servers.\"dotted.name\"]\n[projects.\"/a\"]\n",
        )
        .unwrap();
        let homes = CliHomes {
            codex: Some(tmp.path().into()),
            ..Default::default()
        };
        assert_eq!(codex_servers(&homes), ["node_repl", "dotted.name"]);
        assert!(!codex_notifies(&homes));
        std::fs::write(
            tmp.path().join("config.toml"),
            "notify = [\"say\"]\n[tui]\n",
        )
        .unwrap();
        assert!(codex_notifies(&homes));
    }
}
