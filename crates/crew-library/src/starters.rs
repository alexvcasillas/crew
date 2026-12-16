use crate::check::parse_agent_text;
use crate::model::AgentFile;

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
