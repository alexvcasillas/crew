mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{git, setup};
use crew_core::build_folders;
use crew_core::worktree;

/// A repo whose committed `.gitignore` lists `ignore`, and a worktree of it.
fn ignoring(tmp: &Path, ignore: &str) -> (PathBuf, PathBuf) {
    let root = tmp.join("root");
    common::repo(&root);
    fs::write(root.join(".gitignore"), ignore).unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "ignore"]);
    let dest = tmp.join("worktrees/demo/t");
    worktree::create(&root, "main", &dest, "crew/t").unwrap();
    (root, dest)
}

fn ignoring_build_folders(tmp: &Path) -> (PathBuf, PathBuf) {
    ignoring(tmp, "target/\nnode_modules/\n")
}

fn write(path: PathBuf, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn clone_detected(root: &Path, dest: &Path) -> Vec<String> {
    build_folders::clone(root, dest, &build_folders::detect(root))
}

#[test]
fn build_folders_are_cloned_into_a_new_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring_build_folders(tmp.path());
    write(root.join("Cargo.toml"), "[workspace]\n");
    write(root.join("target/debug/built"), "artifact");
    write(root.join("package.json"), "{}");
    write(root.join("node_modules/left-pad/index.js"), "pad");

    let cloned = clone_detected(&root, &dest);

    assert_eq!(cloned, ["node_modules", "target"]);
    assert_eq!(
        fs::read_to_string(dest.join("target/debug/built")).unwrap(),
        "artifact"
    );
    assert_eq!(
        fs::read_to_string(dest.join("node_modules/left-pad/index.js")).unwrap(),
        "pad"
    );
    fs::write(dest.join("target/debug/built"), "changed").unwrap();
    assert_eq!(
        fs::read_to_string(root.join("target/debug/built")).unwrap(),
        "artifact"
    );
}

#[test]
fn each_ecosystem_is_detected_beside_its_manifest() {
    let cases: &[(&str, &[&str])] = &[
        ("Cargo.toml", &["target"]),
        ("pom.xml", &["target"]),
        ("build.sbt", &["target"]),
        ("package.json", &["node_modules", ".next"]),
        ("turbo.json", &[".turbo"]),
        ("nx.json", &[".nx"]),
        ("Package.swift", &[".build"]),
        ("build.gradle.kts", &["build", ".gradle"]),
        ("settings.gradle", &["build", ".gradle"]),
        ("mix.exs", &["_build", "deps"]),
        ("build.zig", &["zig-cache", ".zig-cache"]),
        ("pubspec.yaml", &[".dart_tool"]),
        ("go.mod", &["vendor"]),
        ("composer.json", &["vendor"]),
    ];
    let all = [
        "target",
        "node_modules",
        ".next",
        ".turbo",
        ".nx",
        ".build",
        "build",
        ".gradle",
        "_build",
        "deps",
        "zig-cache",
        ".zig-cache",
        ".dart_tool",
        "vendor",
    ];
    let ignore: String = all.iter().map(|f| format!("{f}/\n")).collect();
    for (manifest, expected) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let (root, _) = ignoring(tmp.path(), &ignore);
        write(root.join(manifest), "");
        for folder in all {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let mut expected = expected.to_vec();
        expected.sort();
        assert_eq!(build_folders::detect(&root), expected, "{manifest}");
    }
}

#[test]
fn a_build_folder_is_detected_only_for_its_own_kind_of_project() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring_build_folders(tmp.path());
    fs::create_dir_all(root.join("target")).unwrap();
    fs::create_dir_all(root.join("node_modules")).unwrap();
    assert!(build_folders::detect(&root).is_empty());
    assert!(clone_detected(&root, &dest).is_empty());
    assert!(!dest.join("target").exists());
}

#[test]
fn workspace_members_are_looked_in_but_not_the_whole_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring(tmp.path(), "node_modules/\ntarget/\n");
    write(root.join("package.json"), "{}");
    write(root.join("packages/web/package.json"), "{}");
    write(root.join("packages/web/node_modules/x/i.js"), "x");
    write(root.join("crates/cli/Cargo.toml"), "");
    write(root.join("crates/cli/target/built"), "b");
    write(root.join("a/b/c/package.json"), "{}");
    write(root.join("a/b/c/node_modules/x.js"), "deep");
    write(root.join("node_modules/sub/package.json"), "{}");
    fs::create_dir_all(root.join("node_modules/sub/node_modules")).unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "members"]);
    git(&dest, &["merge", "-q", "--ff-only", "main"]);

    let detected = build_folders::detect(&root);
    assert_eq!(
        detected,
        [
            "crates/cli/target",
            "node_modules",
            "packages/web/node_modules"
        ]
    );
    build_folders::clone(&root, &dest, &detected);
    assert_eq!(
        fs::read_to_string(dest.join("packages/web/node_modules/x/i.js")).unwrap(),
        "x"
    );
    assert!(dest.join("crates/cli/target/built").is_file());
}

#[test]
fn a_cloned_nx_folder_leaves_the_daemon_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring(tmp.path(), ".nx/\n");
    write(root.join("nx.json"), "{}");
    write(root.join(".nx/cache/abc/out.txt"), "built");
    write(
        root.join(".nx/workspace-data/d/server-process.json"),
        "{\"pid\": 1}",
    );
    write(root.join(".nx/workspace-data/project-graph.json"), "{}");

    assert_eq!(clone_detected(&root, &dest), [".nx"]);
    assert!(dest.join(".nx/cache/abc/out.txt").is_file());
    assert!(!dest.join(".nx/workspace-data").exists());
    assert!(
        root.join(".nx/workspace-data/d/server-process.json")
            .is_file()
    );
}

#[test]
fn a_build_folder_already_in_the_worktree_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring_build_folders(tmp.path());
    write(root.join("Cargo.toml"), "[workspace]\n");
    write(root.join("target/x"), "root");
    write(dest.join("target/x"), "mine");
    assert!(clone_detected(&root, &dest).is_empty());
    assert_eq!(fs::read_to_string(dest.join("target/x")).unwrap(), "mine");
}

#[test]
fn a_build_folder_git_does_not_ignore_is_neither_detected_nor_cloned() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = setup(tmp.path());
    write(root.join("Cargo.toml"), "[workspace]\n");
    write(root.join("target/x"), "built");
    assert!(build_folders::detect(&root).is_empty());
    assert!(build_folders::clone(&root, &dest, &["target".into()]).is_empty());
    assert!(!dest.join("target").exists());
}

#[test]
fn venvs_and_cmake_builds_are_never_cloned_even_when_listed() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring(tmp.path(), ".venv/\nvenv/\nbuild/\n");
    write(root.join("pyproject.toml"), "");
    write(root.join(".venv/pyvenv.cfg"), "home = /usr/bin\n");
    write(root.join("venv/pyvenv.cfg"), "home = /usr/bin\n");
    write(root.join("CMakeLists.txt"), "");
    write(root.join("build.gradle"), "");
    write(root.join("build/CMakeCache.txt"), "");

    assert!(build_folders::detect(&root).is_empty());
    let listed = [".venv".into(), "venv".into(), "build".into()];
    assert!(build_folders::clone(&root, &dest, &listed).is_empty());
    assert!(!dest.join(".venv").exists());
}

#[test]
fn a_symlinked_build_folder_is_not_cloned() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring_build_folders(tmp.path());
    write(root.join("Cargo.toml"), "[workspace]\n");
    let real = tmp.path().join("fast-disk/target");
    fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, root.join("target")).unwrap();
    assert!(build_folders::detect(&root).is_empty());
    assert!(build_folders::clone(&root, &dest, &["target".into()]).is_empty());
    assert!(fs::symlink_metadata(dest.join("target")).is_err());
}

#[test]
fn links_out_of_the_project_are_never_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring(tmp.path(), "node_modules/\nelsewhere\n");
    let outside = tmp.path().join("outside");
    write(outside.join("web/package.json"), "{}");
    write(outside.join("web/node_modules/x.js"), "x");
    std::os::unix::fs::symlink(&outside, root.join("elsewhere")).unwrap();
    assert!(build_folders::candidates(&root).is_empty());
    let listed = ["elsewhere/web/node_modules".to_string()];
    assert!(build_folders::clone(&root, &dest, &listed).is_empty());

    // A link in the worktree is not written through either.
    write(root.join("web/package.json"), "{}");
    write(root.join("web/node_modules/x.js"), "x");
    let target = tmp.path().join("target-of-link");
    fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, dest.join("web")).unwrap();
    assert!(build_folders::clone(&root, &dest, &["web/node_modules".into()]).is_empty());
    assert!(!target.join("node_modules").exists());
}

#[test]
fn paths_that_climb_out_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest) = ignoring_build_folders(tmp.path());
    write(tmp.path().join("node_modules/x.js"), "x");
    let listed = ["../node_modules".to_string(), "/tmp".to_string()];
    assert!(build_folders::clone(&root, &dest, &listed).is_empty());
}

#[test]
fn folders_are_split_by_repo() {
    let folders = [
        "api/target".to_string(),
        "web/node_modules".into(),
        "target".into(),
    ];
    assert_eq!(build_folders::in_repo(&folders, "api"), ["target"]);
    assert_eq!(build_folders::in_repo(&folders, ""), folders);
}

#[test]
fn a_build_folder_on_another_volume_is_not_copied() {
    let tmp = tempfile::tempdir().unwrap();
    let image = tmp.path().join("other.dmg");
    let made = std::process::Command::new("hdiutil")
        .args([
            "create", "-quiet", "-size", "8m", "-fs", "HFS+", "-volname", "crewtest",
        ])
        .arg(&image)
        .status()
        .unwrap();
    assert!(made.success());
    let mount = tmp.path().join("mnt");
    fs::create_dir_all(&mount).unwrap();
    let attached = std::process::Command::new("hdiutil")
        .args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
        .arg(&mount)
        .arg(&image)
        .status()
        .unwrap();
    assert!(attached.success());
    let result = std::panic::catch_unwind(|| {
        let (root, _) = ignoring_build_folders(tmp.path());
        write(root.join("Cargo.toml"), "[workspace]\n");
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/big"), vec![1u8; 1 << 20]).unwrap();
        let dest = mount.join("wt");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                dest.to_str().unwrap(),
                "-b",
                "crew/hfs",
            ],
        );
        assert!(clone_detected(&root, &dest).is_empty());
        assert!(!dest.join("target").exists());
    });
    let _ = std::process::Command::new("hdiutil")
        .args(["detach", "-quiet", "-force"])
        .arg(&mount)
        .status();
    result.unwrap();
}
