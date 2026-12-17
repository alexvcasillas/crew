mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{git, repo};
use crew_core::build_folders;
use crew_core::worktree::{self, Clash, CombineError, CombineStep};

/// A project whose `origin` is a bare repo, and a clone that opens pull requests on it.
struct Origin {
    root: PathBuf,
    other: PathBuf,
}

impl Origin {
    fn new(tmp: &Path) -> Origin {
        let root = tmp.join("root");
        repo(&root);
        fs::write(root.join(".gitignore"), "target/\n").unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "cargo"]);
        git(tmp, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let origin = tmp.join("origin.git");
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root, &["push", "-q", "-u", "origin", "main"]);
        git(tmp, &["clone", "-q", origin.to_str().unwrap(), "other"]);
        let other = tmp.join("other");
        git(&other, &["config", "user.name", "Test"]);
        git(&other, &["config", "user.email", "test@example.com"]);
        git(&other, &["config", "commit.gpgsign", "false"]);
        Origin { root, other }
    }

    /// Opens pull request `number` off main, writing `file`.
    fn open(&self, number: u64, file: &str, content: &str) {
        git(&self.other, &["checkout", "-q", "--detach", "origin/main"]);
        fs::write(self.other.join(file), content).unwrap();
        git(&self.other, &["add", "-A"]);
        git(
            &self.other,
            &["commit", "-q", "-m", &format!("pr {number}")],
        );
        let spec = format!("HEAD:refs/pull/{number}/head");
        git(&self.other, &["push", "-q", "origin", &spec]);
    }
}

fn try_refs(root: &Path) -> String {
    git(root, &["for-each-ref", "refs/crew/try"])
}

fn worktrees(root: &Path) -> usize {
    git(root, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
}

#[test]
fn two_pull_requests_merge_onto_main_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let o = Origin::new(tmp.path());
    o.open(46, "x.txt", "x\n");
    o.open(47, "y.txt", "y\n");
    fs::create_dir_all(o.root.join("target/debug")).unwrap();
    fs::write(o.root.join("target/debug/built"), "warm").unwrap();
    // Your own checkout has uncommitted work and sits on another branch.
    git(&o.root, &["checkout", "-q", "-b", "mine"]);
    fs::write(o.root.join("a.txt"), "dirty\n").unwrap();
    let dest = tmp.path().join("test-builds/demo");
    let main = git(&o.root, &["rev-parse", "origin/main"]);

    let mut steps = Vec::new();
    let combined = {
        let folders = build_folders::detect(&o.root);
        worktree::combine(&o.root, "main", &[46, 47], &dest, &folders, &mut |s| {
            steps.push(s)
        })
        .unwrap()
    };

    assert_eq!(combined.base_sha, main);
    assert_eq!(
        steps,
        [
            CombineStep::CheckedOut { sha: main.clone() },
            CombineStep::Merged { pr: 46 },
            CombineStep::Merged { pr: 47 },
        ]
    );
    assert_eq!(fs::read_to_string(dest.join("x.txt")).unwrap(), "x\n");
    assert_eq!(fs::read_to_string(dest.join("y.txt")).unwrap(), "y\n");
    assert_eq!(
        fs::read_to_string(dest.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert_eq!(
        fs::read_to_string(dest.join("target/debug/built")).unwrap(),
        "warm",
        "the build starts warm"
    );
    assert_eq!(git(&o.root, &["branch", "--show-current"]), "mine");
    assert_eq!(fs::read_to_string(o.root.join("a.txt")).unwrap(), "dirty\n");
    assert!(git(&dest, &["status", "--porcelain"]).is_empty());

    worktree::remove_combined(&o.root, &dest, &[46, 47]).unwrap();
    assert!(!dest.exists());
    assert_eq!(worktrees(&o.root), 1);
    assert_eq!(try_refs(&o.root), "");
}

#[test]
fn a_clash_names_the_pull_request_and_the_file_and_leaves_nothing_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let o = Origin::new(tmp.path());
    o.open(45, "z.txt", "z\n");
    o.open(46, "a.txt", "ours\n");
    o.open(47, "a.txt", "theirs\n");
    let dest = tmp.path().join("test-builds/demo");

    let err =
        worktree::combine(&o.root, "main", &[45, 46, 47], &dest, &[], &mut |_| {}).unwrap_err();

    match err {
        CombineError::Clash(clash) => assert_eq!(
            clash,
            Clash {
                pr: 47,
                with: vec![46],
                files: vec!["a.txt".into()],
            }
        ),
        other => panic!("expected a clash, got {other:?}"),
    }
    assert!(!dest.exists());
    assert_eq!(worktrees(&o.root), 1);
    assert_eq!(try_refs(&o.root), "");
}

#[test]
fn a_pull_request_that_clashes_with_main_itself_names_no_other() {
    let tmp = tempfile::tempdir().unwrap();
    let o = Origin::new(tmp.path());
    o.open(46, "a.txt", "theirs\n");
    fs::write(o.root.join("a.txt"), "main moved\n").unwrap();
    git(&o.root, &["commit", "-qam", "main moved"]);
    git(&o.root, &["push", "-q", "origin", "main"]);
    let dest = tmp.path().join("tb");

    let err = worktree::combine(&o.root, "main", &[46], &dest, &[], &mut |_| {}).unwrap_err();

    let CombineError::Clash(clash) = err else {
        panic!("expected a clash, got {err:?}");
    };
    assert_eq!((clash.pr, clash.with.len()), (46, 0));
    assert!(!dest.exists());
}

#[test]
fn a_missing_pull_request_is_an_error_before_any_folder_is_made() {
    let tmp = tempfile::tempdir().unwrap();
    let o = Origin::new(tmp.path());
    let dest = tmp.path().join("tb");
    let err = worktree::combine(&o.root, "main", &[99], &dest, &[], &mut |_| {}).unwrap_err();
    assert!(matches!(err, CombineError::Git(_)), "{err:?}");
    assert!(!dest.exists());
    assert_eq!(worktrees(&o.root), 1);
}

#[test]
fn removing_a_combined_folder_that_is_already_gone_tidies_git() {
    let tmp = tempfile::tempdir().unwrap();
    let o = Origin::new(tmp.path());
    o.open(46, "x.txt", "x\n");
    let dest = tmp.path().join("tb");
    worktree::combine(&o.root, "main", &[46], &dest, &[], &mut |_| {}).unwrap();
    fs::remove_dir_all(&dest).unwrap();
    worktree::remove_combined(&o.root, &dest, &[46]).unwrap();
    assert_eq!(worktrees(&o.root), 1);
    assert_eq!(try_refs(&o.root), "");
}
