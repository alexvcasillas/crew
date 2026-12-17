//! Trying open pull requests together: a throwaway checkout of main with
//! them merged in, and the project's test command run there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crew_core::ids::ProjectId;
use crew_core::store::PrState;
use crew_core::worktree::{self, CombineError, CombineStep};
use crew_proto::{
    CheckState, PrToTry, PrsToTry, ServerMsg, StepState, TestBuild, TestBuildPr, TestBuildState,
    TestBuildStep,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;

use crate::build_folders::for_repo;
use crate::pr_details::{Check, check_state, review_decision};
use crate::runner::{RunOutcome, spawn_command};
use crate::service::{Reply, Service, json, log, now_ms, project_slug};

pub(crate) const FOLDER: &str = "test-builds";
const OUTPUT_LINES: usize = 200;
const FLUSH_EVERY: Duration = Duration::from_millis(200);
const CLOSE_GRACE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) struct TestBuilds {
    live: Mutex<HashMap<ProjectId, Entry>>,
    /// Held while a build starts or is ended, so two never overlap.
    turn: std::sync::Arc<tokio::sync::Mutex<()>>,
}

struct Entry {
    build: TestBuild,
    root: PathBuf,
    pgid: Option<i32>,
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl Entry {
    fn record(&self) -> Record {
        Record {
            project: self.build.project,
            root: self.root.clone(),
            folder: self.build.folder.clone(),
            prs: self.build.prs.iter().map(|p| p.number).collect(),
            pgid: self.pgid,
        }
    }
}

/// What a build left on disk, kept beside its folder so a crewd that crashed is
/// cleaned up after by the next.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    project: ProjectId,
    root: PathBuf,
    folder: PathBuf,
    prs: Vec<u64>,
    pgid: Option<i32>,
}

impl Record {
    fn path(&self) -> PathBuf {
        record_path(&self.folder, self.project)
    }

    fn save(&self) {
        let saved = serde_json::to_vec(self)
            .map_err(|e| e.to_string())
            .and_then(|json| std::fs::write(self.path(), json).map_err(|e| e.to_string()));
        if let Err(e) = saved {
            log(format!("couldn't save a test build's record: {e}"));
        }
    }

    /// Closes what the command left running, then removes the folder, its refs and this record.
    /// Says how many programs were still open in the folder.
    fn tear_down(&self) -> usize {
        let inside = inside(&self.folder);
        // The OS reuses group ids: trust the recorded one only while a process in the folder has it.
        let group = self.pgid.map(Pid::from_raw).filter(|&g| {
            inside
                .iter()
                .any(|&p| nix::unistd::getpgid(Some(p)) == Ok(g))
        });
        let others = inside
            .iter()
            .filter(|&&p| group.is_none_or(|g| nix::unistd::getpgid(Some(p)) != Ok(g)))
            .count();
        close(group, &inside);
        if let Err(e) = worktree::remove_combined(&self.root, &self.folder, &self.prs) {
            log(format!("couldn't remove {}: {e}", self.folder.display()));
        }
        let _ = std::fs::remove_file(self.path());
        others
    }
}

fn record_path(folder: &Path, project: ProjectId) -> PathBuf {
    folder
        .parent()
        .unwrap_or(folder)
        .join(format!("{project}.json"))
}

/// Every process whose working folder is in `folder`, such as one a command started that left
/// its process group with `setsid`, or a terminal opened there.
fn inside(folder: &Path) -> Vec<Pid> {
    let Ok(folder) = std::fs::canonicalize(folder) else {
        return Vec::new();
    };
    let Ok(out) = std::process::Command::new("lsof")
        .args(["-n", "-P", "-w", "-d", "cwd", "-F", "pn"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let me = std::process::id() as i32;
    let mut pid = None;
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse::<i32>().ok();
        } else if let (Some(path), Some(p)) = (line.strip_prefix('n'), pid)
            && p != me
            && Path::new(path).starts_with(&folder)
        {
            found.push(Pid::from_raw(p));
        }
    }
    found
}

/// Asks `group` and `pids` to end, and kills what is left after a grace period.
fn close(group: Option<Pid>, pids: &[Pid]) {
    if group.is_none() && pids.is_empty() {
        return;
    }
    if let Some(g) = group {
        let _ = killpg(g, Signal::SIGTERM);
    }
    for &p in pids {
        let _ = kill(p, Signal::SIGTERM);
    }
    let deadline = std::time::Instant::now() + CLOSE_GRACE;
    while pids.iter().any(|&p| kill(p, None).is_ok()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(g) = group {
        let _ = killpg(g, Signal::SIGKILL);
    }
    for &p in pids {
        let _ = kill(p, Signal::SIGKILL);
    }
}

pub(crate) fn closed_text(n: usize) -> Option<String> {
    match n {
        0 => None,
        1 => Some("Closed 1 program that was still open in the folder.".into()),
        n => Some(format!(
            "Closed {n} programs that were still open in the folder."
        )),
    }
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
#[derive(Default)]
struct Listed {
    number: u64,
    title: String,
    is_draft: bool,
    review_decision: Option<String>,
    status_check_rollup: Option<Vec<Check>>,
    is_cross_repository: bool,
}

fn ci(checks: &[Check]) -> Option<CheckState> {
    let states: Vec<CheckState> = checks.iter().map(check_state).collect();
    if states.is_empty() {
        None
    } else if states.contains(&CheckState::Failed) {
        Some(CheckState::Failed)
    } else if states
        .iter()
        .any(|s| matches!(s, CheckState::Running | CheckState::Queued))
    {
        Some(CheckState::Running)
    } else {
        Some(CheckState::Passed)
    }
}

fn working(text: String) -> TestBuildStep {
    TestBuildStep {
        text,
        state: StepState::Working,
        started_at: now_ms(),
        ended_at: None,
    }
}

/// Ends the step under way as `state`, renamed `text`.
fn end_step(build: &mut TestBuild, state: StepState, text: Option<String>) {
    if let Some(step) = build.steps.last_mut()
        && step.state == StepState::Working
    {
        step.state = state;
        step.ended_at = Some(now_ms());
        if let Some(text) = text {
            step.text = text;
        }
    }
}

fn pr_label(build: &TestBuild, number: u64) -> String {
    match build.prs.iter().find(|p| p.number == number) {
        Some(p) if !p.title.is_empty() => format!("#{number} ({})", p.title),
        _ => format!("#{number}"),
    }
}

impl Service {
    fn test_builds(&self) -> MutexGuard<'_, HashMap<ProjectId, Entry>> {
        self.test_builds_state()
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn test_builds_folder(&self) -> PathBuf {
        self.worktrees()
            .parent()
            .unwrap_or(self.worktrees())
            .join(FOLDER)
    }

    async fn open_prs(&self, root: &Path) -> Result<Vec<Listed>, String> {
        let out = self
            .gh()
            .run(
                Some(root),
                &[
                    "pr",
                    "list",
                    "--state",
                    "open",
                    "--limit",
                    "100",
                    "--json",
                    "number,title,isDraft,reviewDecision,statusCheckRollup,isCrossRepository",
                ],
            )
            .await
            .map_err(|e| e.to_string())?;
        serde_json::from_slice(&out).map_err(|e| format!("Couldn't read gh's list: {e}"))
    }

    pub(crate) async fn prs_to_try(&self, project: ProjectId) -> Reply {
        let (root, command) = {
            let db = self.db();
            let root = db.store.project(project).map_err(|e| e.to_string())?.root;
            let command = db.store.test_command(project).map_err(|e| e.to_string())?;
            (root, command.unwrap_or_default())
        };
        let listed = self.open_prs(&root).await?;
        let threads: Vec<(u64, crew_core::ids::ThreadId)> = {
            let db = self.db();
            let prs = db.store.thread_prs().map_err(|e| e.to_string())?;
            prs.into_iter()
                .filter(|p| p.state == PrState::Open)
                .filter(|p| {
                    db.store
                        .project_of_thread(p.thread)
                        .is_ok_and(|o| o.id == project)
                })
                .map(|p| (p.number, p.thread))
                .collect()
        };
        let prs = listed
            .into_iter()
            .map(|l| PrToTry {
                number: l.number,
                title: l.title,
                draft: l.is_draft,
                ci: ci(l.status_check_rollup.as_deref().unwrap_or_default()),
                review: review_decision(l.review_decision.as_deref().unwrap_or_default()),
                thread: threads
                    .iter()
                    .find(|(n, _)| *n == l.number)
                    .map(|(_, t)| *t),
                from_fork: l.is_cross_repository,
            })
            .collect();
        json(PrsToTry { prs, command })
    }

    pub(crate) fn list_test_builds(&self) -> Reply {
        let builds: Vec<TestBuild> = self
            .test_builds()
            .values()
            .map(|e| e.build.clone())
            .collect();
        json(builds)
    }

    pub(crate) async fn start_test_build(
        &self,
        project: ProjectId,
        prs: Vec<u64>,
        command: String,
    ) -> Reply {
        let command = command.trim().to_string();
        if prs.is_empty() {
            return Err("Pick at least one pull request.".into());
        }
        if command.is_empty() {
            return Err("Give the command that builds and tests the project.".into());
        }
        let _turn = self.test_builds_state().turn.lock().await;
        let (root, base, slug) = {
            let db = self.db();
            db.store
                .ensure_project_open(project)
                .map_err(|e| e.to_string())?;
            let stored = db.store.project(project).map_err(|e| e.to_string())?;
            db.store
                .set_test_command(project, &command)
                .map_err(|e| e.to_string())?;
            let projects = db.store.projects().map_err(|e| e.to_string())?;
            let base = match stored.main_branch.as_str() {
                "" => "main".to_string(),
                b => b.to_string(),
            };
            (stored.root, base, project_slug(&projects, project))
        };
        self.end_test_build(project).await;
        let folder = self.test_builds_folder().join(slug);
        let (stop, stop_rx) = watch::channel(false);
        let build = TestBuild {
            project,
            base: base.clone(),
            prs: prs
                .iter()
                .map(|&number| TestBuildPr {
                    number,
                    title: String::new(),
                })
                .collect(),
            command: command.clone(),
            folder: folder.clone(),
            state: TestBuildState::Building,
            steps: vec![working(format!("Checking out {base}"))],
            output: Vec::new(),
            started_at: now_ms(),
            clash: None,
            error: None,
        };
        let entry = Entry {
            build: build.clone(),
            root: root.clone(),
            pgid: None,
            stop,
            task: None,
        };
        if let Err(e) = std::fs::create_dir_all(self.test_builds_folder()) {
            log(format!("couldn't make the test builds folder: {e}"));
        }
        entry.record().save();
        self.test_builds().insert(project, entry);
        self.publish_test_build(build);
        let svc = self.clone();
        let task = tokio::spawn(async move {
            svc.run_test_build(project, root, base, folder, prs, command, stop_rx)
                .await;
        });
        if let Some(entry) = self.test_builds().get_mut(&project) {
            entry.task = Some(task);
        }
        Ok(serde_json::Value::Null)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_test_build(
        &self,
        project: ProjectId,
        root: PathBuf,
        base: String,
        folder: PathBuf,
        prs: Vec<u64>,
        command: String,
        stop_rx: watch::Receiver<bool>,
    ) {
        if let Ok(listed) = self.open_prs(&root).await {
            self.update_test_build(project, |b| {
                for pr in &mut b.prs {
                    if let Some(l) = listed.iter().find(|l| l.number == pr.number) {
                        pr.title.clone_from(&l.title);
                    }
                }
            });
        }
        let (tx, mut steps) = mpsc::unbounded_channel();
        let combining = {
            let (root, base, folder, prs) =
                (root.clone(), base.clone(), folder.clone(), prs.clone());
            let chosen = self.chosen_build_folders(project);
            tokio::task::spawn_blocking(move || {
                let folders = for_repo(&root, chosen.as_deref(), "");
                worktree::combine(&root, &base, &prs, &folder, &folders, &mut |step| {
                    let _ = tx.send(step);
                })
            })
        };
        while let Some(step) = steps.recv().await {
            self.update_test_build(project, |b| {
                let next = |b: &TestBuild, i: usize| {
                    prs.get(i)
                        .map(|&n| working(format!("Merging {}", pr_label(b, n))))
                };
                match step {
                    CombineStep::CheckedOut { sha } => {
                        let sha7 = sha.get(..7).unwrap_or(&sha);
                        let text = format!("Checked out {} at {sha7}", b.base);
                        end_step(b, StepState::Done, Some(text));
                        let first = next(b, 0);
                        b.steps.extend(first);
                    }
                    CombineStep::Merged { pr } => {
                        let text = format!("Merged {}", pr_label(b, pr));
                        end_step(b, StepState::Done, Some(text));
                        let i = prs.iter().position(|&n| n == pr).unwrap_or(prs.len());
                        let after = next(b, i + 1);
                        b.steps.extend(after);
                    }
                }
            });
        }
        let combined = combining.await.unwrap_or_else(|e| {
            Err(CombineError::Git(
                std::io::Error::other(e.to_string()).into(),
            ))
        });
        match combined {
            Err(CombineError::Clash(clash)) => {
                self.update_test_build(project, |b| {
                    let text = format!("Couldn't merge {}", pr_label(b, clash.pr));
                    end_step(b, StepState::Failed, Some(text));
                    b.state = TestBuildState::Clashed;
                    b.clash = Some(clash);
                });
                self.tear_down(project).await;
                return;
            }
            Err(CombineError::Git(e)) => {
                self.update_test_build(project, |b| {
                    end_step(b, StepState::Failed, None);
                    b.state = TestBuildState::Failed;
                    b.error = Some(e.to_string());
                });
                self.tear_down(project).await;
                return;
            }
            Ok(_) => {}
        }
        if *stop_rx.borrow() {
            self.remove_test_folder(project).await;
            return;
        }
        self.update_test_build(project, |b| {
            b.steps.push(working(format!("Running `{}`", b.command)));
            b.state = TestBuildState::Running;
        });
        let priority = self.agent_priority();
        let (mut lines, ended, pgid) =
            spawn_command("command", &command, &folder, stop_rx, priority, None);
        let record = {
            let mut live = self.test_builds();
            live.get_mut(&project).map(|e| {
                e.pgid = pgid;
                e.record()
            })
        };
        if let Some(record) = record {
            record.save();
        }
        let mut tick = tokio::time::interval(FLUSH_EVERY);
        let mut held: Vec<String> = Vec::new();
        loop {
            tokio::select! {
                line = lines.recv() => match line {
                    Some(line) => held.push(line),
                    None => break,
                },
                _ = tick.tick() => if !held.is_empty() {
                    let new = std::mem::take(&mut held);
                    self.update_test_build(project, |b| add_output(b, new));
                },
            }
        }
        let outcome = ended
            .await
            .unwrap_or_else(|e| RunOutcome::Failed(format!("Lost track of the command: {e}")));
        let record = {
            let mut live = self.test_builds();
            live.get_mut(&project).map(|e| {
                e.pgid = None;
                e.record()
            })
        };
        if let Some(record) = record.filter(|r| r.path().exists()) {
            record.save();
        }
        if outcome == RunOutcome::Stopped {
            self.update_test_build(project, |b| add_output(b, held));
            self.remove_test_folder(project).await;
            return;
        }
        self.update_test_build(project, |b| {
            add_output(b, held);
            match outcome {
                RunOutcome::Failed(said) => {
                    end_step(b, StepState::Failed, None);
                    b.state = TestBuildState::Failed;
                    b.error = said.lines().next().map(str::to_string);
                }
                _ => {
                    end_step(b, StepState::Done, None);
                    b.state = TestBuildState::Passed;
                }
            }
        });
    }

    async fn tear_down(&self, project: ProjectId) -> usize {
        let record = self.test_builds().get(&project).map(Entry::record);
        match record {
            Some(record) => tokio::task::spawn_blocking(move || record.tear_down())
                .await
                .unwrap_or_default(),
            None => 0,
        }
    }

    /// Removes a stopped build's folder, then says it stopped.
    async fn remove_test_folder(&self, project: ProjectId) {
        let _ = self.tear_down(project).await;
        self.update_test_build(project, |b| {
            end_step(b, StepState::Failed, None);
            b.state = TestBuildState::Stopped;
        });
    }

    fn update_test_build(&self, project: ProjectId, change: impl FnOnce(&mut TestBuild)) {
        let build = {
            let mut live = self.test_builds();
            let Some(entry) = live.get_mut(&project) else {
                return;
            };
            change(&mut entry.build);
            entry.build.clone()
        };
        self.publish_test_build(build);
    }

    fn publish_test_build(&self, build: TestBuild) {
        let mut db = self.db();
        self.publish_global(
            &mut db,
            ServerMsg::TestBuildChanged {
                build: Box::new(build),
            },
        );
    }

    /// A live build is stopped and kept, so its steps can still be read.
    /// One that ended is forgotten.
    pub(crate) async fn stop_test_build(&self, project: ProjectId) -> Reply {
        let _turn = self.test_builds_state().turn.lock().await;
        let task = {
            let mut live = self.test_builds();
            match live.get_mut(&project) {
                Some(entry) if entry.build.state.is_live() => {
                    entry.stop.send_replace(true);
                    entry.task.take()
                }
                _ => None,
            }
        };
        match task {
            Some(task) => {
                let _ = task.await;
                Ok(serde_json::Value::Null)
            }
            None => json(closed_text(self.end_test_build(project).await)),
        }
    }

    /// Ends the project's build, removes its folder and forgets it. Callers hold the turn.
    /// Says how many programs were still open in the folder.
    async fn end_test_build(&self, project: ProjectId) -> usize {
        let task = {
            let mut live = self.test_builds();
            let Some(entry) = live.get_mut(&project) else {
                return 0;
            };
            entry.stop.send_replace(true);
            entry.task.take()
        };
        if let Some(task) = task {
            let _ = task.await;
        }
        let closed = self.tear_down(project).await;
        if self.test_builds().remove(&project).is_some() {
            let mut db = self.db();
            self.publish_global(&mut db, ServerMsg::TestBuildGone { project });
        }
        closed
    }

    pub(crate) async fn end_project_test_build(&self, project: ProjectId) -> usize {
        let _turn = self.test_builds_state().turn.lock().await;
        self.end_test_build(project).await
    }

    pub(crate) async fn end_all_test_builds(&self) {
        let _turn = self.test_builds_state().turn.lock().await;
        let projects: Vec<ProjectId> = self.test_builds().keys().copied().collect();
        let mut ending = tokio::task::JoinSet::new();
        for project in projects {
            let svc = self.clone();
            ending.spawn(async move {
                svc.end_test_build(project).await;
            });
        }
        while ending.join_next().await.is_some() {}
    }

    /// Ends and removes what an earlier crewd's builds left behind. Holds the turn from the
    /// start, so no build starts before it is done.
    pub(crate) fn clean_test_builds(&self) {
        let Ok(turn) = self.test_builds_state().turn.clone().try_lock_owned() else {
            return;
        };
        let dir = self.test_builds_folder();
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || clean_folder(&dir)).await;
            drop(turn);
        });
    }

    /// Each build's folder, project name, title and whether it is live, for the Disk page.
    pub(crate) fn test_build_folders(&self) -> Vec<(PathBuf, ProjectId, String, bool)> {
        self.test_builds()
            .values()
            .map(|e| {
                let numbers: Vec<String> = e
                    .build
                    .prs
                    .iter()
                    .map(|p| format!("#{}", p.number))
                    .collect();
                (
                    e.build.folder.clone(),
                    e.build.project,
                    format!("Test build · {}", numbers.join(" ")),
                    e.build.state.is_live(),
                )
            })
            .collect()
    }

    /// The project whose build has its folder at `path`, and whether it is live.
    pub(crate) fn test_build_at(&self, path: &Path) -> Option<(ProjectId, bool)> {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.test_builds().values().find_map(|e| {
            let folder = &e.build.folder;
            let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.clone());
            (folder == path).then_some((e.build.project, e.build.state.is_live()))
        })
    }
}

fn clean_folder(dir: &Path) {
    let Ok(found) = std::fs::read_dir(dir) else {
        return;
    };
    let paths: Vec<PathBuf> = found.flatten().map(|e| e.path()).collect();
    let mut kept = Vec::new();
    for path in &paths {
        if path.extension().is_some_and(|x| x == "json") {
            match std::fs::read(path)
                .ok()
                .and_then(|json| serde_json::from_slice::<Record>(&json).ok())
            {
                Some(record) => {
                    let _ = record.tear_down();
                    kept.push(record.folder);
                }
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
    for path in paths.iter().filter(|p| p.is_dir() && !kept.contains(p)) {
        close(None, &inside(path));
        if let Err(e) = std::fs::remove_dir_all(path) {
            log(format!("couldn't remove {}: {e}", path.display()));
        }
    }
}

fn add_output(build: &mut TestBuild, lines: Vec<String>) {
    build.output.extend(lines);
    let over = build.output.len().saturating_sub(OUTPUT_LINES);
    build.output.drain(..over);
}
