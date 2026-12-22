//! Compact and Start fresh: what an agent keeps of its session in a thread.

use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ThreadId};
use crew_core::scheduler::Job;
use crew_core::store::{RunFilter, StoredRun};

use crate::service::{Db, Service};

pub(crate) const COMPACT: &str = "/compact";
pub(crate) const NO_SESSION: &str = "There is no session to compact here yet.";

impl Service {
    pub(crate) fn compact_context(&self, thread: ThreadId, agent: AgentId) -> Result<(), String> {
        {
            // The state lock keeps a run from being queued meanwhile.
            let mut state = self.state();
            let mut db = self.db();
            let spec = db.store.agent(agent).map_err(|e| e.to_string())?.spec;
            if !spec.runtime.compacts() {
                return Err(format!(
                    "{} can't compact when asked.",
                    spec.runtime.label()
                ));
            }
            idle_runs(&db, thread, agent, &spec.name)?;
            db.store
                .resumable_run(thread, agent, &spec.runtime)
                .map_err(|e| e.to_string())?
                .ok_or(NO_SESSION)?;
            let run = db
                .store
                .create_compact_run(thread, agent)
                .map_err(|e| e.to_string())?;
            self.publish_status(&mut db, thread, run, RunStatus::Queued);
            state.scheduler.enqueue(Job {
                run,
                thread,
                agent,
                prompt: COMPACT.into(),
            });
        }
        self.start_ready();
        Ok(())
    }

    pub(crate) fn start_fresh(&self, thread: ThreadId, agent: AgentId) -> Result<(), String> {
        let _state = self.state();
        let mut db = self.db();
        let spec = db.store.agent(agent).map_err(|e| e.to_string())?.spec;
        let runs = idle_runs(&db, thread, agent, &spec.name)?;
        let last = runs.last().ok_or("It hasn't worked here yet.")?;
        db.store
            .set_fresh_start(thread, agent, Some(last.ord))
            .map_err(|e| e.to_string())?;
        self.thread_changed(&mut db, thread)
    }

    pub(crate) fn undo_start_fresh(&self, thread: ThreadId, agent: AgentId) -> Result<(), String> {
        let _state = self.state();
        let mut db = self.db();
        let spec = db.store.agent(agent).map_err(|e| e.to_string())?.spec;
        let after = db
            .store
            .thread(thread)
            .map_err(|e| e.to_string())?
            .fresh_after(agent)
            .ok_or("There is nothing to undo.")?;
        let starting = runs_of(&db, thread, agent)?
            .iter()
            .any(|r| r.ord > after && r.job.is_none() && r.status == RunStatus::Working);
        let began = db
            .store
            .resumable_run(thread, agent, &spec.runtime)
            .map_err(|e| e.to_string())?
            .is_some();
        if starting || began {
            return Err("It has started fresh already.".into());
        }
        db.store
            .set_fresh_start(thread, agent, None)
            .map_err(|e| e.to_string())?;
        self.thread_changed(&mut db, thread)
    }
}

/// Oldest first.
fn runs_of(db: &Db, thread: ThreadId, agent: AgentId) -> Result<Vec<StoredRun>, String> {
    let filter = RunFilter {
        status: None,
        thread: Some(thread),
    };
    let mut runs = db.store.runs(filter).map_err(|e| e.to_string())?;
    runs.retain(|r| r.agent == agent);
    runs.sort_by_key(|r| r.ord);
    Ok(runs)
}

/// The agent's runs in a live thread, refused while one is working or queued.
fn idle_runs(
    db: &Db,
    thread: ThreadId,
    agent: AgentId,
    name: &str,
) -> Result<Vec<StoredRun>, String> {
    db.store
        .ensure_thread_live(thread)
        .map_err(|e| e.to_string())?;
    let runs = runs_of(db, thread, agent)?;
    if runs
        .iter()
        .any(|r| matches!(r.status, RunStatus::Queued | RunStatus::Working))
    {
        return Err(format!("Wait until {name}'s run here ends."));
    }
    Ok(runs)
}
