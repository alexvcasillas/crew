use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crew_core::ids::ThreadId;
use crew_core::project_kind::WorkMode;
use crew_core::store::{Author, Cleanup, PrState, PrWatch, Store, StoredProject, ThreadPr};
use crew_core::worktree;
use crew_proto::{
    CheckState, CleanUpAnswer, GhStatus, MergeMethod, Mergeable, PrAction, PrDetails, ReviewState,
    ReviewVerdict, ServerMsg,
};
use serde::Deserialize;
use tokio::task::JoinHandle;

use crate::folders::{Work, copied_in};
use crate::removals::{is_done, saved_pr};
use crate::service::{Reply, Service, blocking, json, log, now_ms};

const GH_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const OPEN_EVERY_MS: i64 = 120_000;
const QUIET_EVERY_MS: i64 = 300_000;
const TICK: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) enum GhError {
    Missing,
    TimedOut,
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
    /// From a fork: a branch of the same name that isn't this repo's.
    #[serde(default)]
    is_cross_repository: bool,
    #[serde(default)]
    created_at: Option<chrono::DateTime<chrono::Utc>>,
}

const CLOCK_SLACK_MS: i64 = 600_000;

/// Skips pull requests opened before `since` (Unix ms): a cleaned-up thread's branch name can come back.
fn newest(json: &[u8], since: i64) -> Result<Option<GhPr>, GhError> {
    let listed: Vec<Listed> =
        serde_json::from_slice(json).map_err(|e| GhError::Failed(e.to_string()))?;
    let own = listed.into_iter().filter(|l| {
        !l.is_cross_repository
            && l.created_at
                .is_none_or(|at| at.timestamp_millis() >= since - CLOCK_SLACK_MS)
    });
    Ok(own.max_by_key(|l| l.number).map(|l| GhPr {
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

    pub(crate) async fn run(&self, dir: Option<&Path>, args: &[&str]) -> Result<Vec<u8>, GhError> {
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

    pub(crate) async fn status(&self) -> GhStatus {
        match self.run(None, &["auth", "status"]).await {
            Ok(_) => GhStatus::Ready,
            Err(GhError::Missing) => GhStatus::Missing,
            Err(GhError::Failed(_)) => GhStatus::SignedOut,
            Err(GhError::TimedOut) => GhStatus::Unknown,
        }
    }

    /// `since` is Unix ms.
    pub(crate) async fn find(
        &self,
        repo: &Path,
        branch: &str,
        since: i64,
    ) -> Result<Option<GhPr>, GhError> {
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
                    "number,url,state,baseRefName,title,headRefOid,isCrossRepository,createdAt",
                ],
            )
            .await?;
        newest(&out, since)
    }

    pub(crate) async fn view(&self, repo: &Path, number: u64) -> Result<PrDetails, GhError> {
        let number = number.to_string();
        let args = [
            "pr",
            "view",
            number.as_str(),
            "--json",
            crate::pr_details::FIELDS,
        ];
        let out = self.run(Some(repo), &args).await?;
        crate::pr_details::parse(&out, now_ms()).map_err(GhError::Failed)
    }

    pub(crate) async fn repo_name(&self, repo: &Path) -> Result<String, GhError> {
        let args = [
            "repo",
            "view",
            "--json",
            "nameWithOwner",
            "-q",
            ".nameWithOwner",
        ];
        let out = self.run(Some(repo), &args).await?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// Titles of the repo's last `n` merged pull requests, newest first.
    pub(crate) async fn merged_titles(
        &self,
        repo: &Path,
        n: usize,
    ) -> Result<Vec<String>, GhError> {
        #[derive(Deserialize)]
        struct Pr {
            title: String,
        }
        let n = n.to_string();
        let args = [
            "pr", "list", "--state", "merged", "--limit", &n, "--json", "title",
        ];
        let out = self.run(Some(repo), &args).await?;
        let prs: Vec<Pr> =
            serde_json::from_slice(&out).map_err(|e| GhError::Failed(e.to_string()))?;
        Ok(prs.into_iter().map(|pr| pr.title).collect())
    }

    pub(crate) async fn is_issue(&self, repo: &Path, number: u64) -> bool {
        let number = number.to_string();
        let args = ["issue", "view", number.as_str(), "--json", "number"];
        self.run(Some(repo), &args).await.is_ok()
    }

    /// Each var is passed with `-F`, so numbers stay numbers.
    pub(crate) async fn graphql(
        &self,
        repo: &Path,
        query: &str,
        vars: &[(&str, String)],
    ) -> Result<serde_json::Value, GhError> {
        let query = format!("query={query}");
        let vars: Vec<String> = vars.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut args = vec!["api", "graphql", "-f", query.as_str()];
        for v in &vars {
            args.extend(["-F", v.as_str()]);
        }
        let out = self.run(Some(repo), &args).await?;
        let value: serde_json::Value =
            serde_json::from_slice(&out).map_err(|e| GhError::Failed(e.to_string()))?;
        if let Some(errors) = value.get("errors").and_then(|e| e.as_array())
            && let Some(first) = errors.first()
        {
            let said = first["message"].as_str().unwrap_or("GitHub refused it.");
            return Err(GhError::Failed(said.to_string()));
        }
        Ok(value)
    }

    /// Sent as a file so nested variables keep their shape.
    pub(crate) async fn graphql_body(
        &self,
        repo: &Path,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, GhError> {
        let file = std::env::temp_dir().join(format!("crew-gh-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&file, body.to_string()).map_err(|e| GhError::Failed(e.to_string()))?;
        let path = file.to_string_lossy().to_string();
        let out = self
            .run(Some(repo), &["api", "graphql", "--input", path.as_str()])
            .await;
        let _ = std::fs::remove_file(&file);
        let out = out?;
        let value: serde_json::Value =
            serde_json::from_slice(&out).map_err(|e| GhError::Failed(e.to_string()))?;
        if let Some(errors) = value.get("errors").and_then(|e| e.as_array())
            && let Some(first) = errors.first()
        {
            let said = first["message"].as_str().unwrap_or("GitHub refused it.");
            return Err(GhError::Failed(said.to_string()));
        }
        Ok(value)
    }

    pub(crate) async fn viewer(&self) -> Result<String, GhError> {
        let out = self.run(None, &["api", "user", "--jq", ".login"]).await?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    pub(crate) async fn act(&self, repo: &Path, args: &[&str]) -> Result<(), GhError> {
        self.run(Some(repo), args).await.map(drop)
    }

    pub(crate) async fn create(
        &self,
        repo: &Path,
        branch: &str,
        title: &str,
        base: &str,
        body: &str,
    ) -> Result<(), GhError> {
        self.run(
            Some(repo),
            &[
                "pr", "create", "--head", branch, "--base", base, "--title", title, "--body", body,
            ],
        )
        .await
        .map(drop)
    }
}

pub(crate) fn pr_body(subjects: &[String]) -> String {
    subjects
        .iter()
        .map(|s| format!("- {s}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `outside` counts what a thread's folder holds beside its repos.
pub(crate) fn blocked_reason(
    unsaved: usize,
    extra_commits: bool,
    outside: usize,
) -> Option<String> {
    let files = match unsaved {
        0 => None,
        1 => Some("1 uncommitted file".to_string()),
        n => Some(format!("{n} uncommitted files")),
    };
    let commits = extra_commits.then(|| "commits the PR doesn't have".to_string());
    let outside = match outside {
        0 => None,
        1 => Some("1 file outside the repos".to_string()),
        n => Some(format!("{n} files outside the repos")),
    };
    let parts: Vec<String> = [files, commits, outside].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" and "))
}

/// Files in the folder beside `repo`, its last repo, and the project's copied files.
fn outside_repos(path: &Path, repo: &str, copied: &[String]) -> usize {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name != repo && name != ".DS_Store" && name != ".claude")
        .filter(|name| {
            !copied
                .iter()
                .any(|c| c.split('/').next() == Some(name.as_str()))
        })
        .count()
}

/// [`worktree::unsaved_files`]; without a `.git`, git would answer for another repo, so it is
/// every file.
fn files_at_risk(dir: &Path) -> Result<Vec<String>, worktree::WorktreeError> {
    if dir.join(".git").exists() {
        return worktree::unsaved_files(dir);
    }
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(at) = dirs.pop() {
        for entry in std::fs::read_dir(&at)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                dirs.push(path);
            } else if entry.file_name() != ".DS_Store" {
                let path = path.strip_prefix(dir).unwrap_or(&path);
                files.push(path.to_string_lossy().into_owned());
            }
        }
    }
    Ok(files)
}

/// Looks at `origin` when the repo at `src` can't tell yet; not being able to tell counts as no.
fn pr_has(src: &Path, sha: &str, head: &str, number: u64) -> bool {
    let has = || matches!(worktree::is_ancestor(src, sha, head), Ok(true));
    if has() {
        return true;
    }
    if let Err(e) = worktree::fetch(src) {
        log(format!("couldn't fetch in {}: {e}", src.display()));
    }
    if has() {
        return true;
    }
    // GitHub may have deleted the merged branch; the pull request's own
    // ref still has its commits.
    worktree::fetch_pull_head(src, number).is_ok() && has()
}

pub(crate) struct Prs {
    gh: OnceLock<Gh>,
    status: Mutex<GhStatus>,
    /// Held for the length of a round, so there is never a second one.
    round: tokio::sync::Mutex<()>,
    /// The round under way looks at everything, for a client.
    full: AtomicBool,
    /// Unix ms.
    asked: Mutex<HashMap<(ThreadId, String), i64>>,
    viewer: OnceLock<String>,
    pub(crate) sending: Mutex<std::collections::HashSet<ThreadId>>,
}

impl Default for Prs {
    fn default() -> Self {
        Prs {
            gh: OnceLock::new(),
            status: Mutex::new(GhStatus::Unknown),
            round: tokio::sync::Mutex::new(()),
            full: AtomicBool::new(false),
            asked: Mutex::new(HashMap::new()),
            viewer: OnceLock::new(),
            sending: Mutex::default(),
        }
    }
}

struct Target {
    thread: ThreadId,
    /// Empty when the thread's worktree is the repo.
    repo: String,
    branch: String,
    src: PathBuf,
    known: Option<ThreadPr>,
    /// Unix ms.
    since: i64,
    has_upstream: bool,
    head_moved: bool,
}

/// `asked` is when a branch without a known pull request was last asked about.
pub(crate) fn due(
    known: Option<&ThreadPr>,
    asked: Option<i64>,
    has_upstream: bool,
    head_moved: bool,
    now: i64,
) -> bool {
    // An ask that got no answer counts too: gh failing is no reason to
    // run it every round.
    let last = |pr: &ThreadPr| pr.checked_at.max(asked.unwrap_or(0));
    match known {
        Some(pr) if pr.state == PrState::Open => now - last(pr) >= OPEN_EVERY_MS,
        Some(pr) => head_moved && now - last(pr) >= QUIET_EVERY_MS,
        None => has_upstream && asked.is_none_or(|at| now - at >= QUIET_EVERY_MS),
    }
}

/// `found` as the thread's pull request, carrying over what crewd knew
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
        // A new pull request starts its watch over, with the thread's Auto-fix choice.
        watch: same.map(|k| k.watch.clone()).unwrap_or_else(|| PrWatch {
            auto_fix: known.is_some_and(|k| k.watch.auto_fix),
            seeded: true,
            ..PrWatch::default()
        }),
    }
}

pub(crate) fn is_copied(copied: &[String], file: &str) -> bool {
    copied.iter().any(|c| {
        let c = c.trim_end_matches('/');
        file == c
            || file
                .strip_prefix(c)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// What was saved since `known` was read and wins over `pr`, an older copy: auto-fix being
/// flipped, a removal that began or ended, and how a cleanup went.
fn keep_newer(store: &Store, pr: &mut ThreadPr, known: Option<&ThreadPr>) {
    let Some(saved) = saved_pr(store, pr) else {
        return;
    };
    pr.watch.removing = saved.watch.removing;
    if known.is_none_or(|k| saved.cleanup != k.cleanup) {
        pr.cleanup = saved.cleanup;
    }
    if known.is_some_and(|k| saved.watch.auto_fix != k.watch.auto_fix) {
        pr.watch.auto_fix = saved.watch.auto_fix;
        pr.watch.woken = saved.watch.woken;
        pr.watch.gave_up = saved.watch.gave_up;
    }
}

/// Whether git stopped partway through deleting the worktree in place.
async fn is_half_removed(pr: &ThreadPr, work: &Work) -> bool {
    let Work::Copy(wt) = work else {
        return false;
    };
    let dir = wt.path.join(&pr.repo);
    blocking(move || {
        let missing = |f: &String| dir.join(f).symlink_metadata().is_err();
        let files = worktree::unsaved_files(&dir)?;
        Ok::<_, worktree::WorktreeError>(dir.join(".git").exists() && files.iter().any(missing))
    })
    .await
    .unwrap_or(false)
}

fn shows_the_same(a: &ThreadPr, b: &ThreadPr) -> bool {
    let mut b = b.clone();
    b.checked_at = a.checked_at;
    *a == b
}

impl Service {
    fn prs(&self) -> &Prs {
        self.pr_state()
    }

    pub fn set_gh(&self, bin: Option<PathBuf>, timeout: Option<Duration>) {
        let _ = self.prs().gh.set(Gh::new(bin, timeout));
    }

    pub(crate) fn gh(&self) -> &Gh {
        self.prs().gh.get_or_init(|| Gh::new(None, None))
    }

    pub(crate) fn gh_status(&self) -> GhStatus {
        *self
            .prs()
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) async fn refresh_gh_status(&self) -> GhStatus {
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

    /// One round at once: the timer's skips its turn; a client's waits, then runs its own
    /// unless the one it waited for was a client's too.
    pub(crate) async fn check_prs(&self, all: bool) {
        let prs = self.prs();
        let _round = match prs.round.try_lock() {
            Ok(round) => round,
            Err(_) if !all => return,
            Err(_) => {
                let full = prs.full.load(Ordering::SeqCst);
                let round = prs.round.lock().await;
                if full {
                    return;
                }
                round
            }
        };
        prs.full.store(all, Ordering::SeqCst);
        self.round(all).await;
        prs.full.store(false, Ordering::SeqCst);
    }

    async fn round(&self, all: bool) {
        // `gh` is only run for a client that asks, or once there is
        // something to ask it.
        let mut status = if all {
            self.refresh_gh_status().await
        } else {
            self.gh_status()
        };
        let svc = self.clone();
        let targets = match blocking(move || svc.pr_targets()).await {
            Ok(targets) => targets,
            Err(e) => {
                log(format!("couldn't list threads for pull requests: {e}"));
                return;
            }
        };
        let now = now_ms();
        let watched: HashSet<(ThreadId, String)> =
            targets.iter().map(|t| (t.thread, t.repo.clone())).collect();
        for target in targets {
            let key = (target.thread, target.repo.clone());
            let asked = self.asked().get(&key).copied();
            let wanted = if all {
                // A merged one only changes with its branch. A closed one
                // can be opened again, or followed by another.
                match &target.known {
                    Some(pr) if pr.state == PrState::Merged => target.head_moved,
                    Some(_) => true,
                    None => target.has_upstream,
                }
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
            if status == GhStatus::Unknown {
                status = self.refresh_gh_status().await;
            }
            if status != GhStatus::Ready {
                break;
            }
            self.asked().insert(key.clone(), now);
            let found = self
                .gh()
                .find(&target.src, &target.branch, target.since)
                .await;
            let found = match found {
                Ok(Some(found)) => found,
                Ok(None) => continue,
                // The next branch would wait as long for nothing.
                Err(e @ (GhError::TimedOut | GhError::Missing)) => {
                    log(format!("couldn't ask gh about {}: {e}", target.branch));
                    break;
                }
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
            if pr.state == PrState::Open {
                self.watch_pr(&target.src, pr).await;
            }
        }
        self.check_reviews(all).await;
        self.clean_up_merged(&watched).await;
    }

    pub(crate) async fn pr_details(&self, thread: ThreadId, repo: String) -> Reply {
        let (pr, src) = self.pr_for_gh(thread, &repo).await?;
        let mut details = self
            .gh()
            .view(&src, pr.number)
            .await
            .map_err(|e| e.to_string())?;
        details.viewer = self.gh_viewer().await;
        json(details)
    }

    pub(crate) async fn pr_threads(&self, thread: ThreadId, repo: String) -> Reply {
        let (pr, src) = self.pr_for_gh(thread, &repo).await?;
        let (owner, name) = crate::pr_threads::owner_name(&pr.url)
            .ok_or_else(|| format!("Can't tell which repo #{} is in.", pr.number))?;
        let mut threads = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut vars = vec![
                ("owner", owner.clone()),
                ("name", name.clone()),
                ("number", pr.number.to_string()),
            ];
            if let Some(after) = &after {
                vars.push(("after", after.clone()));
            }
            let page = self
                .gh()
                .graphql(&src, crate::pr_threads::THREADS, &vars)
                .await
                .map_err(|e| e.to_string())?;
            let (mut got, next) = crate::pr_threads::parse_page(&page);
            threads.append(&mut got);
            match next {
                Some(cursor) => after = Some(cursor),
                None => break,
            }
        }
        json(threads)
    }

    /// Empty when it can't tell.
    pub(crate) async fn gh_viewer(&self) -> String {
        if let Some(known) = self.pr_state().viewer.get() {
            return known.clone();
        }
        match self.gh().viewer().await {
            Ok(login) if !login.is_empty() => self.pr_state().viewer.get_or_init(|| login).clone(),
            _ => String::new(),
        }
    }

    pub(crate) async fn pr_for_gh(
        &self,
        thread: ThreadId,
        repo: &str,
    ) -> Result<(ThreadPr, PathBuf), String> {
        let (pr, root) = {
            let db = self.db();
            let own = db
                .store
                .thread_prs()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|pr| pr.thread == thread && pr.repo == repo);
            // Else the one the thread reviews.
            let reviewed = || -> Option<ThreadPr> {
                let r = db.store.thread_review(thread).ok()??;
                (r.repo == repo).then_some(ThreadPr {
                    thread,
                    repo: r.repo,
                    branch: r.head_ref,
                    number: r.number,
                    url: r.url,
                    state: r.state,
                    base: r.base,
                    title: r.title,
                    head_sha: r.head_sha,
                    seen_open: true,
                    cleanup: None,
                    checked_at: r.checked_at,
                    watch: PrWatch::default(),
                })
            };
            let pr = own
                .or_else(reviewed)
                .ok_or("This thread has no pull request.")?;
            let project = db
                .store
                .project_of_thread(thread)
                .map_err(|e| e.to_string())?;
            (pr, project.root)
        };
        if self.refresh_gh_status().await != GhStatus::Ready {
            return Err("GitHub's gh isn't ready.".into());
        }
        let src = match repo {
            "" => root,
            repo => root.join(repo),
        };
        Ok((pr, src))
    }

    pub(crate) async fn pr_act(&self, thread: ThreadId, repo: String, action: PrAction) -> Reply {
        let (pr, src) = self.pr_for_gh(thread, &repo).await?;
        // Someone else's pull request: its branch and its draft state
        // are theirs.
        let reviewed = matches!(self.db().store.thread_review(thread), Ok(Some(_)));
        if reviewed
            && matches!(
                action,
                PrAction::UpdateBranch { .. } | PrAction::Ready | PrAction::Draft
            )
        {
            return Err(format!("That's for the author of #{} to do.", pr.number));
        }
        let number = pr.number.to_string();
        let n = number.as_str();
        let mut calls: Vec<Vec<String>> = Vec::new();
        let call = |args: &[&str]| args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        match &action {
            PrAction::Merge { method, auto, head } => {
                let how = match method {
                    MergeMethod::Squash => "--squash",
                    MergeMethod::Merge => "--merge",
                    MergeMethod::Rebase => "--rebase",
                };
                let mut args = vec!["pr", "merge", n, how];
                if *auto {
                    args.push("--auto");
                }
                // Only what was looked at: not a push that came since.
                if !head.is_empty() {
                    args.extend(["--match-head-commit", head.as_str()]);
                }
                calls.push(call(&args));
            }
            PrAction::UpdateBranch { rebase } => {
                let mut args = vec!["pr", "update-branch", n];
                if *rebase {
                    args.push("--rebase");
                }
                calls.push(call(&args));
            }
            PrAction::Ready => calls.push(call(&["pr", "ready", n])),
            PrAction::Draft => calls.push(call(&["pr", "ready", n, "--undo"])),
            PrAction::Review { verdict, body } => {
                let body = body.trim();
                let how = match verdict {
                    ReviewVerdict::Approve => "--approve",
                    ReviewVerdict::RequestChanges => "--request-changes",
                    ReviewVerdict::Comment => "--comment",
                };
                if body.is_empty() && *verdict != ReviewVerdict::Approve {
                    return Err("Write what you have to say first.".into());
                }
                let mut args = vec!["pr", "review", n, how];
                if !body.is_empty() {
                    args.extend(["--body", body]);
                }
                calls.push(call(&args));
            }
            PrAction::Comment { body } => {
                let body = body.trim();
                if body.is_empty() {
                    return Err("Write what you have to say first.".into());
                }
                calls.push(call(&["pr", "comment", n, "--body", body]));
            }
            PrAction::RerunFailed => {
                let details = self
                    .gh()
                    .view(&src, pr.number)
                    .await
                    .map_err(|e| e.to_string())?;
                let runs = crate::pr_details::failed_runs(&details);
                if runs.is_empty() {
                    return Err("No failed check to run again.".into());
                }
                for id in &runs {
                    calls.push(call(&["run", "rerun", id.as_str(), "--failed"]));
                }
            }
        }
        for args in &calls {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            self.gh()
                .act(&src, &args)
                .await
                .map_err(|e| e.to_string())?;
        }
        self.note(thread, &action_note(&action, pr.number));
        if matches!(
            action,
            PrAction::Merge { .. } | PrAction::Ready | PrAction::Draft
        ) {
            let svc = self.clone();
            tokio::spawn(async move { svc.check_prs(true).await });
        }
        Ok(serde_json::Value::Null)
    }

    pub(crate) async fn open_pr(
        &self,
        thread: ThreadId,
        title: String,
        base: String,
        repos: Option<Vec<String>>,
        body: Option<String>,
    ) -> Reply {
        let (title, base) = (title.trim().to_string(), base.trim().to_string());
        let body = body.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
        if title.is_empty() {
            return Err("Write a title.".into());
        }
        if base.is_empty() {
            return Err("Pick a branch to merge into.".into());
        }
        let status = match self.gh_status() {
            GhStatus::Unknown => self.refresh_gh_status().await,
            status => status,
        };
        if status != GhStatus::Ready {
            return Err("GitHub's gh isn't ready.".into());
        }
        let (project, work) = self.claim_work(thread, |name| format!("Stop {name} first."))?;
        let result = self
            .open_pr_claimed(
                thread,
                &project,
                &work,
                (&title, body.as_deref()),
                &base,
                repos,
            )
            .await;
        self.after_change(thread, &project, &work);
        self.thread_overview_stale(thread);
        json(result?)
    }

    async fn open_pr_claimed(
        &self,
        thread: ThreadId,
        project: &StoredProject,
        work: &Work,
        (title, body): (&str, Option<&str>),
        base: &str,
        repos: Option<Vec<String>>,
    ) -> Result<Vec<ThreadPr>, String> {
        let Work::Copy(wt) = work else {
            return Err("This thread has no worktree.".into());
        };
        let known = self
            .db()
            .store
            .thread_prs_of(thread)
            .map_err(|e| e.to_string())?;
        let has_open = |repo: &str| {
            known
                .iter()
                .any(|pr| pr.repo == repo && pr.state == PrState::Open)
        };
        let all: Vec<(String, PathBuf, PathBuf, String)> = if wt.repos.is_empty() {
            vec![(
                String::new(),
                wt.path.clone(),
                project.root.clone(),
                wt.base.clone(),
            )]
        } else {
            wt.repos
                .iter()
                .map(|r| {
                    (
                        r.repo.clone(),
                        wt.path.join(&r.repo),
                        project.root.join(&r.repo),
                        r.base.clone(),
                    )
                })
                .collect()
        };
        if let Some(asked) = &repos
            && let Some(unknown) = asked.iter().find(|a| !all.iter().any(|(r, ..)| r == *a))
        {
            return Err(format!("{unknown} isn't a repo of this thread."));
        }
        let branch = wt.branch.clone();
        let mut opened = Vec::new();
        for (repo, dir, src, from) in all {
            let has_work = {
                let (dir, src, branch, from) =
                    (dir.clone(), src.clone(), branch.clone(), from.clone());
                blocking(move || {
                    Ok::<_, worktree::WorktreeError>(
                        !worktree::unsaved_files(&dir)?.is_empty()
                            || worktree::has_commits_beyond(&src, &branch, &from)?,
                    )
                })
                .await?
            };
            let wanted = match &repos {
                Some(asked) => asked.contains(&repo),
                None => has_work,
            };
            if !wanted || !has_work || has_open(&repo) {
                continue;
            }
            let named = Some(repo.clone()).filter(|r| !r.is_empty());
            self.commit_claimed(thread, project, work, named, title.to_string())
                .await?;
            let subjects = {
                let (dir, branch, onto) = (dir.clone(), branch.clone(), base.to_string());
                blocking(move || {
                    worktree::push_upstream(&dir, &branch)?;
                    worktree::commit_subjects(&dir, &worktree::fork_point(&dir, &onto, &from))
                })
                .await?
            };
            self.gh()
                .create(
                    &src,
                    &branch,
                    title,
                    base,
                    &body.map_or_else(|| pr_body(&subjects), str::to_string),
                )
                .await
                .map_err(|e| e.to_string())?;
            let found = self
                .gh()
                .find(&src, &branch, 0)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("The PR was opened, but gh doesn't list it yet.")?;
            let before = known.iter().find(|pr| pr.repo == repo);
            let pr = merged_with(thread, &repo, &branch, before, found, now_ms());
            self.save_pr(&pr, before);
            opened.push(pr);
        }
        if opened.is_empty() {
            let asked = |repo: &str| repos.as_ref().is_none_or(|r| r.iter().any(|a| a == repo));
            let open = known
                .iter()
                .any(|pr| pr.state == PrState::Open && asked(&pr.repo));
            return Err(match open {
                true => "This thread already has an open PR.".into(),
                false => "Nothing to open a PR for.".into(),
            });
        }
        Ok(opened)
    }

    /// `force` skips the checks for work that would be lost.
    /// Returns what blocked it, if anything did.
    pub(crate) async fn clean_up_repo(
        &self,
        pr: &ThreadPr,
        force: bool,
    ) -> Result<Option<String>, String> {
        let (project, work) = self.claim_work(pr.thread, |name| format!("Stop {name} first."))?;
        let result = self.clean_up_held(pr, &project, &work, force).await;
        self.after_change(pr.thread, &project, &work);
        self.thread_overview_stale(pr.thread);
        result
    }

    async fn clean_up_held(
        &self,
        pr: &ThreadPr,
        project: &StoredProject,
        work: &Work,
        force: bool,
    ) -> Result<Option<String>, String> {
        let result = self.remove_merged(pr, project, work, force).await;
        let over = match &result {
            Ok(None) => false,
            Ok(Some(_)) => true,
            Err(_) => !is_half_removed(pr, work).await,
        };
        if over && let Err(e) = self.set_removing(pr, None) {
            log(format!(
                "couldn't end the cleanup of PR #{}: {e}",
                pr.number
            ));
        }
        result
    }

    async fn remove_merged(
        &self,
        pr: &ThreadPr,
        project: &StoredProject,
        work: &Work,
        force: bool,
    ) -> Result<Option<String>, String> {
        let saved = saved_pr(&self.db().store, pr);
        // `pr` may be from before another cleanup of it.
        if saved.as_ref().is_some_and(is_done) {
            return Ok(None);
        }
        let begun = saved.and_then(|s| s.watch.removing);
        let src = match pr.repo.as_str() {
            "" => project.root.clone(),
            repo => project.root.join(repo),
        };
        // The thread's worktree of this repo, while it is still on the
        // pull request's branch.
        let held = match work {
            Work::Copy(wt) if wt.branch == pr.branch => {
                let has_repo = match wt.repos.is_empty() {
                    true => pr.repo.is_empty(),
                    false => wt.repos.iter().any(|r| r.repo == pr.repo),
                };
                has_repo.then_some(wt)
            }
            _ => None,
        };
        let (at, branch) = (src.clone(), pr.branch.clone());
        let tip = blocking(move || worktree::branch_sha(&at, &branch)).await;
        if !force {
            let agreed = begun.clone();
            let dir = held.map(|wt| wt.path.join(&pr.repo));
            let copied = copied_in(&project.copy_files, &pr.repo);
            // The last repo of a folder takes the folder with it.
            let folder = held
                .filter(|wt| wt.repos.iter().all(|r| r.repo == pr.repo) && !wt.repos.is_empty())
                .map(|wt| (wt.path.clone(), pr.repo.clone(), project.copy_files.clone()));
            let (src, branch, head, number) = (
                src.clone(),
                pr.branch.clone(),
                pr.head_sha.clone(),
                pr.number,
            );
            let reason = blocking(move || {
                let dir = dir.filter(|d| d.exists());
                let unsaved = match &dir {
                    Some(dir) => files_at_risk(dir)?
                        .into_iter()
                        .filter(|f| !is_copied(&copied, f))
                        // Once begun, a missing file is the removal's doing.
                        .filter(|f| agreed.is_none() || dir.join(f).symlink_metadata().is_ok())
                        .count(),
                    None => 0,
                };
                // The branch, and where the worktree stands if it left
                // the branch: commits made there go with it.
                let mut tips: Vec<String> =
                    worktree::branch_sha(&src, &branch)?.into_iter().collect();
                if let Some(at) = dir
                    .as_ref()
                    .filter(|d| d.join(".git").exists())
                    .and_then(|d| worktree::head_sha(d).ok())
                    && !tips.contains(&at)
                {
                    tips.push(at);
                }
                let extra = tips
                    .iter()
                    .filter(|sha| agreed.as_ref() != Some(*sha))
                    .any(|sha| *sha != head && !pr_has(&src, sha, &head, number));
                let outside = folder.map_or(0, |(path, repo, copied)| {
                    outside_repos(&path, &repo, &copied)
                });
                Ok::<_, worktree::WorktreeError>(blocked_reason(unsaved, extra, outside))
            })
            .await
            .map_err(|e| e.to_string())?;
            if reason.is_some() {
                return Ok(reason);
            }
        }
        if begun.is_none() {
            self.set_removing(pr, Some(tip.ok().flatten().unwrap_or_default()))?;
        }
        match held {
            Some(wt) if wt.repos.is_empty() => {
                self.discard_claimed(pr.thread, wt.clone(), true).await?;
            }
            Some(wt) => {
                let repos = Some(vec![pr.repo.clone()]);
                self.discard_repos(pr.thread, project, wt, repos, true)
                    .await?;
            }
            None => {}
        }
        let branch = pr.branch.clone();
        blocking(move || worktree::delete_branch_and_tracking(&src, &branch))
            .await
            .map_err(|e| e.to_string())?;
        // The note comes first: the app settles the thread when it
        // hears of the cleanup, and anything newer would unsettle it.
        let body = format!(
            "PR #{} merged into {} · worktree and branch removed",
            pr.number, pr.base
        );
        let mut done = pr.clone();
        let mut db = self.db();
        // Before the note, which has the app draw the thread again.
        self.drop_files_after_merge(&db, pr.thread, &pr.repo);
        keep_newer(&db.store, &mut done, Some(pr));
        done.cleanup = Some(Cleanup::Done { at: now_ms() });
        done.watch.removing = None;
        // Together, so a crash leaves both or neither.
        let note = db
            .store
            .in_transaction(|store| {
                let id = store.add_message(pr.thread, Author::System, &body, None)?;
                store.upsert_thread_pr(&done)?;
                Ok(id)
            })
            .map_err(|e| e.to_string())?;
        if let Err(e) = self.publish_message(&mut db, pr.thread, note) {
            log(format!(
                "couldn't tell thread {} of its cleanup: {e}",
                pr.thread
            ));
        }
        self.publish_global(&mut db, ServerMsg::ThreadPrChanged { pr: Box::new(done) });
        Ok(None)
    }

    pub(crate) async fn clean_up(&self, thread: ThreadId, force: bool) -> Reply {
        let merged: Vec<ThreadPr> = self
            .db()
            .store
            .thread_prs_of(thread)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|pr| pr.state == PrState::Merged)
            .filter(|pr| !matches!(pr.cleanup, Some(Cleanup::Done { .. })))
            .collect();
        if merged.is_empty() {
            return Err("This thread has no merged PR.".into());
        }
        let mut blocked = Vec::new();
        for pr in merged {
            let Some(reason) = self.clean_up_repo(&pr, force).await? else {
                continue;
            };
            let skipped = ThreadPr {
                cleanup: Some(Cleanup::Skipped {
                    reason: reason.clone(),
                }),
                ..pr.clone()
            };
            self.save_pr(&skipped, Some(&pr));
            blocked.push(match pr.repo.as_str() {
                "" => reason,
                repo => format!("{repo}: {reason}"),
            });
        }
        json(CleanUpAnswer {
            blocked: (!blocked.is_empty()).then(|| blocked.join("; ")),
        })
    }

    /// One whose thread is busy waits for the next round; one that would lose work
    /// is left for the user.
    async fn clean_up_merged(&self, watched: &HashSet<(ThreadId, String)>) {
        let waiting: Vec<ThreadPr> = {
            let db = self.db();
            // Not knowing the setting is not a yes.
            if !db.store.auto_cleanup().unwrap_or(false) {
                return;
            }
            match db.store.thread_prs() {
                Ok(prs) => prs,
                Err(e) => {
                    log(format!("couldn't list pull requests: {e}"));
                    return;
                }
            }
        };
        let waiting = waiting
            .into_iter()
            .filter(|pr| pr.state == PrState::Merged && pr.seen_open && pr.cleanup.is_none())
            .filter(|pr| watched.contains(&(pr.thread, pr.repo.clone())));
        for pr in waiting {
            let Ok((project, work)) =
                self.claim_work(pr.thread, |name| format!("Stop {name} first."))
            else {
                continue;
            };
            self.clean_up_claimed(&pr, &project, &work).await;
            self.after_change(pr.thread, &project, &work);
            self.thread_overview_stale(pr.thread);
        }
    }

    /// Saves why when the work was left. The caller holds the thread, and releases it.
    pub(crate) async fn clean_up_claimed(
        &self,
        pr: &ThreadPr,
        project: &StoredProject,
        work: &Work,
    ) {
        let result = self.clean_up_held(pr, project, work, false).await;
        let reason = match result {
            Ok(None) => return,
            Ok(Some(reason)) => reason,
            Err(e) => {
                log(format!("couldn't clean up PR #{}: {e}", pr.number));
                e
            }
        };
        let skipped = ThreadPr {
            cleanup: Some(Cleanup::Skipped { reason }),
            ..pr.clone()
        };
        self.save_pr(&skipped, Some(pr));
    }

    fn asked(&self) -> std::sync::MutexGuard<'_, HashMap<(ThreadId, String), i64>> {
        self.prs()
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn save_pr(&self, pr: &ThreadPr, known: Option<&ThreadPr>) {
        let mut db = self.db();
        let mut pr = pr.clone();
        keep_newer(&db.store, &mut pr, known);
        let pr = &pr;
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

    fn pr_targets(&self) -> Result<Vec<Target>, String> {
        let (projects, threads, mut known) = {
            let db = self.db();
            // Not the removed ones: those are left as they are.
            let projects = db.store.projects().map_err(|e| e.to_string())?;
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
                    since: thread.created_at,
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

/// Times the PR watch wakes a thread's agent before leaving it to you.
const AUTO_FIX_TRIES: u32 = 3;

impl Service {
    /// Tells the thread what changed on its open PR since the last look: failed checks on the
    /// newest commit, comments by others, a new conflict. The first look only takes note.
    async fn watch_pr(&self, src: &Path, pr: ThreadPr) {
        let view = match self.gh().view(src, pr.number).await {
            Ok(view) => view,
            Err(e) => {
                log(format!("couldn't watch #{}: {e}", pr.number));
                return;
            }
        };
        let viewer = self.gh_viewer().await;
        // Auto-fix may have been flipped while gh ran.
        let pr = self
            .db()
            .store
            .thread_prs_of(pr.thread)
            .ok()
            .and_then(|saved| {
                saved
                    .into_iter()
                    .find(|s| s.repo == pr.repo && s.number == pr.number)
            })
            .unwrap_or(pr);
        let mut watch = pr.watch.clone();
        let mut told = Vec::new();
        let n = pr.number;
        let done = !view.checks.is_empty()
            && view
                .checks
                .iter()
                .all(|c| !matches!(c.state, CheckState::Running | CheckState::Queued));
        if done && watch.checks_sha != pr.head_sha {
            let failed: Vec<&str> = view
                .checks
                .iter()
                .filter(|c| c.state == CheckState::Failed)
                .map(|c| c.name.as_str())
                .collect();
            if !failed.is_empty() {
                let sha7 = pr.head_sha.get(..7).unwrap_or(&pr.head_sha);
                told.push(Told::Checks(format!(
                    "checks failed on #{n} at {sha7}: {}.",
                    failed.join(", ")
                )));
                watch.checks_sha = pr.head_sha.clone();
            }
        }
        // Without your login every comment would look like someone else's: wait a round.
        if !viewer.is_empty() {
            let comments = view
                .comments
                .iter()
                .map(|c| (c.at, &c.author, "commented on", &c.body));
            let reviews = view
                .reviews
                .iter()
                .filter(|r| !r.body.trim().is_empty())
                .filter_map(|r| match r.state {
                    ReviewState::ChangesRequested => {
                        Some((r.at, &r.author, "asked for changes on", &r.body))
                    }
                    ReviewState::Commented => Some((r.at, &r.author, "reviewed", &r.body)),
                    _ => None,
                });
            let mut news: Vec<_> = comments
                .chain(reviews)
                .filter(|(at, ..)| *at > watch.comment_at)
                .collect();
            news.sort_by_key(|(at, ..)| *at);
            for (at, author, did, body) in news {
                watch.comment_at = watch.comment_at.max(at);
                if *author == viewer {
                    continue;
                }
                let line = body
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("");
                told.push(Told::Comment(format!(
                    "{author} {did} #{n}: “{}”",
                    quiet_mentions(line)
                )));
            }
        }
        // GitHub says "unknown" for a while after each push: that isn't news either way.
        if view.mergeable != Mergeable::Unknown {
            let conflict = view.mergeable == Mergeable::Conflicts;
            if conflict && !watch.conflict {
                told.push(Told::Conflict(format!(
                    "#{n} conflicts with {} now.",
                    pr.base
                )));
            }
            watch.conflict = conflict;
        }
        if !watch.seeded {
            told.clear();
            // Seen comments are only known once your login is.
            watch.seeded = !viewer.is_empty();
        }
        if !told.is_empty() && watch.auto_fix && watch.woken < AUTO_FIX_TRIES {
            if self.wake(&pr, &told) {
                watch.woken += 1;
            }
        } else if !told.is_empty() && watch.auto_fix && !watch.gave_up {
            watch.gave_up = true;
            let what: Vec<String> = told.iter().map(Told::sentence).collect();
            self.note(
                pr.thread,
                &format!(
                    "Auto-fix stopped after {AUTO_FIX_TRIES} tries on #{n}. Over to you: {}",
                    what.join(" ")
                ),
            );
        } else {
            for t in &told {
                self.note(pr.thread, &t.sentence());
            }
        }
        if watch != pr.watch {
            let updated = ThreadPr {
                watch,
                ..pr.clone()
            };
            self.save_pr(&updated, Some(&pr));
        }
    }

    /// Wakes the agent that last worked in the thread, as crewd.
    fn wake(&self, pr: &ThreadPr, told: &[Told]) -> bool {
        let agent = {
            let db = self.db();
            db.store
                .last_worked(pr.thread)
                .ok()
                .flatten()
                .and_then(|r| db.store.agent(r.agent).ok())
                .map(|a| a.spec.name)
        };
        let what: Vec<String> = told.iter().map(|t| t.ask(&pr.base)).collect();
        let Some(agent) = agent else {
            for t in told {
                self.note(pr.thread, &t.sentence());
            }
            return false;
        };
        let body = format!("@{agent} {}", what.join(" "));
        if let Err(e) = self.post_as(pr.thread, Author::System, &body, None, None, &[]) {
            log(format!("couldn't wake {agent} for #{}: {e}", pr.number));
            return false;
        }
        true
    }

    pub(crate) fn set_auto_fix(&self, thread: ThreadId, repo: &str, on: bool) -> Reply {
        let known = self
            .db()
            .store
            .thread_prs_of(thread)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|pr| pr.repo == repo)
            .ok_or("This thread has no pull request.")?;
        let mut pr = known.clone();
        pr.watch.auto_fix = on;
        // Turning it on again gives it fresh tries.
        pr.watch.woken = 0;
        pr.watch.gave_up = false;
        self.save_pr(&pr, Some(&known));
        Ok(serde_json::Value::Null)
    }
}

/// Text from outside Crew, with every `@` kept from waking an agent.
pub(crate) fn quiet_mentions(text: &str) -> String {
    text.replace('@', "@\u{200B}")
}

/// Something the watch saw, in lowercase so it reads after a mention.
enum Told {
    Checks(String),
    Comment(String),
    Conflict(String),
}

impl Told {
    fn text(&self) -> &str {
        match self {
            Told::Checks(t) | Told::Comment(t) | Told::Conflict(t) => t,
        }
    }

    /// As a note of its own. A comment starts with a login, which keeps its case.
    fn sentence(&self) -> String {
        let t = self.text();
        if matches!(self, Told::Comment(_)) {
            return t.to_string();
        }
        let mut chars = t.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().chain(chars).collect())
            .unwrap_or_default()
    }

    /// What it asks of the agent.
    fn ask(&self, base: &str) -> String {
        match self {
            Told::Checks(t) => {
                format!(
                    "{t} Read the failing job with `gh run view --log-failed`, fix it and push."
                )
            }
            Told::Comment(t) => format!("{t} Answer or address it, and push any fix."),
            Told::Conflict(t) => format!("{t} Rebase onto {base}, fix the conflicts and push."),
        }
    }
}

fn action_note(action: &PrAction, number: u64) -> String {
    let method = |m: &MergeMethod| match m {
        MergeMethod::Squash => "squash",
        MergeMethod::Merge => "merge commit",
        MergeMethod::Rebase => "rebase",
    };
    match action {
        PrAction::Merge {
            method: m,
            auto: true,
            ..
        } => format!(
            "You set #{number} to merge on GitHub once it's ready ({}).",
            method(m)
        ),
        PrAction::Merge { method: m, .. } => {
            format!("You merged #{number} on GitHub ({}).", method(m))
        }
        PrAction::UpdateBranch { .. } => format!("You updated #{number}'s branch on GitHub."),
        PrAction::Ready => format!("You marked #{number} ready for review on GitHub."),
        PrAction::Draft => format!("You turned #{number} back into a draft on GitHub."),
        PrAction::Review { verdict, .. } => match verdict {
            ReviewVerdict::Approve => format!("You approved #{number} on GitHub."),
            ReviewVerdict::RequestChanges => {
                format!("You requested changes on #{number} on GitHub.")
            }
            ReviewVerdict::Comment => format!("You commented on #{number} on GitHub."),
        },
        PrAction::Comment { .. } => format!("You commented on #{number} on GitHub."),
        PrAction::RerunFailed => format!("You ran #{number}'s failed checks again."),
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
            watch: PrWatch::default(),
        }
    }

    #[test]
    fn due_follows_the_spacing() {
        let open = pr(PrState::Open, 0);
        assert!(!due(Some(&open), None, true, false, 119_999));
        assert!(due(Some(&open), None, true, false, 120_000));
        assert!(due(None, None, true, false, 0), "never asked");
        assert!(!due(None, Some(0), true, false, 299_999));
        assert!(due(None, Some(0), true, false, 300_000));
        assert!(!due(None, None, false, false, 900_000), "not pushed");
        // Asked and not answered: it waits its turn again all the same.
        assert!(!due(Some(&open), Some(100_000), true, false, 150_000));
        assert!(due(Some(&open), Some(100_000), true, false, 220_000));
        let moved = pr(PrState::Merged, 0);
        assert!(!due(Some(&moved), Some(250_000), true, true, 300_000));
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
        let found = newest(json, 0).unwrap().unwrap();
        assert_eq!(found.number, 9);
        assert_eq!(found.state, PrState::Merged);
        assert_eq!(found.base, "development");
        assert_eq!(found.head_sha, "y");
        assert_eq!(newest(b"[]", 0).unwrap(), None);
    }

    #[test]
    fn pr_body_lists_commits() {
        assert_eq!(pr_body(&["one".into(), "two".into()]), "- one\n- two");
        assert_eq!(pr_body(&[]), "");
    }

    #[test]
    fn blocked_reason_words() {
        assert_eq!(blocked_reason(0, false, 0), None);
        assert_eq!(
            blocked_reason(1, false, 0).as_deref(),
            Some("1 uncommitted file")
        );
        assert_eq!(
            blocked_reason(0, true, 0).as_deref(),
            Some("commits the PR doesn't have")
        );
        assert_eq!(
            blocked_reason(2, true, 0).as_deref(),
            Some("2 uncommitted files and commits the PR doesn't have")
        );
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
