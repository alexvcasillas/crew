//! What worktrees and review checkouts take on disk, and freeing it.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use crew_core::build_folders;
use crew_core::ids::ThreadId;
use crew_proto::{DiskEntry, DiskKind, DiskState, FreeWhat};

use crate::service::{Reply, Service, blocking, json};

/// A folder made this recently may be a checkout Crew is still making.
const SETTLING: std::time::Duration = std::time::Duration::from_secs(60);

/// A folder some thread owns.
struct Owner {
    path: PathBuf,
    kind: DiskKind,
    project: String,
    thread: ThreadId,
    title: String,
    state: DiskState,
}

impl Service {
    pub(crate) async fn disk_usage(&self) -> Reply {
        let owners = self.disk_owners()?;
        let root = self.worktrees().to_path_buf();
        let builds: Vec<(PathBuf, String, String, bool)> = {
            let found = self.test_build_folders();
            let db = self.db();
            found
                .into_iter()
                .map(|(folder, project, title, live)| {
                    let name = db
                        .store
                        .project(project)
                        .map(|p| p.name)
                        .unwrap_or_default();
                    (folder, name, title, live)
                })
                .collect()
        };
        let scratch = self.scratch_folders();
        let entries = blocking(move || {
            let mut entries = measure(&root, owners);
            let filled = |path: &PathBuf| fs::read_dir(path).is_ok_and(|mut d| d.next().is_some());
            entries.extend(scratch.into_iter().filter(|f| filled(&f.path)).map(
                |crate::scratch::ScratchFolder { path, owner, live }| {
                    let (thread, project, title) = match owner {
                        Some((thread, project, title)) => (Some(thread), project, title),
                        None => (None, String::new(), name_of(&path)),
                    };
                    DiskEntry {
                        bytes: size_of(&path),
                        build_bytes: 0,
                        path,
                        kind: DiskKind::Scratch,
                        project,
                        thread,
                        title,
                        state: match (live, thread) {
                            (true, _) => DiskState::Working,
                            (false, Some(_)) => DiskState::Active,
                            (false, None) => DiskState::Leftover,
                        },
                    }
                },
            ));
            entries.extend(builds.into_iter().filter(|(f, ..)| f.is_dir()).map(
                |(path, project, title, live)| DiskEntry {
                    bytes: size_of(&path),
                    build_bytes: build_folders(&path).iter().map(|p| size_of(p)).sum(),
                    path,
                    kind: DiskKind::TestBuild,
                    project,
                    thread: None,
                    title,
                    state: if live {
                        DiskState::Working
                    } else {
                        DiskState::Active
                    },
                },
            ));
            entries.sort_by_key(|e| std::cmp::Reverse(e.bytes));
            Ok::<_, String>(entries)
        })
        .await?;
        json(entries)
    }

    pub(crate) async fn free_disk(&self, path: PathBuf, what: FreeWhat) -> Reply {
        let root = self.worktrees().to_path_buf();
        let path = fs::canonicalize(&path).unwrap_or(path);
        if let Some((project, live)) = self.test_build_at(&path) {
            return match (what, live) {
                (_, true) => Err("Stop the test build first.".into()),
                (FreeWhat::Folder, false) => json(crate::test_builds::closed_text(
                    self.end_project_test_build(project).await,
                )),
                (FreeWhat::BuildFolders, false) => {
                    blocking(move || remove_build_folders(&path)).await?;
                    Ok(serde_json::Value::Null)
                }
            };
        }
        if let Some(name) = self.scratch_at(&path) {
            let busy = self.busy_threads();
            if busy
                .into_iter()
                .any(|t| crate::scratch::scratch_name(t) == name)
            {
                return Err("Stop the run first.".into());
            }
            blocking(move || fs::remove_dir_all(&path).map_err(|e| e.to_string())).await?;
            return Ok(serde_json::Value::Null);
        }
        if !is_folder_under(&root, &path) {
            return Err(format!(
                "Crew only frees folders in {}, one level inside a project's folder.",
                root.display()
            ));
        }
        let owner = self.disk_owners()?.into_iter().find(|o| o.path == path);
        match (what, owner) {
            (FreeWhat::Folder, Some(o)) => Err(format!(
                "This folder belongs to the thread “{}”. Archive the thread or clean it up instead.",
                o.title
            )),
            (_, None) if settling(&path) => Err(
                "This folder was just made, and Crew may still be setting it up. Try again in a minute."
                    .to_string(),
            ),
            (FreeWhat::Folder, None) => {
                blocking(move || remove_leftover(&path)).await?;
                Ok(serde_json::Value::Null)
            }
            (FreeWhat::BuildFolders, Some(o)) => {
                self.claim_for_change(o.thread, |name| format!("Stop {name} first."))?;
                let result = blocking(move || remove_build_folders(&path)).await;
                self.release_change(o.thread);
                result.map(|()| serde_json::Value::Null)
            }
            (FreeWhat::BuildFolders, None) => {
                blocking(move || remove_build_folders(&path)).await?;
                Ok(serde_json::Value::Null)
            }
        }
    }

    fn disk_owners(&self) -> Result<Vec<Owner>, String> {
        let live: Vec<ThreadId> = self.state().live.values().map(|(t, _)| *t).collect();
        let db = self.db();
        let store = &db.store;
        let state_of = |thread: ThreadId, archived: bool| match () {
            _ if live.contains(&thread) => DiskState::Working,
            _ if archived => DiskState::Archived,
            _ => DiskState::Active,
        };
        let mut owners = Vec::new();
        let mut titles = Vec::new();
        for project in store.all_projects().map_err(|e| e.to_string())? {
            for t in store
                .project_threads(project.id)
                .map_err(|e| e.to_string())?
            {
                titles.push((
                    t.id,
                    project.name.clone(),
                    t.title.clone(),
                    t.archived_at.is_some(),
                ));
                if let Some(wt) = t.worktree {
                    owners.push(Owner {
                        path: wt.path,
                        kind: DiskKind::Worktree,
                        project: project.name.clone(),
                        thread: t.id,
                        title: t.title,
                        state: state_of(t.id, t.archived_at.is_some()),
                    });
                }
            }
        }
        for review in store.thread_reviews().map_err(|e| e.to_string())? {
            let Some((_, project, title, archived)) =
                titles.iter().find(|(t, ..)| *t == review.thread)
            else {
                continue;
            };
            owners.push(Owner {
                path: review.path,
                kind: DiskKind::Review,
                project: project.clone(),
                thread: review.thread,
                title: title.clone(),
                state: state_of(review.thread, *archived),
            });
        }
        Ok(owners)
    }
}

/// Whether `path` is `root/<project>/<folder>`, with nothing that climbs out.
fn is_folder_under(root: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<_> = rest.components().collect();
    parts.len() == 2 && parts.iter().all(|c| matches!(c, Component::Normal(_)))
}

fn measure(root: &Path, owners: Vec<Owner>) -> Vec<DiskEntry> {
    let mut entries: Vec<DiskEntry> = owners
        .into_iter()
        .filter(|o| o.path.is_dir())
        .map(|o| DiskEntry {
            bytes: size_of(&o.path),
            build_bytes: build_folders(&o.path).iter().map(|p| size_of(p)).sum(),
            path: o.path,
            kind: o.kind,
            project: o.project,
            thread: Some(o.thread),
            title: o.title,
            state: o.state,
        })
        .collect();
    for project in subdirs(root) {
        for folder in subdirs(&project) {
            if entries.iter().any(|e| e.path == folder) || settling(&folder) {
                continue;
            }
            entries.push(DiskEntry {
                bytes: size_of(&folder),
                build_bytes: build_folders(&folder).iter().map(|p| size_of(p)).sum(),
                project: name_of(&project),
                title: name_of(&folder),
                path: folder,
                kind: DiskKind::Leftover,
                thread: None,
                state: DiskState::Leftover,
            });
        }
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.bytes));
    entries
}

/// Build folders git ignores and tracks nothing in: in `dir`, its repos and their workspace
/// members.
fn build_folders(dir: &Path) -> Vec<PathBuf> {
    let repos = if dir.join(".git").exists() {
        vec![dir.to_path_buf()]
    } else {
        crew_core::project_kind::find_repos(dir)
            .into_iter()
            .map(|r| dir.join(r))
            .filter(|r| !r.is_symlink())
            .collect()
    };
    let mut found = Vec::new();
    for repo in repos {
        let ignored = build_folders::ignored(&repo, &build_folders::candidates(&repo));
        let tracked = tracked(&repo, &ignored);
        found.extend(
            ignored
                .iter()
                .filter(|p| !tracked.iter().any(|t| t.starts_with(&format!("{p}/"))))
                .map(|p| repo.join(p)),
        );
    }
    found
}

/// Files git tracks under `paths`, as with a force-added fixture.
fn tracked(repo: &Path, paths: &[String]) -> Vec<String> {
    if paths.is_empty() {
        return Vec::new();
    }
    std::process::Command::new("git")
        .args(["ls-files", "-z", "--"])
        .args(paths)
        .current_dir(repo)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `dir` or something at its top level was made in the last minute. Making a checkout
/// adds entries; freeing its build folders only removes them.
fn settling(dir: &Path) -> bool {
    let new = |path: &Path| {
        fs::symlink_metadata(path)
            .and_then(|m| m.created())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age < SETTLING))
    };
    new(dir) || fs::read_dir(dir).is_ok_and(|read| read.flatten().any(|e| new(&e.path())))
}

fn remove_build_folders(dir: &Path) -> Result<(), String> {
    for folder in build_folders(dir) {
        fs::remove_dir_all(&folder)
            .map_err(|e| format!("Couldn't delete {}: {e}", folder.display()))?;
    }
    Ok(())
}

fn remove_leftover(dir: &Path) -> Result<(), String> {
    fs::remove_dir_all(dir).map_err(|e| format!("Couldn't delete {}: {e}", dir.display()))
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    read.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Blocks on disk, never following links. A cloned file counts in full.
fn size_of(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    let own = meta.blocks() * 512;
    if !meta.is_dir() {
        return own;
    }
    let Ok(read) = fs::read_dir(path) else {
        return own;
    };
    own + read.flatten().map(|e| size_of(&e.path())).sum::<u64>()
}
