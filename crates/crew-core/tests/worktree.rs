mod common;

use std::fs;

use common::{git, repo, setup};
use crew_core::slug::slugify;
use crew_core::worktree::{self, FileChange};

#[test]
fn slug_dedupes_and_truncates() {
    let none = |_: &str| false;
    assert_eq!(slugify("Fix the Login bug!", &none), "fix-the-login-bug");
    assert_eq!(slugify("  --Hello__World--  ", &none), "hello-world");
    assert_eq!(slugify("Café au lait", &none), "caf-au-lait");
    assert_eq!(slugify("!!!", &none), "untitled");

    let long = "a".repeat(30) + " " + &"b".repeat(30);
    let s = slugify(&long, &none);
    assert_eq!(s.len(), 48);
    assert_eq!(s, format!("{}-{}", "a".repeat(30), "b".repeat(17)));
    let s = slugify(&format!("{} tail", "x".repeat(47)), &none);
    assert_eq!(s, "x".repeat(47));

    let taken = |s: &str| ["fix-it", "fix-it-2"].contains(&s);
    assert_eq!(slugify("Fix it", &taken), "fix-it-3");
    assert_eq!(slugify("Other", &taken), "other");

    let full = "z".repeat(48);
    let long_taken = |s: &str| s == full;
    let s = slugify(&"z".repeat(60), &long_taken);
    assert_eq!(s, format!("{}-2", "z".repeat(46)));
    assert!(
        s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    );
}

#[test]
fn worktree_from_main_ignores_dirty_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    repo(&root);
    fs::write(root.join("a.txt"), "dirty\n").unwrap();
    fs::write(root.join("new.txt"), "untracked\n").unwrap();
    let dest = tmp.path().join("worktrees/demo/t");

    let base = worktree::create(&root, "main", &dest, "crew/t").unwrap();

    assert_eq!(base, git(&root, &["rev-parse", "main"]));
    assert_eq!(
        fs::read_to_string(dest.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert!(!dest.join("new.txt").exists());
    assert_eq!(git(&dest, &["branch", "--show-current"]), "crew/t");
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "dirty\n");
    assert_eq!(git(&root, &["branch", "--show-current"]), "main");

    let err = worktree::create(&root, "nope", &tmp.path().join("x"), "crew/x").unwrap_err();
    match err {
        worktree::WorktreeError::Git { args, stderr } => {
            assert_eq!(args[0], "worktree");
            assert!(!stderr.is_empty());
        }
        other => panic!("unexpected error {other:?}"),
    }
}

#[test]
fn diff_lists_modified_added_and_untracked() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, base) = setup(tmp.path());
    fs::write(dest.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    fs::remove_file(dest.join("b.txt")).unwrap();
    fs::write(dest.join("staged.txt"), "s\n").unwrap();
    git(&dest, &["add", "staged.txt"]);
    fs::create_dir_all(dest.join("src")).unwrap();
    fs::write(dest.join("src/new.rs"), "fn main() {}\n").unwrap();
    fs::write(dest.join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(dest.join("ignored.txt"), "nope\n").unwrap();
    let status_before = git(&dest, &["status", "--porcelain"]);

    let diff = worktree::diff(&dest, &base, &[]).unwrap();

    let change = |path: &str, status: char, added: u32, removed: u32| FileChange {
        path: path.into(),
        status,
        added,
        removed,
    };
    assert_eq!(
        diff.files,
        vec![
            change(".gitignore", 'A', 1, 0),
            change("a.txt", 'M', 2, 1),
            change("b.txt", 'D', 0, 1),
            change("src/new.rs", 'A', 1, 0),
            change("staged.txt", 'A', 1, 0),
        ]
    );
    assert!(diff.patch.contains("+fn main() {}"));
    assert!(diff.patch.contains("-two"));
    assert!(!diff.patch.contains("b/ignored.txt"));
    assert_eq!(git(&dest, &["status", "--porcelain"]), status_before);
}

#[test]
fn commit_then_diff_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, base) = setup(tmp.path());
    fs::write(dest.join("a.txt"), "changed\n").unwrap();
    fs::write(dest.join("c.txt"), "new\n").unwrap();

    let sha = worktree::commit(&dest, "feat: change a", &[]).unwrap();

    assert_eq!(sha, git(&dest, &["rev-parse", "HEAD"]));
    assert_eq!(git(&dest, &["rev-parse", "HEAD^"]), base);
    assert_eq!(git(&dest, &["log", "-1", "--format=%s"]), "feat: change a");
    assert_eq!(
        git(&dest, &["log", "-1", "--format=%an <%ae>"]),
        "Test <test@example.com>"
    );
    assert_eq!(git(&dest, &["status", "--porcelain"]), "");
    let diff = worktree::diff(&dest, &sha, &[]).unwrap();
    assert!(diff.files.is_empty());
    assert_eq!(diff.patch, "");
    assert_eq!(worktree::diff(&dest, &base, &[]).unwrap().files.len(), 2);
}

#[test]
fn committed_lists_what_the_branch_holds_since_its_base() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, base) = setup(tmp.path());
    assert!(worktree::committed(&dest, &base).unwrap().is_empty());

    fs::write(dest.join("a.txt"), "changed\n").unwrap();
    fs::write(dest.join("c.txt"), "one\ntwo\n").unwrap();
    // Not committed yet: nothing of it counts.
    assert!(worktree::committed(&dest, &base).unwrap().is_empty());
    worktree::commit(&dest, "feat: change a", &[]).unwrap();
    // What comes after the commit doesn't either.
    fs::write(dest.join("later.txt"), "later\n").unwrap();

    let files = worktree::committed(&dest, &base).unwrap();
    let listed: Vec<(&str, char, u32)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.status, f.added))
        .collect();
    assert_eq!(listed, [("a.txt", 'M', 1), ("c.txt", 'A', 2)]);
}

#[test]
fn remove_deletes_dir_and_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _base) = setup(tmp.path());
    fs::write(dest.join("a.txt"), "unsaved\n").unwrap();
    assert!(worktree::branch_exists(&root, "crew/t").unwrap());

    worktree::remove(&root, &dest, "crew/t", true).unwrap();

    assert!(!dest.exists());
    assert_eq!(git(&root, &["branch", "--list", "crew/t"]), "");
    assert!(!worktree::branch_exists(&root, "crew/t").unwrap());
    assert!(!git(&root, &["worktree", "list"]).contains("worktrees/demo/t "));

    let dest2 = tmp.path().join("worktrees/demo/t2");
    worktree::create(&root, "main", &dest2, "crew/t2").unwrap();
    fs::remove_dir_all(&dest2).unwrap();
    worktree::remove(&root, &dest2, "crew/t2", false).unwrap();
    assert_eq!(git(&root, &["branch", "--list", "crew/t2"]), "crew/t2");
    assert!(!git(&root, &["worktree", "list"]).contains("worktrees/demo/t2"));
}

#[test]
fn commits_beyond_base_are_found() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, base) = setup(tmp.path());
    fs::write(dest.join("a.txt"), "unsaved\n").unwrap();
    assert!(!worktree::has_commits_beyond(&root, "crew/t", &base).unwrap());
    worktree::commit(&dest, "feat: change a", &[]).unwrap();
    assert!(worktree::has_commits_beyond(&root, "crew/t", &base).unwrap());
    let fresh = tmp.path().join("worktrees/demo/u");
    let base_u = worktree::create(&root, "main", &fresh, "crew/u").unwrap();
    fs::write(root.join("a.txt"), "on main\n").unwrap();
    git(&root, &["commit", "-qam", "main moves"]);
    assert!(!worktree::has_commits_beyond(&root, "crew/u", &base_u).unwrap());
}

#[test]
fn copy_files_skips_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _base) = setup(tmp.path());
    fs::write(root.join(".env"), "KEY=1\n").unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join("config/local.toml"), "x = 1\n").unwrap();

    let skipped = worktree::copy_files(
        &root,
        &dest,
        &[
            ".env".into(),
            "missing.env".into(),
            "config/local.toml".into(),
        ],
    )
    .unwrap();

    assert_eq!(skipped, vec!["missing.env".to_string()]);
    assert_eq!(fs::read_to_string(dest.join(".env")).unwrap(), "KEY=1\n");
    assert_eq!(
        fs::read_to_string(dest.join("config/local.toml")).unwrap(),
        "x = 1\n"
    );

    for bad in ["../outside", "/etc/hosts"] {
        assert!(matches!(
            worktree::copy_files(&root, &dest, &[bad.into()]),
            Err(worktree::WorktreeError::BadPath(_))
        ));
    }
}

#[test]
fn excluded_paths_stay_out_of_diff_and_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, base) = setup(tmp.path());
    let root_exclude = root.join(".git/info/exclude");
    let before = fs::read(&root_exclude).ok();
    fs::write(dest.join(".env.local"), "SECRET=1\n").unwrap();
    fs::create_dir_all(dest.join("config")).unwrap();
    fs::write(dest.join("config/dev.toml"), "x = 1\n").unwrap();
    fs::write(dest.join("b.txt"), "copied\n").unwrap();
    fs::write(dest.join("new.txt"), "new\n").unwrap();
    let exclude = vec![
        ".env.local".to_string(),
        "config/dev.toml".to_string(),
        "b.txt".to_string(),
        "not-there.txt".to_string(),
    ];

    let diff = worktree::diff(&dest, &base, &exclude).unwrap();
    let paths: Vec<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["new.txt"]);
    assert!(!diff.patch.contains(".env.local"));
    assert!(!diff.patch.contains("b.txt"));
    assert!(diff.patch.contains("new.txt"));

    worktree::commit(&dest, "Add new", &exclude).unwrap();
    assert_eq!(
        git(&dest, &["show", "--name-only", "--format=", "HEAD"]),
        "new.txt"
    );
    assert!(dest.join(".env.local").is_file());
    assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "copied\n");
    let paths: Vec<String> = worktree::diff(&dest, "HEAD", &[])
        .unwrap()
        .files
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(paths, vec![".env.local", "b.txt", "config/dev.toml"]);
    assert_eq!(fs::read(&root_exclude).ok(), before);
}

#[test]
fn change_counts_cover_commits_and_uncommitted_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, base) = setup(tmp.path());
    let none: &[String] = &[];
    assert_eq!(
        worktree::change_counts(&dest, &base, none).unwrap(),
        worktree::ChangeCounts::default()
    );

    fs::write(dest.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    fs::write(dest.join("new.txt"), "n\n").unwrap();
    let counts = worktree::change_counts(&dest, &base, none).unwrap();
    assert_eq!(
        counts,
        worktree::ChangeCounts {
            uncommitted: 2,
            committed: false,
            files: 2,
            added: 3,
            removed: 1,
        }
    );

    // Committed, then one more edit on top: totals are against the base.
    worktree::commit(&dest, "Edit", none).unwrap();
    let counts = worktree::change_counts(&dest, &base, none).unwrap();
    assert_eq!((counts.uncommitted, counts.committed), (0, true));
    assert_eq!((counts.files, counts.added, counts.removed), (2, 3, 1));
    fs::write(dest.join("b.txt"), "").unwrap();
    let counts = worktree::change_counts(&dest, &base, none).unwrap();
    assert_eq!((counts.uncommitted, counts.committed), (1, true));
    assert_eq!((counts.files, counts.added, counts.removed), (3, 3, 2));

    let copied = vec!["b.txt".to_string()];
    let counts = worktree::change_counts(&dest, &base, &copied).unwrap();
    assert_eq!((counts.uncommitted, counts.files), (0, 2));
}

#[test]
fn channel_names_are_lowercase_numbers_and_dashes() {
    use crew_core::slug::{BAD_CHANNEL_NAME, channel_name};
    assert_eq!(channel_name(" #bugs-2 ").unwrap(), "bugs-2");
    assert_eq!(channel_name("general").unwrap(), "general");
    for bad in ["", "#", "##x", "two words", "Bugs", "a_b", "é"] {
        assert_eq!(channel_name(bad), Err(BAD_CHANNEL_NAME), "{bad:?}");
    }
}

#[test]
fn listed_files_come_from_git_and_skip_ignored_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    repo(&root);
    fs::write(root.join(".gitignore"), "node_modules/\ntarget/\n").unwrap();
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-q", "-m", "ignore"]);
    for dir in ["node_modules/pkg", "target/debug"] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("index.js"), "x").unwrap();
    }
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/new.rs"), "new").unwrap();
    fs::write(root.join("a.txt"), "edited\n").unwrap();
    fs::write(root.join("staged.txt"), "s").unwrap();
    git(&root, &["add", "staged.txt"]);

    let mut list = worktree::list_files(&root).unwrap();
    list.files.sort();
    assert_eq!(
        list.files,
        [".gitignore", "a.txt", "b.txt", "src/new.rs", "staged.txt"]
    );
    let mut changed: Vec<&String> = list.changed.iter().collect();
    changed.sort();
    assert_eq!(changed, ["a.txt", "src/new.rs", "staged.txt"]);

    // Not a repo: an error, not a walk.
    let plain = tmp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    assert!(worktree::list_files(&plain).is_err());
}

#[test]
fn root_info_reads_branch_changes_and_remote() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    repo(&root);
    let info = worktree::root_info(&root);
    assert!(info.exists);
    assert_eq!(info.branch.as_deref(), Some("main"));
    assert_eq!(info.uncommitted, 0);
    assert_eq!(info.remote_url, None);

    fs::write(root.join("a.txt"), "edited\n").unwrap();
    fs::write(root.join("new.txt"), "n").unwrap();
    git(
        &root,
        &["remote", "add", "origin", "https://example.com/demo.git"],
    );
    let info = worktree::root_info(&root);
    assert_eq!(info.uncommitted, 2);
    assert_eq!(
        info.remote_url.as_deref(),
        Some("https://example.com/demo.git")
    );

    let gone = worktree::root_info(&tmp.path().join("gone"));
    assert!(!gone.exists);
    assert_eq!(gone.branch, None);

    let plain = tmp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    let info = worktree::root_info(&plain);
    assert!(info.exists);
    assert!(!info.is_repo);
    // An older answer without the field reads as a repo.
    let old: worktree::RootInfo = serde_json::from_str(r#"{"exists":true}"#).unwrap();
    assert!(old.is_repo);
}

#[test]
fn a_root_inside_a_repo_lists_and_counts_only_its_own_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("root");
    repo(&repo_dir);
    let app = repo_dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("main.rs"), "m").unwrap();
    git(&repo_dir, &["add", "-A"]);
    git(&repo_dir, &["commit", "-q", "-m", "app"]);
    fs::write(app.join("main.rs"), "edited").unwrap();
    fs::write(app.join("src/new.rs"), "n").unwrap();
    fs::write(repo_dir.join("a.txt"), "outside").unwrap();

    let mut list = worktree::list_files(&app).unwrap();
    list.files.sort();
    assert_eq!(list.files, ["main.rs", "src/new.rs"]);
    let mut changed: Vec<&String> = list.changed.iter().collect();
    changed.sort();
    assert_eq!(changed, ["main.rs", "src/new.rs"]);
    let info = worktree::root_info(&app);
    assert!(info.is_repo);
    assert_eq!(info.uncommitted, 2, "the edit outside app doesn't count");
}

#[test]
fn a_scoped_diff_lists_only_the_given_paths_under_a_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("api");
    repo(&root);
    fs::write(root.join("a.txt"), "one\nTWO\n").unwrap();
    fs::write(root.join("b.txt"), "user edit\n").unwrap();
    fs::write(root.join("new.txt"), "fresh\n").unwrap();
    let only = vec!["a.txt".to_string(), "new.txt".to_string()];
    let d = worktree::diff_scoped(&root, "HEAD", &[], Some(&only), "api/").unwrap();
    let paths: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "new.txt"]);
    assert!(d.patch.contains("diff --git a/api/a.txt b/api/a.txt"));
    assert!(!d.patch.contains("b.txt"));
    let none = worktree::diff_scoped(&root, "HEAD", &[], Some(&[]), "").unwrap();
    assert!(none.files.is_empty());
}

#[test]
fn commit_only_leaves_everything_else_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("api");
    repo(&root);
    fs::write(root.join("a.txt"), "agent\n").unwrap();
    fs::write(root.join("new.txt"), "agent made this\n").unwrap();
    fs::write(root.join("b.txt"), "you\n").unwrap();
    git(&root, &["add", "b.txt"]);
    fs::write(root.join("mine.txt"), "yours\n").unwrap();

    let only = vec!["a.txt".to_string(), "new.txt".to_string()];
    let sha = worktree::commit_only(&root, "agent work", &only).unwrap();
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), sha);
    assert_eq!(git(&root, &["branch", "--show-current"]), "main");
    let committed = git(&root, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed, "a.txt\nnew.txt");
    let status = git(&root, &["status", "--porcelain"]);
    assert!(status.contains("M  b.txt"), "{status}");
    assert!(status.contains("?? mine.txt"), "{status}");
}

#[test]
fn restore_tracked_never_touches_new_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("api");
    repo(&root);
    fs::write(root.join("a.txt"), "agent\n").unwrap();
    fs::write(root.join("b.txt"), "you\n").unwrap();
    fs::write(root.join("new.txt"), "agent made this\n").unwrap();
    let paths = vec!["a.txt".to_string(), "new.txt".to_string()];
    let done = worktree::restore_tracked(&root, &paths).unwrap();
    assert_eq!(done.restored, ["a.txt"]);
    assert_eq!(done.kept, ["new.txt"]);
    assert_eq!(
        fs::read_to_string(root.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "you\n");
    assert!(root.join("new.txt").exists());
    assert!(worktree::restore_tracked(&root, &["../x".to_string()]).is_err());
}

#[test]
fn ignored_files_at_the_top_are_listed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("api");
    repo(&root);
    fs::write(root.join(".gitignore"), ".env*\ncerts/\nlogs/\n").unwrap();
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-q", "-m", "ignore"]);
    fs::write(root.join(".env"), "A=1\n").unwrap();
    fs::write(root.join(".env.production"), "A=2\n").unwrap();
    fs::create_dir_all(root.join("certs")).unwrap();
    fs::write(root.join("certs/a.pem"), "x").unwrap();
    fs::create_dir_all(root.join("src/deep")).unwrap();
    fs::write(root.join("src/deep/.env"), "x").unwrap();
    let mut got = worktree::ignored_top_level(&root).unwrap();
    got.sort();
    assert_eq!(got, [".env", ".env.production", "certs/"]);
    assert_eq!(worktree::current_branch(&root).as_deref(), Some("main"));
    let mut changed = worktree::changed_files(&root).unwrap();
    changed.sort();
    assert!(changed.is_empty(), "{changed:?}");
}

#[test]
fn a_failed_commit_only_unstages_what_it_staged() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("api");
    repo(&root);
    let hook = root.join(".git/hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    fs::write(root.join("b.txt"), "you\n").unwrap();
    git(&root, &["add", "b.txt"]);
    fs::write(root.join("a.txt"), "agent\n").unwrap();
    fs::write(root.join("new.txt"), "agent\n").unwrap();
    let paths = vec![
        "a.txt".to_string(),
        "new.txt".to_string(),
        "b.txt".to_string(),
    ];
    assert!(worktree::commit_only(&root, "m", &paths).is_err());
    let status = git(&root, &["status", "--porcelain"]);
    assert!(!status.contains("M  a.txt"), "{status}");
    assert!(status.contains("M a.txt"), "{status}");
    assert!(status.contains("?? new.txt"), "{status}");
    assert!(status.contains("M  b.txt"), "{status}");
}

/// Gives `root` a bare repo as `origin`, with main pushed.
fn with_origin(tmp: &std::path::Path, root: &std::path::Path) -> std::path::PathBuf {
    let origin = tmp.join("origin.git");
    git(tmp, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git(root, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(root, &["push", "-q", "-u", "origin", "main"]);
    origin
}

#[test]
fn push_sets_the_upstream() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _base) = setup(tmp.path());
    let origin = with_origin(tmp.path(), &root);
    assert!(!worktree::has_upstream(&dest, "crew/t"));
    worktree::push_upstream(&dest, "crew/t").unwrap();
    assert!(worktree::has_upstream(&dest, "crew/t"));
    assert_eq!(git(&origin, &["branch", "--list", "crew/t"]), "crew/t");
}

#[test]
fn is_ancestor_tells_order() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, a) = setup(tmp.path());
    fs::write(dest.join("a.txt"), "next\n").unwrap();
    let b = worktree::commit(&dest, "feat: next", &[]).unwrap();
    assert!(worktree::is_ancestor(&root, &a, &b).unwrap());
    assert!(!worktree::is_ancestor(&root, &b, &a).unwrap());
    assert!(worktree::is_ancestor(&root, &a, &a).unwrap());
    let unknown = "0123456789012345678901234567890123456789";
    assert!(worktree::is_ancestor(&root, &a, unknown).is_err());
}

#[test]
fn commit_subjects_lists_since_base() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, base) = setup(tmp.path());
    fs::write(dest.join("a.txt"), "1\n").unwrap();
    worktree::commit(&dest, "one", &[]).unwrap();
    fs::write(dest.join("a.txt"), "2\n").unwrap();
    worktree::commit(&dest, "two", &[]).unwrap();
    assert_eq!(
        worktree::commit_subjects(&dest, &base).unwrap(),
        ["one", "two"]
    );
}

#[test]
fn delete_branch_and_tracking_removes_both() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _base) = setup(tmp.path());
    let origin = with_origin(tmp.path(), &root);
    worktree::push_upstream(&dest, "crew/t").unwrap();
    worktree::remove(&root, &dest, "crew/t", false).unwrap();
    assert!(git(&root, &["branch", "-a"]).contains("remotes/origin/crew/t"));

    worktree::delete_branch_and_tracking(&root, "crew/t").unwrap();
    let branches = git(&root, &["branch", "-a"]);
    assert!(!branches.contains("crew/t"), "{branches}");
    // Again, with both gone.
    worktree::delete_branch_and_tracking(&root, "crew/t").unwrap();
    // The remote keeps its branch.
    assert_eq!(git(&origin, &["branch", "--list", "crew/t"]), "crew/t");
}

#[test]
fn unsaved_files_ignores_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, _base) = setup(tmp.path());
    assert!(worktree::unsaved_files(&dest).unwrap().is_empty());
    fs::write(dest.join(".gitignore"), "build/\n").unwrap();
    worktree::commit(&dest, "chore: ignore build", &[]).unwrap();
    fs::write(dest.join("a.txt"), "changed\n").unwrap();
    fs::write(dest.join("new.txt"), "new\n").unwrap();
    fs::create_dir_all(dest.join("build")).unwrap();
    fs::write(dest.join("build/out.bin"), "x").unwrap();
    let mut unsaved = worktree::unsaved_files(&dest).unwrap();
    unsaved.sort();
    assert_eq!(unsaved, ["a.txt", "new.txt"]);
}

#[test]
fn branch_sha_is_none_without_the_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, _dest, base) = setup(tmp.path());
    assert_eq!(worktree::branch_sha(&root, "crew/t").unwrap(), Some(base));
    assert_eq!(worktree::branch_sha(&root, "crew/none").unwrap(), None);
}

#[test]
fn fetch_brings_what_the_remote_got() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _base) = setup(tmp.path());
    let origin = with_origin(tmp.path(), &root);
    worktree::push_upstream(&dest, "crew/t").unwrap();
    // Someone else pushes to the branch.
    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &["clone", "-q", origin.to_str().unwrap(), "other"],
    );
    git(&other, &["config", "user.name", "Test"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    git(&other, &["checkout", "-q", "crew/t"]);
    fs::write(other.join("a.txt"), "theirs\n").unwrap();
    git(&other, &["commit", "-qam", "theirs"]);
    git(&other, &["push", "-q"]);
    let theirs = git(&other, &["rev-parse", "HEAD"]);
    let ours = worktree::head_sha(&dest).unwrap();
    assert!(worktree::is_ancestor(&root, &ours, &theirs).is_err());
    worktree::fetch(&root).unwrap();
    assert!(worktree::is_ancestor(&root, &ours, &theirs).unwrap());
}

#[test]
fn fetch_pull_head_brings_a_pull_request_whose_branch_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _base) = setup(tmp.path());
    let origin = with_origin(tmp.path(), &root);
    worktree::push_upstream(&dest, "crew/t").unwrap();
    // Someone else adds a commit; it is merged and the branch deleted,
    // so only the pull request's own ref still has it.
    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &["clone", "-q", origin.to_str().unwrap(), "other"],
    );
    git(&other, &["config", "user.name", "Test"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    git(&other, &["checkout", "-q", "crew/t"]);
    fs::write(other.join("a.txt"), "theirs\n").unwrap();
    git(&other, &["commit", "-qam", "theirs"]);
    git(&other, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
    git(&origin, &["branch", "-q", "-D", "crew/t"]);
    let theirs = git(&other, &["rev-parse", "HEAD"]);
    let ours = worktree::head_sha(&dest).unwrap();
    worktree::fetch(&root).unwrap();
    assert!(worktree::is_ancestor(&root, &ours, &theirs).is_err());
    worktree::fetch_pull_head(&root, 7).unwrap();
    assert!(worktree::is_ancestor(&root, &ours, &theirs).unwrap());
    assert!(worktree::fetch_pull_head(&root, 8).is_err());
}

#[test]
fn a_pull_request_is_checked_out_detached() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, _dest, _base) = setup(tmp.path());
    let origin = with_origin(tmp.path(), &root);
    // Someone opens pull request 7 from a clone of their own.
    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &["clone", "-q", origin.to_str().unwrap(), "other"],
    );
    git(&other, &["config", "user.name", "Test"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    fs::write(other.join("a.txt"), "theirs\n").unwrap();
    git(&other, &["commit", "-qam", "theirs"]);
    git(&other, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
    let first = git(&other, &["rev-parse", "HEAD"]);
    let branches = git(&root, &["branch", "--list"]);

    let sha = worktree::fetch_pull(&root, "origin", 7).unwrap();
    assert_eq!(sha, first);
    assert_eq!(git(&root, &["rev-parse", "refs/crew/pull/7"]), first);
    let review = tmp.path().join("review-7");
    worktree::add_detached(&root, &review, &sha).unwrap();
    assert_eq!(worktree::head_sha(&review).unwrap(), first);
    let symbolic = std::process::Command::new("git")
        .arg("-C")
        .arg(&review)
        .args(["symbolic-ref", "-q", "HEAD"])
        .status()
        .unwrap();
    assert!(!symbolic.success(), "detached: no branch checked out");
    assert_eq!(
        git(&root, &["branch", "--list"]),
        branches,
        "no branch made"
    );

    // They force-push something else, and the checkout follows.
    git(&other, &["reset", "-q", "--hard", "HEAD~1"]);
    fs::write(other.join("b.txt"), "again\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "again"]);
    git(
        &other,
        &["push", "-q", "-f", "origin", "HEAD:refs/pull/7/head"],
    );
    let second = git(&other, &["rev-parse", "HEAD"]);
    fs::write(review.join("scratch.txt"), "left by a run\n").unwrap();
    let sha = worktree::fetch_pull(&root, "origin", 7).unwrap();
    assert_eq!(sha, second);
    worktree::move_detached(&review, &sha).unwrap();
    assert_eq!(worktree::head_sha(&review).unwrap(), second);
    assert!(!review.join("scratch.txt").exists());
    assert!(review.join("b.txt").exists());
    assert_eq!(
        worktree::commits_between(&root, &first, &second).unwrap(),
        1
    );

    worktree::fetch_branch(&root, "main").unwrap();
    worktree::remove_review(&root, &review, 7).unwrap();
    assert!(!review.exists());
    let gone = std::process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rev-parse", "-q", "--verify", "refs/crew/pull/7"])
        .status()
        .unwrap();
    assert!(!gone.success(), "Crew's own ref goes with it");
    assert_eq!(git(&root, &["branch", "--list"]), branches);
    assert!(worktree::fetch_pull(&root, "origin", 8).is_err());
    // The pull request and its base in one fetch.
    git(&other, &["push", "-q", "origin", "HEAD:refs/heads/release"]);
    let sha = worktree::fetch_pull_with_base(&root, "origin", 7, "release").unwrap();
    assert_eq!(sha, second);
    assert_eq!(git(&root, &["rev-parse", "origin/release"]), second);
    // A base the remote doesn't have still brings the pull request.
    let sha = worktree::fetch_pull_with_base(&root, "origin", 7, "no-such-base").unwrap();
    assert_eq!(sha, second);
    // The remote GitHub's name points to, else origin.
    assert_eq!(worktree::remote_named(&root, "someone/else"), "origin");
    git(
        &root,
        &["remote", "add", "upstream", "git@github.com:Demo/Repo.git"],
    );
    assert_eq!(worktree::remote_named(&root, "demo/repo"), "upstream");
    git(
        &root,
        &["remote", "add", "web", "https://github.com/demo/web/"],
    );
    assert_eq!(worktree::remote_named(&root, "demo/web"), "web");
    assert_eq!(worktree::remote_named(&root, "o/demo/web"), "origin");
    // Removing again finds nothing to do.
    worktree::remove_review(&root, &review, 7).unwrap();
}

#[test]
fn a_pull_requests_diff_is_against_its_merge_base() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, _dest, _base) = setup(tmp.path());
    let origin = with_origin(tmp.path(), &root);
    let other = tmp.path().join("other");
    git(
        tmp.path(),
        &["clone", "-q", origin.to_str().unwrap(), "other"],
    );
    git(&other, &["config", "user.name", "Test"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    let main = git(&other, &["rev-parse", "--abbrev-ref", "HEAD"]);
    // The pull request adds a file and changes another.
    fs::write(other.join("new.txt"), "one\ntwo\n").unwrap();
    fs::write(other.join("a.txt"), "theirs\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "pr"]);
    git(&other, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
    // Then main moves on with work of its own.
    git(&other, &["checkout", "-q", "HEAD~1"]);
    fs::write(other.join("later.txt"), "later\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "later"]);
    git(
        &other,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{main}")],
    );

    worktree::fetch_pull_with_base(&root, "origin", 7, &main).unwrap();
    let head = git(&root, &["rev-parse", "refs/crew/pull/7"]);
    let diff = worktree::pull_diff(&root, &format!("origin/{main}"), head.trim(), "").unwrap();
    let mut paths: Vec<_> = diff.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["a.txt", "new.txt"], "only the pull request's files");
    let new = diff.files.iter().find(|f| f.path == "new.txt").unwrap();
    assert_eq!((new.status, new.added, new.removed), ('A', 2, 0));
    assert!(diff.patch.contains("+theirs"));
    assert!(!diff.patch.contains("later"));
}

#[test]
fn build_folders_are_cloned_into_a_new_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = ignoring_build_folders(tmp.path());
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();
    fs::write(root.join("target/debug/built"), "artifact").unwrap();
    fs::write(root.join("package.json"), "{}").unwrap();
    fs::create_dir_all(root.join("node_modules/left-pad")).unwrap();
    fs::write(root.join("node_modules/left-pad/index.js"), "pad").unwrap();

    let cloned = worktree::clone_build_folders(&root, &dest);

    assert_eq!(cloned, ["target", "node_modules"]);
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
fn a_build_folder_is_cloned_only_for_its_own_kind_of_project() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = ignoring_build_folders(tmp.path());
    fs::create_dir_all(root.join("target")).unwrap();
    fs::create_dir_all(root.join("node_modules")).unwrap();
    assert!(worktree::clone_build_folders(&root, &dest).is_empty());
    assert!(!dest.join("target").exists());
}

#[test]
fn a_build_folder_already_in_the_worktree_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = ignoring_build_folders(tmp.path());
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(root.join("target/x"), "root").unwrap();
    fs::create_dir_all(dest.join("target")).unwrap();
    fs::write(dest.join("target/x"), "mine").unwrap();
    assert!(worktree::clone_build_folders(&root, &dest).is_empty());
    assert_eq!(fs::read_to_string(dest.join("target/x")).unwrap(), "mine");
}

#[test]
fn a_build_folder_git_does_not_ignore_is_not_cloned() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = setup(tmp.path());
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(root.join("target/x"), "built").unwrap();
    assert!(worktree::clone_build_folders(&root, &dest).is_empty());
    assert!(!dest.join("target").exists());
}

/// A repo whose committed `.gitignore` lists both build folders, and a worktree of it.
fn ignoring_build_folders(
    tmp: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let root = tmp.join("root");
    common::repo(&root);
    fs::write(root.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "ignore"]);
    let dest = tmp.join("worktrees/demo/t");
    let base = worktree::create(&root, "main", &dest, "crew/t").unwrap();
    (root, dest, base)
}

#[test]
fn a_symlinked_build_folder_is_not_cloned() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = ignoring_build_folders(tmp.path());
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    let real = tmp.path().join("fast-disk/target");
    fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, root.join("target")).unwrap();
    assert!(worktree::clone_build_folders(&root, &dest).is_empty());
    assert!(fs::symlink_metadata(dest.join("target")).is_err());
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
        let (root, _, _) = ignoring_build_folders(tmp.path());
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/big"), vec![1u8; 1 << 20]).unwrap();
        let dest = mount.join("wt");
        common::git(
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
        assert!(worktree::clone_build_folders(&root, &dest).is_empty());
        assert!(!dest.join("target").exists());
    });
    let _ = std::process::Command::new("hdiutil")
        .args(["detach", "-quiet", "-force"])
        .arg(&mount)
        .status();
    result.unwrap();
}
