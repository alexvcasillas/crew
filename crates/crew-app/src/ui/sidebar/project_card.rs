//! What a project's card in the projects sidebar shows, worked out from
//! what the client already knows.

// Task 2 of plan 18 draws the cards; until then only tests use this.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;
use std::path::Path;

use crew_core::agent::Runtime;
use crew_core::ids::{ProjectId, ThreadId};

use crate::model::{State, ThreadFacts, ThreadStatus};

/// A project at a glance.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProjectCard {
    /// Its folder, with the home folder as `~`.
    pub(crate) folder: String,
    /// Its main branch; `None` when it follows the repo's current one.
    pub(crate) branch: Option<String>,
    pub(crate) channels: usize,
    /// Its threads, archived ones left out.
    pub(crate) threads: usize,
    pub(crate) needs_you: usize,
    pub(crate) working: usize,
    pub(crate) terminals: usize,
    /// When something last happened in one of its threads, in Unix ms.
    pub(crate) last: Option<i64>,
    /// The CLIs its threads last ran on, each once.
    pub(crate) runtimes: Vec<Runtime>,
}

pub(crate) fn project_card(
    state: &State,
    facts: &HashMap<ThreadId, ThreadFacts>,
    project: ProjectId,
    home: Option<&Path>,
) -> Option<ProjectCard> {
    let stored = state.project(project)?;
    let channels = state.channels(project);
    let mut card = ProjectCard {
        folder: short_folder(&stored.root, home),
        branch: Some(stored.main_branch.clone()).filter(|b| !b.is_empty()),
        channels: channels.len(),
        threads: 0,
        needs_you: 0,
        working: 0,
        terminals: state.terminal_sessions(project).len(),
        last: None,
        runtimes: Vec::new(),
    };
    for thread in channels.iter().flat_map(|c| state.threads(c.id)) {
        card.threads += 1;
        let Some(f) = facts.get(&thread.id) else {
            continue;
        };
        match f.status {
            ThreadStatus::NeedsYou => card.needs_you += 1,
            ThreadStatus::Working => card.working += 1,
            _ => {}
        }
        card.last = Some(card.last.map_or(f.activity, |l| l.max(f.activity)));
        if let Some(r) = &f.runtime
            && !card.runtimes.contains(r)
        {
            card.runtimes.push(r.clone());
        }
    }
    Some(card)
}

/// `root` with `home` as `~`, when it is inside it.
pub(crate) fn short_folder(root: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| root.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => root.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crew_proto::{ServerMsg, TerminalSession};

    use super::*;
    use crate::model::tests::{channel, project, thread};

    fn facts(status: ThreadStatus, activity: i64, runtime: Option<Runtime>) -> ThreadFacts {
        ThreadFacts {
            status,
            last_run: None,
            runtime,
            working_since: None,
            activity,
        }
    }

    #[test]
    fn short_folder_puts_home_as_tilde() {
        let home = Path::new("/Users/a");
        let short = |root: &str, home| short_folder(Path::new(root), home);
        assert_eq!(short("/Users/a/code/crew", Some(home)), "~/code/crew");
        assert_eq!(short("/Users/a", Some(home)), "~");
        assert_eq!(short("/opt/x", Some(home)), "/opt/x");
        assert_eq!(short("/Users/ab/x", Some(home)), "/Users/ab/x");
        assert_eq!(short("/Users/a/x", None), "/Users/a/x");
    }

    #[test]
    fn a_card_counts_threads_by_status() {
        let mut p = project(1);
        p.root = PathBuf::from("/Users/a/code/demo");
        let (c1, c2) = (channel(p.id), channel(p.id));
        let needs = thread(c1.id, "a", 1);
        let working = thread(c2.id, "b", 1);
        let mut archived = thread(c2.id, "c", 1);
        archived.archived_at = Some(5);
        let mut state = State::default();
        state.apply(ServerMsg::Snapshot {
            projects: vec![p.clone()],
            channels: vec![c1, c2],
            threads: vec![needs.clone(), working.clone(), archived.clone()],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![TerminalSession {
                id: "s".into(),
                project: p.id,
                cwd: "/Users/a/code/demo".into(),
                title: String::new(),
                started_at: 1,
                last_active_at: 1,
                live: false,
            }],
            limits: Default::default(),
            titles: Default::default(),
            jobs: vec![],
            job_history: Default::default(),
        });
        let facts = HashMap::from([
            (
                needs.id,
                facts(ThreadStatus::NeedsYou, 40, Some(Runtime::ClaudeCode)),
            ),
            (
                working.id,
                facts(ThreadStatus::Working, 70, Some(Runtime::Codex)),
            ),
            (archived.id, facts(ThreadStatus::Working, 90, None)),
        ]);
        let card = project_card(&state, &facts, p.id, Some(Path::new("/Users/a"))).unwrap();
        assert_eq!(card.folder, "~/code/demo");
        assert_eq!(card.branch.as_deref(), Some("main"));
        assert_eq!(card.channels, 2);
        assert_eq!(card.threads, 2, "archived left out");
        assert_eq!(card.needs_you, 1);
        assert_eq!(card.working, 1);
        assert_eq!(card.terminals, 1);
        assert_eq!(card.last, Some(70));
        assert_eq!(card.runtimes, vec![Runtime::ClaudeCode, Runtime::Codex]);
    }

    #[test]
    fn an_empty_project_has_no_time_or_runtimes() {
        let mut p = project(1);
        p.main_branch = String::new();
        let mut state = State::default();
        state.apply(ServerMsg::Snapshot {
            projects: vec![p.clone()],
            channels: vec![],
            threads: vec![],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: Default::default(),
            titles: Default::default(),
            jobs: vec![],
            job_history: Default::default(),
        });
        let card = project_card(&state, &HashMap::new(), p.id, None).unwrap();
        assert_eq!(card.threads, 0);
        assert_eq!(card.last, None);
        assert!(card.runtimes.is_empty());
        assert_eq!(card.branch, None);
    }
}
