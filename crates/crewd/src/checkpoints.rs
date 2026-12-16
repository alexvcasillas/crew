//! Restore points: the worktree saved just before each run, so a run can be undone.

use std::path::PathBuf;

use crew_core::ids::{RunId, ThreadId};
use crew_core::store::{Author, ThreadWorktree};
use crew_core::worktree::{self, SinceCheckpoint, checkpoint_ref};

use crate::folders::{Work, prefix};
use crate::service::{Reply, Service, blocking, json, log};

const NONE: &str = "This run has no restore point.";

/// `(repo, folder)` for each repo the worktree has.
fn dirs(wt: &ThreadWorktree) -> Vec<(String, PathBuf)> {
    if wt.repos.is_empty() {
        vec![(String::new(), wt.path.clone())]
    } else {
        wt.repos
            .iter()
            .map(|r| (r.repo.clone(), wt.path.join(&r.repo)))
            .collect()
    }
}

impl Service {
    pub(crate) async fn take_checkpoint(&self, run: RunId, wt: &ThreadWorktree) {
        let (dirs, name) = (dirs(wt), checkpoint_ref(&wt.branch, &run.to_string()));
        // A restore can't be undone past a later run.
        let undo = checkpoint_ref(&wt.branch, "undo");
        let taken = blocking(move || {
            dirs.iter().try_for_each(|(_, dir)| {
                worktree::drop_checkpoints(dir, &undo)?;
                worktree::checkpoint(dir, &name).map(drop)
            })
        })
        .await;
        if let Err(e) = taken {
            log(format!("couldn't save a restore point for run {run}: {e}"));
        }
    }

    pub(crate) async fn restore_preview(&self, run: RunId) -> Reply {
        let thread = self.db().store.run(run).map_err(|e| e.to_string())?.thread;
        let wt = self
            .db()
            .store
            .thread(thread)
            .map_err(|e| e.to_string())?
            .worktree
            .ok_or(NONE)?;
        let name = checkpoint_ref(&wt.branch, &run.to_string());
        let since = blocking(move || {
            let mut all = SinceCheckpoint::default();
            for (repo, dir) in dirs(&wt) {
                let since = worktree::since_checkpoint(&dir, &name)?;
                all.commits += since.commits;
                all.files.extend(since.files.into_iter().map(|mut f| {
                    f.path = format!("{}{}", prefix(&repo), f.path);
                    f
                }));
            }
            Ok::<_, worktree::WorktreeError>(all)
        })
        .await
        .map_err(|_| NONE.to_string())?;
        json(since)
    }

    pub(crate) async fn restore_run(&self, run: RunId) -> Reply {
        let stored = self.db().store.run(run).map_err(|e| e.to_string())?;
        let name = self.agent_name(stored.agent);
        let body = |files: usize| {
            let files = if files == 1 {
                "1 file".to_string()
            } else {
                format!("{files} files")
            };
            format!("You restored the files to before {name}'s run. {files} went back.")
        };
        self.restore_to(stored.thread, run.to_string(), true, body)
            .await
    }

    pub(crate) async fn undo_restore(&self, thread: ThreadId) -> Reply {
        self.restore_to(thread, "undo".into(), false, |_| {
            "You undid the restore. The files are back as they were.".to_string()
        })
        .await
        .map_err(|e| {
            if e == NONE {
                "There's no restore to undo.".into()
            } else {
                e
            }
        })
    }

    /// Restores the point `point` of the thread's worktree. With `undoable`,
    /// what's there now is saved first, so it can be put back.
    async fn restore_to(
        &self,
        thread: ThreadId,
        point: String,
        undoable: bool,
        note: impl FnOnce(usize) -> String,
    ) -> Reply {
        let (project, work) = self.claim_work(thread, |name| format!("Stop {name} first."))?;
        let result = match &work {
            Work::Copy(wt) => {
                let wt = wt.clone();
                blocking(move || {
                    let name = checkpoint_ref(&wt.branch, &point);
                    let undo = checkpoint_ref(&wt.branch, "undo");
                    let dirs = dirs(&wt);
                    let mut files = 0;
                    for (_, dir) in &dirs {
                        files += worktree::since_checkpoint(dir, &name)
                            .map_err(|_| NONE.to_string())?
                            .files
                            .len();
                    }
                    for (_, dir) in &dirs {
                        if undoable {
                            worktree::checkpoint(dir, &undo).map_err(|e| e.to_string())?;
                        }
                        worktree::restore_checkpoint(dir, &name).map_err(|e| e.to_string())?;
                        if !undoable {
                            worktree::drop_checkpoints(dir, &name).map_err(|e| e.to_string())?;
                        }
                    }
                    Ok::<_, String>(files)
                })
                .await
            }
            _ => Err(NONE.to_string()),
        };
        self.after_change(thread, &project, &work);
        self.thread_overview_stale(thread);
        let files = result?;
        let mut db = self.db();
        self.add_message(&mut db, thread, Author::System, &note(files), None)
            .map_err(|e| e.to_string())?;
        self.thread_changed_or_log(&mut db, thread);
        Ok(serde_json::Value::Null)
    }
}
