use std::fs;
use std::path::Path;

use crew_library::{Problem, SkillFile, SkillPart, load_dir, runs_code, safe_relative_path};
use tempfile::TempDir;

fn agent(name: &str, extra: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\nrole: Engineer\ndescription: Builds things.\nemoji: 🔨\ndivision: Engineering\n{extra}---\n{body}\n"
    )
}

fn write(root: &Path, rel: &str, contents: impl AsRef<[u8]>) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn valid() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        root,
        "agents/forge.md",
        agent(
            "Forge",
            "permission: edit-files\nruntime: claude-code\nmodel: sonnet\n",
            "Build it.",
        ),
    );
    write(
        root,
        "skills/notes/SKILL.md",
        "---\nname: notes\ndescription: Writes notes.\n---\nDo it.\n",
    );
    write(
        root,
        "teams/ship.json",
        r#"{"name":"Ship","description":"Ships.","agents":["forge"]}"#,
    );
    dir
}

fn problems(root: &Path) -> Vec<String> {
    match load_dir(root) {
        Ok(_) => vec![],
        Err(p) => p.iter().map(Problem::to_string).collect(),
    }
}

fn has(problems: &[String], needle: &str) -> bool {
    problems.iter().any(|p| p.contains(needle))
}

#[test]
fn a_valid_library_loads() {
    let dir = valid();
    let lib = load_dir(dir.path()).unwrap();
    assert_eq!(lib.agents.len(), 1);
    assert_eq!(lib.agents[0].slug, "forge");
    assert_eq!(lib.agents[0].instructions, "Build it.");
    assert_eq!(lib.skills[0].files[0].path, "SKILL.md");
    assert_eq!(lib.teams[0].agents, vec!["forge"]);
}

#[test]
fn an_unknown_key_is_refused() {
    let dir = valid();
    write(
        dir.path(),
        "agents/forge.md",
        agent("Forge", "color: red\n", "x"),
    );
    let p = problems(dir.path());
    assert!(has(&p, "agents/forge.md: unknown key `color`"), "{p:?}");
}

#[test]
fn an_agent_needs_a_role_a_division_and_an_emoji() {
    let dir = valid();
    write(
        dir.path(),
        "agents/bare.md",
        "---\nname: Bare\ndescription: x\n---\nbody\n",
    );
    let p = problems(dir.path());
    for key in ["role", "division", "emoji"] {
        assert!(
            has(&p, &format!("agents/bare.md: missing `{key}`")),
            "{p:?}"
        );
    }
}

#[test]
fn an_agent_over_twelve_thousand_tokens_is_refused() {
    let dir = valid();
    write(
        dir.path(),
        "agents/big.md",
        agent("Big", "", &"a".repeat(48_000)),
    );
    assert!(problems(dir.path()).is_empty());
    write(
        dir.path(),
        "agents/big.md",
        agent("Big", "", &"a".repeat(48_001)),
    );
    assert!(has(&problems(dir.path()), "over 12000 tokens"));
}

#[test]
fn duplicate_slugs_and_names_are_refused() {
    let dir = valid();
    write(dir.path(), "agents/forge-two.md", agent("forge", "", "x"));
    write(
        dir.path(),
        "teams/forge.json",
        r#"{"name":"Forge team","description":"x","agents":["forge"]}"#,
    );
    let p = problems(dir.path());
    assert!(has(&p, "duplicate name `forge`"), "{p:?}");
    assert_eq!(p.len(), 1, "{p:?}");
}

#[test]
fn a_team_naming_a_missing_agent_is_refused() {
    let dir = valid();
    write(
        dir.path(),
        "teams/ship.json",
        r#"{"name":"Ship","description":"x","agents":["forge","ghost"]}"#,
    );
    assert!(has(
        &problems(dir.path()),
        "teams/ship.json: no agent `ghost`"
    ));
}

#[test]
fn secrets_are_refused() {
    let cases = [
        format!("AKIA{}", "A".repeat(16)),
        format!("ghp_{}", "a".repeat(36)),
        "sk-ant-api03-abcdefghijklmnopqrstuvwxyz".to_string(),
        "-----BEGIN PRIVATE KEY-----".to_string(),
        "xoxb-1234567890-abcdefghij".to_string(),
        format!("AIza{}", "b".repeat(35)),
    ];
    for secret in cases {
        let dir = valid();
        write(
            dir.path(),
            "agents/forge.md",
            agent("Forge", "", &format!("key {secret} here")),
        );
        assert!(
            has(&problems(dir.path()), "looks like a secret"),
            "{secret}"
        );
    }
    let dir = valid();
    write(
        dir.path(),
        "agents/forge.md",
        agent("Forge", "", "AKIA and ghp_ alone are fine"),
    );
    assert!(problems(dir.path()).is_empty());
}

#[test]
fn absolute_paths_are_refused() {
    for path in ["/Users/x/", "/home/x/", "C:\\work", "file:///tmp"] {
        let dir = valid();
        write(
            dir.path(),
            "skills/notes/SKILL.md",
            format!("---\nname: notes\ndescription: x\n---\nsee {path}\n"),
        );
        assert!(has(&problems(dir.path()), "absolute path"), "{path}");
    }
    let dir = valid();
    write(
        dir.path(),
        "skills/notes/SKILL.md",
        "---\nname: notes\ndescription: x\n---\nsee ~/.claude/skills\n",
    );
    assert!(problems(dir.path()).is_empty());
}

#[test]
fn a_file_over_64kb_or_binary_is_refused() {
    let dir = valid();
    write(dir.path(), "skills/notes/data.txt", "a".repeat(65_536));
    assert!(problems(dir.path()).is_empty());
    write(dir.path(), "skills/notes/data.txt", "a".repeat(65_537));
    assert!(has(&problems(dir.path()), "over 65536 bytes"));
    write(dir.path(), "skills/notes/data.txt", b"a\0b");
    assert!(has(&problems(dir.path()), "binary"));
    write(dir.path(), "skills/notes/data.txt", [0xff, 0xfe, b'a']);
    assert!(has(&problems(dir.path()), "binary"));
}

#[test]
fn skill_files_must_stay_inside_the_folder() {
    let dir = valid();
    write(dir.path(), "skills/notes/scripts/a.sh", "echo hi\n");
    assert!(problems(dir.path()).is_empty());
    write(dir.path(), "skills/notes/.hidden", "x");
    assert!(has(&problems(dir.path()), "skills/notes/.hidden: hidden"));
    fs::remove_file(dir.path().join("skills/notes/.hidden")).unwrap();
    std::os::unix::fs::symlink("/etc/hosts", dir.path().join("skills/notes/link")).unwrap();
    assert!(has(&problems(dir.path()), "skills/notes/link: symlink"));

    assert!(safe_relative_path("scripts/a.sh"));
    for bad in [
        "..",
        "../x",
        "a/../b",
        "/etc/passwd",
        ".hidden",
        "a/.git/x",
        "",
        "a//b",
        "C:\\x",
    ] {
        assert!(!safe_relative_path(bad), "{bad}");
    }
}

fn skill(files: &[(&str, &str)]) -> SkillFile {
    SkillFile {
        slug: "s".into(),
        name: "s".into(),
        description: "d".into(),
        category: None,
        min_crew: None,
        based_on: None,
        files: files
            .iter()
            .map(|(p, b)| SkillPart {
                path: p.to_string(),
                bytes: b.as_bytes().to_vec(),
            })
            .collect(),
    }
}

#[test]
fn runs_code_follows_the_spec() {
    assert!(runs_code(&skill(&[
        ("SKILL.md", "x"),
        ("scripts/a.sh", "echo")
    ])));
    assert!(runs_code(&skill(&[("SKILL.md", "```bash\nls\n```\n")])));
    assert!(runs_code(&skill(&[(
        "SKILL.md",
        "Get [it](https://example.com/x.py)."
    )])));
    assert!(!runs_code(&skill(&[
        ("SKILL.md", "```text\nls\n```\n"),
        ("templates/notes.md", "# Notes")
    ])));
}

#[test]
fn bad_min_crew_and_based_on_are_refused() {
    let dir = valid();
    write(
        dir.path(),
        "agents/forge.md",
        agent("Forge", "min_crew: soon\nbased_on: ftp://x\n", "x"),
    );
    let p = problems(dir.path());
    assert!(has(&p, "`min_crew`"), "{p:?}");
    assert!(has(&p, "`based_on`"), "{p:?}");
}

#[test]
fn an_absolute_path_after_a_harmless_match_is_refused() {
    for text in ["src/Users/x then /Users/x/", "foo/home/bar then /home/x/"] {
        let dir = valid();
        write(
            dir.path(),
            "skills/notes/SKILL.md",
            format!("---\nname: notes\ndescription: x\n---\n{text}\n"),
        );
        assert!(has(&problems(dir.path()), "absolute path"), "{text}");
    }
}
