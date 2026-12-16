use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Agent,
    Skill,
    Team,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SuggestedRuntime {
    ClaudeCode,
    Codex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SuggestedPermission {
    ReadOnly,
    EditFiles,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFile {
    pub slug: String,
    pub name: String,
    pub role: String,
    pub description: String,
    pub emoji: String,
    pub division: String,
    pub runtime: Option<SuggestedRuntime>,
    pub model: Option<String>,
    pub permission: Option<SuggestedPermission>,
    pub can: Option<String>,
    pub min_crew: Option<String>,
    pub based_on: Option<String>,
    pub instructions: String,
    /// The whole file, front matter included.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPart {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: Option<String>,
    pub min_crew: Option<String>,
    pub based_on: Option<String>,
    /// Sorted by path; includes `SKILL.md`.
    pub files: Vec<SkillPart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamFile {
    #[serde(skip)]
    pub slug: String,
    pub name: String,
    pub description: String,
    pub agents: Vec<String>,
    #[serde(skip)]
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Library {
    pub agents: Vec<AgentFile>,
    pub skills: Vec<SkillFile>,
    pub teams: Vec<TeamFile>,
}
