use std::collections::HashMap;
use std::path::Path;

use crew_core::agent::Runtime;
use crew_core::ids::{ProjectId, ThreadId};

use crate::model::{State, ThreadFacts, ThreadStatus};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProjectCard {
    pub(crate) folder: String,
    /// Its main branch; `None` when it follows the repo's current one.
    pub(crate) branch: Option<String>,
    pub(crate) channels: usize,
    pub(crate) threads: usize,
    pub(crate) needs_you: usize,
    pub(crate) working: usize,
    pub(crate) terminals: usize,
    /// When something last happened in one of its threads, in Unix ms.
    pub(crate) last: Option<i64>,
    /// The CLIs its threads last ran on, each once.
    pub(crate) runtimes: Vec<Runtime>,
}

/// Every project's card, in one pass over channels, threads and terminal
/// sessions: it is worked out again on each change crewd sends.
pub(crate) fn project_cards(
    state: &State,
    facts: &HashMap<ThreadId, ThreadFacts>,
    home: Option<&Path>,
) -> HashMap<ProjectId, ProjectCard> {
    let mut cards: HashMap<ProjectId, ProjectCard> = state
        .projects()
        .into_iter()
        .map(|p| {
            let card = ProjectCard {
                folder: short_folder(&p.root, home),
                branch: Some(p.main_branch.clone()).filter(|b| !b.is_empty()),
                channels: 0,
                threads: 0,
                needs_you: 0,
                working: 0,
                terminals: 0,
                last: None,
                runtimes: Vec::new(),
            };
            (p.id, card)
        })
        .collect();
    let mut project_of = HashMap::new();
    for c in state.all_channels().filter(|c| c.archived_at.is_none()) {
        if let Some(card) = cards.get_mut(&c.project) {
            card.channels += 1;
            project_of.insert(c.id, c.project);
        }
    }
    for s in state.all_terminal_sessions() {
        if let Some(card) = cards.get_mut(&s.project) {
            card.terminals += 1;
        }
    }
    for thread in state.all_threads() {
        let Some(card) = project_of
            .get(&thread.channel)
            .and_then(|p| cards.get_mut(p))
        else {
            continue;
        };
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
    // Threads come in no order: keep the icons from moving about.
    for card in cards.values_mut() {
        sort_runtimes(&mut card.runtimes);
    }
    cards
}

/// In the order the Runtimes page lists them.
fn sort_runtimes(runtimes: &mut [Runtime]) {
    runtimes.sort_by_key(|r| Runtime::ALL.iter().position(|a| a == r));
}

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
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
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
        let card = project_cards(&state, &facts, Some(Path::new("/Users/a")))
            .remove(&p.id)
            .unwrap();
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
    fn grok_and_gemini_come_after_codex() {
        let mut r = vec![
            Runtime::Gemini,
            Runtime::Codex,
            Runtime::Grok,
            Runtime::ClaudeCode,
        ];
        super::sort_runtimes(&mut r);
        assert_eq!(
            r,
            [
                Runtime::ClaudeCode,
                Runtime::Codex,
                Runtime::Grok,
                Runtime::Gemini
            ]
        );
    }

    #[test]
    fn every_card_comes_from_one_pass() {
        let (a, b) = (project(1), project(2));
        let (ca, cb) = (channel(a.id), channel(b.id));
        let (ta, tb) = (thread(ca.id, "a", 1), thread(cb.id, "b", 1));
        let mut state = State::default();
        state.apply(ServerMsg::Snapshot {
            projects: vec![a.clone(), b.clone()],
            channels: vec![ca, cb],
            threads: vec![ta.clone(), tb.clone()],
            agents: vec![],
            runs: vec![],
            approvals: vec![],
            terminal_sessions: vec![],
            limits: Default::default(),
            titles: Default::default(),
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        let facts = HashMap::from([
            (
                ta.id,
                facts(ThreadStatus::Working, 10, Some(Runtime::Codex)),
            ),
            (
                tb.id,
                facts(ThreadStatus::NeedsYou, 20, Some(Runtime::ClaudeCode)),
            ),
        ]);
        let cards = project_cards(&state, &facts, None);
        assert_eq!(cards.len(), 2);
        assert_eq!(
            (
                cards[&a.id].working,
                cards[&a.id].needs_you,
                cards[&a.id].last
            ),
            (1, 0, Some(10))
        );
        assert_eq!(
            (
                cards[&b.id].working,
                cards[&b.id].needs_you,
                cards[&b.id].last
            ),
            (0, 1, Some(20))
        );
        assert_eq!(cards[&a.id].runtimes, vec![Runtime::Codex]);
        assert_eq!(cards[&b.id].runtimes, vec![Runtime::ClaudeCode]);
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
            agent_priority: Default::default(),
            jobs: vec![],
            pulls: Default::default(),
            job_history: Default::default(),
        });
        let card = project_cards(&state, &HashMap::new(), None)
            .remove(&p.id)
            .unwrap();
        assert_eq!(card.threads, 0);
        assert_eq!(card.last, None);
        assert!(card.runtimes.is_empty());
        assert_eq!(card.branch, None);
    }
}
