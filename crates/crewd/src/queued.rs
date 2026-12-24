use crew_core::event::RunStatus;
use crew_core::ids::{MessageId, RunId};
use crew_core::scheduler::Job;
use crew_core::store::{Author, RunFilter};
use crew_proto::ServerMsg;

use crate::service::{Service, State};

pub(crate) const STEERED_AWAY: &str =
    "Stopped to take your new message. Its changes so far are kept.";
const STEERED: &str =
    "Your last run was stopped so you could take this message now. Its changes so far are kept.";

/// `asker`: the project whose question or work the stopped run was on.
pub(crate) fn tell_steered(job: &mut Job, asker: Option<String>) {
    let back = asker.map_or(String::new(), |p| {
        format!(" Your final reply still goes back to it, the project {p}.")
    });
    job.prompt = format!("{STEERED}{back}\n\n{}", job.prompt);
}

fn mentioned(body: &str, names: &[&str]) -> Vec<String> {
    let mut known = crew_core::mention::parse_mentions(body, names).0;
    known.sort();
    known.dedup();
    known
}

impl Service {
    pub(crate) fn edit_queued(&self, run: RunId, body: &str) -> Result<(), String> {
        let body = body.trim();
        if body.is_empty() {
            return Err("Write something, or take the message back.".into());
        }
        let mut state = self.state();
        let (message, runs) = self.queued_ask(&state, run)?;
        let mut db = self.db();
        let old = db.store.message(message).map_err(|e| e.to_string())?;
        let agents = db.store.agents().map_err(|e| e.to_string())?;
        let names: Vec<&str> = agents.iter().map(|(_, a)| a.name.as_str()).collect();
        if mentioned(&old.body, &names) != mentioned(body, &names) {
            return Err("Take it back to change who it's for.".into());
        }
        db.store
            .edit_message(message, body)
            .map_err(|e| e.to_string())?;
        for run in &runs {
            if let Some(job) = state.scheduler.queued_mut(*run) {
                job.prompt = body.to_string();
            }
        }
        self.publish_message(&mut db, old.thread, message)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Answers with the message's text.
    pub(crate) fn take_back(&self, run: RunId) -> Result<String, String> {
        let mut state = self.state();
        let (message, runs) = self.queued_ask(&state, run)?;
        let mut db = self.db();
        let stored = db.store.message(message).map_err(|e| e.to_string())?;
        let thread = stored.thread;
        for run in runs {
            let ask = db.store.run(run).ok().and_then(|r| r.ask);
            state.scheduler.remove(run);
            state.pending.remove(&run);
            state.retry_rules.remove(&run);
            state.steering.remove(&run);
            db.store.delete_queued_run(run).map_err(|e| e.to_string())?;
            self.publish(&mut db, thread, ServerMsg::RunRemoved { thread, run });
            if ask.is_some() {
                self.conclude_in(&mut state, &mut db, thread);
            }
        }
        db.store
            .delete_message(message)
            .map_err(|e| e.to_string())?;
        self.publish(
            &mut db,
            thread,
            ServerMsg::MessageRemoved { thread, message },
        );
        drop(db);
        drop(state);
        self.start_ready();
        Ok(stored.body)
    }

    /// The stopped run ends as it does when you stop it; `finish` tells why.
    pub(crate) fn steer_now(&self, run: RunId) -> Result<(), String> {
        let mut state = self.state();
        let Some(job) = state
            .scheduler
            .queued()
            .iter()
            .find(|j| j.run == run)
            .cloned()
        else {
            drop(state);
            return Err(self.not_queued(run));
        };
        let live: Vec<RunId> = state
            .live
            .iter()
            .filter(|(_, (thread, _))| *thread == job.thread)
            .map(|(run, _)| *run)
            .collect();
        let live = {
            let db = self.db();
            live.into_iter()
                .find(|r| db.store.run(*r).is_ok_and(|r| r.agent == job.agent))
        };
        let ahead = state
            .scheduler
            .queued()
            .iter()
            .take_while(|j| j.run != run)
            .any(|j| j.thread == job.thread && j.agent == job.agent);
        let Some(live) = live.filter(|_| !ahead) else {
            drop(state);
            let name = self.agent_name(job.agent);
            return Err(if ahead {
                format!("Only {name}'s next message can start now.")
            } else {
                format!("{name} isn't working in this thread.")
            });
        };
        state.scheduler.promote(run);
        state.steered.insert(live, run);
        state.steering.insert(run);
        self.stop_live(&mut state, live);
        Ok(())
    }

    /// The message a queued run waits on, and its runs, all still queued.
    fn queued_ask(&self, state: &State, run: RunId) -> Result<(MessageId, Vec<RunId>), String> {
        let queued = |run: RunId| state.scheduler.queued().iter().any(|j| j.run == run);
        if !queued(run) {
            return Err(self.not_queued(run));
        }
        let message = state.pending.get(&run).map(|p| p.message);
        let db = self.db();
        let Some(message) =
            message.filter(|m| db.store.message(*m).is_ok_and(|m| m.author == Author::You))
        else {
            return Err("Only a message you sent can be changed.".into());
        };
        let thread = db.store.run(run).map_err(|e| e.to_string())?.thread;
        let asked: Vec<_> = db
            .store
            .runs(RunFilter {
                status: None,
                thread: Some(thread),
            })
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|r| r.message == Some(message))
            .collect();
        drop(db);
        if let Some(started) = asked.iter().find(|r| !queued(r.id)) {
            return Err(self.not_queued(started.id));
        }
        Ok((message, asked.into_iter().map(|r| r.id).collect()))
    }

    fn not_queued(&self, run: RunId) -> String {
        let Ok(stored) = self.db().store.run(run) else {
            return "That message isn't queued anymore.".into();
        };
        if stored.status == RunStatus::Working || !stored.session_id.is_empty() {
            format!("{} already started on this.", self.agent_name(stored.agent))
        } else {
            "That message isn't queued anymore.".into()
        }
    }
}
