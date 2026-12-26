//! macOS notifications while Crew isn't in front: an agent asking for something, and a run
//! ending. Each carries what it is about; clicking one opens its thread.

use std::str::FromStr as _;

use crew_core::agent::Runtime;
use crew_core::event::{RunStatus, tool_label};
use crew_core::ids::{ApprovalId, RunId, ThreadId};
use crew_core::store::{ApprovalKind, Author, StoredApproval, short_input, stopper_name};
use gpui_kit::*;

use super::asks::asks_for;
use super::workspace::Workspace;
use crate::prefs::NotifyPrefs;

fn ask_tag(approval: ApprovalId, thread: ThreadId) -> SharedString {
    format!("ask:{approval}:{thread}").into()
}

fn run_tag(run: RunId, thread: ThreadId) -> SharedString {
    format!("run:{run}:{thread}").into()
}

/// The thread a notification's tag is about.
pub fn thread_of(tag: &str) -> Option<ThreadId> {
    let thread = tag.rsplit(':').next()?;
    uuid::Uuid::from_str(thread).ok().map(ThreadId)
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

/// What the ask wants, as its card says it.
pub fn ask_body(
    kind: &ApprovalKind,
    runtime: &Runtime,
    name_of: impl Fn(crew_core::ids::AgentId) -> String,
) -> String {
    match kind {
        ApprovalKind::Permission { tool, input, .. } => {
            format!("{}: {}", tool_label(tool), short_input(input))
        }
        ApprovalKind::Blocked { tool, input, .. } => format!(
            "{} stopped {}: {}",
            stopper_name(runtime),
            tool_label(tool),
            short_input(input)
        ),
        ApprovalKind::Handoff { to, brief, .. } => {
            format!("Wants to bring in {}: {}", name_of(*to), first_line(brief))
        }
        ApprovalKind::Ask {
            project,
            work,
            body,
            ..
        } => format!(
            "Wants to {}: {}",
            asks_for(project, *work),
            first_line(body)
        ),
    }
}

impl Workspace {
    pub(crate) fn set_notify(&mut self, prefs: NotifyPrefs, cx: &mut Context<Self>) {
        self.notify_prefs = prefs;
        let home = self.conn.crew_home.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = prefs.save(&home) {
                    eprintln!("crew: couldn't save the notification settings: {e}");
                }
            })
            .detach();
        cx.notify();
    }

    /// After a batch from crewd: notifies about asks that came in and runs that `ended`, and
    /// takes back the notifications of asks that were answered.
    pub(super) fn notify_after(
        &mut self,
        ended: &[RunId],
        snapshot: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let pending: Vec<StoredApproval> = self
            .state()
            .needs_you()
            .into_iter()
            .map(|n| n.approval.clone())
            .collect();
        let answered: Vec<(ApprovalId, ThreadId)> = self
            .notified
            .iter()
            .filter(|(id, _)| !pending.iter().any(|a| a.id == *id))
            .copied()
            .collect();
        for (id, thread) in answered {
            self.notified.remove(&(id, thread));
            cx.dismiss_system_notification(&ask_tag(id, thread));
        }
        // What was already waiting when Crew opened isn't news.
        let tell = self.notify_seeded && !self.windows.in_front(window, cx);
        self.notify_seeded |= snapshot;
        for a in pending {
            if !self.notified.insert((a.id, a.thread)) || !tell || !self.notify_prefs.asks {
                continue;
            }
            let run = self.state().run(a.run);
            let asker = run.map(|r| r.agent);
            let runtime = run.map_or(Runtime::ClaudeCode, |r| r.runtime.clone());
            let name = |agent| {
                self.state()
                    .agent(agent)
                    .map_or_else(|| "An agent".to_string(), |s| s.spec.name.clone())
            };
            let who = asker.map_or_else(|| "An agent".to_string(), name);
            cx.show_system_notification(SystemNotification {
                tag: ask_tag(a.id, a.thread),
                title: format!("{who} needs you · {}", self.thread_title(a.thread)).into(),
                body: ask_body(&a.kind, &runtime, name).into(),
                actions: Vec::new(),
            });
        }
        // Every end is remembered, told or not: crewd sends an end again when its project is
        // re-added, and a run that ended before Crew opened isn't news either.
        if snapshot {
            let done = seen_at_snapshot(self.state().all_runs().map(|r| (r.id, &r.status)), ended);
            self.notified_runs.extend(done);
        }
        let fresh: Vec<RunId> = ended
            .iter()
            .copied()
            .filter(|run| self.notified_runs.insert(*run))
            .collect();
        if !tell || !self.notify_prefs.runs {
            return;
        }
        for run in fresh {
            let Some(r) = self.state().run(run) else {
                continue;
            };
            if r.compact && r.status == RunStatus::Done {
                continue;
            }
            let job = r.job.and_then(|j| self.state().job(j));
            if job.is_some_and(|job| {
                quiet_job_run(crate::model::State::job_run_found(job, r), &r.status)
            }) {
                continue;
            }
            let who = self
                .state()
                .agent(r.agent)
                .map_or_else(|| "An agent".to_string(), |s| s.spec.name.clone());
            let verb = match r.status {
                RunStatus::Done => "finished",
                RunStatus::Failed => "failed",
                _ => continue,
            };
            let reply = self
                .state()
                .messages(r.thread)
                .iter()
                .rev()
                .find(|m| m.run == Some(run) && matches!(m.author, Author::Agent(_)));
            if reply.is_some_and(|m| m.quiet) {
                continue;
            }
            let reply = reply.map(|m| first_line(&m.body).to_string());
            let body = r
                .summary
                .as_deref()
                .map(|s| first_line(s).to_string())
                .or(reply)
                .unwrap_or_default();
            let thread = r.thread;
            let title = format!("{who} {verb} · {}", self.thread_title(thread));
            cx.show_system_notification(SystemNotification {
                tag: run_tag(run, thread),
                title: title.into(),
                body: body.into(),
                actions: Vec::new(),
            });
        }
    }

    fn thread_title(&self, thread: ThreadId) -> String {
        self.state()
            .thread(thread)
            .map_or_else(String::new, |t| t.title.clone())
    }
}

/// Runs a snapshot shows as ended, less those this batch just ended: a reconnect can bring
/// both in one batch, and that end is still news.
fn seen_at_snapshot<'a>(
    runs: impl Iterator<Item = (RunId, &'a RunStatus)>,
    ended: &[RunId],
) -> Vec<RunId> {
    runs.filter(|(r, s)| matches!(s, RunStatus::Done | RunStatus::Failed) && !ended.contains(r))
        .map(|(r, _)| r)
        .collect()
}

/// A scheduled job's run that finished without finding anything stays quiet. A failed one never does.
pub(super) fn quiet_job_run(found: bool, status: &RunStatus) -> bool {
    *status == RunStatus::Done && !found
}

/// Opens a notification's thread when it's clicked. Called while Crew launches: macOS only
/// hands over the click that launched Crew to a listener that was set by then.
pub fn listen_to_notifications(ws: &Entity<Workspace>, cx: &mut App) {
    let ws = ws.downgrade();
    cx.on_system_notification_response(move |response, cx| {
        let Some(thread) = thread_of(&response.tag) else {
            return;
        };
        // GPUI calls this outside an update, which is what runs deferred calls.
        ws.update(cx, |ws, cx| ws.windows.go_to(thread, cx)).ok();
    });
}

#[cfg(test)]
mod tests {
    use crew_core::agent::Runtime;
    use crew_core::ids::{AgentId, RunId, ThreadId};
    use crew_core::store::ApprovalKind;

    use crew_core::event::RunStatus;

    use super::{ask_body, quiet_job_run, seen_at_snapshot, thread_of};

    #[test]
    fn a_run_ending_in_the_snapshots_batch_is_still_news() {
        let (old, new, live) = (RunId::new(), RunId::new(), RunId::new());
        let runs = [
            (old, RunStatus::Done),
            (new, RunStatus::Done),
            (live, RunStatus::Working),
        ];
        assert_eq!(
            seen_at_snapshot(runs.iter().map(|(r, s)| (*r, s)), &[new]),
            vec![old]
        );
    }

    #[test]
    fn a_job_run_that_failed_is_told_even_if_it_found_nothing() {
        assert!(quiet_job_run(false, &RunStatus::Done));
        assert!(!quiet_job_run(true, &RunStatus::Done));
        assert!(!quiet_job_run(false, &RunStatus::Failed));
    }

    #[test]
    fn an_ask_reads_as_its_card() {
        let name = |_: AgentId| "Sentinel".to_string();
        let bash = ApprovalKind::Permission {
            tool: "Bash".into(),
            input: serde_json::json!({"command": "cargo test"}),
            tool_use_id: None,
        };
        assert_eq!(
            ask_body(&bash, &Runtime::ClaudeCode, name),
            "Bash: cargo test"
        );
        let blocked = ApprovalKind::Blocked {
            tool: "Bash".into(),
            input: serde_json::json!({"command": "ls -la"}),
            reason: String::new(),
            another_way: false,
        };
        assert_eq!(
            ask_body(&blocked, &Runtime::ClaudeCode, name),
            "Claude's safety check stopped Bash: ls -la"
        );
        assert_eq!(
            ask_body(&blocked, &Runtime::Gemini, name),
            "Gemini stopped Bash: ls -la"
        );
        let handoff = ApprovalKind::Handoff {
            from: AgentId(uuid::Uuid::nil()),
            to: AgentId(uuid::Uuid::nil()),
            brief: "\nReview the diff\nthen merge".into(),
            paused: false,
        };
        assert_eq!(
            ask_body(&handoff, &Runtime::ClaudeCode, name),
            "Wants to bring in Sentinel: Review the diff"
        );
        assert_eq!(
            ask_body(
                &crate::model::tests::ask_kind(false),
                &Runtime::ClaudeCode,
                name
            ),
            "Wants to ask supakit: Is the day in UTC?"
        );
    }

    #[test]
    fn a_tag_names_its_thread() {
        let thread = ThreadId(uuid::Uuid::new_v4());
        let tag = super::ask_tag(crew_core::ids::ApprovalId(uuid::Uuid::new_v4()), thread);
        assert_eq!(thread_of(&tag), Some(thread));
        assert_eq!(thread_of("nonsense"), None);
    }
}
