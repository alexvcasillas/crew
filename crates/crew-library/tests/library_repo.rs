use std::fs;
use std::path::PathBuf;

use crew_library::{DIVISIONS, Library, STARTER_SLUGS, check_dir, estimate_tokens, load_dir};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
}

fn library() -> Library {
    load_dir(&root()).unwrap_or_else(|p| panic!("{p:?}"))
}

#[test]
fn the_real_library_passes_the_checker() {
    if let Err(problems) = check_dir(&root()) {
        panic!(
            "{}",
            problems
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[test]
fn the_seed_is_between_fifteen_and_twenty_five_agents() {
    assert_eq!(library().agents.len(), 20);
}

#[test]
fn every_adapted_agent_credits_its_source() {
    for a in library()
        .agents
        .iter()
        .filter(|a| !STARTER_SLUGS.contains(&a.slug.as_str()))
    {
        let source = a.based_on.as_deref().unwrap_or("");
        assert!(
            source.starts_with("https://github.com/msitarzewski/agency-agents/blob/"),
            "{}: {source}",
            a.slug
        );
    }
    let notice = fs::read_to_string(root().join("NOTICE")).unwrap();
    assert!(notice.contains("AgentLand Contributors"));
}

#[test]
fn every_division_has_agents() {
    let lib = library();
    for division in DIVISIONS {
        let n = lib.agents.iter().filter(|a| a.division == division).count();
        assert!(n >= 2, "{division} has {n}");
    }
}

#[test]
fn adapted_agents_fit_the_cap_with_room() {
    for a in library().agents {
        assert!(estimate_tokens(&a.instructions) < 9000, "{}", a.slug);
    }
}

#[test]
fn adapted_agents_dropped_persona_padding() {
    for a in library().agents {
        assert!(
            !a.instructions.contains("Your Identity & Memory"),
            "{}",
            a.slug
        );
        assert!(
            !a.instructions.lines().any(|l| l.starts_with("color:")),
            "{}",
            a.slug
        );
        assert!(!a.text.contains("\nvibe:"), "{}", a.slug);
    }
}

#[test]
fn the_library_has_skills_with_and_without_code() {
    let lib = library();
    let mut slugs: Vec<&str> = lib.skills.iter().map(|s| s.slug.as_str()).collect();
    slugs.sort();
    assert_eq!(
        slugs,
        ["bug-report", "pr-description", "release-notes", "test-plan"]
    );
    for skill in &lib.skills {
        let scripts = skill
            .files
            .iter()
            .filter(|f| !f.path.ends_with(".md"))
            .count();
        if skill.slug == "release-notes" {
            assert!(crew_library::runs_code(skill));
            assert_eq!(scripts, 2);
        } else {
            assert!(!crew_library::runs_code(skill), "{}", skill.slug);
        }
    }
}

#[test]
fn there_are_three_teams_and_each_member_exists() {
    let lib = library();
    assert_eq!(lib.teams.len(), 3);
    for team in &lib.teams {
        for member in &team.agents {
            assert!(lib.agents.iter().any(|a| &a.slug == member), "{member}");
        }
    }
}

#[test]
fn codeowners_covers_the_library_its_checker_and_ci() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.github/CODEOWNERS");
    let text = fs::read_to_string(path).unwrap();
    for dir in ["/library/", "/crates/crew-library/", "/.github/"] {
        assert!(
            text.lines()
                .any(|l| l.split_whitespace().next() == Some(dir) && l.contains("@alexvcasillas")),
            "{dir}"
        );
    }
}

#[test]
fn read_only_agents_are_never_told_to_run_commands() {
    for a in library().agents {
        if a.permission != Some(crew_library::SuggestedPermission::ReadOnly) {
            continue;
        }
        let body = a.instructions.to_lowercase();
        for phrase in [
            "foreground",
            "under 10 minutes",
            "npx ",
            "run scans",
            "run the tests",
            "reproduce it on",
        ] {
            assert!(!body.contains(phrase), "{} says {phrase:?}", a.slug);
        }
    }
}

#[test]
fn the_auditors_match_their_permissions() {
    let lib = library();
    let agent = |slug: &str| lib.agents.iter().find(|a| a.slug == slug).unwrap().clone();
    let a11y = agent("accessibility-auditor");
    assert_eq!(
        a11y.permission,
        Some(crew_library::SuggestedPermission::Auto)
    );
    assert!(
        a11y.instructions.contains("Never change"),
        "auto, but never edits"
    );
    for slug in ["ai-generated-code-auditor", "security-engineer"] {
        let a = agent(slug);
        assert_eq!(
            a.permission,
            Some(crew_library::SuggestedPermission::ReadOnly),
            "{slug}"
        );
        assert!(a.instructions.contains("You only read"), "{slug}");
    }
}

#[test]
fn sentinel_reads_build_scripts_before_running_an_outside_pr() {
    let body = crew_library::starter("sentinel").unwrap().instructions;
    for needle in [
        "outside the project",
        "build.rs",
        "package.json",
        "Makefile",
        "CI",
        "before you run",
    ] {
        assert!(body.contains(needle), "{needle}");
    }
}

#[test]
fn the_accessibility_auditor_reads_build_scripts_before_running_an_outside_pr() {
    let lib = library();
    let a11y = lib
        .agents
        .iter()
        .find(|a| a.slug == "accessibility-auditor")
        .unwrap();
    for needle in [
        "outside the project",
        "build.rs",
        "package.json",
        "install hooks",
        "dev server config",
        "before you run",
    ] {
        assert!(a11y.instructions.contains(needle), "{needle}");
    }
}
