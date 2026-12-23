//! Threads started from an agent's reply: the files and the conversation as they were then.

use std::path::{Path, PathBuf};

use crew_core::ids::{MessageId, ThreadId};
use crew_core::project_kind::WorkMode;
use crew_core::store::{
    Author, OriginFiles, RepoWorktree, RunFilter, StoreError, StoredMessage, StoredProject,
    StoredThread, ThreadOrigin,
};
use crew_core::worktree::{self, WorktreeError, checkpoint_names, checkpoint_ref};
use crew_proto::SkillRef;

use crate::folders::copied_in;
use crate::service::{Db, Reply, Service, Start, blocking, json, log};

const PINS: &str = "refs/crew/starts/";

/// The ref that keeps a new thread's files until its first run makes the worktree.
fn pin_ref(thread: ThreadId) -> String {
    format!("{PINS}{thread}")
}

const CHANGING: &str = "The files are changing right now. Try again in a moment.";

struct Source {
    reply: StoredMessage,
    thread: StoredThread,
    project: StoredProject,
    /// Restore points of the runs since the reply, oldest first, up to one that should have files and may not.
    points: Vec<Point>,
    /// Restore points of the runs up to the reply that may have changed files.
    before: Vec<String>,
}

struct Point {
    name: String,
    /// It may have changed files, so without its restore point those from before it are gone.
    wrote: bool,
}

/// Where one repo's files from then are.
#[derive(PartialEq)]
enum Files {
    Point(String),
    Now,
    Gone,
}

#[derive(PartialEq)]
struct Repo {
    repo: String,
    dir: PathBuf,
    base: String,
    files: Files,
}

impl Source {
    fn read(db: &Db, message: MessageId) -> Result<Source, String> {
        let text = |e: StoreError| e.to_string();
        let store = &db.store;
        let reply = store.message(message).map_err(text)?;
        if !matches!(reply.author, Author::Agent(_)) {
            return Err("Only an agent's reply can start a thread.".into());
        }
        if store.thread_review(reply.thread).map_err(text)?.is_some() {
            return Err("A pull request review can't start another thread.".into());
        }
        let thread = store.thread(reply.thread).map_err(text)?;
        let project = store.project_of_thread(reply.thread).map_err(text)?;
        // A run from before this was saved counts as one that wrote: nobody knows.
        let read_only = store.read_only_runs(reply.thread).map_err(text)?;
        let branch = thread.worktree.as_ref().map_or("", |wt| &wt.branch);
        let mut runs = store
            .runs(RunFilter {
                status: None,
                thread: Some(reply.thread),
            })
            .map_err(text)?;
        runs.retain(|r| !r.compact && !r.session_id.is_empty());
        runs.sort_by_key(|r| r.started_at);
        let (mut points, mut before) = (Vec::new(), Vec::new());
        for run in runs {
            let point = Point {
                name: checkpoint_ref(branch, &run.id.to_string()),
                wrote: !read_only.contains(&run.id),
            };
            if Some(run.id) != reply.run && run.started_at >= reply.created_at {
                points.push(point);
            } else if point.wrote {
                before.push(point.name);
            }
        }
        Ok(Source {
            reply,
            thread,
            project,
            points,
            before,
        })
    }

    fn files_in(&self, dir: &Path) -> Files {
        let has = |name: &str| checkpoint_names(dir, name).is_ok_and(|n| !n.is_empty());
        // Restore points go with their worktree, so one from then means it's still the same.
        let same = self.before.is_empty() || self.before.iter().rev().any(|name| has(name));
        if !dir.is_dir() || !same {
            return Files::Gone;
        }
        for point in &self.points {
            if has(&point.name) {
                return Files::Point(point.name.clone());
            }
            if point.wrote {
                return Files::Gone;
            }
        }
        Files::Now
    }

    fn repos(&self) -> Vec<Repo> {
        let Some(wt) = &self.thread.worktree else {
            return Vec::new();
        };
        if wt.repos.is_empty() {
            return vec![Repo {
                repo: String::new(),
                files: self.files_in(&wt.path),
                dir: wt.path.clone(),
                base: wt.base.clone(),
            }];
        }
        wt.repos
            .iter()
            .map(|r| {
                let dir = wt.path.join(&r.repo);
                Repo {
                    repo: r.repo.clone(),
                    files: self.files_in(&dir),
                    dir,
                    base: r.base.clone(),
                }
            })
            .collect()
    }

    /// The files a new thread gets, keeping them at `pin` when there is one.
    fn files(
        &self,
        repos: &[Repo],
        pin: Option<&str>,
    ) -> Result<(OriginFiles, Vec<RepoWorktree>), WorktreeError> {
        let (mut changed, mut pins) = (0, Vec::new());
        for r in repos {
            let copied = copied_in(&self.project.copy_files, &r.repo);
            changed += match (&r.files, pin) {
                (Files::Gone, _) => continue,
                (Files::Point(name), None) => {
                    worktree::checkpoint_changes(&r.dir, name, &r.base, &copied)?
                }
                (Files::Now, None) => worktree::change_counts(&r.dir, &r.base, &copied)?.files,
                (files, Some(pin)) => {
                    match files {
                        Files::Point(name) => worktree::copy_checkpoint(&r.dir, name, pin)?,
                        _ => drop(worktree::checkpoint(&r.dir, pin)?),
                    }
                    worktree::checkpoint_changes(&r.dir, pin, &r.base, &copied)?
                }
            };
            pins.push(RepoWorktree {
                repo: r.repo.clone(),
                base: r.base.clone(),
            });
        }
        if pins.is_empty() && self.project.work_mode == WorkMode::InPlace {
            return Ok((OriginFiles::Shared, pins));
        }
        if pins.is_empty() {
            let started_with_files = self
                .thread
                .origin
                .as_ref()
                .is_some_and(|o| matches!(o.files, OriginFiles::Then { .. }));
            let lost = !self.before.is_empty()
                || self.points.iter().any(|p| p.wrote)
                || !repos.is_empty()
                || started_with_files;
            return Ok((OriginFiles::Main { lost }, pins));
        }
        // A repo taken out of the thread is only in the project still.
        let mut gone = self.project.kind.repos();
        gone.extend(repos.iter().map(|r| r.repo.clone()));
        gone.retain(|repo| !pins.iter().any(|p| p.repo == *repo));
        gone.sort();
        gone.dedup();
        Ok((OriginFiles::Then { changed, gone }, pins))
    }
}

/// A repo's worktree at its pinned files, or at `main` without any. Returns the base sha.
pub(crate) fn make_worktree(
    root: &Path,
    main: &str,
    dest: &Path,
    branch: &str,
    start: Option<(ThreadId, &RepoWorktree)>,
) -> Result<String, WorktreeError> {
    let Some((thread, pinned)) = start else {
        return worktree::create(root, main, dest, branch);
    };
    worktree::create_from_checkpoint(root, &pin_ref(thread), dest, branch)?;
    Ok(pinned.base.clone())
}

fn unpin(root: &Path, repos: &[String], thread: ThreadId) {
    for repo in repos {
        let dir = root.join(repo);
        if dir.is_dir()
            && let Err(e) = worktree::drop_checkpoints(&dir, &pin_ref(thread))
        {
            log(format!("couldn't drop the kept files of {thread}: {e}"));
        }
    }
}

/// The thread a pin or an attachments folder is named after, when it has a thread's name.
fn thread_named(name: &str) -> Option<ThreadId> {
    let id = ThreadId(name.parse().ok()?);
    (id.to_string() == name).then_some(id)
}

/// Clones of the earlier messages' files, in a folder per attachment so names can repeat.
fn earlier_dir(attachments: &Path) -> PathBuf {
    attachments.join("earlier")
}

/// `messages` with the files of other threads read from the clones in `dir`, where it has them.
fn from_clones(mut messages: Vec<StoredMessage>, own: ThreadId, dir: &Path) -> Vec<StoredMessage> {
    for m in messages.iter_mut().filter(|m| m.thread != own) {
        for file in &mut m.attachments {
            let clone = earlier_dir(dir).join(file.id.to_string()).join(&file.name);
            if clone.is_file() {
                file.path = clone;
            }
        }
    }
    messages
}

impl Service {
    /// What came before a thread started from a reply; nothing for any other thread.
    pub(crate) fn earlier_messages(
        &self,
        db: &Db,
        thread: ThreadId,
    ) -> Result<Vec<StoredMessage>, StoreError> {
        let messages = db.store.earlier_messages(thread)?;
        Ok(from_clones(messages, thread, &self.attachments_of(thread)))
    }

    fn messages_until(&self, db: &Db, reply: &StoredMessage) -> Result<Vec<StoredMessage>, String> {
        let messages = db
            .store
            .messages_until(reply.id)
            .map_err(|e| e.to_string())?;
        let dir = self.attachments_of(reply.thread);
        Ok(from_clones(messages, reply.thread, &dir))
    }

    pub(crate) fn earlier_of(&self, message: MessageId, thread: Option<ThreadId>) -> Reply {
        let db = self.db();
        match thread {
            Some(thread) => json(
                self.earlier_messages(&db, thread)
                    .map_err(|e| e.to_string())?,
            ),
            None => {
                let reply = db.store.message(message).map_err(|e| e.to_string())?;
                json(self.messages_until(&db, &reply)?)
            }
        }
    }

    pub(crate) async fn reply_files(&self, message: MessageId) -> Reply {
        let source = Source::read(&self.db(), message)?;
        let (files, _) = blocking(move || source.files(&source.repos(), None)).await?;
        json(files)
    }

    /// Keeps the files a new thread gets at `pin`. A run, restore or discard may start meanwhile, so
    /// it looks again after, and once more keeps what is there then.
    fn keep_files(
        &self,
        message: MessageId,
        pin: &str,
    ) -> Result<(OriginFiles, Vec<RepoWorktree>), String> {
        let mut failed = CHANGING.to_string();
        for _ in 0..2 {
            let source = Source::read(&self.db(), message)?;
            let repos = source.repos();
            match source.files(&repos, Some(pin)) {
                Ok(kept) if self.still_so(message, &repos, pin)? => return Ok(kept),
                Ok(_) => failed = CHANGING.to_string(),
                Err(e) => failed = format!("Couldn't keep the files from then: {e}"),
            }
            for r in repos.iter().filter(|r| r.dir.is_dir()) {
                worktree::drop_checkpoints(&r.dir, pin).map_err(|e| e.to_string())?;
            }
        }
        Err(failed)
    }

    fn still_so(&self, message: MessageId, repos: &[Repo], pin: &str) -> Result<bool, String> {
        let source = Source::read(&self.db(), message)?;
        if source.repos() != repos {
            return Ok(false);
        }
        let mut now = repos.iter().filter(|r| r.files == Files::Now).peekable();
        if now.peek().is_none() {
            return Ok(true);
        }
        // Held without a live run: a restore or a discard is at its files.
        let held = {
            let state = self.state();
            let thread = source.reply.thread;
            state.scheduler.is_active(thread) && !state.live.values().any(|(t, _)| *t == thread)
        };
        Ok(!held && now.all(|r| worktree::matches_checkpoint(&r.dir, pin).unwrap_or(false)))
    }

    /// Makes the thread and posts its first message, or does neither.
    pub(crate) async fn start_from_reply(
        &self,
        message: MessageId,
        title: String,
        body: String,
        skill: Option<SkillRef>,
        model_override: Option<String>,
        attachments: Vec<PathBuf>,
    ) -> Reply {
        let id = ThreadId::new();
        let dir = self.attachments_of(id);
        let (source, earlier) = {
            let db = self.db();
            let source = Source::read(&db, message)?;
            let earlier = self.messages_until(&db, &source.reply)?;
            (source, earlier)
        };
        let Author::Agent(agent) = source.reply.author else {
            return Err("Only an agent's reply can start a thread.".into());
        };
        let (root, repos) = (source.project.root.clone(), source.project.kind.repos());
        let channel = source.thread.channel;
        let folder = dir.clone();
        let svc = self.clone();
        let made = blocking(move || {
            let (files, pins) = svc.keep_files(message, &pin_ref(id))?;
            let earlier: Vec<_> = earlier.into_iter().flat_map(|m| m.attachments).collect();
            crate::attachments::clone_all(&earlier_dir(&folder), &earlier)?;
            let sent = match attachments.is_empty() {
                true => Vec::new(),
                false => crate::attachments::store(&folder, &attachments)?,
            };
            let origin = ThreadOrigin {
                message: source.reply.id,
                thread: source.reply.thread,
                agent,
                at: source.reply.created_at,
                files,
                pins,
            };
            Ok::<_, String>((origin, sent))
        })
        .await;
        let started = made.and_then(|(origin, sent)| {
            let start = Start {
                channel,
                title,
                origin,
            };
            self.post_in(
                id,
                Author::You,
                &body,
                skill,
                model_override,
                &sent,
                Some(start),
            )
        });
        if let Err(e) = started {
            // One that failed after the thread was saved keeps what it has.
            if self.db().store.thread(id).is_err() {
                let _ = blocking(move || {
                    unpin(&root, &repos, id);
                    crate::attachments::remove_all(&dir);
                    Ok::<_, String>(())
                })
                .await;
            }
            return Err(e);
        }
        json(id)
    }

    /// Once the worktree is saved, it holds the files.
    pub(crate) async fn drop_pins(&self, thread: ThreadId, root: PathBuf) {
        let origin = self.db().store.thread(thread).ok().and_then(|t| t.origin);
        let Some(mut origin) = origin.filter(|o| !o.pins.is_empty()) else {
            return;
        };
        let repos = origin.pins.drain(..).map(|p| p.repo).collect::<Vec<_>>();
        if let Err(e) = self.db().store.set_thread_origin(thread, &origin) {
            return log(format!("couldn't save how thread {thread} started: {e}"));
        }
        let _ = blocking(move || {
            unpin(&root, &repos, thread);
            Ok::<_, String>(())
        })
        .await;
    }

    /// Drops the kept files and attachments of threads that were never saved, left by a crash. Only
    /// at startup, before anyone can start a thread.
    pub(crate) fn sweep_starts(&self) {
        let found = {
            let store = &self.db().store;
            store.all_projects().and_then(|projects| {
                let threads = store.thread_ids()?;
                Ok((projects, threads))
            })
        };
        let (projects, threads) = match found {
            Ok(found) => found,
            Err(e) => return log(format!("couldn't sweep files kept for new threads: {e}")),
        };
        let lost = |name: &str| thread_named(name).is_some_and(|id| !threads.contains(&id));
        for project in projects {
            for repo in project.kind.repos() {
                let dir = project.root.join(repo);
                if !dir.is_dir() {
                    continue;
                }
                let pins = worktree::checkpoint_names(&dir, PINS).unwrap_or_default();
                for pin in pins
                    .iter()
                    .filter(|p| p.strip_prefix(PINS).is_some_and(lost))
                {
                    if let Err(e) = worktree::drop_checkpoints(&dir, pin) {
                        log(format!("couldn't drop {pin}: {e}"));
                    }
                }
            }
        }
        let Ok(folders) = std::fs::read_dir(self.attachments_root()) else {
            return;
        };
        for folder in folders.flatten() {
            if folder.file_name().to_str().is_some_and(lost) {
                crate::attachments::remove_all(&folder.path());
            }
        }
    }
}
