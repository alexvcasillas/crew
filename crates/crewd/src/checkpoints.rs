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
        // A read-only run that made the worktree has files that are gone with it, too.
        if let Err(e) = self.db().store.set_run_wrote(run, true) {
            log(format!("couldn't save that run {run} has files: {e}"));
        }
        // A restore can't be undone past a later run.
        let (undo, restored) = (
            checkpoint_ref(&wt.branch, "undo/"),
            checkpoint_ref(&wt.branch, "restored/"),
        );
        let taken = blocking(move || {
            dirs.iter().try_for_each(|(_, dir)| {
                worktree::drop_checkpoints(dir, &undo)?;
                worktree::drop_checkpoints(dir, &restored)?;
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
                all.kept
                    .extend(since.kept.iter().map(|k| format!("{}{k}", prefix(&repo))));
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
        let thread = stored.thread;
        let (project, work) = self.claim_work(thread, |name| format!("Stop {name} first."))?;
        let result = match &work {
            Work::Copy(wt) => {
                let wt = wt.clone();
                blocking(move || restore(&wt, &run.to_string())).await
            }
            _ => Err(NONE.to_string()),
        };
        self.after_change(thread, &project, &work);
        self.thread_overview_stale(thread);
        let files = match result? {
            1 => "1 file".to_string(),
            n => format!("{n} files"),
        };
        self.restore_note(
            thread,
            &format!("You restored the files to before {name}'s run. {files} went back."),
        )
    }

    pub(crate) async fn undo_restore(&self, thread: ThreadId) -> Reply {
        let (project, work) = self.claim_work(thread, |name| format!("Stop {name} first."))?;
        let result = match &work {
            Work::Copy(wt) => {
                let wt = wt.clone();
                blocking(move || undo(&wt)).await
            }
            _ => Err(NO_UNDO.to_string()),
        };
        self.after_change(thread, &project, &work);
        self.thread_overview_stale(thread);
        result?;
        self.restore_note(
            thread,
            "You undid the restore. The files are back as they were.",
        )
    }

    fn restore_note(&self, thread: ThreadId, body: &str) -> Reply {
        let mut db = self.db();
        self.add_message(&mut db, thread, Author::System, body, None)
            .map_err(|e| e.to_string())?;
        self.thread_changed_or_log(&mut db, thread);
        Ok(serde_json::Value::Null)
    }
}

const NO_UNDO: &str = "There's no restore to undo.";

/// Each restore saves where it left from, `undo/<n>`, and where it left
/// the files, `restored/<n>`; undo takes back the latest.
fn level(branch: &str, n: usize) -> (String, String) {
    (
        checkpoint_ref(branch, &format!("undo/{n}")),
        checkpoint_ref(branch, &format!("restored/{n}")),
    )
}

/// The highest undo level saved in any of the thread's repos.
fn levels(wt: &ThreadWorktree, dirs: &[(String, PathBuf)]) -> Result<usize, String> {
    let prefix = checkpoint_ref(&wt.branch, "undo/");
    let mut top = 0;
    for (_, dir) in dirs {
        for name in worktree::checkpoint_names(dir, &prefix).map_err(|e| e.to_string())? {
            if let Some(n) = name.strip_prefix(&prefix).and_then(|n| n.parse().ok()) {
                top = top.max(n);
            }
        }
    }
    Ok(top)
}

fn has(dir: &std::path::Path, name: &str) -> bool {
    worktree::checkpoint_names(dir, name).is_ok_and(|n| !n.is_empty())
}

/// How many files went back. A repo that fails puts every repo back.
fn restore(wt: &ThreadWorktree, run: &str) -> Result<usize, String> {
    let dirs = dirs(wt);
    let point = checkpoint_ref(&wt.branch, run);
    let mut files = 0;
    for (_, dir) in &dirs {
        files += worktree::since_checkpoint(dir, &point)
            .map_err(|_| NONE.to_string())?
            .files
            .len();
    }
    let (undo, restored) = level(&wt.branch, levels(wt, &dirs)? + 1);
    let one = |dir: &std::path::Path| -> worktree::Result<()> {
        worktree::checkpoint_keeping(dir, &undo, &point)?;
        worktree::restore_checkpoint(dir, &point)?;
        worktree::checkpoint(dir, &restored).map(drop)
    };
    for (i, (_, dir)) in dirs.iter().enumerate() {
        if let Err(e) = one(dir) {
            for (_, done) in &dirs[..=i] {
                if has(done, &undo) {
                    let _ = worktree::restore_checkpoint(done, &undo);
                }
                let _ = worktree::drop_checkpoints(done, &undo);
                let _ = worktree::drop_checkpoints(done, &restored);
            }
            return Err(e.to_string());
        }
    }
    Ok(files)
}

fn undo(wt: &ThreadWorktree) -> Result<(), String> {
    let dirs = dirs(wt);
    let n = levels(wt, &dirs)?;
    if n == 0 {
        return Err(NO_UNDO.into());
    }
    let (undo, restored) = level(&wt.branch, n);
    let dirs: Vec<_> = dirs.into_iter().filter(|(_, d)| has(d, &undo)).collect();
    for (_, dir) in &dirs {
        if !worktree::matches_checkpoint(dir, &restored).map_err(|e| e.to_string())? {
            return Err("Files changed since the restore, so Undo would lose them.".into());
        }
    }
    for (_, dir) in &dirs {
        worktree::restore_checkpoint(dir, &undo).map_err(|e| e.to_string())?;
        worktree::drop_checkpoints(dir, &undo).map_err(|e| e.to_string())?;
        worktree::drop_checkpoints(dir, &restored).map_err(|e| e.to_string())?;
    }
    Ok(())
}
