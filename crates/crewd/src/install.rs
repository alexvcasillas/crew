//! Installing a check suggestion. Only ever after the person's click, only the
//! suggestion's own command, in the project folder.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crew_core::checks::{Check, Suggestion};
use crew_core::ids::ProjectId;
use crew_proto::{Installed, ServerMsg};
use nix::sys::signal::Signal;
use nix::unistd::Pid;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;

use crate::checks::READER_GRACE;
use crate::runner::signal_group;
use crate::service::{Service, log};

const INSTALL_LIMIT: Duration = Duration::from_secs(600);
const LINE_CAP: usize = 500;

#[derive(Default)]
pub(crate) struct Installs {
    running: Mutex<HashMap<ProjectId, watch::Sender<bool>>>,
    undo: Mutex<HashMap<(ProjectId, String), Undo>>,
}

struct Undo {
    /// Files the install changed, and whether git tracks them.
    files: Vec<(String, bool)>,
    /// The project's saved checks before; `None` when it had none saved.
    checks: Option<Option<Vec<Check>>>,
    /// What the install left in each file, so Undo never loses a later edit.
    left: Vec<Option<[u8; 32]>>,
}

/// A file's SHA-256, or `None` when it's gone.
fn fingerprint(path: &Path) -> Option<[u8; 32]> {
    use sha2::Digest;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(hasher.finalize().into())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Paths under `root` that `git status` shows as changed, relative to `root`,
/// each with whether git tracks it.
fn dirty(root: &Path) -> Result<HashMap<String, bool>, String> {
    let prefix = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--show-prefix"])
        .output()
        .map_err(|e| e.to_string())?;
    let prefix = String::from_utf8_lossy(&prefix.stdout).trim().to_string();
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("Crew installs only in a git project, so Undo can put files back.".into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut entries = text.split('\0');
    let mut paths = HashMap::new();
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let (status, path) = entry.split_at(3);
        if matches!(status.as_bytes()[0], b'R' | b'C') {
            entries.next();
        }
        if let Some(path) = path.strip_prefix(prefix.as_str()) {
            paths.insert(path.to_string(), !status.starts_with("??"));
        }
    }
    Ok(paths)
}

/// Puts `files` back as git has them, and removes the untracked ones.
/// False when git couldn't.
fn put_back(root: &Path, files: &[(String, bool)]) -> bool {
    let tracked: Vec<&str> = files
        .iter()
        .filter(|(_, t)| *t)
        .map(|(p, _)| p.as_str())
        .collect();
    if !tracked.is_empty() {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["checkout", "HEAD", "--"])
            .args(&tracked)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            log(format!("couldn't put back {}", tracked.join(", ")));
            return false;
        }
    }
    for (path, _) in files.iter().filter(|(_, t)| !*t) {
        let _ = std::fs::remove_file(root.join(path));
    }
    true
}

fn names(files: &[&str]) -> String {
    match files {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

impl Service {
    fn installs(&self) -> &Installs {
        &self.checks().installs
    }

    fn progress(&self, project: ProjectId, id: &str, line: String) {
        let mut db = self.db();
        self.publish_global(
            &mut db,
            ServerMsg::InstallProgress {
                project,
                id: id.to_string(),
                line,
            },
        );
    }

    pub(crate) async fn install_suggestion(
        &self,
        project: ProjectId,
        id: String,
        command: Vec<String>,
    ) -> Result<Installed, String> {
        let root = self
            .db()
            .store
            .project(project)
            .map_err(|e| e.to_string())?
            .root;
        let found = self.checks().detect_fresh(&root);
        let Some(suggestion) = found.suggestions.iter().find(|s| s.id == id).cloned() else {
            return Err("Crew no longer suggests that for this project.".into());
        };
        if suggestion.command != command {
            return Err("The suggestion changed, open it again.".into());
        }
        let before = dirty(&root)?;
        let busy: Vec<&str> = suggestion
            .changes
            .iter()
            .filter(|f| before.contains_key(*f))
            .map(String::as_str)
            .collect();
        if !busy.is_empty() {
            return Err(format!(
                "Commit or stash {} first, so Undo can't lose your changes.",
                names(&busy)
            ));
        }
        let (stop_tx, stop) = watch::channel(false);
        {
            let mut running = lock(&self.installs().running);
            if running.contains_key(&project) {
                return Err("An install is already running for this project.".into());
            }
            running.insert(project, stop_tx);
        }
        let result = self
            .install(project, &root, &suggestion, &before, stop)
            .await;
        lock(&self.installs().running).remove(&project);
        let installed = result?;
        let mut db = self.db();
        self.publish_global(
            &mut db,
            ServerMsg::InstallDone {
                project,
                id,
                installed: Box::new(installed.clone()),
            },
        );
        Ok(installed)
    }

    async fn install(
        &self,
        project: ProjectId,
        root: &Path,
        suggestion: &Suggestion,
        before: &HashMap<String, bool>,
        stop: watch::Receiver<bool>,
    ) -> Result<Installed, String> {
        let Some((program, args)) = suggestion.command.split_first() else {
            return Err("That suggestion has no command.".into());
        };
        let id = suggestion.id.as_str();
        let failed = |error: String, changed: Vec<String>| Installed {
            ok: false,
            changed,
            reading_after: None,
            tried: None,
            error: Some(error),
        };
        let mut cmd = tokio::process::Command::new(program);
        if let Some(path) = self.checks().path() {
            cmd.env("PATH", path);
        }
        cmd.args(args)
            .current_dir(root)
            .env("CI", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Ok(failed(format!("{program} couldn't start: {e}"), Vec::new())),
        };
        let group = child.id().map(|p| Pid::from_raw(p as i32));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        for pipe in [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let line: String = crew_core::text::strip_hidden(&line)
                        .chars()
                        .take(LINE_CAP)
                        .collect();
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut stop = stop;
        let deadline = tokio::time::sleep(INSTALL_LIMIT);
        tokio::pin!(deadline);
        let mut lines_open = true;
        let mut stopped = None;
        let status = loop {
            tokio::select! {
                line = rx.recv(), if lines_open => match line {
                    Some(line) => self.progress(project, id, line),
                    None => lines_open = false,
                },
                status = child.wait() => break status.ok(),
                _ = stop.changed() => {
                    stopped = Some("Stopped.".to_string());
                    signal_group(group, Signal::SIGKILL);
                }
                _ = &mut deadline => {
                    stopped = Some(format!("{program} took more than 10 min, so Crew stopped it."));
                    signal_group(group, Signal::SIGKILL);
                }
            }
        };
        // Its last lines can still be in the pipes, which a process it left
        // behind may hold open.
        let _ = tokio::time::timeout(READER_GRACE, async {
            while let Some(line) = rx.recv().await {
                self.progress(project, id, line);
            }
        })
        .await;
        let after = dirty(root)?;
        // Only the files the suggestion says it changes: anything else that
        // changed meanwhile is the person's.
        let changed: Vec<(String, bool)> = after
            .iter()
            .filter(|(p, _)| !before.contains_key(*p) && suggestion.changes.contains(*p))
            .map(|(p, t)| (p.clone(), *t))
            .collect();
        let code = status.and_then(|s| s.code());
        if stopped.is_some() || code != Some(0) {
            let _ = put_back(root, &changed);
            let why = stopped.unwrap_or_else(|| match code {
                Some(c) => format!("{program} exited with code {c}"),
                None => format!("{program} was stopped by a signal"),
            });
            return Ok(failed(why, Vec::new()));
        }
        let mut files: Vec<String> = changed.iter().map(|(p, _)| p.clone()).collect();
        files.sort();

        // The check as detection reads it now, saved over the old one if
        // the person keeps their own list.
        let fresh = self.checks().detect_fresh(root);
        let check = fresh
            .checks
            .iter()
            .find(|c| c.id == suggestion.check_id)
            .cloned();
        let mut undo_checks = None;
        if let Some(new) = &check {
            let stored = self.db().store.checks(project).map_err(|e| e.to_string())?;
            if let Some(list) = &stored {
                let updated: Vec<Check> = list
                    .iter()
                    .map(|c| match c.id == new.id {
                        true => Check {
                            command: new.command.clone(),
                            runner: new.runner,
                            report_flags: new.report_flags.clone(),
                            reading: new.reading,
                            ..c.clone()
                        },
                        false => c.clone(),
                    })
                    .collect();
                self.db()
                    .store
                    .set_checks(project, Some(&updated))
                    .map_err(|e| e.to_string())?;
            }
            undo_checks = Some(stored);
        }
        lock(&self.installs().undo).insert(
            (project, suggestion.id.clone()),
            Undo {
                left: changed
                    .iter()
                    .map(|(f, _)| fingerprint(&root.join(f)))
                    .collect(),
                files: changed,
                checks: undo_checks,
            },
        );
        let Some(check) = check else {
            return Ok(Installed {
                ok: true,
                changed: files,
                reading_after: None,
                tried: None,
                error: None,
            });
        };
        let check = self
            .db()
            .store
            .checks(project)
            .ok()
            .flatten()
            .and_then(|list| list.into_iter().find(|c| c.id == check.id))
            .unwrap_or(check);
        self.progress(
            project,
            id,
            format!("Trying the {} check once with the new report…", check.name),
        );
        let reading_after = Some(check.reading);
        let tried = self.try_check(project, check).await.ok();
        Ok(Installed {
            ok: true,
            changed: files,
            reading_after,
            tried,
            error: None,
        })
    }

    pub(crate) fn stop_install(&self, project: ProjectId) {
        if let Some(stop) = lock(&self.installs().running).get(&project) {
            let _ = stop.send(true);
        }
    }

    pub(crate) fn undo_install(&self, project: ProjectId, id: &str) -> Result<(), String> {
        let key = (project, id.to_string());
        let Some(undo) = lock(&self.installs().undo).remove(&key) else {
            return Err("There's no install of that to undo.".into());
        };
        let db = self.db();
        let root = db.store.project(project).map_err(|e| e.to_string())?.root;
        let edited: Vec<&str> = undo
            .files
            .iter()
            .zip(&undo.left)
            .filter(|((f, _), left)| fingerprint(&root.join(f)) != **left)
            .map(|((f, _), _)| f.as_str())
            .collect();
        if !edited.is_empty() {
            let text = format!(
                "{} changed after the install, so Crew won't undo it. Use git.",
                names(&edited)
            );
            drop(db);
            lock(&self.installs().undo).insert(key, undo);
            return Err(text);
        }
        if let Some(checks) = &undo.checks {
            db.store
                .set_checks(project, checks.as_deref())
                .map_err(|e| e.to_string())?;
        }
        drop(db);
        if !put_back(&root, &undo.files) {
            let files: Vec<&str> = undo.files.iter().map(|(p, _)| p.as_str()).collect();
            return Err(format!(
                "Crew couldn't put {} back. Check them with git status.",
                names(&files)
            ));
        }
        Ok(())
    }

    pub(crate) fn dismiss_suggestion(
        &self,
        project: ProjectId,
        id: &str,
        dismissed: bool,
    ) -> Result<(), String> {
        let db = self.db();
        let done = if dismissed {
            db.store.dismiss_suggestion(project, id)
        } else {
            db.store.undismiss_suggestion(project, id)
        };
        done.map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_read_as_a_list() {
        assert_eq!(names(&["package.json"]), "package.json");
        assert_eq!(names(&["a", "b", "c"]), "a, b and c");
    }

    #[test]
    fn dirty_reads_tracked_and_untracked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-q"]);
        std::fs::write(root.join("a"), "1").unwrap();
        git(&["add", "a"]);
        git(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "i",
        ]);
        std::fs::write(root.join("a"), "2").unwrap();
        std::fs::write(root.join("b c"), "x").unwrap();
        let d = dirty(root).unwrap();
        assert_eq!(d.get("a"), Some(&true));
        assert_eq!(d.get("b c"), Some(&false));
    }
}
