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

/// A file that isn't there is empty.
fn read_toml(path: &Path) -> Result<toml::Table, PathBuf> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::read_to_string(path) {
        Ok(text) => text.parse().map_err(|_| path.to_path_buf()),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(toml::Table::new()),
        Err(_) => Err(path.to_path_buf()),
    }
}

fn toml_servers(path: &Path) -> Result<Vec<String>, PathBuf> {
    match read_toml(path)?.remove("mcp_servers") {
        None => Ok(Vec::new()),
        Some(toml::Value::Table(servers)) => Ok(servers.into_iter().map(|(n, _)| n).collect()),
        Some(_) => Err(path.to_path_buf()),
    }
}

/// Whether Codex's `config.toml` sets a top-level `notify` hook.
pub fn codex_notifies(homes: &CliHomes) -> bool {
    let config = homes.codex.as_ref().map(|h| h.join("config.toml"));
    config.is_some_and(|c| read_toml(&c).is_ok_and(|t| t.contains_key("notify")))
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
            .names
            .into_iter()
            .map(|name| info(name, McpSource::User))
            .collect(),
        crew_core::agent::Runtime::Grok | crew_core::agent::Runtime::Gemini => Vec::new(),
    }
}

/// The servers a CLI could load, from the user's own config.
#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub names: BTreeSet<String>,
    /// A file that could hold more, or settings Crew can't overrule.
    pub unsure: Option<PathBuf>,
}

impl Found {
    fn add(&mut self, names: Result<Vec<String>, PathBuf>) {
        match names {
            Ok(names) => self.names.extend(names),
            Err(path) => {
                self.unsure.get_or_insert(path);
            }
        }
    }

    /// For a file that may hold servers and isn't TOML.
    fn check_json(&mut self, path: &Path) {
        if path.exists() && read_json(path).is_none() {
            self.add(Err(path.to_path_buf()));
        }
    }
}

pub fn codex_servers(homes: &CliHomes) -> Found {
    codex_servers_in(homes, Path::new(ETC_CODEX))
}

fn codex_servers_in(homes: &CliHomes, etc: &Path) -> Found {
    let mut found = Found::default();
    for dir in homes.codex.iter().map(PathBuf::as_path).chain([etc]) {
        found.add(toml_servers(&dir.join("config.toml")));
    }
    let managed = etc.join("managed_config.toml");
    if managed.symlink_metadata().is_ok() {
        found.add(Err(managed));
    }
    found
}

/// Where an administrator's Codex settings are.
const ETC_CODEX: &str = "/etc/codex";
const ETC_GROK: &str = "/etc/grok";

/// Whether Codex's read-only sandbox holds. A rule that allows a command runs it outside the
/// sandbox, and no setting turns rules off. One that can't be read counts as allowing.
pub fn codex_reads_only(homes: &CliHomes) -> bool {
    let dirs = homes.codex.iter().map(|h| h.join("rules"));
    dirs.chain([Path::new(ETC_CODEX).join("rules")])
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

/// The servers a Grok run could load besides Crew's: Grok has no way to leave them out. `folders`
/// are the run's own, those above it and its project's.
pub fn grok_servers(folders: &[&Path], homes: &CliHomes) -> Found {
    grok_servers_in(folders, homes, Path::new(ETC_GROK))
}

fn grok_servers_in(project: &[&Path], homes: &CliHomes, etc: &Path) -> Found {
    let mut found = Found::default();
    let folders = |dir: PathBuf| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
    };
    let mut plugins: Vec<PathBuf> = Vec::new();
    let project_homes = project.iter().map(|dir| dir.join(".grok"));
    for home in project_homes.chain(homes.grok.clone()).chain([etc.into()]) {
        for file in ["config.toml", "managed_config.toml", "requirements.toml"] {
            found.add(toml_servers(&home.join(file)));
        }
        plugins.extend(folders(home.join("plugins")));
        plugins.extend(folders(home.join("installed-plugins")));
    }
    for dir in project {
        let file = dir.join(".mcp.json");
        found.check_json(&file);
        if let Some(v) = read_json(&file) {
            found
                .names
                .extend(servers_of(v.get("mcpServers")).into_keys());
        }
    }
    if let Some(home) = &homes.claude {
        plugins.extend(enabled_plugins(home).into_iter().map(|(_, root)| root));
    }
    for root in plugins {
        for file in [".mcp.json", ".claude-plugin/plugin.json", "plugin.json"] {
            found.check_json(&root.join(file));
        }
        found.names.extend(plugin_servers(&root).into_keys());
    }
    found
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
        let etc = tmp.path().join("etc");
        std::fs::create_dir(&etc).unwrap();
        for (dir, name) in [(&grok, "one"), (&etc, "two")] {
            let inline = format!("mcp_servers = {{ {name} = {{ command = \"x\" }} }}\n");
            std::fs::write(dir.join("managed_config.toml"), inline).unwrap();
            let dotted = format!("mcp_servers.{name}-more.command = \"x\"\n");
            std::fs::write(dir.join("requirements.toml"), dotted).unwrap();
        }
        let homes = CliHomes {
            grok: Some(grok),
            ..Default::default()
        };
        let found = || grok_servers_in(&[&project], &homes, &etc);
        let all = [
            "db", "deploy", "mail", "odd name", "one", "one-more", "shell", "two", "two-more",
        ];
        assert_eq!(found().names, all.map(String::from).into());
        assert_eq!(found().unsure, None);
        for file in [
            project.join(".grok/config.toml"),
            project.join(".mcp.json"),
            etc.join("requirements.toml"),
            homes
                .grok
                .as_ref()
                .unwrap()
                .join("plugins/tools/plugin.json"),
        ] {
            let was = std::fs::read(&file).unwrap();
            std::fs::write(&file, "{ not = right").unwrap();
            assert_eq!(found().unsure.as_ref(), Some(&file));
            std::fs::write(&file, was).unwrap();
        }
    }

    #[test]
    fn codex_servers_are_found_however_they_are_written() {
        let tmp = tempfile::tempdir().unwrap();
        let etc = tmp.path().join("etc");
        std::fs::create_dir(&etc).unwrap();
        let homes = CliHomes {
            codex: Some(tmp.path().into()),
            ..Default::default()
        };
        let config = tmp.path().join("config.toml");
        let found = || codex_servers_in(&homes, &etc);
        assert_eq!(found(), Found::default(), "no config at all");
        for text in [
            "[mcp_servers.a]\ncommand = \"x\"\n[mcp_servers.\"b.c\"]\n",
            "mcp_servers = { a = { command = \"x\" }, \"b.c\" = {} }",
            "mcp_servers.a.command = \"x\"\nmcp_servers.\"b.c\".command = \"y\"",
            "[mcp_servers]\na = { command = \"x\" }\n'b.c' = {}",
            "[ mcp_servers . a ]\n[mcp_servers.'b.c'.env]\nKEY = \"s\"",
        ] {
            std::fs::write(&config, text).unwrap();
            assert_eq!(
                found().names,
                ["a", "b.c"].map(String::from).into(),
                "{text}"
            );
            assert_eq!(found().unsure, None, "{text}");
        }
        let system = etc.join("config.toml");
        std::fs::write(&system, "[mcp_servers.everyone]\n").unwrap();
        assert!(found().names.contains("everyone"));

        std::fs::write(&system, "[mcp_servers").unwrap();
        assert_eq!(found().unsure, Some(system.clone()));
        assert!(found().names.contains("a"), "what can be read still counts");
        std::fs::remove_file(&system).unwrap();
        for bad in [&b"mcp_servers = 1"[..], &[0xff, 0xfe]] {
            std::fs::write(&config, bad).unwrap();
            assert_eq!(found().unsure, Some(config.clone()));
        }
        std::fs::remove_file(&config).unwrap();
        let managed = etc.join("managed_config.toml");
        std::fs::write(&managed, "").unwrap();
        assert_eq!(found().unsure, Some(managed), "it outranks Crew's settings");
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
    fn codex_notifies_only_from_the_top_of_its_config() {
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
        assert!(!codex_notifies(&homes));
        std::fs::write(
            tmp.path().join("config.toml"),
            "notify = [\"say\"]\n[tui]\n",
        )
        .unwrap();
        assert!(codex_notifies(&homes));
    }
}
