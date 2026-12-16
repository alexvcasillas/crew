use crew_library::{STARTER_SLUGS, builtin_teams};

#[test]
fn builtin_teams_match_the_files() {
    let teams = builtin_teams();
    let names: Vec<&str> = teams.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["Ship a feature", "Explore a codebase", "Security pass"]
    );
    assert_eq!(teams[0].agents, ["forge", "sentinel"]);
    assert_eq!(teams[1].agents, ["scout"]);
    assert_eq!(teams[2].agents, ["security-engineer", "sentinel"]);
    assert_eq!(teams[0].slug, "ship-a-feature");
    assert_eq!(
        teams[0].description,
        "Forge builds it, Sentinel reviews it before you merge."
    );
}

#[test]
fn a_team_template_for_scout_needs_nothing_from_the_library() {
    let teams = builtin_teams();
    for team in &teams[..2] {
        assert!(
            team.agents
                .iter()
                .all(|a| STARTER_SLUGS.contains(&a.as_str())),
            "{}",
            team.name
        );
    }
    let extra: Vec<&str> = teams[2]
        .agents
        .iter()
        .map(String::as_str)
        .filter(|a| !STARTER_SLUGS.contains(a))
        .collect();
    assert_eq!(extra, ["security-engineer"]);
}
