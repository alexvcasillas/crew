use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::check::{Problem, load_dir, runs_code};
use crate::format::estimate_tokens;
use crate::model::{Kind, Library, SuggestedPermission, SuggestedRuntime};

pub const INDEX_VERSION: u32 = 1;
const STALE: &str =
    "index.json is stale, run `cargo run -p crew-library --bin library-check -- --write`";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexFile {
    /// Relative to `library/`.
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub kind: Kind,
    pub slug: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    /// An agent's division or a skill's category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub division: Option<String>,
    /// Agents: the instructions. Skills: the description, which is in every run.
    pub tokens: u32,
    /// Skills: the whole `SKILL.md`, loaded when the skill is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_when_used: Option<u32>,
    #[serde(default)]
    pub runs_code: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_crew: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub based_on: Option<String>,
    pub hash: String,
    pub files: Vec<IndexFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<SuggestedRuntime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<SuggestedPermission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub version: u32,
    pub items: Vec<IndexEntry>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn skill_hash(files: &[IndexFile]) -> String {
    let mut sorted: Vec<&IndexFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let joined: String = sorted
        .iter()
        .map(|f| format!("{}\0{}\n", f.path, f.sha256))
        .collect();
    sha256_hex(joined.as_bytes())
}

fn file(path: String, bytes: &[u8]) -> IndexFile {
    IndexFile {
        path,
        sha256: sha256_hex(bytes),
        bytes: bytes.len() as u64,
    }
}

fn entry(
    kind: Kind,
    slug: &str,
    name: &str,
    description: &str,
    files: Vec<IndexFile>,
) -> IndexEntry {
    let hash = match kind {
        Kind::Skill => skill_hash(&files),
        _ => files[0].sha256.clone(),
    };
    IndexEntry {
        kind,
        slug: slug.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        emoji: None,
        division: None,
        tokens: 0,
        tokens_when_used: None,
        runs_code: false,
        min_crew: None,
        based_on: None,
        hash,
        files,
        members: Vec::new(),
        runtime: None,
        model: None,
        permission: None,
        can: None,
        role: None,
    }
}

pub fn build_index(lib: &Library) -> Index {
    let mut items = Vec::new();
    for a in &lib.agents {
        let files = vec![file(format!("agents/{}.md", a.slug), a.text.as_bytes())];
        items.push(IndexEntry {
            emoji: Some(a.emoji.clone()),
            division: Some(a.division.clone()),
            tokens: estimate_tokens(&a.instructions),
            min_crew: a.min_crew.clone(),
            based_on: a.based_on.clone(),
            runtime: a.runtime,
            model: a.model.clone(),
            permission: a.permission,
            can: a.can.clone(),
            role: Some(a.role.clone()),
            ..entry(Kind::Agent, &a.slug, &a.name, &a.description, files)
        });
    }
    for s in &lib.skills {
        let mut files: Vec<IndexFile> = s
            .files
            .iter()
            .map(|f| file(format!("skills/{}/{}", s.slug, f.path), &f.bytes))
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let main = s.files.iter().find(|f| f.path == "SKILL.md");
        items.push(IndexEntry {
            division: s.category.clone(),
            tokens: estimate_tokens(&s.description),
            tokens_when_used: main.map(|f| estimate_tokens(&String::from_utf8_lossy(&f.bytes))),
            runs_code: runs_code(s),
            min_crew: s.min_crew.clone(),
            based_on: s.based_on.clone(),
            ..entry(Kind::Skill, &s.slug, &s.name, &s.description, files)
        });
    }
    for t in &lib.teams {
        let files = vec![file(format!("teams/{}.json", t.slug), t.text.as_bytes())];
        items.push(IndexEntry {
            members: t.agents.clone(),
            ..entry(Kind::Team, &t.slug, &t.name, &t.description, files)
        });
    }
    items.sort_by(|a, b| (a.kind, &a.slug).cmp(&(b.kind, &b.slug)));
    Index {
        version: INDEX_VERSION,
        items,
    }
}

pub fn render_index(index: &Index) -> String {
    let mut out = serde_json::to_string_pretty(index).expect("the index serializes");
    out.push('\n');
    out
}

pub fn check_dir(root: &Path) -> Result<Index, Vec<Problem>> {
    let index = build_index(&load_dir(root)?);
    let committed = fs::read(root.join("index.json")).unwrap_or_default();
    if committed != render_index(&index).as_bytes() {
        return Err(vec![Problem {
            path: "index.json".into(),
            message: STALE.into(),
        }]);
    }
    Ok(index)
}

pub fn write_index(root: &Path) -> Result<(), Vec<Problem>> {
    let index = build_index(&load_dir(root)?);
    fs::write(root.join("index.json"), render_index(&index)).map_err(|e| {
        vec![Problem {
            path: "index.json".into(),
            message: format!("couldn't write: {e}"),
        }]
    })
}
