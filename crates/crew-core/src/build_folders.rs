//! Build folders: found in a project, cloned copy-on-write into its worktrees, counted on the
//! Disk page. Only folders git ignores, only real folders, never through a link.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path};
use std::process::{Command, Stdio};

const GRADLE: &[&str] = &[
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
];

/// Each folder with the manifests that say a project uses it. Python venvs and CMake build
/// folders are left out: they hold absolute paths back to the folder they were made in, so a
/// clone runs the original's code or builds into it.
const CLONED: &[(&str, &[&str])] = &[
    ("target", &["Cargo.toml", "pom.xml", "build.sbt"]),
    ("node_modules", &["package.json"]),
    (".next", &["package.json"]),
    (".turbo", &["turbo.json"]),
    (".nx", &["nx.json"]),
    (".build", &["Package.swift"]),
    ("build", GRADLE),
    (".gradle", GRADLE),
    ("_build", &["mix.exs"]),
    ("deps", &["mix.exs"]),
    ("zig-cache", &["build.zig"]),
    (".zig-cache", &["build.zig"]),
    (".dart_tool", &["pubspec.yaml"]),
    ("vendor", &["go.mod", "composer.json", "Gemfile"]),
];

/// Counted and freed on the Disk page but never cloned.
const NOT_CLONED: &[&str] = &[".venv", "venv"];

/// A folder holding one of these at its top was made for one place only.
const PINNED_TO_ITS_FOLDER: &[&str] = &["pyvenv.cfg", "CMakeCache.txt"];

/// Dropped from a fresh clone: the Nx daemon's PID, socket and log belong to the original.
const LEFT_BEHIND: &[(&str, &str)] = &[(".nx", "workspace-data")];

/// Workspace members are looked for this many levels down, such as `packages/web`.
const MEMBER_DEPTH: usize = 2;

fn is_build_name(name: &str) -> bool {
    CLONED.iter().any(|(n, _)| *n == name) || NOT_CLONED.contains(&name)
}

/// Real folders with a build folder's name, relative to `root`: at its top and in workspace
/// members up to two levels down. Doesn't go into hidden or build folders, or through links.
pub fn candidates(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut dirs = vec![(String::new(), 0)];
    while let Some((rel, depth)) = dirs.pop() {
        let Ok(read) = fs::read_dir(root.join(&rel)) else {
            continue;
        };
        for entry in read.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = join(&rel, &name);
            if is_build_name(&name) {
                found.push(path);
            } else if depth < MEMBER_DEPTH && !name.starts_with('.') {
                dirs.push((path, depth + 1));
            }
        }
    }
    found.sort();
    found
}

/// The build folders worth cloning from `root`: ignored by git and beside their manifest.
pub fn detect(root: &Path) -> Vec<String> {
    let found: Vec<String> = candidates(root)
        .into_iter()
        .filter(|rel| {
            let path = Path::new(rel);
            let dir = root.join(path.parent().unwrap_or(Path::new("")));
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            CLONED
                .iter()
                .any(|(n, manifests)| *n == name && manifests.iter().any(|m| dir.join(m).is_file()))
                && !pinned(&root.join(path))
        })
        .collect();
    ignored(root, &found)
}

/// Clones each of `folders` from `root` into `dest` copy-on-write, so the worktree's first build
/// reuses what `root` already built. Each must be a real folder git ignores in `dest` and
/// missing there. One that can't be cloned is skipped, never copied in full.
pub fn clone(root: &Path, dest: &Path, folders: &[String]) -> Vec<String> {
    let wanted: Vec<String> = folders
        .iter()
        .filter(|f| {
            let rel = Path::new(f.as_str());
            plain(rel)
                && real_dirs(root, rel)
                && !pinned(&root.join(rel))
                && rel.parent().is_none_or(|p| real_dirs(dest, p))
                && fs::symlink_metadata(dest.join(rel)).is_err()
        })
        .cloned()
        .collect();
    let mut cloned = Vec::new();
    for folder in ignored(dest, &wanted) {
        let to = dest.join(&folder);
        if clone_dir(&root.join(&folder), &to) {
            let name = Path::new(&folder).file_name().unwrap_or_default();
            for (_, inner) in LEFT_BEHIND.iter().filter(|(n, _)| name == *n) {
                let _ = fs::remove_dir_all(to.join(inner));
            }
            cloned.push(folder);
        } else {
            let _ = fs::remove_dir_all(&to);
        }
    }
    cloned
}

/// The folders of `folders` inside `repo`, relative to it. A `Repo` project's repo is `""`.
pub fn in_repo(folders: &[String], repo: &str) -> Vec<String> {
    if repo.is_empty() {
        return folders.to_vec();
    }
    let prefix = format!("{repo}/");
    folders
        .iter()
        .filter_map(|f| f.strip_prefix(&prefix).map(str::to_string))
        .collect()
}

/// Which of `paths` git ignores in `dir`, in one `git check-ignore`.
pub fn ignored(dir: &Path, paths: &[String]) -> Vec<String> {
    if paths.is_empty() {
        return Vec::new();
    }
    let Ok(mut child) = Command::new("git")
        .args(["check-ignore", "--no-index", "--stdin", "-z"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let input: Vec<u8> = paths
        .iter()
        .flat_map(|p| format!("{p}/\0").into_bytes())
        .collect();
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&input);
    }
    let Ok(out) = child.wait_with_output() else {
        return Vec::new();
    };
    let hits: HashSet<&str> = std::str::from_utf8(&out.stdout)
        .unwrap_or_default()
        .split('\0')
        .map(|p| p.trim_end_matches('/'))
        .collect();
    paths
        .iter()
        .filter(|p| hits.contains(p.as_str()))
        .cloned()
        .collect()
}

fn pinned(dir: &Path) -> bool {
    PINNED_TO_ITS_FOLDER.iter().any(|f| dir.join(f).exists())
}

/// Whether every step from `base` down to `base/rel` is a real folder, not a link.
fn real_dirs(base: &Path, rel: &Path) -> bool {
    let mut path = base.to_path_buf();
    rel.components().all(|c| {
        path.push(c);
        fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir())
    })
}

fn plain(rel: &Path) -> bool {
    !rel.as_os_str().is_empty() && rel.components().all(|c| matches!(c, Component::Normal(_)))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// `clonefile(2)` fails rather than copying when the two paths can't share blocks, such as
/// across volumes.
#[cfg(target_os = "macos")]
fn clone_dir(from: &Path, to: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let (Ok(from), Ok(to)) = (
        CString::new(from.as_os_str().as_bytes()),
        CString::new(to.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: both are valid NUL-terminated paths that outlive the call.
    const CLONE_NOFOLLOW: u32 = 0x0001; // <sys/clonefile.h>
    unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), CLONE_NOFOLLOW) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn clone_dir(_: &Path, _: &Path) -> bool {
    false
}
