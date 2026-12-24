//! Git worktrees for threads. Everything shells out to the `git` binary.

use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    #[error("git {} failed: {stderr}", args.join(" "))]
    Git { args: Vec<String>, stderr: String },
    #[error("could not run git: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0:?} must be a relative path inside the project")]
    BadPath(String),
    #[error(
        "The folder {} is no longer a worktree git knows. Check it for files you want to keep, \
         delete it by hand, then try again to finish.",
        .0.display()
    )]
    NotAWorktree(PathBuf),
}

pub type Result<T> = std::result::Result<T, WorktreeError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    /// Git's status letter: `A`, `M`, `D` or `T`.
    pub status: char,
    /// Lines added. Binary files count 0.
    pub added: u32,
    /// Lines removed. Binary files count 0.
    pub removed: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diff {
    pub files: Vec<FileChange>,
    pub patch: String,
}

/// What restoring a checkpoint would undo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinceCheckpoint {
    pub files: Vec<FileChange>,
    /// Commits made on the branch since.
    pub commits: usize,
    /// Ignored files a restore leaves as they are.
    #[serde(default)]
    pub kept: Vec<String>,
}

/// The ref of a worktree's restore point `name`. Keyed by branch, so they
/// go when the worktree does.
pub fn checkpoint_ref(branch: &str, name: &str) -> String {
    format!("refs/crew/checkpoints/{branch}/{name}")
}

/// Saves the worktree as it is under the ref `name`: untracked files are
/// in it, ignored ones (build folders) aren't. Its parent is HEAD.
pub fn checkpoint(dir: &Path, name: &str) -> Result<String> {
    save_checkpoint(dir, name, &[])
}

/// A checkpoint that also keeps the ignored files restoring `target`
/// would write over, so undoing that restore brings them back.
pub fn checkpoint_keeping(dir: &Path, name: &str, target: &str) -> Result<String> {
    let commit = checkpoint_commit(dir, target)?;
    save_checkpoint(dir, name, &ignored_in(dir, &commit)?)
}

/// Ignored files that restoring `commit` would write over.
fn ignored_in(dir: &Path, commit: &str) -> Result<Vec<String>> {
    let tracked = |rev: &str| -> Result<std::collections::HashSet<String>> {
        Ok(git(dir, ["ls-tree", "-r", "-z", "--name-only", rev])?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
    };
    let mut written = tracked(commit)?;
    written.extend(tracked(&format!("{commit}^1"))?);
    Ok(git(
        dir,
        [
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
        ],
    )?
    .split('\0')
    .filter(|p| written.contains(*p))
    .map(str::to_string)
    .collect())
}

/// Whether the worktree is still exactly as restoring to `name` left it.
pub fn matches_checkpoint(dir: &Path, name: &str) -> Result<bool> {
    let commit = checkpoint_commit(dir, name)?;
    if head_sha(dir)? != git(dir, ["rev-parse", &format!("{commit}^1")])?.trim() {
        return Ok(false);
    }
    let index = TempIndex::new(dir)?;
    index.git(["add", "-A"])?;
    let now = index.git(["write-tree"])?;
    let then = git(dir, ["rev-parse", &format!("{commit}^{{tree}}")])?;
    Ok(now.trim() == then.trim())
}

fn save_checkpoint(dir: &Path, name: &str, ignored: &[String]) -> Result<String> {
    let index = TempIndex::new(dir)?;
    index.git(["add", "-A"])?;
    if !ignored.is_empty() {
        let mut add = vec!["add", "-f", "--"];
        add.extend(ignored.iter().map(String::as_str));
        index.git(add)?;
    }
    let tree = index.git(["write-tree"])?.trim().to_string();
    let head = head_sha(dir)?;
    let commit = git(
        dir,
        [
            "-c",
            "user.name=Crew",
            "-c",
            "user.email=crew@localhost",
            "commit-tree",
            &tree,
            "-p",
            &head,
            "-m",
            "crew checkpoint",
        ],
    )?
    .trim()
    .to_string();
    git(dir, ["update-ref", name, &commit])?;
    Ok(commit)
}

pub fn since_checkpoint(dir: &Path, name: &str) -> Result<SinceCheckpoint> {
    let commit = checkpoint_commit(dir, name)?;
    let kept = ignored_in(dir, &commit)?;
    let mut files = diff(dir, &commit, &[])?.files;
    files.retain(|f| !kept.contains(&f.path));
    let commits = git(dir, ["rev-list", "--count", &format!("{commit}^1..HEAD")])?
        .trim()
        .parse()
        .unwrap_or(0);
    Ok(SinceCheckpoint {
        files,
        commits,
        kept,
    })
}

/// Puts the worktree and its branch back as they were at the checkpoint.
/// Ignored files are left alone.
pub fn restore_checkpoint(dir: &Path, name: &str) -> Result<()> {
    let commit = checkpoint_commit(dir, name)?;
    let parent = format!("{commit}^1");
    let mut kept = Vec::new();
    for path in ignored_in(dir, &commit)? {
        if let Ok(bytes) = fs::read(dir.join(&path)) {
            kept.push((path, bytes));
        }
    }
    git(dir, ["reset", "-q", "--hard", &parent])?;
    git(dir, ["clean", "-fdq"])?;
    let index = TempIndex::new(dir)?;
    index.git(["read-tree", &commit])?;
    index.git(["checkout-index", "-a", "-f"])?;
    let gone = git(
        dir,
        [
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=D",
            "-z",
            &parent,
            &commit,
        ],
    )?;
    for path in gone.split('\0').filter(|p| !p.is_empty()) {
        let file = dir.join(path);
        if file.symlink_metadata().is_ok() {
            fs::remove_file(file)?;
        }
    }
    for (path, bytes) in kept {
        let file = dir.join(path);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(file, bytes)?;
    }
    Ok(())
}

/// The checkpoints whose ref starts with `prefix`.
pub fn checkpoint_names(dir: &Path, prefix: &str) -> Result<Vec<String>> {
    let refs = git(dir, ["for-each-ref", "--format=%(refname)", prefix])?;
    Ok(refs
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Removes every checkpoint whose ref starts with `prefix`.
pub fn drop_checkpoints(dir: &Path, prefix: &str) -> Result<()> {
    for name in checkpoint_names(dir, prefix)? {
        git(dir, ["update-ref", "-d", &name])?;
    }
    Ok(())
}

/// Saves the checkpoint `from` under `to` as well, so it outlives the worktree it came from.
pub fn copy_checkpoint(dir: &Path, from: &str, to: &str) -> Result<()> {
    let commit = checkpoint_commit(dir, from)?;
    git(dir, ["update-ref", to, &commit]).map(drop)
}

/// How many files the checkpoint has changed since `base`, without the paths in `exclude`.
pub fn checkpoint_changes(dir: &Path, name: &str, base: &str, exclude: &[String]) -> Result<u32> {
    let commit = checkpoint_commit(dir, name)?;
    let mut args: Vec<String> = ["diff", "--name-only", "--no-renames", "-z", base, &commit]
        .iter()
        .chain(&["--", "."])
        .map(ToString::to_string)
        .collect();
    args.extend(exclude.iter().map(|p| format!(":(exclude,literal){p}")));
    let changed = git(dir, args)?;
    Ok(changed.split('\0').filter(|s| !s.is_empty()).count() as u32)
}

/// A worktree with the checkpoint's commits as commits and its other changes uncommitted.
pub fn create_from_checkpoint(root: &Path, name: &str, dest: &Path, branch: &str) -> Result<()> {
    let commit = checkpoint_commit(root, name)?;
    create(root, &format!("{commit}^1"), dest, branch)?;
    let restored = restore_checkpoint(dest, &commit);
    if restored.is_err() {
        let _ = remove(root, dest, branch, true);
    }
    restored
}

fn checkpoint_commit(dir: &Path, name: &str) -> Result<String> {
    Ok(git(
        dir,
        ["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")],
    )?
    .trim()
    .to_string())
}

/// Uncommitted changes in `root` are not carried over. Returns the base sha.
pub fn create(root: &Path, main_branch: &str, dest: &Path, branch: &str) -> Result<String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    git(
        root,
        [
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("-q"),
            OsStr::new("-b"),
            OsStr::new(branch),
            dest.as_os_str(),
            OsStr::new(main_branch),
        ],
    )?;
    head(dest)
}

/// Returns the paths that did not exist in `root`.
pub fn copy_files(root: &Path, dest: &Path, files: &[String]) -> Result<Vec<String>> {
    if let Some(bad) = files.iter().find(|f| !is_plain_relative(f)) {
        return Err(WorktreeError::BadPath(bad.clone()));
    }
    let mut skipped = Vec::new();
    for file in files {
        let from = root.join(file);
        if !from.is_file() {
            skipped.push(file.clone());
            continue;
        }
        let to = dest.join(file);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&from, &to)?;
    }
    Ok(skipped)
}

fn is_plain_relative(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Commits, staged and unstaged edits, and untracked files that are not ignored. `exclude` is
/// relative to `dest`. The real index is left untouched.
pub fn diff(dest: &Path, base: &str, exclude: &[String]) -> Result<Diff> {
    diff_scoped(dest, base, exclude, None, "")
}

/// File paths stay relative to `dest`; the patch names them under `prefix` (such as `api/`),
/// so patches of several repos read as one.
pub fn diff_scoped(
    dest: &Path,
    base: &str,
    exclude: &[String],
    only: Option<&[String]>,
    prefix: &str,
) -> Result<Diff> {
    if only.is_some_and(<[String]>::is_empty) {
        return Ok(Diff::default());
    }
    let index = TempIndex::new(dest)?;
    index.git(["add", "-A"])?;
    let mut paths = match only {
        Some(only) => only.iter().map(|p| format!(":(literal){p}")).collect(),
        None => vec![".".to_string()],
    };
    paths.extend(exclude.iter().map(|p| format!(":(exclude,literal){p}")));
    let src = format!("--src-prefix=a/{prefix}");
    let dst = format!("--dst-prefix=b/{prefix}");
    // Paths relative to `dest`, which may be a folder inside its repo.
    let diff = |opts: &[&str]| {
        let mut args = vec!["diff", "--cached", "--no-renames", "--relative"];
        args.extend_from_slice(opts);
        args.extend([base, "--"]);
        args.extend(paths.iter().map(String::as_str));
        index.git(args)
    };
    let names = diff(&["-z", "--name-status"])?;
    let counts = diff(&["-z", "--numstat"])?;
    let patch = diff(&[src.as_str(), dst.as_str()])?;
    Ok(parse_diff(&names, &counts, patch))
}

/// The diff of a pull request at commit `head`, against where it
/// branched from `base_ref` (such as `origin/main`). Read from the repo at
/// `dir`; no checkout is needed or touched. The patch names files under
/// `prefix`, as [`diff_scoped`] does.
pub fn pull_diff(dir: &Path, base_ref: &str, head: &str, prefix: &str) -> Result<Diff> {
    let head = head.to_string();
    let base = merge_base(dir, base_ref, &head)?;
    let src = format!("--src-prefix=a/{prefix}");
    let dst = format!("--dst-prefix=b/{prefix}");
    let diff = |opts: &[&str]| {
        let mut args = vec!["diff", "--no-renames"];
        args.extend_from_slice(opts);
        args.extend([base.as_str(), head.as_str(), "--"]);
        git(dir, args)
    };
    let names = diff(&["-z", "--name-status"])?;
    let counts = diff(&["-z", "--numstat"])?;
    let patch = diff(&[src.as_str(), dst.as_str()])?;
    Ok(parse_diff(&names, &counts, patch))
}

/// Where `a` and `b` branched from each other.
pub fn merge_base(dir: &Path, a: &str, b: &str) -> Result<String> {
    Ok(git(dir, ["merge-base", a, b])?.trim().to_string())
}

/// A [`Diff`] from git's `-z --name-status` and `-z --numstat` output and
/// the patch.
fn parse_diff(names: &str, counts: &str, patch: String) -> Diff {
    let mut files = Vec::new();
    let mut fields = names.split('\0').filter(|s| !s.is_empty());
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        files.push(FileChange {
            path: path.to_string(),
            status: status.chars().next().unwrap_or('M'),
            added: 0,
            removed: 0,
        });
    }
    for entry in counts.split('\0').filter(|s| !s.is_empty()) {
        let mut parts = entry.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let Some(f) = files.iter_mut().find(|f| f.path == path) {
            f.added = added.parse().unwrap_or(0);
            f.removed = removed.parse().unwrap_or(0);
        }
    }
    Diff { files, patch }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeCounts {
    pub uncommitted: u32,
    pub committed: bool,
    /// Commits and uncommitted edits together.
    pub files: u32,
    /// Lines added against the base. Binary files count 0.
    pub added: u32,
    /// Lines removed against the base. Binary files count 0.
    pub removed: u32,
}

/// The files the branch checked out in `dest` holds since `base`: what
/// is committed, whatever the working copy looks like. Paths are
/// relative to `dest`.
pub fn committed(dest: &Path, base: &str) -> Result<Vec<FileChange>> {
    if head(dest)? == base {
        return Ok(Vec::new());
    }
    let diff = |opt: &str| {
        git(
            dest,
            [
                "diff",
                "--no-renames",
                "--relative",
                "-z",
                opt,
                base,
                "HEAD",
                "--",
                ".",
            ],
        )
    };
    let names = diff("--name-status")?;
    let mut files = Vec::new();
    let mut fields = names.split('\0').filter(|s| !s.is_empty());
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        files.push(FileChange {
            path: path.to_string(),
            status: status.chars().next().unwrap_or('M'),
            added: 0,
            removed: 0,
        });
    }
    for entry in diff("--numstat")?.split('\0').filter(|s| !s.is_empty()) {
        let mut parts = entry.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let Some(file) = files.iter_mut().find(|f| f.path == path) {
            file.added = added.parse().unwrap_or(0);
            file.removed = removed.parse().unwrap_or(0);
        }
    }
    Ok(files)
}

/// Counts what changed in `dest` since `base`, the way [`diff`] sees it,
/// without building a patch. Paths in `exclude` are left out.
pub fn change_counts(dest: &Path, base: &str, exclude: &[String]) -> Result<ChangeCounts> {
    let index = TempIndex::new(dest)?;
    index.git(["add", "-A"])?;
    let mut paths = vec![".".to_string()];
    paths.extend(exclude.iter().map(|p| format!(":(exclude,literal){p}")));
    let numstat = |against: &str| {
        let mut args = vec![
            "diff",
            "--cached",
            "--no-renames",
            "-z",
            "--numstat",
            against,
        ];
        args.push("--");
        args.extend(paths.iter().map(String::as_str));
        index.git(args)
    };
    let mut counts = ChangeCounts::default();
    for entry in numstat(base)?.split('\0').filter(|s| !s.is_empty()) {
        let mut parts = entry.splitn(3, '\t');
        let (Some(added), Some(removed)) = (parts.next(), parts.next()) else {
            continue;
        };
        counts.files += 1;
        counts.added += added.parse().unwrap_or(0);
        counts.removed += removed.parse().unwrap_or(0);
    }
    let head = head(dest)?;
    counts.committed = head != base;
    counts.uncommitted = if counts.committed {
        let changed = numstat("HEAD")?;
        changed.split('\0').filter(|s| !s.is_empty()).count() as u32
    } else {
        counts.files
    };
    Ok(counts)
}

/// Uses the repo's git identity, or `Crew <crew@localhost>` for any part that is not set.
pub fn commit(dest: &Path, message: &str, exclude: &[String]) -> Result<String> {
    git(dest, ["add", "-A"])?;
    let present: Vec<String> = exclude
        .iter()
        .filter(|p| dest.join(p).exists())
        .map(|p| format!(":(literal){p}"))
        .collect();
    if !present.is_empty() {
        let mut args = vec!["reset".to_string(), "-q".into(), "--".into()];
        args.extend(present);
        git(dest, &args)?;
    }
    let mut args: Vec<String> = Vec::new();
    for (key, fallback) in [("user.name", "Crew"), ("user.email", "crew@localhost")] {
        if config(dest, key)?.is_none() {
            args.extend(["-c".into(), format!("{key}={fallback}")]);
        }
    }
    args.extend(["commit", "-q", "-m", message].map(String::from));
    git(dest, &args)?;
    head(dest)
}

/// Leaves anything else you staged or changed as it was. New files among them are added.
pub fn commit_only(dest: &Path, message: &str, paths: &[String]) -> Result<String> {
    if paths.is_empty() {
        return Err(WorktreeError::BadPath(String::new()));
    }
    if let Some(bad) = paths.iter().find(|f| !is_plain_relative(f)) {
        return Err(WorktreeError::BadPath(bad.clone()));
    }
    let literal: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
    // What you had staged among them stays staged if the commit fails.
    let mut args = vec![
        "diff".to_string(),
        "--cached".into(),
        "--name-only".into(),
        "-z".into(),
        "--relative".into(),
        "--".into(),
    ];
    args.extend(literal.iter().cloned());
    let staged: Vec<String> = git(dest, &args)?
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    let mut args = vec!["add".to_string(), "-A".into(), "--".into()];
    args.extend(literal.iter().cloned());
    git(dest, &args)?;
    let unstage = || {
        let ours: Vec<String> = paths
            .iter()
            .filter(|p| !staged.contains(p))
            .map(|p| format!(":(literal){p}"))
            .collect();
        if ours.is_empty() {
            return;
        }
        let mut args = vec!["reset".to_string(), "-q".into(), "--".into()];
        args.extend(ours);
        let _ = git(dest, &args);
    };
    let mut args: Vec<String> = Vec::new();
    for (key, fallback) in [("user.name", "Crew"), ("user.email", "crew@localhost")] {
        if config(dest, key)?.is_none() {
            args.extend(["-c".into(), format!("{key}={fallback}")]);
        }
    }
    args.extend(["commit", "-q", "-m", message, "--only", "--"].map(String::from));
    args.extend(literal);
    if let Err(e) = git(dest, &args) {
        unstage();
        return Err(e);
    }
    head(dest)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restored {
    pub restored: Vec<String>,
    /// Left alone: not in `HEAD`, so git can't put them back.
    pub kept: Vec<String>,
}

/// Only files `HEAD` has are touched; new files are listed as kept and never deleted.
pub fn restore_tracked(dest: &Path, paths: &[String]) -> Result<Restored> {
    if let Some(bad) = paths.iter().find(|f| !is_plain_relative(f)) {
        return Err(WorktreeError::BadPath(bad.clone()));
    }
    let mut out = Restored::default();
    for path in paths {
        let spec = format!("HEAD:./{path}");
        let tracked = command(dest)
            .args(["cat-file", "-e", spec.as_str()])
            .output()?
            .status
            .success();
        if tracked {
            out.restored.push(path.clone());
        } else {
            out.kept.push(path.clone());
        }
    }
    if !out.restored.is_empty() {
        let mut args = vec![
            "restore".to_string(),
            "--source=HEAD".into(),
            "--staged".into(),
            "--worktree".into(),
            "--".into(),
        ];
        args.extend(out.restored.iter().map(|p| format!(":(literal){p}")));
        git(dest, &args)?;
    }
    Ok(out)
}

/// `None` for a missing file. With `write`, the blobs are saved in the repo, so their content
/// can be put back later.
pub fn hash_files(dir: &Path, paths: &[String], write: bool) -> Result<Vec<Option<String>>> {
    let present: Vec<&String> = paths.iter().filter(|p| dir.join(p).is_file()).collect();
    let mut ids = Vec::new();
    if !present.is_empty() {
        let mut cmd = command(dir);
        cmd.args(["hash-object", "--no-filters", "--stdin-paths"]);
        if write {
            cmd.arg("-w");
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("piped stdin");
            for p in &present {
                writeln!(stdin, "{p}")?;
            }
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            return Err(git_error(["hash-object", "--stdin-paths"], &out.stderr));
        }
        ids = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect();
    }
    let mut ids = ids.into_iter();
    Ok(paths
        .iter()
        .map(|p| {
            if dir.join(p).is_file() {
                ids.next()
            } else {
                None
            }
        })
        .collect())
}

pub fn head_blob(dir: &Path, path: &str) -> Option<String> {
    blob_at(dir, "HEAD", path)
}

pub fn blob_at(dir: &Path, rev: &str, path: &str) -> Option<String> {
    let spec = format!("{rev}:./{path}");
    git(dir, ["rev-parse", "-q", "--verify", spec.as_str()])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Also unstages it.
pub fn restore_from_head(dir: &Path, path: &str) -> Result<()> {
    if !is_plain_relative(path) {
        return Err(WorktreeError::BadPath(path.to_string()));
    }
    let spec = format!(":(literal){path}");
    git(
        dir,
        [
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            spec.as_str(),
        ],
    )?;
    Ok(())
}

/// New files are listed one by one.
pub fn changed_files(dir: &Path) -> Result<Vec<String>> {
    let prefix = show_prefix(dir)?;
    Ok(changed_paths(dir)?
        .into_iter()
        .filter_map(|p| p.strip_prefix(&prefix).map(str::to_string))
        .collect())
}

pub fn is_ignored(dir: &Path, path: &str) -> bool {
    command(dir)
        .args(["check-ignore", "-q", "--", path])
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn untracked_files(dir: &Path) -> Result<Vec<String>> {
    let prefix = show_prefix(dir)?;
    let status = git(
        dir,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
            ".",
        ],
    )?;
    Ok(status
        .split('\0')
        .filter(|e| e.starts_with("?? "))
        .filter_map(|e| e[3..].strip_prefix(&prefix).map(str::to_string))
        .collect())
}

/// `None` if detached or not a checkout.
pub fn current_branch(dir: &Path) -> Option<String> {
    git(dir, ["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
}

pub fn head_sha(dir: &Path) -> Result<String> {
    head(dir)
}

/// Every ignored file or folder git doesn't track, at any depth. A folder that is ignored as a whole
/// comes once, with a trailing `/`.
pub fn ignored_paths(dir: &Path) -> Result<Vec<String>> {
    let out = git(
        dir,
        [
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
        ],
    )?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

/// Folders have a trailing `/`. Nothing deeper is read.
pub fn ignored_top_level(dir: &Path) -> Result<Vec<String>> {
    let out = git(
        dir,
        [
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
        ],
    )?;
    let top: Vec<&str> = out
        .split('\0')
        .filter(|p| !p.is_empty())
        .filter(|p| !p.trim_end_matches('/').contains('/'))
        .collect();
    // A folder that only holds ignored files is listed too: keep those
    // that are ignored themselves.
    let dirs: Vec<&str> = top.iter().copied().filter(|p| p.ends_with('/')).collect();
    let ignored_dirs: Vec<String> = if dirs.is_empty() {
        Vec::new()
    } else {
        let mut args = vec!["check-ignore", "--"];
        args.extend(dirs.iter().copied());
        let out = command(dir).args(&args).output()?;
        match out.status.code() {
            Some(0) | Some(1) => String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim_end_matches('/').to_string())
                .collect(),
            _ => return Err(git_error(args, &out.stderr)),
        }
    };
    Ok(top
        .into_iter()
        .filter(|p| !p.ends_with('/') || ignored_dirs.iter().any(|d| d == p.trim_end_matches('/')))
        .map(str::to_string)
        .collect())
}

/// What a worktree Crew made has checked out.
#[derive(Debug, Clone, Copy)]
pub enum At<'a> {
    Branch(&'a str),
    Commit(&'a str),
}

struct Listed {
    path: PathBuf,
    head: Option<String>,
    branch: Option<String>,
}

/// Git's own record of the worktree at `dest`, which may be gone; never the main one.
fn listed(root: &Path, dest: &Path) -> Result<Option<Listed>> {
    let want = resolved(dest);
    let out = git(root, ["worktree", "list", "--porcelain"])?;
    Ok(out.split("\n\n").skip(1).find_map(|block| {
        let value = |key: &str| block.lines().find_map(|l| l.strip_prefix(key));
        let path = PathBuf::from(value("worktree ")?);
        (resolved(&path) == want).then(|| Listed {
            path,
            head: value("HEAD ").map(str::to_string),
            branch: value("branch refs/heads/").map(str::to_string),
        })
    }))
}

/// `path` without symlinks, as far as it exists.
fn resolved(path: &Path) -> PathBuf {
    match (fs::canonicalize(path), path.parent(), path.file_name()) {
        (Ok(real), _, _) => real,
        (Err(_), Some(parent), Some(name)) => resolved(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// Whether `dest` is an unlocked worktree of the repo at `root` with `at` checked out. The
/// list alone doesn't tell: it still names `dest` when something else was put there.
pub fn is_worktree_on(root: &Path, dest: &Path, at: At) -> bool {
    if !dest.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    match record_of(root, dest) {
        Ok(Some(record)) if !record.join("locked").exists() => {}
        _ => return false,
    }
    let Ok(Some(found)) = listed(root, dest) else {
        return false;
    };
    match at {
        At::Branch(branch) => found.branch.as_deref() == Some(branch),
        At::Commit(sha) => found.branch.is_none() && found.head.as_deref() == Some(sha),
    }
}

/// The record in the repo at `root` that `dest/.git` points at, and that points back.
fn record_of(root: &Path, dest: &Path) -> Result<Option<PathBuf>> {
    let link = dest.join(".git");
    let record = fs::read_to_string(&link)
        .ok()
        .and_then(|s| fs::canonicalize(dest.join(s.strip_prefix("gitdir:")?.trim())).ok());
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let common = fs::canonicalize(git(root, args)?.trim())?;
    let Some(record) = record else {
        return Ok(None);
    };
    let back = fs::read_to_string(record.join("gitdir"))
        .ok()
        .and_then(|s| fs::canonicalize(record.join(s.trim())).ok());
    let known = record.parent() == Some(common.join("worktrees").as_path())
        && back.is_some()
        && back == fs::canonicalize(&link).ok();
    Ok(known.then_some(record))
}

/// Removes the worktree at `dest` with git's record of it, also when the folder is gone.
/// `git worktree prune` would take the records of other missing worktrees too.
pub fn drop_worktree(root: &Path, dest: &Path) -> Result<()> {
    let dest = if dest.exists() {
        dest.to_path_buf()
    } else {
        // Git finds a missing one only by the path it has on record.
        match listed(root, dest)? {
            Some(found) => found.path,
            None => return Ok(()),
        }
    };
    git(
        root,
        [
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
            dest.as_os_str(),
        ],
    )
    .map(drop)
    .map_err(|e| match record_of(root, &dest) {
        Ok(None) if dest.exists() => WorktreeError::NotAWorktree(dest),
        _ => e,
    })
}

/// `dest` may be gone already, and the branch too.
pub fn remove(root: &Path, dest: &Path, branch: &str, delete_branch: bool) -> Result<()> {
    let _ = drop_checkpoints(root, &checkpoint_ref(branch, ""));
    drop_worktree(root, dest)?;
    if delete_branch && branch_exists(root, branch)? {
        git(root, ["branch", "-q", "-D", branch])?;
    }
    Ok(())
}

pub fn has_commits_beyond(root: &Path, branch: &str, base: &str) -> Result<bool> {
    let range = format!("{base}..refs/heads/{branch}");
    let count = git(root, ["rev-list", "--count", range.as_str()])?;
    Ok(count.trim() != "0")
}

pub fn branch_exists(root: &Path, branch: &str) -> Result<bool> {
    let refname = format!("refs/heads/{branch}");
    let args = ["show-ref", "--verify", "--quiet", refname.as_str()];
    let out = command(root).args(args).output()?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(git_error(args, &out.stderr)),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileList {
    pub files: Vec<String>,
    pub changed: std::collections::HashSet<String>,
}

/// Uses `git ls-files`, so ignored folders such as `node_modules` are never read. `dir` may be a
/// folder inside a repo: only its files are listed, relative to it.
pub fn list_files(dir: &Path) -> Result<FileList> {
    let prefix = show_prefix(dir)?;
    let all = git(
        dir,
        [
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut files: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in all.split('\0').filter(|p| !p.is_empty()) {
        // A file with unmerged stages is listed once per stage.
        if seen.insert(path) {
            files.push(path.to_string());
        }
    }
    let changed = changed_paths(dir)?
        .into_iter()
        .filter_map(|p| p.strip_prefix(&prefix).map(str::to_string))
        .collect();
    Ok(FileList { files, changed })
}

/// Where `dir` sits in its repo, such as `app/` or empty at the top.
fn show_prefix(dir: &Path) -> Result<String> {
    Ok(git(dir, ["rev-parse", "--show-prefix"])?.trim().to_string())
}

/// Relative to the repo's top, new files one by one.
fn changed_paths(dir: &Path) -> Result<Vec<String>> {
    let status = git(
        dir,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
            ".",
        ],
    )?;
    Ok(status
        .split('\0')
        .filter(|e| e.len() > 3)
        .map(|e| e[3..].to_string())
        .collect())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RootInfo {
    /// Whether the folder exists. Nothing else is read when it doesn't.
    pub exists: bool,
    /// Whether it is in a git checkout. When not, the rest stays empty.
    #[serde(default = "yes")]
    pub is_repo: bool,
    /// The checked out branch. `None` if detached.
    pub branch: Option<String>,
    /// Each new file is counted.
    pub uncommitted: u32,
    pub remote_url: Option<String>,
}

fn yes() -> bool {
    true
}

/// Git failures leave those parts empty.
pub fn root_info(root: &Path) -> RootInfo {
    if !root.is_dir() {
        return RootInfo::default();
    }
    if show_prefix(root).is_err() {
        return RootInfo {
            exists: true,
            ..RootInfo::default()
        };
    }
    let branch = current_branch(root);
    let uncommitted = changed_paths(root).map_or(0, |p| p.len());
    let remote_url = git(root, ["remote", "get-url", "origin"])
        .ok()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    RootInfo {
        exists: true,
        is_repo: true,
        branch,
        uncommitted: u32::try_from(uncommitted).unwrap_or(u32::MAX),
        remote_url,
    }
}

fn head(dir: &Path) -> Result<String> {
    Ok(git(dir, ["rev-parse", "HEAD"])?.trim().to_string())
}

fn config(dir: &Path, key: &str) -> Result<Option<String>> {
    let out = command(dir).args(["config", "--get", key]).output()?;
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        _ => Err(git_error(["config", "--get", key], &out.stderr)),
    }
}

/// Whether `branch` has an upstream set.
pub fn has_upstream(dir: &Path, branch: &str) -> bool {
    let name = format!("{branch}@{{upstream}}");
    command(dir)
        .args(["rev-parse", "--verify", "--quiet", name.as_str()])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Pushes `branch` to `origin` and sets it as its upstream.
pub fn push_upstream(dir: &Path, branch: &str) -> Result<()> {
    remote(dir, ["push", "-q", "-u", "origin", branch]).map(drop)
}

/// Where `HEAD` leaves branch `base`: its merge base with `origin/<base>` after fetching it, else with the
/// local `base`, else `fallback`. The commits since are the branch's own, however it was rebased.
pub fn fork_point(dir: &Path, base: &str, fallback: &str) -> String {
    if base.is_empty() {
        return fallback.to_string();
    }
    let _ = remote(dir, ["fetch", "-q", "origin", base]);
    [
        format!("refs/remotes/origin/{base}"),
        format!("refs/heads/{base}"),
    ]
    .iter()
    .find_map(|r| git(dir, ["merge-base", r.as_str(), "HEAD"]).ok())
    .map_or_else(|| fallback.to_string(), |sha| sha.trim().to_string())
}

/// Fetches from `origin`.
pub fn fetch(dir: &Path) -> Result<()> {
    remote(dir, ["fetch", "-q", "origin"]).map(drop)
}

/// Fetches the commits of pull request `number` from `origin`. GitHub
/// keeps them under the pull request's own ref after its branch is
/// deleted.
pub fn fetch_pull_head(dir: &Path, number: u64) -> Result<()> {
    let refname = format!("refs/pull/{number}/head");
    remote(dir, ["fetch", "-q", "origin", refname.as_str()]).map(drop)
}

/// The ref Crew keeps pull request `number`'s head under.
fn pull_ref(number: u64) -> String {
    format!("refs/crew/pull/{number}")
}

/// The remote of the repo at `dir` that is GitHub's `owner/name`: the
/// one whose address ends with it. `origin` when none does.
pub fn remote_named(dir: &Path, owner_name: &str) -> String {
    let want = owner_name.trim_end_matches(".git").to_lowercase();
    let listing = git(dir, ["remote", "-v"]).unwrap_or_default();
    listing
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?, parts.next()?))
        })
        .find(|(_, url)| {
            let url = url
                .trim_end_matches('/')
                .trim_end_matches(".git")
                .to_lowercase();
            url.ends_with(&format!("/{want}")) || url.ends_with(&format!(":{want}"))
        })
        .map_or_else(|| "origin".to_string(), |(name, _)| name.to_string())
}

/// Fetches pull request `number`'s head from `from` (a remote's name)
/// into `refs/crew/pull/<number>`, and gives its sha. A force-push
/// replaces what was there.
pub fn fetch_pull(dir: &Path, from: &str, number: u64) -> Result<String> {
    let into = pull_ref(number);
    let spec = format!("+refs/pull/{number}/head:{into}");
    remote(dir, ["fetch", "-q", from, spec.as_str()])?;
    Ok(git(dir, ["rev-parse", into.as_str()])?.trim().to_string())
}

/// [`fetch_pull`] and the branch `base` it merges into, in one trip to
/// the remote. A base the remote doesn't have is left out.
pub fn fetch_pull_with_base(dir: &Path, from: &str, number: u64, base: &str) -> Result<String> {
    let into = pull_ref(number);
    let head = format!("+refs/pull/{number}/head:{into}");
    let base_spec = format!("+refs/heads/{base}:refs/remotes/{from}/{base}");
    if remote(
        dir,
        ["fetch", "-q", from, head.as_str(), base_spec.as_str()],
    )
    .is_err()
    {
        return fetch_pull(dir, from, number);
    }
    Ok(git(dir, ["rev-parse", into.as_str()])?.trim().to_string())
}

/// Fetches `branch` from `origin`, which brings `origin/<branch>` up to
/// date.
pub fn fetch_branch(dir: &Path, branch: &str) -> Result<()> {
    remote(dir, ["fetch", "-q", "origin", branch]).map(drop)
}

/// A worktree at `dest` on `sha`, with no branch checked out.
pub fn add_detached(root: &Path, dest: &Path, sha: &str) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    git(
        root,
        [
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("-q"),
            OsStr::new("--detach"),
            dest.as_os_str(),
            OsStr::new(sha),
        ],
    )
    .map(drop)
}

/// Whether `dest` is a worktree of the repo at `root` with no branch
/// checked out: what [`add_detached`] makes, and nothing a thread works
/// on. Only such a folder is moved or removed as a review's checkout.
pub fn is_detached_worktree(root: &Path, dest: &Path) -> bool {
    let Ok(want) = fs::canonicalize(dest) else {
        return false;
    };
    let Ok(listing) = git(root, ["worktree", "list", "--porcelain"]) else {
        return false;
    };
    listing.split("\n\n").any(|block| {
        let here = block
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("worktree "))
            .and_then(|p| fs::canonicalize(p).ok());
        here.as_deref() == Some(want.as_path()) && block.lines().any(|l| l == "detached")
    })
}

/// Moves the detached worktree at `dest` to `sha`. What isn't committed
/// there is dropped: the checkout is Crew's own, not anyone's work.
pub fn move_detached(dest: &Path, sha: &str) -> Result<()> {
    git(dest, ["checkout", "-q", "--detach", "--force", sha])?;
    git(dest, ["clean", "-fdq"]).map(drop)
}

/// Removes the worktree at `dest` and the ref [`fetch_pull`] kept for
/// pull request `number`. Nothing else: no branch is touched.
pub fn remove_review(root: &Path, dest: &Path, number: u64) -> Result<()> {
    drop_worktree(root, dest)?;
    let refname = pull_ref(number);
    let known = command(root)
        .args(["rev-parse", "-q", "--verify", refname.as_str()])
        .output()?;
    if known.status.success() {
        git(root, ["update-ref", "-d", refname.as_str()])?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combined {
    pub base_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CombineStep {
    CheckedOut { sha: String },
    Merged { pr: u64 },
}

/// Pull request `pr` didn't merge on top of the ones before it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clash {
    pub pr: u64,
    /// The earlier pull requests that changed a clashing file. Empty when
    /// `pr` clashes with the base itself.
    pub with: Vec<u64>,
    pub files: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CombineError {
    #[error("#{} clashes with what was merged before it", .0.pr)]
    Clash(Clash),
    #[error(transparent)]
    Git(#[from] WorktreeError),
}

fn try_ref(number: u64) -> String {
    format!("refs/crew/try/{number}")
}

/// Checks out `origin/<base>` detached at `dest` and merges each of `prs`
/// into it in order. Nothing is pushed, and `root`'s own checkout is left
/// alone. When something doesn't merge, `dest` is removed again.
pub fn combine(
    root: &Path,
    base: &str,
    prs: &[u64],
    dest: &Path,
    build_folders: &[String],
    on_step: &mut dyn FnMut(CombineStep),
) -> std::result::Result<Combined, CombineError> {
    let mut specs = vec![format!("+refs/heads/{base}:refs/remotes/origin/{base}")];
    specs.extend(
        prs.iter()
            .map(|n| format!("+refs/pull/{n}/head:{}", try_ref(*n))),
    );
    let mut args = vec!["fetch".to_string(), "-q".into(), "origin".into()];
    args.extend(specs);
    remote(root, &args)?;
    let made = check_out_and_merge(root, base, prs, dest, on_step);
    if made.is_err() {
        let _ = remove_combined(root, dest, prs);
    }
    let base_sha = made?;
    crate::build_folders::clone(root, dest, build_folders);
    Ok(Combined { base_sha })
}

fn check_out_and_merge(
    root: &Path,
    base: &str,
    prs: &[u64],
    dest: &Path,
    on_step: &mut dyn FnMut(CombineStep),
) -> std::result::Result<String, CombineError> {
    let base_sha = git(root, ["rev-parse", format!("origin/{base}").as_str()])?
        .trim()
        .to_string();
    add_detached(root, dest, &base_sha)?;
    on_step(CombineStep::CheckedOut {
        sha: base_sha.clone(),
    });
    merge_each(dest, &base_sha, prs, on_step)?;
    Ok(base_sha)
}

fn merge_each(
    dest: &Path,
    base_sha: &str,
    prs: &[u64],
    on_step: &mut dyn FnMut(CombineStep),
) -> std::result::Result<(), CombineError> {
    for (i, &pr) in prs.iter().enumerate() {
        let message = format!("Merge #{pr}");
        let refname = try_ref(pr);
        // Throwaway commits: no signing, hooks or identity of yours.
        let merged = git(
            dest,
            [
                "-c",
                "user.name=Crew",
                "-c",
                "user.email=crew@localhost",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "merge",
                "-q",
                "--no-edit",
                "-m",
                message.as_str(),
                refname.as_str(),
            ],
        );
        if let Err(e) = merged {
            let files = git(dest, ["diff", "--name-only", "--diff-filter=U"])?;
            let files: Vec<String> = files.lines().map(str::to_string).collect();
            if files.is_empty() {
                return Err(e.into());
            }
            let _ = git(dest, ["merge", "--abort"]);
            let with = prs[..i]
                .iter()
                .copied()
                .filter(|earlier| {
                    let range = format!("{base_sha}...{}", try_ref(*earlier));
                    git(dest, ["diff", "--name-only", range.as_str()])
                        .is_ok_and(|changed| changed.lines().any(|f| files.iter().any(|c| c == f)))
                })
                .collect();
            return Err(CombineError::Clash(Clash { pr, with, files }));
        }
        on_step(CombineStep::Merged { pr });
    }
    Ok(())
}

/// Removes what [`combine`] made at `dest` for `prs`, even when the folder is
/// gone already.
pub fn remove_combined(root: &Path, dest: &Path, prs: &[u64]) -> Result<()> {
    let removed = drop_worktree(root, dest);
    if dest.exists() {
        fs::remove_dir_all(dest)?;
    }
    if removed.is_err() {
        drop_worktree(root, dest)?;
    }
    for pr in prs {
        let refname = try_ref(*pr);
        let known = command(root)
            .args(["rev-parse", "-q", "--verify", refname.as_str()])
            .output()?;
        if known.status.success() {
            git(root, ["update-ref", "-d", refname.as_str()])?;
        }
    }
    Ok(())
}

/// How many commits `sha` has that `from` doesn't.
pub fn commits_between(dir: &Path, from: &str, sha: &str) -> Result<u32> {
    let range = format!("{from}..{sha}");
    let count = git(dir, ["rev-list", "--count", range.as_str()])?;
    Ok(count.trim().parse().unwrap_or(0))
}

/// Whether `ancestor` is `descendant` or one of its ancestors. A sha the
/// repo doesn't have is an error.
pub fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let args = ["merge-base", "--is-ancestor", ancestor, descendant];
    let out = command(dir).args(args).output()?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(git_error(args, &out.stderr)),
    }
}

/// The sha `branch` points at in the repo at `root`, `None` when it has
/// no such branch.
pub fn branch_sha(root: &Path, branch: &str) -> Result<Option<String>> {
    if !branch_exists(root, branch)? {
        return Ok(None);
    }
    let refname = format!("refs/heads/{branch}");
    let sha = git(root, ["rev-parse", refname.as_str()])?;
    Ok(Some(sha.trim().to_string()))
}

/// Subjects of the commits on `HEAD` since `base`, oldest first.
pub fn commit_subjects(dir: &Path, base: &str) -> Result<Vec<String>> {
    let range = format!("{base}..HEAD");
    let log = git(dir, ["log", "--reverse", "--format=%s", range.as_str()])?;
    Ok(log.lines().map(str::to_string).collect())
}

/// Subjects of the last `n` commits on `HEAD`, newest first. None in a repo without commits.
pub fn recent_subjects(dir: &Path, n: usize) -> Result<Vec<String>> {
    let n = format!("-{n}");
    match git(dir, ["log", n.as_str(), "--format=%s"]) {
        Ok(log) => Ok(log.lines().map(str::to_string).collect()),
        Err(_) if !has_head(dir) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn has_head(dir: &Path) -> bool {
    git(dir, ["rev-parse", "--verify", "-q", "HEAD"]).is_ok()
}

/// Deletes `branch`, merged or not, and what is remembered of it on
/// `origin`, in the repo at `root`. Either may be gone already. The
/// remote's own branch is left alone.
pub fn delete_branch_and_tracking(root: &Path, branch: &str) -> Result<()> {
    if branch_exists(root, branch)? {
        git(root, ["branch", "-q", "-D", branch])?;
    }
    let tracking = format!("refs/remotes/origin/{branch}");
    git(root, ["update-ref", "-d", tracking.as_str()]).map(drop)
}

/// Files that would be lost with the checkout at `dir`: tracked files
/// that changed and files git neither tracks nor ignores, relative to
/// `dir`.
pub fn unsaved_files(dir: &Path) -> Result<Vec<String>> {
    let prefix = show_prefix(dir)?;
    let status = git(
        dir,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
            ".",
        ],
    )?;
    Ok(status
        .split('\0')
        .filter(|e| e.len() > 3)
        .filter_map(|e| e[3..].strip_prefix(&prefix).map(str::to_string))
        .collect())
}

/// `git -C <dir>` with no inherited repo overrides.
fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    cmd
}

fn git<I, S>(dir: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S> + Clone,
    S: AsRef<OsStr>,
{
    run(command(dir), args)
}

/// How long a git command that talks to a remote may take.
const REMOTE_LIMIT: Duration = Duration::from_secs(30);

/// Runs a git command that talks to a remote. It never asks for a
/// password, and is given up on after [`REMOTE_LIMIT`]: a remote that
/// doesn't answer must not hold up whoever waits for this.
fn remote<I, S>(dir: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S> + Clone,
    S: AsRef<OsStr>,
{
    let mut cmd = command(dir);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    run_within(cmd, args, REMOTE_LIMIT)
}

/// [`run`], killing the command once it has taken `limit`. Only for
/// commands that print little: their output is read once they end.
fn run_within<I, S>(mut cmd: Command, args: I, limit: Duration) -> Result<String>
where
    I: IntoIterator<Item = S> + Clone,
    S: AsRef<OsStr>,
{
    let mut child = cmd
        .args(args.clone())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + limit;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let said = format!("gave up after {limit:?}");
            return Err(git_error(args, said.as_bytes()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(git_error(args, &out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run<I, S>(mut cmd: Command, args: I) -> Result<String>
where
    I: IntoIterator<Item = S> + Clone,
    S: AsRef<OsStr>,
{
    let out = cmd.args(args.clone()).output()?;
    if !out.status.success() {
        return Err(git_error(args, &out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_error<I, S>(args: I, stderr: &[u8]) -> WorktreeError
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    WorktreeError::Git {
        args: args
            .into_iter()
            .map(|a| a.as_ref().to_string_lossy().into_owned())
            .collect(),
        stderr: String::from_utf8_lossy(stderr).trim().to_string(),
    }
}

/// Ends a temporary file's name. Two can be made in the same clock tick, so the time alone
/// isn't enough.
pub fn unique_suffix() -> String {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = MADE.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{n}", std::process::id())
}

struct TempIndex {
    dir: PathBuf,
    path: PathBuf,
}

impl TempIndex {
    fn new(dir: &Path) -> Result<TempIndex> {
        let real = PathBuf::from(git(dir, ["rev-parse", "--git-path", "index"])?.trim());
        let real = if real.is_absolute() {
            real
        } else {
            dir.join(real)
        };
        let mut name = real.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".crew-{}", unique_suffix()));
        let path = real.with_file_name(name);
        if real.exists() {
            fs::copy(&real, &path)?;
        }
        Ok(TempIndex {
            dir: dir.to_path_buf(),
            path,
        })
    }

    fn git<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S> + Clone,
        S: AsRef<OsStr>,
    {
        let mut cmd = command(&self.dir);
        cmd.env("GIT_INDEX_FILE", &self.path);
        run(cmd, args)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{command, run_within};

    #[test]
    fn a_git_that_hangs_is_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let hang = ["-c", "alias.hang=!sleep 20", "hang"];
        let err = run_within(command(dir.path()), hang, Duration::from_millis(300)).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(err.to_string().contains("gave up"), "{err}");
        // One that answers in time is read as usual.
        let out = run_within(command(dir.path()), ["version"], Duration::from_secs(20)).unwrap();
        assert!(out.starts_with("git version"), "{out}");
    }

    /// Two reads of one worktree at once must not share a temporary index.
    #[test]
    fn diffs_read_at_the_same_time_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        super::git(root, ["init", "-q"]).unwrap();
        std::fs::write(root.join("README.md"), "hello\nworld\n").unwrap();
        super::git(root, ["add", "README.md"]).unwrap();
        let commit = [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "readme",
        ];
        super::git(root, commit).unwrap();
        std::fs::write(root.join("README.md"), "hello\nthere\n").unwrap();
        let mut bad = Vec::new();
        for round in 0..40 {
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                let reads: Vec<_> = (0..8)
                    .map(|_| {
                        s.spawn(|| {
                            start.wait();
                            super::diff(root, "HEAD", &[])
                        })
                    })
                    .collect();
                for r in reads {
                    match r.join().unwrap() {
                        Ok(d) if d.files.len() == 1 && d.files[0].status == 'M' => {}
                        other => bad.push(format!("round {round}: {other:?}")),
                    }
                }
            });
        }
        assert!(bad.is_empty(), "{} bad reads: {bad:#?}", bad.len());
    }
}
