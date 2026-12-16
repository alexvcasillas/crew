use std::path::PathBuf;

/// Skills install into `<claude>/skills/<name>` and `<codex>/skills/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRoots {
    pub claude: PathBuf,
    pub codex: PathBuf,
}
