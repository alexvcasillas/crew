//! Pull requests of threads: crewd asks GitHub's `gh` which pull request
//! a thread's branch has, keeps what it learns in the store and tells
//! clients when it changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crew_core::ids::ThreadId;
use crew_core::project_kind::WorkMode;
use crew_core::store::{PrState, ThreadPr};
use crew_core::worktree;
use crew_proto::{GhStatus, ServerMsg};
use serde::Deserialize;
use tokio::task::JoinHandle;

use crate::service::{Service, blocking, log, now_ms};

/// How long one `gh` call may take, unless set otherwise.
const GH_TIMEOUT: Duration = Duration::from_secs(20);
/// How often an open pull request is looked at again.
const OPEN_EVERY_MS: i64 = 120_000;
/// How often a pushed branch without a pull request is looked at again,
/// and a merged or closed one whose branch moved since.
const QUIET_EVERY_MS: i64 = 300_000;
/// How often crewd sees what is due.
const TICK: Duration = Duration::from_secs(30);

/// Why a `gh` call gave nothing.
#[derive(Debug)]
pub(crate) enum GhError {
    /// `gh` isn't installed.
    Missing,
    TimedOut,
    /// It ran and failed: what it said.
    Failed(String),
}

impl std::fmt::Display for GhError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GhError::Missing => f.write_str("GitHub's gh isn't installed."),
            GhError::TimedOut => f.write_str("GitHub's gh took too long."),
            GhError::Failed(said) => f.write_str(said),
        }
    }
}

/// One pull request as `gh` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GhPr {
    pub number: u64,
    pub url: String,
    pub state: PrState,
    pub base: String,
    pub title: String,
    pub head_sha: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    number: u64,
    url: String,
    state: String,
    base_ref_name: String,
    title: String,
    head_ref_oid: String,
}

/// The newest of the pull requests `gh pr list --json` printed.
fn newest(json: &[u8]) -> Result<Option<GhPr>, GhError> {
    let listed: Vec<Listed> =
        serde_json::from_slice(json).map_err(|e| GhError::Failed(e.to_string()))?;
    Ok(listed.into_iter().max_by_key(|l| l.number).map(|l| GhPr {
        number: l.number,
        url: l.url,
        state: match l.state.as_str() {
            "OPEN" => PrState::Open,
            "MERGED" => PrState::Merged,
            _ => PrState::Closed,
        },
        base: l.base_ref_name,
        title: l.title,
        head_sha: l.head_ref_oid,
    }))
}

/// GitHub's CLI.
pub(crate) struct Gh {
    bin: PathBuf,
    timeout: Duration,
}

impl Gh {
    pub(crate) fn new(bin: Option<PathBuf>, timeout: Option<Duration>) -> Gh {
        Gh {
            bin: bin.unwrap_or_else(|| PathBuf::from("gh")),
            timeout: timeout.unwrap_or(GH_TIMEOUT),
        }
    }

    /// Runs `gh` in `dir` and gives its output if it succeeded.
    async fn run(&self, dir: Option<&Path>, args: &[&str]) -> Result<Vec<u8>, GhError> {
        let mut cmd = tokio::process::Command::new(&self.bin);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        if let Some(dir) = dir {
            cmd.current_dir(dir);
        }
        let out = match tokio::time::timeout(self.timeout, cmd.output()).await {
            Err(_) => return Err(GhError::TimedOut),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => return Err(GhError::Missing),
            Ok(Err(e)) => return Err(GhError::Failed(e.to_string())),
            Ok(Ok(out)) => out,
        };
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(GhError::Failed(said));
        }
        Ok(out.stdout)
    }

    /// Whether `gh` is there and signed in.
    pub(crate) async fn status(&self) -> GhStatus {
        match self.run(None, &["auth", "status"]).await {
            Ok(_) => GhStatus::Ready,
            Err(GhError::Missing) => GhStatus::Missing,
            Err(GhError::Failed(_)) => GhStatus::SignedOut,
            Err(GhError::TimedOut) => GhStatus::Unknown,
        }
    }

    /// The newest pull request from `branch` in the repo at `repo`.
    pub(crate) async fn find(&self, repo: &Path, branch: &str) -> Result<Option<GhPr>, GhError> {
        let out = self
            .run(
                Some(repo),
                &[
                    "pr",
                    "list",
                    "--head",
                    branch,
                    "--state",
                    "all",
                    "--json",
                    "number,url,state,baseRefName,title,headRefOid",
                ],
            )
            .await?;
        newest(&out)
    }
}

/// What crewd keeps about `gh` while it runs.
pub(crate) struct Prs {
    gh: OnceLock<Gh>,
    status: Mutex<GhStatus>,
    /// Held for the length of a round, so there is never a second one.
    round: tokio::sync::Mutex<()>,
    /// When each pushed branch without a pull request was last asked
    /// about, in Unix ms.
    asked: Mutex<HashMap<(ThreadId, String), i64>>,
}

impl Default for Prs {
    fn default() -> Self {
        Prs {
            gh: OnceLock::new(),
            status: Mutex::new(GhStatus::Unknown),
            round: tokio::sync::Mutex::new(()),
            asked: Mutex::new(HashMap::new()),
        }
    }
}

/// One repo of a thread that may have a pull request.
struct Target {
    thread: ThreadId,
    /// Empty when the thread's worktree is the repo.
    repo: String,
    branch: String,
    /// The project's own checkout of the repo.
    src: PathBuf,
    known: Option<ThreadPr>,
    has_upstream: bool,
    /// The branch no longer points at the known pull request's head.
    head_moved: bool,
}

/// Whether a thread's repo is due a look at `now`. `asked` is when a
/// branch without a known pull request was last asked about.
pub(crate) fn due(
    known: Option<&ThreadPr>,
    asked: Option<i64>,
    has_upstream: bool,
    head_moved: bool,
    now: i64,
) -> bool {
    match known {
        Some(pr) if pr.state == PrState::Open => now - pr.checked_at >= OPEN_EVERY_MS,
        Some(pr) => head_moved && now - pr.checked_at >= QUIET_EVERY_MS,
        None => has_upstream && asked.is_none_or(|at| now - at >= QUIET_EVERY_MS),
    }
}

/// `found` as the thread's pull request, carrying over what crewd knew
/// when it is the same one.
fn merged_with(
    thread: ThreadId,
    repo: &str,
    branch: &str,
    known: Option<&ThreadPr>,
    found: GhPr,
    now: i64,
) -> ThreadPr {
    let same = known.filter(|k| k.number == found.number);
    ThreadPr {
        thread,
        repo: repo.to_string(),
        branch: branch.to_string(),
        number: found.number,
        url: found.url,
        seen_open: found.state == PrState::Open || same.is_some_and(|k| k.seen_open),
        state: found.state,
        base: found.base,
        title: found.title,
        head_sha: found.head_sha,
        cleanup: same.and_then(|k| k.cleanup.clone()),
        checked_at: now,
    }
}

/// Whether a client would show `a` and `b` differently.
fn shows_the_same(a: &ThreadPr, b: &ThreadPr) -> bool {
    let mut b = b.clone();
    b.checked_at = a.checked_at;
    *a == b
}

impl Service {
    fn prs(&self) -> &Prs {
        self.pr_state()
    }

    /// Which `gh` to run and how long a call may take. Before the first
    /// look, or the defaults stand.
    pub fn set_gh(&self, bin: Option<PathBuf>, timeout: Option<Duration>) {
        let _ = self.prs().gh.set(Gh::new(bin, timeout));
    }

    pub(crate) fn gh(&self) -> &Gh {
        self.prs().gh.get_or_init(|| Gh::new(None, None))
    }

    /// Whether `gh` could be used when crewd last looked.
    pub(crate) fn gh_status(&self) -> GhStatus {
        *self
            .prs()
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Looks at `gh` again and tells clients if that changed.
    async fn refresh_gh_status(&self) -> GhStatus {
        let status = self.gh().status().await;
        let changed = {
            let mut known = self
                .prs()
                .status
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *known, status) != status
        };
        if changed {
            let mut db = self.db();
            self.publish_global(&mut db, ServerMsg::GhStatusChanged { status });
        }
        status
    }

    /// Looks at what is due every [`TICK`].
    pub fn watch_prs(&self) -> JoinHandle<()> {
        let svc = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            loop {
                tick.tick().await;
                svc.check_prs(false).await;
            }
        })
    }

    /// One round over every thread that may have a pull request: asks
    /// `gh`, saves what changed and tells clients. `all` looks at each
    /// whatever the spacing, and at `gh` itself again. There is never a
    /// second round at once: an `all` that meets one waits for it.
    pub(crate) async fn check_prs(&self, all: bool) {
        let Ok(_round) = self.prs().round.try_lock() else {
            if all {
                drop(self.prs().round.lock().await);
            }
            return;
        };
        let status = if all || self.gh_status() == GhStatus::Unknown {
            self.refresh_gh_status().await
        } else {
            self.gh_status()
        };
        if status != GhStatus::Ready {
            return;
        }
        let svc = self.clone();
        let targets = match blocking(move || svc.pr_targets()).await {
            Ok(targets) => targets,
            Err(e) => {
                log(format!("couldn't list threads for pull requests: {e}"));
                return;
            }
        };
        let now = now_ms();
        for target in targets {
            let key = (target.thread, target.repo.clone());
            let asked = self.asked().get(&key).copied();
            let wanted = if all {
                target.known.is_some() || target.has_upstream
            } else {
                due(
                    target.known.as_ref(),
                    asked,
                    target.has_upstream,
                    target.head_moved,
                    now,
                )
            };
            if !wanted {
                continue;
            }
            self.asked().insert(key.clone(), now);
            let found = match self.gh().find(&target.src, &target.branch).await {
                Ok(Some(found)) => found,
                Ok(None) => continue,
                Err(e) => {
                    log(format!("couldn't ask gh about {}: {e}", target.branch));
                    continue;
                }
            };
            self.asked().remove(&key);
            let pr = merged_with(
                target.thread,
                &target.repo,
                &target.branch,
                target.known.as_ref(),
                found,
                now,
            );
            self.save_pr(&pr, target.known.as_ref());
        }
    }

    fn asked(&self) -> std::sync::MutexGuard<'_, HashMap<(ThreadId, String), i64>> {
        self.prs()
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Saves `pr`, and tells clients unless it shows as `known` did.
    pub(crate) fn save_pr(&self, pr: &ThreadPr, known: Option<&ThreadPr>) {
        let mut db = self.db();
        if let Err(e) = db.store.upsert_thread_pr(pr) {
            log(format!("couldn't save pull request #{}: {e}", pr.number));
            return;
        }
        if !known.is_some_and(|k| shows_the_same(k, pr)) {
            self.publish_global(
                &mut db,
                ServerMsg::ThreadPrChanged {
                    pr: Box::new(pr.clone()),
                },
            );
        }
    }

    /// Every repo of a thread that may have a pull request: those of
    /// threads with a worktree, and those whose known pull request is
    /// still open, or merged and not cleaned up, with the worktree gone.
    fn pr_targets(&self) -> Result<Vec<Target>, String> {
        let (projects, threads, mut known) = {
            let db = self.db();
            let projects = db.store.all_projects().map_err(|e| e.to_string())?;
            let mut threads = Vec::new();
            for p in &projects {
                if p.work_mode == WorkMode::InPlace {
                    continue;
                }
                for t in db.store.project_threads(p.id).map_err(|e| e.to_string())? {
                    threads.push((p.root.clone(), t));
                }
            }
            let known: HashMap<(ThreadId, String), ThreadPr> = db
                .store
                .thread_prs()
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|pr| ((pr.thread, pr.repo.clone()), pr))
                .collect();
            (projects, threads, known)
        };
        drop(projects);
        let mut targets = Vec::new();
        for (root, thread) in threads {
            let repos: Vec<String> = match &thread.worktree {
                Some(wt) if wt.repos.is_empty() => vec![String::new()],
                Some(wt) => wt.repos.iter().map(|r| r.repo.clone()).collect(),
                None => Vec::new(),
            };
            let mut of_thread: Vec<(String, String)> = repos
                .into_iter()
                .filter_map(|repo| Some((repo, thread.worktree.as_ref()?.branch.clone())))
                .collect();
            // Pull requests still to follow, with the worktree gone.
            let left: Vec<(String, String)> = known
                .values()
                .filter(|pr| pr.thread == thread.id)
                .filter(|pr| !of_thread.iter().any(|(repo, _)| *repo == pr.repo))
                .filter(|pr| match pr.state {
                    PrState::Open => true,
                    PrState::Merged => {
                        !matches!(pr.cleanup, Some(crew_core::store::Cleanup::Done { .. }))
                    }
                    PrState::Closed => false,
                })
                .map(|pr| (pr.repo.clone(), pr.branch.clone()))
                .collect();
            of_thread.extend(left);
            for (repo, branch) in of_thread {
                let src = if repo.is_empty() {
                    root.clone()
                } else {
                    root.join(&repo)
                };
                if !src.join(".git").exists() {
                    continue;
                }
                let known = known.remove(&(thread.id, repo.clone()));
                let sha = worktree::branch_sha(&src, &branch).ok().flatten();
                let head_moved = known
                    .as_ref()
                    .is_some_and(|pr| sha.as_deref().is_some_and(|sha| sha != pr.head_sha));
                targets.push(Target {
                    thread: thread.id,
                    has_upstream: sha.is_some() && worktree::has_upstream(&src, &branch),
                    repo,
                    branch,
                    src,
                    known,
                    head_moved,
                });
            }
        }
        Ok(targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(state: PrState, checked_at: i64) -> ThreadPr {
        ThreadPr {
            thread: ThreadId::new(),
            repo: String::new(),
            branch: "crew/t".into(),
            number: 7,
            url: String::new(),
            state,
            base: "main".into(),
            title: String::new(),
            head_sha: "abc".into(),
            seen_open: true,
            cleanup: None,
            checked_at,
        }
    }

    #[test]
    fn due_follows_the_spacing() {
        let open = pr(PrState::Open, 0);
        assert!(!due(Some(&open), None, true, false, 119_999));
        assert!(due(Some(&open), None, true, false, 120_000));
        // A pushed branch without a pull request.
        assert!(due(None, None, true, false, 0), "never asked");
        assert!(!due(None, Some(0), true, false, 299_999));
        assert!(due(None, Some(0), true, false, 300_000));
        assert!(!due(None, None, false, false, 900_000), "not pushed");
        // Merged or closed: only once the branch moved.
        for state in [PrState::Merged, PrState::Closed] {
            let done = pr(state, 0);
            assert!(!due(Some(&done), None, true, false, 900_000));
            assert!(!due(Some(&done), None, true, true, 299_999));
            assert!(due(Some(&done), None, true, true, 300_000));
        }
    }

    #[test]
    fn the_newest_pull_request_wins() {
        let json = br#"[
            {"number":3,"url":"u3","state":"CLOSED","baseRefName":"main","title":"a","headRefOid":"x"},
            {"number":9,"url":"u9","state":"MERGED","baseRefName":"development","title":"b","headRefOid":"y"}
        ]"#;
        let found = newest(json).unwrap().unwrap();
        assert_eq!(found.number, 9);
        assert_eq!(found.state, PrState::Merged);
        assert_eq!(found.base, "development");
        assert_eq!(found.head_sha, "y");
        assert_eq!(newest(b"[]").unwrap(), None);
    }

    #[test]
    fn a_new_number_starts_over() {
        let mut known = pr(PrState::Merged, 0);
        known.cleanup = Some(crew_core::store::Cleanup::Skipped { reason: "x".into() });
        let found = |number, state| GhPr {
            number,
            url: String::new(),
            state,
            base: "main".into(),
            title: String::new(),
            head_sha: "abc".into(),
        };
        let same = merged_with(
            known.thread,
            "",
            "crew/t",
            Some(&known),
            found(7, PrState::Merged),
            5,
        );
        assert!(same.seen_open, "it was seen open before");
        assert_eq!(same.cleanup, known.cleanup);
        let next = merged_with(
            known.thread,
            "",
            "crew/t",
            Some(&known),
            found(8, PrState::Merged),
            5,
        );
        assert!(!next.seen_open);
        assert_eq!(next.cleanup, None);
    }
}
