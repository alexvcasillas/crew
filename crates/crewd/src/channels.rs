//! Archiving a channel with its threads, and bringing it back.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use crew_core::ids::{ChannelId, ThreadId};
use crew_core::store::{Author, ThreadWorktree};
use crew_core::worktree;
use crew_proto::ServerMsg;

use crate::folders::copied_in;
use crate::prs::is_copied;
use crate::service::{Reply, Service, blocking, log};

/// A stopped run ends within the runner's kill and reader grace; past this its worktree is kept.
const STOP_WAIT: Duration = Duration::from_secs(15);

enum Freed {
    Yes,
    Kept(String),
}

impl Service {
    pub(crate) async fn archive_channel(&self, channel: ChannelId, stop_runs: bool) -> Reply {
        let err = |e: crew_core::store::StoreError| e.to_string();
        let (name, threads) = {
            let state = self.state();
            let db = self.db();
            let stored = db.store.channel(channel).map_err(err)?;
            db.store.ensure_project_open(stored.project).map_err(err)?;
            if stored.archived_at.is_some() {
                return Err(format!("#{} is already archived.", stored.name));
            }
            if db.store.open_channel_count(stored.project).map_err(err)? <= 1 {
                return Err("A project needs at least one channel.".into());
            }
            let threads: Vec<ThreadId> = db
                .store
                .threads(channel)
                .map_err(err)?
                .into_iter()
                .map(|t| t.id)
                .collect();
            let ids: HashSet<ThreadId> = threads.iter().copied().collect();
            let live = state.live.values().filter(|(t, _)| ids.contains(t)).count()
                + state
                    .scheduler
                    .queued()
                    .iter()
                    .filter(|j| ids.contains(&j.thread))
                    .count();
            if live > 0 && !stop_runs {
                return Err(match live {
                    1 => "1 run is still working here.".to_string(),
                    n => format!("{n} runs are still working here."),
                });
            }
            (stored.name, threads)
        };
        for &thread in &threads {
            self.stop_thread(thread).map_err(err)?;
        }
        {
            let mut db = self.db();
            db.store.set_channel_archived(channel, true).map_err(err)?;
            let stored = db.store.channel(channel).map_err(err)?;
            self.publish_global(&mut db, ServerMsg::ChannelArchived { channel: stored });
        }
        for &thread in &threads {
            let open = self
                .db()
                .store
                .thread(thread)
                .map_err(err)?
                .archived_at
                .is_none();
            if open {
                self.archive_thread(thread, true)?;
            }
        }
        self.until_runs_end(&threads).await;
        for &thread in &threads {
            self.free_on_archive(thread, &name).await;
        }
        self.sweep_scratch();
        Ok(serde_json::Value::Null)
    }

    pub(crate) fn restore_channel(&self, channel: ChannelId) -> Reply {
        let err = |e: crew_core::store::StoreError| e.to_string();
        let mut db = self.db();
        let stored = db.store.channel(channel).map_err(err)?;
        db.store.ensure_project_open(stored.project).map_err(err)?;
        if stored.archived_at.is_none() {
            return Ok(serde_json::Value::Null);
        }
        db.store.set_channel_archived(channel, false).map_err(err)?;
        let stored = db.store.channel(channel).map_err(err)?;
        self.publish_global(&mut db, ServerMsg::ChannelRestored { channel: stored });
        Ok(serde_json::Value::Null)
    }

    async fn until_runs_end(&self, threads: &[ThreadId]) {
        let ids: HashSet<ThreadId> = threads.iter().copied().collect();
        let busy = || self.state().live.values().any(|(t, _)| ids.contains(t));
        let waited = tokio::time::timeout(STOP_WAIT, async {
            while busy() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        if waited.await.is_err() {
            log("a stopped run outlived the wait; its worktree is kept".to_string());
        }
    }

    /// Frees the thread's worktree unless that would lose uncommitted work. Never deletes a branch.
    async fn free_on_archive(&self, thread: ThreadId, channel: &str) {
        let Ok(Some(wt)) = self.claim_for_change(thread, |name| format!("{name} is working."))
        else {
            return;
        };
        let found = self.db().store.project_of_thread(thread);
        let Ok(project) = found else {
            return self.release_change(thread);
        };
        let own = self.worktrees().to_path_buf();
        let (root, copied, held) = (project.root.clone(), project.copy_files.clone(), wt.clone());
        let freed = blocking(move || Ok::<_, String>(free_worktree(&root, &own, &held, &copied)))
            .await
            .unwrap_or_else(Freed::Kept);
        self.changes_may_differ(thread);
        let body = match freed {
            Freed::Yes => {
                let mut db = self.db();
                if let Err(e) = db.store.set_thread_worktree(thread, None) {
                    log(format!(
                        "couldn't clear the worktree of thread {thread}: {e}"
                    ));
                }
                self.thread_changed_or_log(&mut db, thread);
                format!(
                    "Archived with #{channel}: worktree freed, branch {} kept.",
                    wt.branch
                )
            }
            Freed::Kept(why) => {
                format!("Archived with #{channel}: kept the worktree, it has {why}.")
            }
        };
        {
            let mut db = self.db();
            if let Err(e) = self.add_message(&mut db, thread, Author::System, &body, None) {
                log(format!("couldn't note the archive in thread {thread}: {e}"));
            }
        }
        self.release_change(thread);
        self.thread_overview_stale(thread);
    }
}

fn free_worktree(root: &Path, own: &Path, wt: &ThreadWorktree, copied: &[String]) -> Freed {
    if !wt.path.starts_with(own) {
        return Freed::Kept("a folder Crew didn't make".into());
    }
    let repos: Vec<String> = match wt.repos.is_empty() {
        true => vec![String::new()],
        false => wt.repos.iter().map(|r| r.repo.clone()).collect(),
    };
    let mut unsaved = 0;
    for repo in &repos {
        let dest = wt.path.join(repo);
        if !dest.exists() {
            continue;
        }
        if !root.join(repo).join(".git").exists() {
            return Freed::Kept(format!("a repo that is gone from {}", root.display()));
        }
        let ours = copied_in(copied, repo);
        match worktree::unsaved_files(&dest) {
            Ok(files) => unsaved += files.iter().filter(|f| !is_copied(&ours, f)).count(),
            Err(e) => return Freed::Kept(format!("files git couldn't read ({e})")),
        }
    }
    if !wt.repos.is_empty() {
        unsaved += outside_repos(&wt.path, &repos, copied);
    }
    match unsaved {
        0 => {}
        1 => return Freed::Kept("1 uncommitted file".into()),
        n => return Freed::Kept(format!("{n} uncommitted files")),
    }
    for repo in &repos {
        let (src, dest) = (root.join(repo), wt.path.join(repo));
        if let Err(e) = worktree::remove(&src, &dest, &wt.branch, false) {
            return Freed::Kept(format!("a worktree git couldn't remove ({e})"));
        }
    }
    if wt.path.exists()
        && let Err(e) = std::fs::remove_dir_all(&wt.path)
    {
        log(format!("couldn't remove {}: {e}", wt.path.display()));
    }
    Freed::Yes
}

/// Files in a folder of repos beside the repos and the copied files.
fn outside_repos(path: &Path, repos: &[String], copied: &[String]) -> usize {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !repos.contains(name) && name != ".DS_Store" && name != ".claude")
        .filter(|name| {
            !copied
                .iter()
                .any(|c| c.split('/').next() == Some(name.as_str()))
        })
        .count()
}
