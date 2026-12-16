use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::format::{FrontMatter, estimate_tokens, split_front, version_at_least};
use crate::model::{
    AgentFile, Library, SkillFile, SkillPart, SuggestedPermission, SuggestedRuntime, TeamFile,
};

pub const DIVISIONS: [&str; 5] = ["Engineering", "Testing", "Security", "Design", "Product"];
pub const MAX_AGENT_TOKENS: u32 = 12_000;
pub const MAX_FILE_BYTES: usize = 65_536;

const AGENT_KEYS: [&str; 11] = [
    "name",
    "role",
    "description",
    "emoji",
    "division",
    "runtime",
    "model",
    "permission",
    "can",
    "min_crew",
    "based_on",
];
const SKILL_KEYS: [&str; 7] = [
    "name",
    "description",
    "license",
    "allowed-tools",
    "category",
    "min_crew",
    "based_on",
];
const TOP_LEVEL: [&str; 6] = [
    "index.json",
    "NOTICE",
    "README.md",
    "agents",
    "skills",
    "teams",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub path: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

#[derive(Default)]
struct Problems(Vec<Problem>);

impl Problems {
    fn add(&mut self, path: &str, message: impl Into<String>) {
        self.0.push(Problem {
            path: path.to_string(),
            message: message.into(),
        });
    }
}

pub fn load_dir(root: &Path) -> Result<Library, Vec<Problem>> {
    let mut p = Problems::default();
    let mut lib = Library::default();
    check_top_level(root, &mut p);

    for (rel, bytes) in files_in(root, "agents", &mut p) {
        let Some(slug) = rel
            .strip_prefix("agents/")
            .and_then(|f| f.strip_suffix(".md"))
        else {
            p.add(&rel, "agents are `agents/<slug>.md` files");
            continue;
        };
        if let Some(text) = text_of(&rel, &bytes, &mut p)
            && let Some(agent) = parse_agent(&rel, slug, text, &mut p)
        {
            lib.agents.push(agent);
        }
    }

    for dir in subdirs(root, "skills", &mut p) {
        let rel_dir = format!("skills/{dir}");
        let mut files = Vec::new();
        for (rel, bytes) in files_in(root, &rel_dir, &mut p) {
            text_of(&rel, &bytes, &mut p);
            let path = rel[rel_dir.len() + 1..].to_string();
            files.push(SkillPart { path, bytes });
        }
        let Some(main) = files.iter().find(|f| f.path == "SKILL.md") else {
            p.add(&rel_dir, "a skill needs a `SKILL.md`");
            continue;
        };
        let rel = format!("{rel_dir}/SKILL.md");
        let Ok(text) = std::str::from_utf8(&main.bytes) else {
            continue;
        };
        if let Some(skill) = parse_skill(&rel, &dir, text, &mut p) {
            lib.skills.push(SkillFile { files, ..skill });
        }
    }

    for (rel, bytes) in files_in(root, "teams", &mut p) {
        let Some(slug) = rel
            .strip_prefix("teams/")
            .and_then(|f| f.strip_suffix(".json"))
        else {
            p.add(&rel, "teams are `teams/<slug>.json` files");
            continue;
        };
        let Some(text) = text_of(&rel, &bytes, &mut p) else {
            continue;
        };
        check_slug(&rel, slug, &mut p);
        match serde_json::from_str::<TeamJson>(text) {
            Ok(t) => {
                if t.agents.is_empty() {
                    p.add(&rel, "a team needs at least one agent");
                }
                lib.teams.push(TeamFile {
                    slug: slug.to_string(),
                    name: t.name,
                    description: t.description,
                    agents: t.agents,
                    text: text.to_string(),
                })
            }
            Err(e) => p.add(&rel, format!("bad team file: {e}")),
        }
    }

    for name in ["NOTICE", "README.md"] {
        if let Ok(bytes) = fs::read(root.join(name)) {
            text_of(name, &bytes, &mut p);
        }
    }

    check_duplicates(&lib, &mut p);
    let agent_slugs: HashSet<&str> = lib.agents.iter().map(|a| a.slug.as_str()).collect();
    for team in &lib.teams {
        for member in &team.agents {
            if !agent_slugs.contains(member.as_str()) {
                p.add(
                    &format!("teams/{}.json", team.slug),
                    format!("no agent `{member}`"),
                );
            }
        }
    }

    if p.0.is_empty() { Ok(lib) } else { Err(p.0) }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TeamJson {
    name: String,
    description: String,
    agents: Vec<String>,
}

fn check_top_level(root: &Path, p: &mut Problems) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        if !TOP_LEVEL.contains(&name.as_str()) {
            p.add(&name, "unknown entry, the library holds only agents, skills, teams, index.json, NOTICE and README.md");
        } else if fs::symlink_metadata(root.join(&name)).is_ok_and(|m| m.file_type().is_symlink()) {
            p.add(&name, "symlinks are not allowed");
        }
    }
}

fn check_duplicates(lib: &Library, p: &mut Problems) {
    type Group<'a> = (&'a str, &'a str, Vec<(&'a str, &'a str)>);
    let groups: [Group; 3] = [
        (
            "agents",
            ".md",
            lib.agents
                .iter()
                .map(|a| (a.slug.as_str(), a.name.as_str()))
                .collect(),
        ),
        (
            "skills",
            "/SKILL.md",
            lib.skills
                .iter()
                .map(|s| (s.slug.as_str(), s.name.as_str()))
                .collect(),
        ),
        (
            "teams",
            ".json",
            lib.teams
                .iter()
                .map(|t| (t.slug.as_str(), t.name.as_str()))
                .collect(),
        ),
    ];
    for (dir, ext, items) in groups {
        let mut seen: HashMap<String, &str> = HashMap::new();
        for (slug, name) in items {
            let key = name.to_lowercase();
            if let Some(first) = seen.get(&key) {
                p.add(
                    &format!("{dir}/{slug}{ext}"),
                    format!("duplicate name `{key}` (also {dir}/{first}{ext})"),
                );
            } else {
                seen.insert(key, slug);
            }
        }
    }
}

fn subdirs(root: &Path, dir: &str, p: &mut Problems) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root.join(dir)) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{dir}/{name}");
        match fs::symlink_metadata(entry.path()) {
            Ok(m) if m.is_dir() => {
                check_slug(&rel, &name, p);
                out.push(name);
            }
            _ => p.add(&rel, "expected a skill folder"),
        }
    }
    out.sort();
    out
}

/// Every regular file under `root/dir`, recursively, as (path relative to root, bytes), sorted.
fn files_in(root: &Path, dir: &str, p: &mut Problems) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    walk(root, dir, p, &mut out);
    out.sort();
    out
}

fn walk(root: &Path, dir: &str, p: &mut Problems, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = fs::read_dir(root.join(dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{dir}/{name}");
        if name.starts_with('.') {
            p.add(&rel, "hidden files are not allowed");
            continue;
        }
        if !plain_name(&name) {
            p.add(&rel, "file name has `:`, `\\` or a control character");
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            p.add(&rel, "symlinks are not allowed");
        } else if meta.is_dir() {
            walk(root, &rel, p, out);
        } else if let Ok(bytes) = fs::read(entry.path()) {
            out.push((rel, bytes));
        }
    }
}

/// Size, binary, secret and absolute path checks shared by every file.
fn text_of<'a>(rel: &str, bytes: &'a [u8], p: &mut Problems) -> Option<&'a str> {
    if bytes.len() > MAX_FILE_BYTES {
        p.add(rel, format!("file is over {MAX_FILE_BYTES} bytes"));
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(t) if !t.contains('\0') => t,
        _ => {
            p.add(rel, "binary files are not allowed");
            return None;
        }
    };
    if let Some(kind) = has_secret(text) {
        p.add(rel, format!("looks like a secret ({kind})"));
    }
    if let Some(path) = has_absolute_path(text) {
        p.add(
            rel,
            format!("absolute path `{path}`, use a path relative to the repo or the skill"),
        );
    }
    Some(text)
}

fn check_slug(rel: &str, slug: &str, p: &mut Problems) {
    let ok = !slug.is_empty()
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        });
    if !ok {
        p.add(
            rel,
            format!("`{slug}` is not a slug (lowercase letters, digits and single dashes)"),
        );
    }
}

struct Fields<'a> {
    rel: &'a str,
    pairs: FrontMatter,
}

impl Fields<'_> {
    fn get(&self, key: &str) -> Option<String> {
        self.pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    }

    fn required(&self, key: &str, p: &mut Problems) -> String {
        self.get(key).unwrap_or_else(|| {
            p.add(self.rel, format!("missing `{key}`"));
            String::new()
        })
    }

    fn only(&self, allowed: &[&str], p: &mut Problems) {
        for (k, _) in &self.pairs {
            if !allowed.contains(&k.as_str()) {
                p.add(self.rel, format!("unknown key `{k}`"));
            }
        }
    }

    fn min_crew(&self, p: &mut Problems) -> Option<String> {
        let v = self.get("min_crew")?;
        if !version_at_least(&v, &v) {
            p.add(
                self.rel,
                format!("`min_crew` must be a version like 0.2.0, not `{v}`"),
            );
        }
        Some(v)
    }

    fn based_on(&self, p: &mut Problems) -> Option<String> {
        let v = self.get("based_on")?;
        if !v.starts_with("https://") || v.contains(char::is_whitespace) {
            p.add(
                self.rel,
                format!("`based_on` must be an https URL, not `{v}`"),
            );
        }
        Some(v)
    }

    fn parsed<T: for<'de> Deserialize<'de>>(&self, key: &str, p: &mut Problems) -> Option<T> {
        let v = self.get(key)?;
        serde_json::from_value(serde_json::Value::String(v.clone()))
            .map_err(|_| p.add(self.rel, format!("bad `{key}` value `{v}`")))
            .ok()
    }
}

fn fields<'a>(rel: &'a str, text: &'a str, p: &mut Problems) -> Option<(Fields<'a>, &'a str)> {
    match split_front(text) {
        Ok((pairs, body)) => Some((Fields { rel, pairs }, body)),
        Err(e) => {
            p.add(rel, e.0);
            None
        }
    }
}

fn parse_agent(rel: &str, slug: &str, text: &str, p: &mut Problems) -> Option<AgentFile> {
    check_slug(rel, slug, p);
    let (f, body) = fields(rel, text, p)?;
    f.only(&AGENT_KEYS, p);
    let division = f.required("division", p);
    if !division.is_empty() && !DIVISIONS.contains(&division.as_str()) {
        p.add(
            rel,
            format!(
                "unknown division `{division}`, use one of {}",
                DIVISIONS.join(", ")
            ),
        );
    }
    let instructions = body.trim().to_string();
    let tokens = estimate_tokens(&instructions);
    if tokens > MAX_AGENT_TOKENS {
        p.add(
            rel,
            format!("instructions are {tokens} tokens, over {MAX_AGENT_TOKENS} tokens"),
        );
    }
    Some(AgentFile {
        slug: slug.to_string(),
        name: f.required("name", p),
        role: f.required("role", p),
        description: f.required("description", p),
        emoji: f.required("emoji", p),
        division,
        runtime: f.parsed::<SuggestedRuntime>("runtime", p),
        model: f.get("model"),
        permission: f.parsed::<SuggestedPermission>("permission", p),
        can: f.get("can"),
        min_crew: f.min_crew(p),
        based_on: f.based_on(p),
        instructions,
        text: text.to_string(),
    })
}

fn parse_skill(rel: &str, slug: &str, text: &str, p: &mut Problems) -> Option<SkillFile> {
    let (f, _) = fields(rel, text, p)?;
    f.only(&SKILL_KEYS, p);
    let name = f.required("name", p);
    if !name.is_empty() && name != slug {
        p.add(rel, format!("`name` must match the folder name `{slug}`"));
    }
    Some(SkillFile {
        slug: slug.to_string(),
        name,
        description: f.required("description", p),
        category: f.get("category"),
        min_crew: f.min_crew(p),
        based_on: f.based_on(p),
        files: Vec::new(),
    })
}

/// Parses one agent file, as `load_dir` would, without the library around it.
pub fn parse_agent_text(slug: &str, text: &str) -> Result<AgentFile, Vec<Problem>> {
    let mut p = Problems::default();
    let rel = format!("agents/{slug}.md");
    let agent = parse_agent(&rel, slug, text, &mut p);
    match agent {
        Some(agent) if p.0.is_empty() => Ok(agent),
        _ => Err(p.0),
    }
}

/// A path from an index or a skill folder that stays inside its folder.
pub fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path
            .split('/')
            .all(|part| !part.is_empty() && plain_name(part))
}

fn plain_name(name: &str) -> bool {
    !name.starts_with('.')
        && !name
            .chars()
            .any(|c| c == ':' || c == '\\' || c.is_control())
}

pub fn runs_code(skill: &SkillFile) -> bool {
    skill.files.iter().any(|f| {
        if !f.path.ends_with(".md") {
            return true;
        }
        let text = String::from_utf8_lossy(&f.bytes)
            .replace("\\\r\n", " ")
            .replace("\\\n", " ");
        has_shell_fence(&text)
            || pipes_to_shell(&text)
            || fenced_blocks(&text)
                .iter()
                .any(|b| pipes_to_shell(&b.replace('\n', " ")))
            || has_script_url(&text)
    })
}

const SHELL_FENCES: [&str; 18] = [
    "sh",
    "bash",
    "zsh",
    "shell",
    "console",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "powershell",
    "pwsh",
    "ps1",
    "ps",
    "cmd",
    "bat",
    "batch",
    "shellscript",
    "shell-session",
];

fn has_shell_fence(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        let rest = if line.starts_with("```") {
            line.trim_start_matches('`')
        } else if line.starts_with("~~~") {
            line.trim_start_matches('~')
        } else {
            return false;
        };
        let lang: String = rest
            .trim_start()
            .trim_start_matches('{')
            .trim_start_matches('.')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let lang = lang.to_ascii_lowercase();
        SHELL_FENCES.contains(&lang.as_str()) || lang.starts_with("sh-")
    })
}

const FETCHERS: [&str; 6] = [
    "curl",
    "wget",
    "iwr",
    "irm",
    "invoke-webrequest",
    "invoke-restmethod",
];
const RUNNERS: [&str; 18] = [
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "eval",
    "source",
    "exec",
    "iex",
    "invoke-expression",
    "python",
    "python3",
    "ruby",
    "perl",
    "node",
    "pwsh",
    "powershell",
];

/// The text inside each ``` or ~~~ block.
fn fenced_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut open: Option<String> = None;
    for line in text.lines() {
        let fence = line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~");
        match (&mut open, fence) {
            (None, true) => open = Some(String::new()),
            (Some(_), true) => blocks.extend(open.take()),
            (Some(block), false) => {
                block.push_str(line);
                block.push('\n');
            }
            (None, false) => {}
        }
    }
    blocks.extend(open);
    blocks
}

/// A download and a shell or `eval` on the same line: `curl … | sh`, `sh -c "$(curl …)"`,
/// `bash <(curl …)`, `iex (irm …)` and the like, in or out of a code block.
fn pipes_to_shell(text: &str) -> bool {
    text.to_ascii_lowercase().lines().any(|line| {
        let words: Vec<&str> = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')))
            .filter(|w| !w.is_empty())
            .map(|w| w.rsplit('/').next().unwrap_or(w))
            .collect();
        words.iter().any(|w| FETCHERS.contains(w)) && words.iter().any(|w| RUNNERS.contains(w))
    })
}

const SCRIPT_EXTENSIONS: [&str; 14] = [
    ".sh", ".bash", ".zsh", ".py", ".js", ".mjs", ".cjs", ".ts", ".rb", ".pl", ".ps1", ".bat",
    ".cmd", ".command",
];

fn has_script_url(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("http") {
        let tail = &rest[at..];
        if tail.starts_with("http://") || tail.starts_with("https://") {
            let end = tail
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, ')' | '>' | '"' | '\'' | ']' | '`' | '<')
                })
                .unwrap_or(tail.len());
            let url = tail[..end].split(['?', '#']).next().unwrap_or("");
            let url = url.trim_end_matches(['.', ',', ';', ':', '!', '?']);
            if SCRIPT_EXTENSIONS.iter().any(|ext| url.ends_with(ext)) {
                return true;
            }
        }
        rest = &tail[4..];
    }
    false
}

#[derive(Clone, Copy, PartialEq)]
enum Run {
    /// Letters, digits, `_` and `-`.
    Token,
    /// Letters and digits only.
    Alnum,
    /// A token with at least one digit.
    WithDigit,
}

const SECRET_PREFIXES: [(&str, usize, &str, Run); 24] = [
    ("AKIA", 16, "AWS access key", Run::Token),
    ("ASIA", 16, "AWS access key", Run::Token),
    ("ghp_", 36, "GitHub token", Run::Token),
    ("gho_", 36, "GitHub token", Run::Token),
    ("ghs_", 36, "GitHub token", Run::Token),
    ("ghu_", 36, "GitHub token", Run::Token),
    ("ghr_", 36, "GitHub token", Run::Token),
    ("glpat-", 20, "GitLab token", Run::Token),
    ("npm_", 36, "npm token", Run::Alnum),
    ("sk_live_", 24, "Stripe key", Run::Token),
    ("rk_live_", 24, "Stripe key", Run::Token),
    ("github_pat_", 22, "GitHub token", Run::Token),
    ("sk-ant-", 20, "Anthropic key", Run::Token),
    ("sk-proj-", 20, "OpenAI key", Run::Token),
    ("sk-", 20, "OpenAI key", Run::WithDigit),
    ("xoxa-", 10, "Slack token", Run::Token),
    ("xoxb-", 10, "Slack token", Run::Token),
    ("xoxo-", 10, "Slack token", Run::Token),
    ("xoxp-", 10, "Slack token", Run::Token),
    ("xoxr-", 10, "Slack token", Run::Token),
    ("xoxs-", 10, "Slack token", Run::Token),
    ("xoxe-", 10, "Slack token", Run::Token),
    ("xoxe.", 10, "Slack token", Run::Token),
    ("AIza", 35, "Google API key", Run::Token),
];

pub(crate) fn has_secret(text: &str) -> Option<&'static str> {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        return Some("private key");
    }
    let token_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    for (prefix, min, kind, rule) in SECRET_PREFIXES {
        for (at, _) in text.match_indices(prefix) {
            if text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            let run: String = text[at + prefix.len()..]
                .chars()
                .take_while(|c| match rule {
                    Run::Alnum => c.is_ascii_alphanumeric(),
                    _ => token_char(*c),
                })
                .collect();
            let digits = rule != Run::WithDigit || run.chars().any(|c| c.is_ascii_digit());
            if run.chars().count() >= min && digits {
                return Some(kind);
            }
        }
    }
    let lower = text.to_ascii_lowercase();
    let keys = ["aws_secret_access_key", "secretaccesskey", "aws_secret_key"];
    for (at, key) in keys.iter().flat_map(|k| lower.match_indices(k)) {
        let after = text[at + key.len()..].trim_start_matches([' ', '\t', '"', '\'']);
        let Some(value) = after.strip_prefix(['=', ':']) else {
            continue;
        };
        let value = value.trim_start_matches([' ', '\t', '"', '\'']);
        let run = value
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '+' | '='))
            .count();
        if run >= 30 {
            return Some("AWS secret key");
        }
    }
    None
}

/// First folders of absolute paths on macOS, Linux and in containers. Paths like `/api/users`
/// are URL routes, not files, and stay allowed.
const ROOTS: [&str; 18] = [
    "Users",
    "root",
    "etc",
    "usr",
    "var",
    "tmp",
    "opt",
    "private",
    "bin",
    "sbin",
    "Library",
    "System",
    "Applications",
    "Volumes",
    "proc",
    "mnt",
    "srv",
    "nix",
];

/// Also common as URL routes, so they count only with a folder below them.
const NESTED_ROOTS: [&str; 3] = ["home", "dev", "workspace"];

/// Standard streams and devices every shell script uses.
const DEVICES: [&str; 8] = [
    "null", "stdin", "stdout", "stderr", "tty", "zero", "random", "urandom",
];

/// `rest` is the text after the leading `/`, starting with `segment`.
fn deeper(segment: &str, rest: &str) -> bool {
    let Some(below) = rest[segment.len()..].strip_prefix('/') else {
        return false;
    };
    let next: String = below
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    !next.is_empty() && !(segment == "dev" && DEVICES.contains(&next.as_str()))
}

fn path_start(before: Option<char>) -> bool {
    before.is_none_or(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '"' | '\'' | '(' | '[' | '<' | '>' | '|' | '=' | ':' | ',' | '{'
            )
    })
}

fn has_absolute_path(text: &str) -> Option<String> {
    if text.contains("file://") {
        return Some("file://".into());
    }
    let lower = text.to_ascii_lowercase();
    for home in ["$home", "${home}", "%userprofile%"] {
        for (at, _) in lower.match_indices(home) {
            if matches!(lower[at + home.len()..].chars().next(), Some('/' | '\\')) {
                return Some(text[at..at + home.len()].to_string());
            }
        }
    }
    for (at, c) in text.char_indices() {
        if !matches!(c, '/' | '~') || !path_start(text[..at].chars().next_back()) {
            continue;
        }
        let rest = &text[at + 1..];
        let segment: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .collect();
        let after = rest[segment.len()..].chars().next();
        let absolute = match c {
            '~' => {
                rest.starts_with('/')
                    || (!segment.is_empty()
                        && !segment.starts_with(|c: char| c.is_ascii_digit())
                        && after == Some('/'))
            }
            _ => {
                (ROOTS.contains(&segment.as_str())
                    || (NESTED_ROOTS.contains(&segment.as_str()) && deeper(&segment, rest)))
                    && after.is_none_or(|c| {
                        c == '/' || c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ')')
                    })
            }
        };
        if absolute {
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ')'))
                .unwrap_or(rest.len());
            return Some(format!("{c}{}", &rest[..end]));
        }
    }
    let bytes = text.as_bytes();
    for i in 0..bytes.len().saturating_sub(2) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && bytes[i + 2] == b'\\'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            return Some(format!("{}:\\", bytes[i] as char));
        }
    }
    None
}
