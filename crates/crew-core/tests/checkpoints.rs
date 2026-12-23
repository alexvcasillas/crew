mod common;

use std::fs;

use common::{git, setup};
use crew_core::worktree;

const POINT: &str = "refs/crew/checkpoints/t1/r1";

/// A worktree with your own edits in it, and a build folder Git ignores.
fn before_the_run(tmp: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let (root, dest, base) = setup(tmp);
    fs::write(root.join(".git/info/exclude"), "target/\n").unwrap();
    fs::write(dest.join("a.txt"), "mine\n").unwrap();
    fs::write(dest.join("keep.txt"), "untracked but mine\n").unwrap();
    (root, dest, base)
}

/// What an agent might do: edit, delete, add, commit, build.
fn the_run(dest: &std::path::Path) {
    fs::write(dest.join("a.txt"), "agent\n").unwrap();
    fs::remove_file(dest.join("b.txt")).unwrap();
    fs::write(dest.join("new.txt"), "agent made this\n").unwrap();
    git(dest, &["add", "-A"]);
    git(dest, &["commit", "-q", "-m", "agent"]);
    fs::write(dest.join("later.txt"), "not committed\n").unwrap();
    fs::create_dir_all(dest.join("target")).unwrap();
    fs::write(dest.join("target/big"), "build output\n").unwrap();
}

#[test]
fn restoring_brings_back_the_files_from_before_a_run() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, base) = before_the_run(tmp.path());
    worktree::checkpoint(&dest, POINT).unwrap();
    the_run(&dest);

    worktree::restore_checkpoint(&dest, POINT).unwrap();

    assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "mine\n");
    assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "bee\n");
    assert_eq!(
        fs::read_to_string(dest.join("keep.txt")).unwrap(),
        "untracked but mine\n"
    );
    assert!(!dest.join("new.txt").exists());
    assert!(!dest.join("later.txt").exists());
    // The build folder isn't part of a checkpoint, so it isn't touched.
    assert!(dest.join("target/big").exists());
    assert_eq!(git(&dest, &["rev-parse", "HEAD"]), base);
    assert_eq!(git(&dest, &["branch", "--show-current"]), "crew/t");
    // Your edit stays an edit, not a staged change.
    assert_eq!(git(&dest, &["diff", "--cached", "--name-only"]), "");
}

#[test]
fn a_checkpoint_says_what_restoring_would_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, _) = before_the_run(tmp.path());
    worktree::checkpoint(&dest, POINT).unwrap();
    assert_eq!(
        worktree::since_checkpoint(&dest, POINT).unwrap().files,
        vec![]
    );
    the_run(&dest);

    let since = worktree::since_checkpoint(&dest, POINT).unwrap();
    let paths: Vec<(&str, char)> = since
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.status))
        .collect();
    assert_eq!(
        paths,
        [
            ("a.txt", 'M'),
            ("b.txt", 'D'),
            ("later.txt", 'A'),
            ("new.txt", 'A')
        ]
    );
    assert_eq!(since.commits, 1);
}

#[test]
fn restoring_can_be_undone() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, _) = before_the_run(tmp.path());
    worktree::checkpoint(&dest, POINT).unwrap();
    the_run(&dest);
    let after_run = git(&dest, &["rev-parse", "HEAD"]);

    let undo = "refs/crew/checkpoints/t1/undo";
    worktree::checkpoint(&dest, undo).unwrap();
    worktree::restore_checkpoint(&dest, POINT).unwrap();
    worktree::restore_checkpoint(&dest, undo).unwrap();

    assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "agent\n");
    assert!(!dest.join("b.txt").exists());
    assert!(dest.join("new.txt").exists());
    assert!(dest.join("later.txt").exists());
    assert_eq!(git(&dest, &["rev-parse", "HEAD"]), after_run);
}

#[test]
fn a_threads_checkpoints_are_dropped_together() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = before_the_run(tmp.path());
    worktree::checkpoint(&dest, POINT).unwrap();
    worktree::checkpoint(&dest, "refs/crew/checkpoints/t1/r2").unwrap();
    worktree::checkpoint(&dest, "refs/crew/checkpoints/t2/r3").unwrap();

    worktree::drop_checkpoints(&root, "refs/crew/checkpoints/t1/").unwrap();

    let left = git(
        &root,
        &["for-each-ref", "--format=%(refname)", "refs/crew/"],
    );
    assert_eq!(left, "refs/crew/checkpoints/t2/r3");
    assert!(worktree::restore_checkpoint(&dest, POINT).is_err());
}

#[test]
fn a_restore_leaves_ignored_files_as_they_are() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, _base) = setup(tmp.path());
    fs::write(dest.join(".env"), "old\n").unwrap();
    git(&dest, &["add", ".env"]);
    git(&dest, &["commit", "-q", "-m", "env"]);
    worktree::checkpoint(&dest, POINT).unwrap();
    // The run stops tracking it; your own copy stays, ignored.
    git(&dest, &["rm", "-q", "--cached", ".env"]);
    git(&dest, &["commit", "-q", "-m", "untrack env"]);
    let exclude = git(&dest, &["rev-parse", "--git-path", "info/exclude"]);
    fs::write(dest.join(exclude.trim()), ".env\n").unwrap();
    fs::write(dest.join(".env"), "mine\n").unwrap();

    let undo = "refs/crew/checkpoints/t1/undo/1";
    worktree::checkpoint_keeping(&dest, undo, POINT).unwrap();
    worktree::restore_checkpoint(&dest, POINT).unwrap();
    assert_eq!(fs::read_to_string(dest.join(".env")).unwrap(), "mine\n");
    worktree::restore_checkpoint(&dest, undo).unwrap();
    assert_eq!(fs::read_to_string(dest.join(".env")).unwrap(), "mine\n");
}

#[test]
fn a_worktree_matches_the_point_it_was_restored_to_until_it_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, _base) = before_the_run(tmp.path());
    worktree::checkpoint(&dest, POINT).unwrap();
    the_run(&dest);
    assert!(!worktree::matches_checkpoint(&dest, POINT).unwrap());
    worktree::restore_checkpoint(&dest, POINT).unwrap();
    assert!(worktree::matches_checkpoint(&dest, POINT).unwrap());
    fs::write(dest.join("keep.txt"), "edited after\n").unwrap();
    assert!(!worktree::matches_checkpoint(&dest, POINT).unwrap());
}

#[test]
fn the_preview_lists_ignored_files_as_staying() {
    let tmp = tempfile::tempdir().unwrap();
    let (_root, dest, _base) = setup(tmp.path());
    fs::write(dest.join("settings.json"), "mine\n").unwrap();
    git(&dest, &["add", "settings.json"]);
    git(&dest, &["commit", "-q", "-m", "settings"]);
    worktree::checkpoint(&dest, POINT).unwrap();
    git(&dest, &["rm", "-q", "--cached", "settings.json"]);
    git(&dest, &["commit", "-q", "-m", "untrack"]);
    let exclude = git(&dest, &["rev-parse", "--git-path", "info/exclude"]);
    fs::write(dest.join(exclude.trim()), "settings.json\n").unwrap();
    fs::write(dest.join("settings.json"), "agent\n").unwrap();

    let since = worktree::since_checkpoint(&dest, POINT).unwrap();
    assert!(since.files.iter().all(|f| f.path != "settings.json"));
    assert_eq!(since.kept, vec!["settings.json".to_string()]);
}

const START: &str = "refs/crew/starts/t2";

#[test]
fn a_new_worktree_starts_from_a_restore_point_after_the_first_one_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, base) = before_the_run(tmp.path());
    the_run(&dest);
    fs::remove_file(dest.join("a.txt")).unwrap();
    worktree::checkpoint(&dest, POINT).unwrap();
    let head = git(&dest, &["rev-parse", "HEAD"]);

    worktree::copy_checkpoint(&dest, POINT, START).unwrap();
    // `a.txt`, `b.txt`, `keep.txt`, `new.txt` and `later.txt`.
    let changed =
        |exclude: &[String]| worktree::checkpoint_changes(&root, START, &base, exclude).unwrap();
    assert_eq!(changed(&[]), 5);
    assert_eq!(changed(&["later.txt".into()]), 4);
    worktree::remove(&root, &dest, "crew/t", true).unwrap();
    let second = tmp.path().join("worktrees/demo/second");
    worktree::create_from_checkpoint(&root, START, &second, "crew/second").unwrap();

    assert_eq!(git(&second, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&second, &["branch", "--show-current"]), "crew/second");
    assert!(second.join("new.txt").exists());
    assert_eq!(
        git(&second, &["status", "--porcelain"]).trim(),
        "D a.txt\n?? later.txt"
    );
    assert!(!second.join("target").exists());
}

#[test]
fn a_restore_point_that_is_gone_makes_no_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, dest, _) = before_the_run(tmp.path());
    assert!(worktree::copy_checkpoint(&dest, POINT, START).is_err());
    let second = tmp.path().join("worktrees/demo/second");
    assert!(worktree::create_from_checkpoint(&root, START, &second, "crew/second").is_err());
    assert!(!second.exists());
    assert!(!worktree::branch_exists(&root, "crew/second").unwrap());
}
