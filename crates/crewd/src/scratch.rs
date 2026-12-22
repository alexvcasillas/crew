//! Each thread's scratch folder, its runs' `TMPDIR`: `<home>/tmp/<12 hex of the thread id>`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crew_core::event::RunStatus;
use crew_core::ids::ThreadId;
use crew_core::store::RunFilter;

use crate::service::{Db, Service, log};

impl Service {
    pub(crate) fn scratch_root(&self) -> PathBuf {
        let worktrees = self.worktrees();
        worktrees.parent().unwrap_or(worktrees).join("tmp")
    }

    pub(crate) fn scratch(&self, thread: ThreadId) -> PathBuf {
        self.scratch_root().join(scratch_name(thread))
    }

    pub(crate) fn make_scratch(&self, thread: ThreadId) -> std::io::Result<PathBuf> {
        let dir = self.scratch(thread);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Left while a run in the thread is working or queued; a later sweep takes it.
    pub(crate) fn remove_scratch(&self, db: &Db, thread: ThreadId) {
        if busy_threads(db).contains(&thread) {
            return;
        }
        remove(&self.scratch(thread));
    }

    /// Removes the folders of threads that are gone, archived or in a removed project, unless a run
    /// in one is working or queued. Only names of 12 hex characters are touched.
    pub(crate) fn sweep_scratch(&self) {
        let root = self.scratch_root();
        let Ok(read) = std::fs::read_dir(&root) else {
            return;
        };
        let found: Vec<String> = read
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| is_scratch_name(name))
            .collect();
        if found.is_empty() {
            return;
        }
        // Read after the listing, so a thread made in between is kept.
        let mut keep: HashSet<ThreadId> = self.busy_threads();
        match self.db().store.open_threads(None) {
            Ok(open) => keep.extend(open.into_iter().map(|t| t.id)),
            Err(e) => return log(format!("couldn't sweep scratch folders: {e}")),
        }
        let keep: HashSet<String> = keep.into_iter().map(scratch_name).collect();
        let gone: Vec<PathBuf> = found
            .into_iter()
            .filter(|name| !keep.contains(name))
            .map(|name| root.join(name))
            .collect();
        if gone.is_empty() {
            return;
        }
        let sweep = move || gone.iter().for_each(|dir| remove(dir));
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(sweep)),
            Err(_) => sweep(),
        }
    }

    /// Run files a crash left (kept servers, Grok's prompt and agent files, agy's run folders), open
    /// threads included. Only at startup, before any run.
    pub(crate) fn sweep_server_files(&self) {
        let Ok(read) = std::fs::read_dir(self.scratch_root()) else {
            return;
        };
        let dirs = read
            .flatten()
            .filter(|e| e.file_name().to_str().is_some_and(is_scratch_name));
        for dir in dirs {
            let Ok(files) = std::fs::read_dir(dir.path()) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name();
                let name = name.to_string_lossy();
                let run_file = (name.starts_with("mcp-") && name.ends_with(".json"))
                    || (name.starts_with("grok-prompt-") && name.ends_with(".txt"))
                    || (name.starts_with("grok-agent-") && name.ends_with(".md"));
                if run_file {
                    let _ = std::fs::remove_file(file.path());
                } else if let Some(dir) = crate::adapters::gemini::run_dir(&file.path()) {
                    let _ = std::fs::remove_dir_all(dir);
                }
            }
        }
    }

    pub(crate) fn busy_threads(&self) -> HashSet<ThreadId> {
        busy_threads(&self.db())
    }

    /// The name of the scratch folder at `path`, if it is one.
    pub(crate) fn scratch_at(&self, path: &Path) -> Option<String> {
        let name = path.file_name()?.to_str()?;
        let root = self.scratch_root();
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        (path.parent() == Some(root.as_path()) && is_scratch_name(name)).then(|| name.to_string())
    }

    /// Each scratch folder, for the Disk page.
    pub(crate) fn scratch_folders(&self) -> Vec<ScratchFolder> {
        let root = self.scratch_root();
        let Ok(read) = std::fs::read_dir(&root) else {
            return Vec::new();
        };
        let names: Vec<String> = read
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| is_scratch_name(name))
            .collect();
        let busy = self.busy_threads();
        let db = self.db();
        let mut threads: Vec<ThreadId> = db
            .store
            .open_threads(None)
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.id)
            .collect();
        threads.extend(busy.iter().copied());
        names
            .into_iter()
            .map(|name| {
                let owner = threads
                    .iter()
                    .find(|t| scratch_name(**t) == name)
                    .and_then(|t| {
                        let thread = db.store.thread(*t).ok()?;
                        let project = db
                            .store
                            .project_of_thread(*t)
                            .map(|p| p.name)
                            .unwrap_or_default();
                        Some((*t, project, thread.title))
                    });
                let live = owner.as_ref().is_some_and(|(t, ..)| busy.contains(t));
                ScratchFolder {
                    path: root.join(name),
                    owner,
                    live,
                }
            })
            .collect()
    }
}

pub(crate) struct ScratchFolder {
    pub path: PathBuf,
    /// Its thread, the thread's project and its title.
    pub owner: Option<(ThreadId, String, String)>,
    /// A run in its thread is working or queued.
    pub live: bool,
}

/// Threads with a run working or queued.
pub(crate) fn busy_threads(db: &Db) -> HashSet<ThreadId> {
    [RunStatus::Working, RunStatus::Queued]
        .into_iter()
        .flat_map(|status| {
            db.store
                .runs(RunFilter {
                    status: Some(status),
                    thread: None,
                })
                .unwrap_or_default()
        })
        .map(|r| r.thread)
        .collect()
}

pub(crate) fn scratch_name(thread: ThreadId) -> String {
    thread
        .to_string()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect()
}

pub(crate) fn is_scratch_name(name: &str) -> bool {
    name.len() == 12 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn remove(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log(format!("couldn't remove {}: {e}", dir.display()));
        }
        _ => {}
    }
}
