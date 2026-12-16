use std::fs;
use std::path::Path;

use crew_library::{Kind, build_index, check_dir, load_dir, render_index, sha256_hex, write_index};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, contents: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

const AGENT: &str = "---\nname: Forge\nrole: Engineer\ndescription: Builds things.\nemoji: 🔨\ndivision: Engineering\npermission: edit-files\ncan: edits files\n---\nBuild it well.\n";
const SKILL: &str = "---\nname: notes\ndescription: Writes release notes for you.\n---\nRun the script, then fill the template. This line makes the file longer.\n";

fn library() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(root, "agents/forge.md", AGENT);
    write(root, "skills/notes/SKILL.md", SKILL);
    write(root, "skills/notes/scripts/b.sh", "echo b\n");
    write(root, "skills/notes/scripts/a.sh", "echo a\n");
    write(
        root,
        "teams/ship.json",
        r#"{"name":"Ship","description":"Ships.","agents":["forge"]}"#,
    );
    dir
}

#[test]
fn the_index_lists_each_item_with_hashes() {
    let dir = library();
    let index = build_index(&load_dir(dir.path()).unwrap());
    assert_eq!(index.version, 1);
    let kinds: Vec<Kind> = index.items.iter().map(|i| i.kind).collect();
    assert_eq!(kinds, [Kind::Agent, Kind::Skill, Kind::Team]);

    let agent = &index.items[0];
    assert_eq!(agent.hash, sha256_hex(AGENT.as_bytes()));
    assert_eq!(agent.files[0].path, "agents/forge.md");
    assert_eq!(agent.files[0].bytes, AGENT.len() as u64);
    assert_eq!(agent.role.as_deref(), Some("Engineer"));
    assert_eq!(agent.can.as_deref(), Some("edits files"));

    let skill = &index.items[1];
    let paths: Vec<&str> = skill.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "skills/notes/SKILL.md",
            "skills/notes/scripts/a.sh",
            "skills/notes/scripts/b.sh"
        ]
    );
    assert!(skill.runs_code);
    let before = skill.hash.clone();
    write(dir.path(), "skills/notes/scripts/a.sh", "echo A\n");
    let after = build_index(&load_dir(dir.path()).unwrap());
    assert_ne!(after.items[1].hash, before);
    assert_eq!(after.items[0].hash, agent.hash);

    assert_eq!(index.items[2].members, vec!["forge"]);
}

#[test]
fn skill_cards_count_the_description_and_the_whole_file() {
    let dir = library();
    let index = build_index(&load_dir(dir.path()).unwrap());
    let skill = &index.items[1];
    assert_eq!(
        skill.tokens,
        crew_library::estimate_tokens("Writes release notes for you.")
    );
    assert_eq!(
        skill.tokens_when_used,
        Some(crew_library::estimate_tokens(SKILL))
    );
}

#[test]
fn a_stale_index_is_reported_and_write_fixes_it() {
    let dir = library();
    let stale = |r: Result<_, Vec<crew_library::Problem>>| {
        r.err().is_some_and(|p| {
            p.iter()
                .any(|p| p.to_string().contains("index.json is stale"))
        })
    };
    assert!(stale(check_dir(dir.path())));
    write_index(dir.path()).unwrap();
    assert!(check_dir(dir.path()).is_ok());
    write(dir.path(), "agents/forge.md", &format!("{AGENT}x\n"));
    assert!(stale(check_dir(dir.path())));
}

#[test]
fn the_index_is_stable() {
    let dir = library();
    let lib = load_dir(dir.path()).unwrap();
    let a = render_index(&build_index(&lib));
    let b = render_index(&build_index(&load_dir(dir.path()).unwrap()));
    assert_eq!(a, b);
    assert!(a.ends_with("}\n"));
    assert!(a.contains("\n  \"version\": 1"));
}

#[test]
fn index_paths_never_escape() {
    let dir = library();
    let index = build_index(&load_dir(dir.path()).unwrap());
    for file in index.items.iter().flat_map(|i| &i.files) {
        assert!(!file.path.starts_with('/'), "{}", file.path);
        assert!(!file.path.split('/').any(|p| p == ".."), "{}", file.path);
        assert!(crew_library::safe_relative_path(&file.path));
    }
}
