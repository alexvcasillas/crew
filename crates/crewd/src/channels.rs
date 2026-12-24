//! Archiving a channel with its threads, and bringing it back.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use crew_core::ids::{ChannelId, ThreadId};
use crew_core::store::{ApprovalStatus, Author, ThreadWorktree};
use crew_core::worktree::{self, At};
use crew_proto::ServerMsg;

use crate::build_folders::for_repo;
use crate::folders::copied_in;
use crate::prs::is_copied;
use crate::removals::set_aside;
use crate::service::{Db, Reply, Service, blocking, log};

/// A stopped run ends within the runner's kill and reader grace; past this its worktree is kept.
const STOP_WAIT: Duration = Duration::from_secs(15);

enum Freed {
    Yes,
    Kept(String),
}

impl Service {
    pub(crate) async fn archive_channel(&self, channel: ChannelId, stop_runs: bool) -> Reply {
        let err = |e: crew_core::store::StoreError| e.to_string();
        // The run check and the write share one hold of both locks, and an archived channel
        // takes no new run, so nothing starts in between that `stop_runs` didn't agree to stop.
        let (name, all, archiving) = {
            let state = self.state();
            let mut db = self.db();
            let stored = db.store.channel(channel).map_err(err)?;
            db.store.ensure_project_open(stored.project).map_err(err)?;
            if stored.archived_at.is_some() {
                return Err(format!("#{} is already archived.", stored.name));
            }
            let threads = db.store.threads(channel).map_err(err)?;
            let ids: HashSet<ThreadId> = threads.iter().map(|t| t.id).collect();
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
            if !db.store.archive_channel_unless_last(channel).map_err(err)? {
                return Err("A project needs at least one channel.".into());
            }
            self.pause_channel_jobs(&mut db, channel)?;
            self.close_approvals(&mut db, &ids, &stored.name)?;
            let archived = db.store.channel(channel).map_err(err)?;
            self.publish_global(&mut db, ServerMsg::ChannelArchived { channel: archived });
            // Threads archived before are left as they were.
            let archiving: Vec<ThreadId> = threads
                .iter()
                .filter(|t| t.archived_at.is_none())
                .map(|t| t.id)
                .collect();
            (stored.name, ids.into_iter().collect::<Vec<_>>(), archiving)
        };
        if stop_runs {
            for &thread in &all {
                self.stop_thread(thread).map_err(err)?;
            }
        }
        for &thread in &archiving {
            self.archive_thread_with(thread, true, false)?;
        }
        self.until_runs_end(&all).await;
        for &thread in &archiving {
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
        drop(db);
        self.resume_channel_jobs(channel);
        Ok(serde_json::Value::Null)
    }

    /// Approving one later would start a run in an archived channel.
    fn close_approvals(
        &self,
        db: &mut Db,
        threads: &HashSet<ThreadId>,
        channel: &str,
    ) -> Result<(), String> {
        let err = |e: crew_core::store::StoreError| e.to_string();
        let pending = db.store.pending_approvals(None).map_err(err)?;
        let body = format!("Closed because #{channel} was archived.");
        for a in pending.iter().filter(|a| threads.contains(&a.thread)) {
            let approval = db
                .store
                .decide_approval(a.id, ApprovalStatus::Cancelled, None)
                .map_err(err)?;
            let thread = a.thread;
            self.publish(db, thread, ServerMsg::Approval { thread, approval });
            self.add_message(db, thread, Author::System, &body, Some(a.run))
                .map_err(err)?;
        }
        Ok(())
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
        let chosen = self.chosen_build_folders(project.id);
        let (root, copied, held) = (project.root.clone(), project.copy_files.clone(), wt.clone());
        let freed = blocking(move || {
            let left = Left {
                copied: &copied,
                build: chosen.as_deref(),
            };
            Ok::<_, String>(free_worktree(&root, &own, &held, &left))
        })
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

/// What Crew itself put in a worktree, so freeing it loses nothing of yours.
struct Left<'a> {
    copied: &'a [String],
    /// The project's build folders setting; unset means those found in the repo.
    build: Option<&'a [String]>,
}

/// Kept unless every file is committed on the worktree's branch: nothing uncommitted, ignored files
/// only where Crew put them, and HEAD at the branch's tip.
fn free_worktree(root: &Path, own: &Path, wt: &ThreadWorktree, left: &Left) -> Freed {
    if !wt.path.starts_with(own) {
        return Freed::Kept("a folder Crew didn't make".into());
    }
    let repos: Vec<String> = match wt.repos.is_empty() {
        true => vec![String::new()],
        false => wt.repos.iter().map(|r| r.repo.clone()).collect(),
    };
    let mut unsaved = 0;
    for repo in &repos {
        let (src, dest) = (root.join(repo), wt.path.join(repo));
        if !dest.exists() {
            continue;
        }
        if !src.join(".git").exists() {
            return Freed::Kept(format!("a repo that is gone from {}", root.display()));
        }
        let copied = copied_in(left.copied, repo);
        // Build output is only Crew's while git ignores it: a build folder set by hand may hold
        // tracked or untracked work of yours.
        let mut built = copied.clone();
        built.extend(for_repo(&src, left.build, repo));
        built.push(".DS_Store".into());
        let found = (|| {
            let files = worktree::unsaved_files(&dest)?;
            let ignored = worktree::ignored_paths(&dest)?;
            let head = worktree::head_sha(&dest)?;
            let tip = worktree::branch_sha(&src, &wt.branch)?;
            Ok::<_, worktree::WorktreeError>((files, ignored, head, tip))
        })();
        let (files, ignored, head, tip) = match found {
            Ok(found) => found,
            Err(e) => return Freed::Kept(format!("files git couldn't read ({e})")),
        };
        if tip.as_deref() != Some(head.as_str()) {
            return Freed::Kept(format!("commits that aren't on {}", wt.branch));
        }
        unsaved += files.iter().filter(|f| !is_copied(&copied, f)).count();
        unsaved += ignored
            .iter()
            .filter(|f| !is_copied(&built, f.trim_end_matches('/')))
            .count();
    }
    if !wt.repos.is_empty() {
        unsaved += outside_repos(&wt.path, &repos, left.copied);
    }
    match unsaved {
        0 => {}
        1 => return Freed::Kept("1 uncommitted file".into()),
        n => return Freed::Kept(format!("{n} uncommitted files")),
    }
    for repo in &repos {
        let (src, dest) = (root.join(repo), wt.path.join(repo));
        set_aside(own, &src, &dest, At::Branch(&wt.branch));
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
