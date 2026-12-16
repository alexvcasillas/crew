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
use serde::Deserialize;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::pr_details::{Check, check_state, review_decision};
use crate::runner::{RunOutcome, spawn_command};
use crate::service::{Reply, Service, blocking, json, log, now_ms, project_slug};

pub(crate) const FOLDER: &str = "test-builds";
const OUTPUT_LINES: usize = 200;
const FLUSH_EVERY: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(crate) struct TestBuilds {
    live: Mutex<HashMap<ProjectId, Entry>>,
    /// Held while a build starts or is ended, so two never overlap.
    turn: tokio::sync::Mutex<()>,
}

struct Entry {
    build: TestBuild,
    root: PathBuf,
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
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
                    "number,title,isDraft,reviewDecision,statusCheckRollup",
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
        self.test_builds().insert(
            project,
            Entry {
                build: build.clone(),
                root: root.clone(),
                stop,
                task: None,
            },
        );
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
            tokio::task::spawn_blocking(move || {
                worktree::combine(&root, &base, &prs, &folder, &mut |step| {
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
                return;
            }
            Err(CombineError::Git(e)) => {
                self.update_test_build(project, |b| {
                    end_step(b, StepState::Failed, None);
                    b.state = TestBuildState::Failed;
                    b.error = Some(e.to_string());
                });
                return;
            }
            Ok(_) => {}
        }
        if *stop_rx.borrow() {
            self.remove_test_folder(project, &root, &folder).await;
            return;
        }
        self.update_test_build(project, |b| {
            b.steps.push(working(format!("Running `{}`", b.command)));
            b.state = TestBuildState::Running;
        });
        let (mut lines, ended) = spawn_command("command", &command, &folder, stop_rx);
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
        if outcome == RunOutcome::Stopped {
            self.update_test_build(project, |b| add_output(b, held));
            self.remove_test_folder(project, &root, &folder).await;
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

    /// Removes a stopped build's folder, then says it stopped.
    async fn remove_test_folder(&self, project: ProjectId, root: &Path, folder: &Path) {
        let (root, folder) = (root.to_path_buf(), folder.to_path_buf());
        if let Err(e) = blocking(move || worktree::remove_combined(&root, &folder)).await {
            log(format!("couldn't remove a test build's folder: {e}"));
        }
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
            }
            None => self.end_test_build(project).await,
        }
        Ok(serde_json::Value::Null)
    }

    /// Ends the project's build, removes its folder and forgets it. Callers hold the turn.
    async fn end_test_build(&self, project: ProjectId) {
        let task = {
            let mut live = self.test_builds();
            let Some(entry) = live.get_mut(&project) else {
                return;
            };
            entry.stop.send_replace(true);
            entry.task.take()
        };
        if let Some(task) = task {
            let _ = task.await;
        }
        let Some(entry) = self.test_builds().remove(&project) else {
            return;
        };
        let (root, folder) = (entry.root, entry.build.folder);
        if let Err(e) = blocking(move || worktree::remove_combined(&root, &folder)).await {
            log(format!("couldn't remove a test build's folder: {e}"));
        }
        let mut db = self.db();
        self.publish_global(&mut db, ServerMsg::TestBuildGone { project });
    }

    pub(crate) async fn end_project_test_build(&self, project: ProjectId) {
        let _turn = self.test_builds_state().turn.lock().await;
        self.end_test_build(project).await;
    }

    pub(crate) async fn end_all_test_builds(&self) {
        let _turn = self.test_builds_state().turn.lock().await;
        let projects: Vec<ProjectId> = self.test_builds().keys().copied().collect();
        for project in projects {
            self.end_test_build(project).await;
        }
    }

    /// Removes test build folders an earlier crewd left behind.
    pub(crate) fn clean_test_builds(&self) {
        let dir = self.test_builds_folder();
        let Ok(found) = std::fs::read_dir(&dir) else {
            return;
        };
        let projects = match self.db().store.projects() {
            Ok(p) => p,
            Err(e) => return log(format!("couldn't list projects: {e}")),
        };
        for folder in found.flatten().map(|e| e.path()) {
            let root = projects
                .iter()
                .find(|p| dir.join(project_slug(&projects, p.id)) == folder)
                .map(|p| p.root.clone());
            let removed = match root {
                Some(root) => worktree::remove_combined(&root, &folder).map_err(|e| e.to_string()),
                None => std::fs::remove_dir_all(&folder).map_err(|e| e.to_string()),
            };
            if let Err(e) = removed {
                log(format!("couldn't remove {}: {e}", folder.display()));
            }
        }
    }
}

fn add_output(build: &mut TestBuild, lines: Vec<String>) {
    build.output.extend(lines);
    let over = build.output.len().saturating_sub(OUTPUT_LINES);
    build.output.drain(..over);
}
