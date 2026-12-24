//! Worktrees go in one step: the folder is renamed to `<home>/removing/<uuid>` and deleted from
//! there, so a stopped crewd never leaves half of one in place.

use std::path::{Path, PathBuf};

use crew_core::store::{Cleanup, PrState, ThreadPr};

use crate::service::{Service, log};

/// `own` is the folder of Crew's worktrees. A folder that stays where it is, such as a locked
/// worktree, is left to git.
pub(crate) fn set_aside(own: &Path, dir: &Path) {
    if !dir.starts_with(own) || !dir.exists() || is_locked(dir) {
        return;
    }
    let root = removing(own);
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

fn is_locked(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(".git"))
        .ok()
        .and_then(|s| Some(dir.join(s.strip_prefix("gitdir:")?.trim()).join("locked")))
        .is_some_and(|lock| lock.exists())
}

/// In the background when there is a runtime.
fn delete(dirs: Vec<PathBuf>) {
    let delete = move || {
        for dir in dirs {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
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
        let Ok(read) = std::fs::read_dir(removing(self.worktrees())) else {
            return;
        };
        let left: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
        if !left.is_empty() {
            delete(left);
        }
    }

    /// Finishes the cleanups a stopped crewd had begun. Their threads are claimed before this
    /// returns; the rest runs in the background.
    pub(crate) fn finish_removals(&self) {
        let begun: Vec<ThreadPr> = match self.db().store.thread_prs() {
            Ok(prs) => prs,
            Err(e) => return log(format!("couldn't list begun cleanups: {e}")),
        }
        .into_iter()
        .filter(|pr| pr.state == PrState::Merged && pr.watch.removing.is_some())
        .collect();
        if begun.is_empty() {
            return;
        }
        let claim = |svc: &Service, pr: &ThreadPr| {
            svc.claim_work(pr.thread, |name| format!("Stop {name} first."))
        };
        let begun: Vec<_> = begun
            .into_iter()
            .map(|pr| (claim(self, &pr).ok(), pr))
            .collect();
        let svc = self.clone();
        tokio::spawn(async move {
            for (claimed, pr) in begun {
                // One before it may have held the same thread or folder.
                let claimed = match claimed {
                    Some(claimed) => Ok(claimed),
                    None => claim(&svc, &pr),
                };
                match claimed {
                    Ok((project, work)) => svc.clean_up_claimed(&pr, &project, &work).await,
                    Err(e) => log(format!(
                        "couldn't finish the cleanup of PR #{}: {e}",
                        pr.number
                    )),
                }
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

    #[test]
    fn a_folder_goes_whole_and_a_locked_or_foreign_one_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let own = tmp.path().join("worktrees");
        let make = |dir: &Path, git: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(".git"), git).unwrap();
        };
        let record = tmp.path().join("record");
        std::fs::create_dir_all(&record).unwrap();
        let gitdir = format!("gitdir: {}\n", record.display());
        let (free, foreign) = (own.join("p/free"), tmp.path().join("foreign"));
        make(&free, &gitdir);
        make(&foreign, &gitdir);
        set_aside(&own, &free);
        set_aside(&own, &foreign);
        assert!(!free.exists());
        assert!(foreign.exists());
        let left = std::fs::read_dir(tmp.path().join("removing")).unwrap();
        assert_eq!(left.count(), 0);

        std::fs::write(record.join("locked"), "").unwrap();
        make(&free, &gitdir);
        set_aside(&own, &free);
        assert!(free.join(".git").exists());
    }
}
