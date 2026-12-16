use std::fs;

use crew_library::{
    STARTER_SLUGS, SuggestedPermission, SuggestedRuntime, estimate_tokens, starter, starter_text,
    starters,
};

#[test]
fn the_three_starters_parse_in_order() {
    let all = starters();
    let names: Vec<&str> = all.iter().map(|a| a.name.as_str()).collect();
    let roles: Vec<&str> = all.iter().map(|a| a.role.as_str()).collect();
    assert_eq!(names, ["Forge", "Sentinel", "Scout"]);
    assert_eq!(roles, ["Engineer", "Reviewer", "Explorer"]);
    assert_eq!(STARTER_SLUGS, ["forge", "sentinel", "scout"]);
    assert!(starter("nobody").is_none());
}

#[test]
fn starter_settings_match_the_spec() {
    let expect = [
        ("forge", SuggestedPermission::EditFiles, "edits files"),
        ("sentinel", SuggestedPermission::Auto, "reads, runs tests"),
        ("scout", SuggestedPermission::ReadOnly, "read-only"),
    ];
    for (slug, permission, can) in expect {
        let a = starter(slug).unwrap();
        assert_eq!(a.runtime, Some(SuggestedRuntime::ClaudeCode), "{slug}");
        assert_eq!(a.model.as_deref(), Some("sonnet"), "{slug}");
        assert_eq!(a.permission, Some(permission), "{slug}");
        assert_eq!(a.can.as_deref(), Some(can), "{slug}");
    }
}

#[test]
fn starters_are_light() {
    for a in starters() {
        assert!(estimate_tokens(&a.instructions) < 1500, "{}", a.name);
    }
}

#[test]
fn starters_teach_crews_way_of_working() {
    for a in starters() {
        assert!(
            a.instructions.contains('@'),
            "{} hands off with an @mention",
            a.name
        );
    }
    let body = |slug| starter(slug).unwrap().instructions;
    assert!(body("forge").contains("10 minutes"));
    assert!(body("forge").contains("pull request"));
    assert!(body("sentinel").contains("draft"));
    assert!(body("sentinel").contains("never post"));
    assert!(body("scout").contains("read-only"));
}

#[test]
fn the_embedded_text_is_the_file() {
    for slug in STARTER_SLUGS {
        let path = format!(
            "{}/../../library/agents/{slug}.md",
            env!("CARGO_MANIFEST_DIR")
        );
        assert_eq!(
            starter_text(slug).unwrap(),
            fs::read_to_string(path).unwrap()
        );
    }
}
