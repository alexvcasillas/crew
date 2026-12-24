//! Worktrees go in one step: the folder is renamed to `<home>/removing/<uuid>` and deleted from
//! there, so a stopped crewd never leaves half of one in place.

use std::collections::HashMap;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crew_core::ids::ThreadId;
use crew_core::store::{Cleanup, PrState, ThreadPr};
use crew_core::worktree::{self, At};

use crate::service::{Service, log};

/// `own` is the folder of Crew's worktrees. Only the worktree of `src` that Crew expects, with
/// `at` checked out, is moved; anything else stays for git to remove or refuse.
pub(crate) fn set_aside(own: &Path, src: &Path, dir: &Path, at: At) {
    let root = removing(own);
    if !dir.starts_with(own) || root.is_symlink() || !worktree::is_worktree_on(src, dir, at) {
        return;
    }
    let to = root.join(uuid::Uuid::new_v4().to_string());
    let moved = std::fs::create_dir_all(&root).and_then(|()| std::fs::rename(dir, &to));
    match moved {
        Ok(()) => delete(vec![to]),
        Err(e) => log(format!("couldn't move {} away: {e}", dir.display())),
    }
}

fn removing(own: &Path) -> PathBuf {
    own.parent().unwrap_or(own).join("removing")
}

/// What [`set_aside`] moved there.
fn moved_away(own: &Path) -> Vec<PathBuf> {
    let root = removing(own);
    if root.is_symlink() {
        return Vec::new();
    }
    let is_ours = |name: &str| uuid::Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name);
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(is_ours))
        .map(|e| e.path())
        .collect()
}

/// A read-only folder, such as one of Go's module cache, keeps its files from being deleted.
fn delete_all(dir: &Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(dir).or_else(|_| {
        make_writable(dir);
        std::fs::remove_dir_all(dir)
    })
}

fn make_writable(dir: &Path) {
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        // Not through a symlink.
        let Some(meta) = dir.symlink_metadata().ok().filter(|m| m.is_dir()) else {
            continue;
        };
        let mode = Permissions::from_mode(meta.permissions().mode() | 0o700);
        let _ = std::fs::set_permissions(&dir, mode);
        let inside = std::fs::read_dir(&dir).into_iter().flatten().flatten();
        dirs.extend(inside.map(|e| e.path()));
    }
}

/// In the background when there is a runtime.
fn delete(dirs: Vec<PathBuf>) {
    let delete = move || {
        for dir in dirs {
            if let Err(e) = delete_all(&dir) {
                log(format!("couldn't remove {}: {e}", dir.display()));
            }
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => drop(rt.spawn_blocking(delete)),
        Err(_) => delete(),
    }
}

impl Service {
    /// Deletes what a stopped crewd had moved away. Only at startup.
    pub(crate) fn sweep_removing(&self) {
        let left = moved_away(self.worktrees());
        if !left.is_empty() {
            delete(left);
        }
    }

    /// Finishes the cleanups a stopped crewd had begun. Their threads are claimed before this
    /// returns; the rest runs in the background.
    pub(crate) fn finish_removals(&self) {
        let prs = match self.db().store.thread_prs() {
            Ok(prs) => prs,
            Err(e) => return log(format!("couldn't list begun cleanups: {e}")),
        };
        let mut begun: HashMap<ThreadId, Vec<ThreadPr>> = HashMap::new();
        for pr in prs {
            if pr.state == PrState::Merged && pr.watch.removing.is_some() {
                begun.entry(pr.thread).or_default().push(pr);
            }
        }
        // Not the project's folder: a thread without a worktree only loses its branch.
        begun.retain(|thread, _| {
            let claimed = self.claim_for_change(*thread, |name| format!("Stop {name} first."));
            if let Err(e) = &claimed {
                log(format!("couldn't finish a cleanup of thread {thread}: {e}"));
            }
            claimed.is_ok()
        });
        if begun.is_empty() {
            return;
        }
        let svc = self.clone();
        tokio::spawn(async move {
            for (thread, prs) in begun {
                for pr in prs {
                    // The one before it may have changed the worktree.
                    let wt = svc.db().store.thread(thread).map(|t| t.worktree);
                    match wt
                        .map_err(|e| e.to_string())
                        .and_then(|wt| svc.work_of(thread, wt))
                    {
                        Ok((project, work)) => svc.clean_up_claimed(&pr, &project, &work).await,
                        Err(e) => log(format!(
                            "couldn't finish the cleanup of PR #{}: {e}",
                            pr.number
                        )),
                    }
                }
                svc.changes_may_differ(thread);
                svc.release_change(thread);
                svc.thread_overview_stale(thread);
            }
        });
    }

    /// Notes that the removal has begun, at `tip`; without one, that it is over.
    pub(crate) fn set_removing(&self, pr: &ThreadPr, tip: Option<String>) -> Result<(), String> {
        let db = self.db();
        let Some(mut saved) = saved_pr(&db.store, pr) else {
            return Err("This thread has no pull request.".into());
        };
        if saved.watch.removing == tip {
            return Ok(());
        }
        saved.watch.removing = tip;
        db.store.upsert_thread_pr(&saved).map_err(|e| e.to_string())
    }
}

pub(crate) fn saved_pr(store: &crew_core::store::Store, pr: &ThreadPr) -> Option<ThreadPr> {
    let saved = store.thread_prs_of(pr.thread).ok()?;
    saved
        .into_iter()
        .find(|s| s.repo == pr.repo && s.number == pr.number)
}

pub(crate) fn is_done(pr: &ThreadPr) -> bool {
    matches!(pr.cleanup, Some(Cleanup::Done { .. }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "6f1c1b1e-3c5a-4b7e-9a39-0d6b3b0c7a11";

    fn git(dir: &Path, args: &[&str]) {
        let mut cmd = std::process::Command::new("git");
        cmd.args(["-c", "user.name=T", "-c", "user.email=t@example.com"]);
        assert!(cmd.current_dir(dir).args(args).status().unwrap().success());
    }

    #[test]
    fn only_crews_own_worktree_is_moved_away() {
        let tmp = tempfile::tempdir().unwrap();
        let (own, src) = (tmp.path().join("worktrees"), tmp.path().join("src"));
        std::fs::create_dir_all(&src).unwrap();
        git(&src, &["init", "-q", "-b", "main"]);
        git(&src, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let (free, foreign) = (own.join("p/free"), tmp.path().join("foreign"));
        for (dir, branch) in [(&free, "free"), (&foreign, "foreign")] {
            let dir = dir.to_str().unwrap();
            git(&src, &["worktree", "add", "-q", "-b", branch, dir]);
        }
        set_aside(&own, &src, &foreign, At::Branch("foreign"));
        set_aside(&own, &src, &free, At::Branch("other"));
        assert!(foreign.exists() && free.exists());

        let (root, elsewhere) = (removing(&own), tmp.path().join("elsewhere"));
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &root).unwrap();
        set_aside(&own, &src, &free, At::Branch("free"));
        assert!(free.exists());
        std::fs::remove_file(&root).unwrap();

        set_aside(&own, &src, &free, At::Branch("free"));
        assert!(!free.exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn only_what_crew_moved_away_is_swept() {
        let tmp = tempfile::tempdir().unwrap();
        let (own, root) = (tmp.path().join("worktrees"), tmp.path().join("removing"));
        std::fs::create_dir_all(root.join(ID)).unwrap();
        std::fs::create_dir(root.join("mine")).unwrap();
        assert_eq!(moved_away(&own), [root.join(ID)]);

        let elsewhere = tmp.path().join("elsewhere");
        std::fs::rename(&root, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &root).unwrap();
        assert!(moved_away(&own).is_empty());
    }

    #[test]
    fn a_read_only_folder_is_deleted_and_a_link_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, outside) = (tmp.path().join(ID), tmp.path().join("outside"));
        let read_only = Permissions::from_mode(0o555);
        for made in [dir.join("mod/sub"), outside.clone()] {
            std::fs::create_dir_all(&made).unwrap();
            std::fs::write(made.join("file"), "").unwrap();
            std::fs::set_permissions(&made, read_only.clone()).unwrap();
        }
        std::os::unix::fs::symlink(&outside, dir.join("mod/link")).unwrap();
        std::fs::set_permissions(dir.join("mod"), read_only).unwrap();
        delete(vec![dir.clone()]);
        assert!(!dir.exists());
        let mode = outside.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o555);
        assert!(outside.join("file").exists());
        make_writable(&outside);
    }
}
