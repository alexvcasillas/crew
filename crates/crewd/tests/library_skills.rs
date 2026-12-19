#[path = "library/mod.rs"]
mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crew_core::agent::Runtime;
use crew_proto::{InstalledSkill, LIBRARY_SKILL_EXISTS, Request, ServerMsg};
use support::*;

const SKILL: &str = "release-notes";

fn install_req(runtimes: &[Runtime], name: Option<&str>, replace: bool) -> Request {
    Request::InstallLibrarySkill {
        slug: SKILL.into(),
        runtimes: runtimes.to_vec(),
        name: name.map(str::to_string),
        replace,
        hash: library_hash(SKILL),
    }
}

async fn install(
    c: &mut Client,
    runtimes: &[Runtime],
    name: Option<&str>,
    replace: bool,
) -> Result<Vec<InstalledSkill>, String> {
    c.call(install_req(runtimes, name, replace))
        .await
        .map(|v| serde_json::from_value(v).unwrap())
}

/// Every entry under `dir`, relative, sorted.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            out.push(
                path.strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string(),
            );
            if path.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn library_files(s: &Setup) -> Vec<(String, Vec<u8>)> {
    let root = s.fixture.root().join("skills").join(SKILL);
    tree(&root)
        .into_iter()
        .filter(|p| root.join(p).is_file())
        .map(|p| {
            let bytes = std::fs::read(root.join(&p)).unwrap();
            (p, bytes)
        })
        .collect()
}

fn manifest(s: &Setup) -> Vec<serde_json::Value> {
    std::fs::read(s.home().join("library/installed.json"))
        .map(|b| serde_json::from_slice(&b).unwrap())
        .unwrap_or_default()
}

fn skill_hash(s: &Setup) -> String {
    s.fixture
        .index()
        .items
        .into_iter()
        .find(|e| e.slug == SKILL)
        .unwrap()
        .hash
}

fn skill_dir(root: PathBuf, name: &str) -> PathBuf {
    root.join("skills").join(name)
}

#[tokio::test]
async fn a_skill_installs_into_each_chosen_cli_with_a_marker() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let got = install(&mut c, &[Runtime::ClaudeCode, Runtime::Codex], None, false)
        .await
        .unwrap();
    assert_eq!(got.len(), 2);
    for (root, runtime) in [
        (s.claude(), Runtime::ClaudeCode),
        (s.codex(), Runtime::Codex),
    ] {
        let dir = skill_dir(root, SKILL);
        assert!(
            got.iter()
                .any(|i| i.runtime == runtime && Path::new(&i.path) == dir)
        );
        for (rel, bytes) in library_files(&s) {
            assert_eq!(std::fs::read(dir.join(&rel)).unwrap(), bytes, "{rel}");
        }
        let marker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join(".crew-library")).unwrap()).unwrap();
        assert_eq!(marker["slug"], SKILL);
        assert_eq!(marker["hash"], skill_hash(&s));
    }
    let rows = manifest(&s);
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r["slug"] == SKILL && r["hash"] == skill_hash(&s))
    );
    d.stop().await;
}

#[tokio::test]
async fn gemini_gets_its_own_folder_and_grok_reads_claudes() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let got = install(&mut c, &[Runtime::Gemini], None, false)
        .await
        .unwrap();
    let dir = skill_dir(s.gemini(), SKILL);
    assert!(dir.join("SKILL.md").exists());
    assert_eq!(got[0].runtime, Runtime::Gemini);
    assert_eq!(Path::new(&got[0].path), dir);
    assert!(tree(&s.claude()).is_empty());
    assert_eq!(
        tree(&s.gemini())
            .iter()
            .filter(|p| !p.starts_with("skills"))
            .count(),
        0,
        "nothing but the skill"
    );
    let got = install(
        &mut c,
        &[Runtime::Grok, Runtime::ClaudeCode],
        Some("notes-2"),
        false,
    )
    .await
    .unwrap();
    assert_eq!(got.len(), 1, "one folder serves both");
    assert!(skill_dir(s.claude(), "notes-2").join("SKILL.md").exists());
    d.stop().await;
}

#[tokio::test]
async fn skill_folders_say_where_each_cli_reads() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let got: Vec<crew_proto::SkillFolder> = c.ok(Request::LibrarySkillFolders).await;
    let pairs: Vec<(Runtime, PathBuf)> = got
        .into_iter()
        .map(|f| (f.runtime, PathBuf::from(f.path)))
        .collect();
    assert_eq!(
        pairs,
        [
            (Runtime::ClaudeCode, s.claude().join("skills")),
            (Runtime::Codex, s.codex().join("skills")),
            (Runtime::Gemini, s.gemini().join("skills")),
        ]
    );
    d.stop().await;
}

#[tokio::test]
async fn claude_only_leaves_the_codex_folder_alone() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    install(&mut c, &[Runtime::ClaudeCode], None, false)
        .await
        .unwrap();
    assert!(skill_dir(s.claude(), SKILL).join("SKILL.md").exists());
    assert!(tree(&s.codex()).is_empty());
    assert_eq!(manifest(&s).len(), 1);
    d.stop().await;
}

#[tokio::test]
async fn progress_names_each_file_in_order_before_the_answer() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    install(&mut c, &[Runtime::ClaudeCode, Runtime::Codex], None, false)
        .await
        .unwrap();
    let progress: Vec<(String, u32, u32)> = c
        .pending
        .iter()
        .filter_map(|m| match m {
            ServerMsg::LibrarySkillFile {
                slug,
                path,
                index,
                total,
            } => {
                assert_eq!(slug, SKILL);
                Some((path.clone(), *index, *total))
            }
            _ => None,
        })
        .collect();
    let expected: Vec<(String, u32, u32)> = library_files(&s)
        .into_iter()
        .enumerate()
        .map(|(i, (rel, _))| (rel, i as u32 + 1, 4))
        .collect();
    assert_eq!(progress, expected);
    d.stop().await;
}

#[tokio::test]
async fn an_existing_folder_is_refused_for_both_clis_and_nothing_changes() {
    let s = Setup::new();
    let mine = skill_dir(s.codex(), SKILL);
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("SKILL.md"), "my own").unwrap();
    let d = s.start().await;
    let mut c = d.client().await;
    assert_eq!(
        install(&mut c, &[Runtime::ClaudeCode, Runtime::Codex], None, false)
            .await
            .unwrap_err(),
        LIBRARY_SKILL_EXISTS
    );
    assert_eq!(
        install(&mut c, &[Runtime::Codex], None, true)
            .await
            .unwrap_err(),
        LIBRARY_SKILL_EXISTS,
        "a folder Crew didn't make is never replaced"
    );
    assert!(tree(&s.claude()).is_empty());
    assert_eq!(
        tree(&s.codex()),
        [
            "skills",
            "skills/release-notes",
            "skills/release-notes/SKILL.md"
        ]
    );
    assert_eq!(
        std::fs::read_to_string(mine.join("SKILL.md")).unwrap(),
        "my own"
    );
    assert!(manifest(&s).is_empty());
    d.stop().await;
}

#[tokio::test]
async fn a_failure_halfway_leaves_no_temp_folder_and_no_install() {
    let s = Setup::new();
    let index = s.fixture.index();
    let third = &index.items.iter().find(|e| e.slug == SKILL).unwrap().files[2];
    assert!(third.path.ends_with("format-notes.py"));
    s.fixture.fetcher.put_file(
        "skills/release-notes/scripts/format-notes.py",
        "print('other')\n",
    );
    let d = s.start().await;
    let mut c = d.client().await;
    assert_eq!(
        install(&mut c, &[Runtime::ClaudeCode, Runtime::Codex], None, false)
            .await
            .unwrap_err(),
        "Couldn't download release-notes, try again."
    );
    assert!(
        tree(&s.claude()).iter().all(|p| p == "skills"),
        "{:?}",
        tree(&s.claude())
    );
    assert!(
        tree(&s.codex()).iter().all(|p| p == "skills"),
        "{:?}",
        tree(&s.codex())
    );
    assert!(manifest(&s).is_empty());
    d.stop().await;
}

#[tokio::test]
async fn replace_needs_the_marker_and_the_manifest_to_match() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    install(&mut c, &[Runtime::ClaudeCode], None, false)
        .await
        .unwrap();
    let dir = skill_dir(s.claude(), SKILL);
    let marker = dir.join(".crew-library");
    let good = std::fs::read(&marker).unwrap();

    std::fs::write(&marker, r#"{"slug":"release-notes","hash":"0000"}"#).unwrap();
    assert_eq!(
        install(&mut c, &[Runtime::ClaudeCode], None, true)
            .await
            .unwrap_err(),
        LIBRARY_SKILL_EXISTS
    );
    std::fs::remove_file(&marker).unwrap();
    assert_eq!(
        install(&mut c, &[Runtime::ClaudeCode], None, true)
            .await
            .unwrap_err(),
        LIBRARY_SKILL_EXISTS
    );
    std::fs::write(&marker, &good).unwrap();
    let manifest_path = s.home().join("library/installed.json");
    let rows = std::fs::read(&manifest_path).unwrap();
    std::fs::write(&manifest_path, "[]").unwrap();
    assert_eq!(
        install(&mut c, &[Runtime::ClaudeCode], None, true)
            .await
            .unwrap_err(),
        LIBRARY_SKILL_EXISTS
    );
    std::fs::write(&manifest_path, &rows).unwrap();

    std::fs::write(dir.join("SKILL.md"), "changed by hand").unwrap();
    s.fixture
        .edit("skills/release-notes/templates/notes.md", |t| {
            format!("{t}\nA new line.\n")
        });
    s.fixture.publish();
    c.call(Request::LibraryIndex { refresh: true })
        .await
        .unwrap();
    c.call(Request::InstallLibrarySkill {
        slug: SKILL.into(),
        runtimes: vec![Runtime::ClaudeCode],
        name: None,
        replace: true,
        hash: skill_hash(&s),
    })
    .await
    .unwrap();
    for (rel, bytes) in library_files(&s) {
        assert_eq!(std::fs::read(dir.join(&rel)).unwrap(), bytes, "{rel}");
    }
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert_eq!(marker["hash"], skill_hash(&s));
    let rows = manifest(&s);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["hash"], skill_hash(&s));
    assert!(tree(&s.claude()).iter().all(|p| !p.contains(".crew-tmp")));
    d.stop().await;
}

#[tokio::test]
async fn a_renamed_install_uses_the_new_folder_name() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    install(
        &mut c,
        &[Runtime::ClaudeCode],
        Some("release-notes-2"),
        false,
    )
    .await
    .unwrap();
    let dir = skill_dir(s.claude(), "release-notes-2");
    let text = std::fs::read_to_string(dir.join("SKILL.md")).unwrap();
    assert!(text.contains("\nname: release-notes-2\n"), "{text}");
    assert!(!text.contains("name: release-notes\n"));
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(".crew-library")).unwrap()).unwrap();
    assert_eq!(marker["slug"], SKILL);
    assert_eq!(marker["hash"], skill_hash(&s));
    assert!(!skill_dir(s.claude(), SKILL).exists());
    for bad in ["../evil", "a/b", ".hidden", "UPPER", "-x"] {
        assert!(
            install(&mut c, &[Runtime::ClaudeCode], Some(bad), false)
                .await
                .is_err(),
            "{bad}"
        );
    }
    assert_eq!(
        tree(&s.claude().join("skills")),
        [
            "release-notes-2",
            "release-notes-2/.crew-library",
            "release-notes-2/SKILL.md",
            "release-notes-2/scripts",
            "release-notes-2/scripts/collect-commits.sh",
            "release-notes-2/scripts/format-notes.py",
            "release-notes-2/templates",
            "release-notes-2/templates/notes.md"
        ]
    );
    d.stop().await;
}

#[tokio::test]
async fn scripts_are_not_executable_after_install() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    install(&mut c, &[Runtime::ClaudeCode], None, false)
        .await
        .unwrap();
    let dir = skill_dir(s.claude(), SKILL);
    for rel in tree(&dir) {
        let mode = std::fs::metadata(dir.join(&rel))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        if dir.join(&rel).is_dir() {
            assert_eq!(mode, 0o700, "{rel}");
        } else {
            assert_eq!(mode, 0o600, "{rel}");
        }
    }
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    d.stop().await;
}

#[tokio::test]
async fn an_install_with_no_cli_or_an_unknown_skill_writes_nothing() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    assert!(install(&mut c, &[], None, false).await.is_err());
    assert!(
        c.call(Request::InstallLibrarySkill {
            slug: "nope".into(),
            runtimes: vec![Runtime::ClaudeCode],
            name: None,
            replace: false,
            hash: "x".into(),
        })
        .await
        .is_err()
    );
    assert!(tree(&s.claude()).is_empty());
    d.stop().await;
}

#[tokio::test]
async fn an_install_is_pinned_to_the_version_the_user_saw() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let pinned = |hash: &str| Request::InstallLibrarySkill {
        slug: SKILL.into(),
        runtimes: vec![Runtime::ClaudeCode],
        name: None,
        replace: false,
        hash: hash.into(),
    };
    assert_eq!(
        c.call(pinned("0000")).await.unwrap_err(),
        crew_proto::LIBRARY_CHANGED
    );
    assert!(tree(&s.claude()).is_empty());
    c.call(pinned(&skill_hash(&s))).await.unwrap();
    assert!(skill_dir(s.claude(), SKILL).exists());
    d.stop().await;
}

#[tokio::test]
async fn a_skill_installed_only_for_gemini_is_listed_for_gemini_agents() {
    let s = Setup::new();
    let agy = s.tmp.path().join("agy");
    std::fs::write(&agy, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut opts = s.options();
    opts.agy_bin = Some(agy);
    opts.claude_home = Some(s.claude());
    opts.grok_bin = Some(PathBuf::from("/nonexistent/grok"));
    opts.codex_bin = Some(PathBuf::from("/nonexistent/codex"));
    let d = Daemon::start(&s.home(), opts).await;
    let mut c = d.client().await;
    install(&mut c, &[Runtime::Gemini], None, false)
        .await
        .unwrap();
    std::fs::create_dir_all(s.gemini().join("skills/broken")).unwrap();
    let root = s.tmp.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    let project: crew_core::ids::ProjectId = c
        .ok(Request::CreateProject {
            name: "demo".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: String::new(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        })
        .await;
    let list = |listed: &[crew_proto::SkillInfo], runtime: Runtime| -> Vec<String> {
        listed
            .iter()
            .filter(|s| s.runtime == runtime)
            .map(|s| s.name.clone())
            .collect()
    };
    let listed: Vec<crew_proto::SkillInfo> = c
        .ok(Request::Skills {
            project,
            force_reload: true,
        })
        .await;
    assert_eq!(
        list(&listed, Runtime::Gemini),
        [SKILL],
        "the broken one is skipped"
    );
    assert!(list(&listed, Runtime::ClaudeCode).is_empty());
    install(&mut c, &[Runtime::ClaudeCode], None, false)
        .await
        .unwrap();
    let listed: Vec<crew_proto::SkillInfo> = c
        .ok(Request::Skills {
            project,
            force_reload: true,
        })
        .await;
    assert_eq!(
        list(&listed, Runtime::Gemini),
        [SKILL],
        "a name in both folders shows once"
    );
    d.stop().await;
}
