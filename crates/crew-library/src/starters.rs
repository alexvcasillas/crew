use crate::check::parse_agent_text;
use crate::model::{AgentFile, TeamFile};

pub const STARTER_SLUGS: [&str; 3] = ["forge", "sentinel", "scout"];

pub fn starter_text(slug: &str) -> Option<&'static str> {
    match slug {
        "forge" => Some(include_str!("../../../library/agents/forge.md")),
        "sentinel" => Some(include_str!("../../../library/agents/sentinel.md")),
        "scout" => Some(include_str!("../../../library/agents/scout.md")),
        _ => None,
    }
}

pub fn starter(slug: &str) -> Option<AgentFile> {
    let text = starter_text(slug)?;
    Some(parse_agent_text(slug, text).expect("the bundled starters pass library-check"))
}

/// Forge, Sentinel and Scout, in that order.
pub fn starters() -> Vec<AgentFile> {
    STARTER_SLUGS
        .iter()
        .filter_map(|slug| starter(slug))
        .collect()
}

const TEAM_FILES: [(&str, &str); 3] = [
    (
        "ship-a-feature",
        include_str!("../../../library/teams/ship-a-feature.json"),
    ),
    (
        "explore-a-codebase",
        include_str!("../../../library/teams/explore-a-codebase.json"),
    ),
    (
        "security-pass",
        include_str!("../../../library/teams/security-pass.json"),
    ),
];

/// Ship a feature, Explore a codebase and Security pass, in that order.
pub fn builtin_teams() -> Vec<TeamFile> {
    TEAM_FILES
        .iter()
        .map(|(slug, text)| TeamFile {
            slug: slug.to_string(),
            text: text.to_string(),
            ..serde_json::from_str(text).expect("the bundled teams pass library-check")
        })
        .collect()
}
