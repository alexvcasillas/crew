//! Same lock order as the rest of the service: `state` before `db`.

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::claude::{retry_prompt, retry_prompt_by, retry_rule};
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ApprovalId, RunId, ThreadId};
use crew_core::policy::{self, Decision, PolicyInputs};
use crew_core::scheduler::Job;
use crew_core::store::{
    ApprovalKind, ApprovalStatus, Author, Store, StoreError, StoredApproval, StoredThread,
    another_way_text, blocked_text_for, handoff_ask_text, paused_text, permission_text, stopper,
};
use crew_proto::{PermissionAnswer, ServerMsg};
use tokio::sync::oneshot;

use crate::service::{Db, Service, State};

const RUN_STOPPED: &str = "The run was stopped.";
/// A day, in minutes.
const BLOCKED_TTL_MINUTES: u32 = 24 * 60;
const ONLY_READS: &str = "You can only read here.";
const DECLINED: &str = "The user declined this.";

pub(crate) struct PermissionWait {
    /// The approval made for the ask, or `None` if the run was stopping
    /// and the answer is already in `answer`.
    pub(crate) approval: Option<ApprovalId>,
    pub(crate) answer: oneshot::Receiver<PermissionAnswer>,
}

pub(crate) fn cancel_stale_permissions(store: &Store) -> Result<(), StoreError> {
    for approval in store.pending_approvals(None)? {
        if matches!(approval.kind, ApprovalKind::Permission { .. }) {
            store.decide_approval(approval.id, ApprovalStatus::Cancelled, None)?;
        }
    }
    Ok(())
}

fn store_err(e: StoreError) -> String {
    e.to_string()
}

fn spec_of(agents: &[(AgentId, AgentSpec)], id: AgentId) -> Result<&AgentSpec, StoreError> {
    agents
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, spec)| spec)
        .ok_or(StoreError::NotFound("agent"))
}

struct HandoffReq {
    thread: ThreadId,
    run: RunId,
    from: AgentId,
    to: AgentId,
    brief: String,
}

fn running(state: &State, run: RunId) -> bool {
    state
        .live
        .get(&run)
        .is_some_and(|(_, handle)| !handle.is_stopped())
}

impl Service {
    /// A run that is stopping, or of a job that denies asks, is denied at once.
    pub(crate) fn ask_permission(
        &self,
        run: RunId,
        tool: &str,
        input: serde_json::Value,
        tool_use_id: Option<String>,
    ) -> Result<PermissionWait, String> {
        let (tx, rx) = oneshot::channel();
        let mut state = self.state();
        if state.live.contains_key(&run) && !running(&state, run) {
            let _ = tx.send(stopped_answer());
            return Ok(PermissionWait {
                approval: None,
                answer: rx,
            });
        }
        if !running(&state, run) {
            return Err("That run isn't running.".into());
        }
        let mut db = self.db();
        let stored = db.store.run(run).map_err(store_err)?;
        let refused = if crate::asks::only_answers(&db.store, run) {
            Some(ONLY_READS)
        } else {
            crate::jobs::denies_asks(&db, &stored).then_some(crate::jobs::JOB_DENIED)
        };
        if let Some(why) = refused {
            let _ = tx.send(PermissionAnswer {
                allow: false,
                message: Some(why.into()),
            });
            return Ok(PermissionWait {
                approval: None,
                answer: rx,
            });
        }
        let agents = db.store.agents().map_err(store_err)?;
        let name = spec_of(&agents, stored.agent)
            .map_err(store_err)?
            .name
            .clone();
        let body = permission_text(&name, tool, &input);
        let kind = ApprovalKind::Permission {
            tool: tool.to_string(),
            input,
            tool_use_id,
        };
        let id = db
            .store
            .create_approval(stored.thread, run, &kind)
            .map_err(store_err)?;
        self.publish_approval(&mut db, id).map_err(store_err)?;
        self.add_approval_message(&mut db, stored.thread, &body, run, id)
            .map_err(store_err)?;
        state.waiting.insert(id, tx);
        Ok(PermissionWait {
            approval: Some(id),
            answer: rx,
        })
    }

    /// For an ask nobody waits for any more (crew-mcp went away, or Claude gave up). Does nothing once decided.
    pub(crate) fn abandon_permission(&self, id: ApprovalId) {
        let mut state = self.state();
        let mut db = self.db();
        state.waiting.remove(&id);
        let pending = db
            .store
            .approval(id)
            .is_ok_and(|a| a.status == ApprovalStatus::Pending);
        if !pending {
            return;
        }
        let result = db
            .store
            .decide_approval(id, ApprovalStatus::Cancelled, None)
            .and_then(|cancelled| {
                let (thread, run) = (cancelled.thread, cancelled.run);
                self.publish(
                    &mut db,
                    thread,
                    ServerMsg::Approval {
                        thread,
                        approval: cancelled,
                    },
                );
                let agents = db.store.agents_with_deleted()?;
                let agent = db.store.run(run)?.agent;
                let name = spec_of(&agents, agent)?.name.clone();
                let body = format!("{name} stopped waiting for permission.");
                self.add_approval_message(&mut db, thread, &body, run, id)
            });
        if let Err(e) = result {
            crate::service::log(format!("couldn't cancel an abandoned ask: {e}"));
        }
    }

    /// Only if the run's agent is a Claude agent in `Auto` mode, or a Grok or Gemini agent that edits. Nothing
    /// waits on it: the run already went on or ended. A call you answered yourself is left out.
    pub(crate) fn note_blocked(
        &self,
        run: RunId,
        tool: &str,
        input: serde_json::Value,
        reason: String,
    ) {
        let mut db = self.db();
        if crate::asks::only_answers(&db.store, run) {
            return;
        }
        let result = (|| -> Result<(), StoreError> {
            let stored = db.store.run(run)?;
            let agents = db.store.agents_with_deleted()?;
            let spec = spec_of(&agents, stored.agent)?;
            let blocks = match spec.runtime {
                Runtime::ClaudeCode => spec.permission_mode == PermissionMode::Auto,
                Runtime::Grok | Runtime::Gemini => spec.permission_mode.edits(),
                Runtime::Codex => false,
            };
            if !blocks {
                return Ok(());
            }
            let answered = db.store.approvals(stored.thread)?.iter().any(|a| {
                a.run == run
                    && matches!(&a.kind, ApprovalKind::Permission { tool: t, input: i, .. }
                        if t == tool && *i == input)
            });
            if answered {
                return Ok(());
            }
            let body = blocked_text_for(&spec.runtime, &spec.name, tool, &input);
            let kind = ApprovalKind::Blocked {
                tool: tool.to_string(),
                input,
                reason,
                another_way: false,
            };
            let id = db.store.create_approval(stored.thread, run, &kind)?;
            self.publish_approval(&mut db, id)?;
            self.add_approval_message(&mut db, stored.thread, &body, run, id)?;
            Ok(())
        })();
        if let Err(e) = result {
            crate::service::log(format!("couldn't note a blocked call of run {run}: {e}"));
        }
    }

    /// It waits behind whatever runs in the thread, the stopped run included.
    fn queue_retry(
        &self,
        state: &mut State,
        db: &mut Db,
        approval: &StoredApproval,
        tool: &str,
        input: &serde_json::Value,
        rules: Vec<String>,
    ) -> Result<RunId, StoreError> {
        let stopped = db.store.run(approval.run)?;
        let agent = stopped.agent;
        let thread = approval.thread;
        let run = db.store.create_retry_run(thread, agent, approval.run)?;
        let prompt = match stopper(&stopped.runtime) {
            Some(cli) => retry_prompt_by(cli, tool, input),
            None => retry_prompt(tool, input),
        };
        self.publish_status(db, thread, run, RunStatus::Queued);
        state.scheduler.enqueue(Job {
            run,
            thread,
            agent,
            prompt,
        });
        state.retry_rules.insert(run, rules);
        Ok(run)
    }

    pub(crate) fn handoff(&self, run: RunId, agent: &str, brief: String) -> Result<String, String> {
        let text = {
            let mut state = self.state();
            if !running(&state, run) {
                return Err("That run isn't running.".into());
            }
            let mut db = self.db();
            if crate::asks::only_answers(&db.store, run) {
                return Err("You can only answer the question here.".into());
            }
            let stored = db.store.run(run).map_err(store_err)?;
            let agents = db.store.agents().map_err(store_err)?;
            let wanted = agent.trim().trim_start_matches('@');
            let to = agents
                .iter()
                .find(|(_, spec)| spec.name.eq_ignore_ascii_case(wanted))
                .map(|(id, _)| *id)
                .ok_or_else(|| format!("There's no agent named {wanted}."))?;
            if to == stored.agent {
                return Err("You can't hand off to yourself.".into());
            }
            state.handed.entry(run).or_default().push(to);
            let req = HandoffReq {
                thread: stored.thread,
                run,
                from: stored.agent,
                to,
                brief,
            };
            self.request_handoff(&mut state, &mut db, &agents, req)
                .map_err(store_err)?
        };
        self.start_ready();
        Ok(text)
    }

    /// Each agent the reply mentions, minus those the run already handed off to with the tool, gets
    /// the reply as its brief.
    pub(crate) fn reply_handoffs(
        &self,
        state: &mut State,
        db: &mut Db,
        run: RunId,
        agent: AgentId,
        reply: &str,
        handed: &[AgentId],
    ) -> Result<(), StoreError> {
        let agents = db.store.agents()?;
        let names: Vec<&str> = agents.iter().map(|(_, a)| a.name.as_str()).collect();
        let me = spec_of(&agents, agent)?.name.clone();
        let thread = db.store.run(run)?.thread;
        for name in policy::mentions_in_reply(reply, &names, &me) {
            let Some((to, _)) = agents.iter().find(|(_, a)| a.name == name) else {
                continue;
            };
            if handed.contains(to) {
                continue;
            }
            let req = HandoffReq {
                thread,
                run,
                from: agent,
                to: *to,
                brief: reply.to_string(),
            };
            self.request_handoff(state, db, &agents, req)?;
        }
        Ok(())
    }

    fn request_handoff(
        &self,
        state: &mut State,
        db: &mut Db,
        agents: &[(AgentId, AgentSpec)],
        req: HandoffReq,
    ) -> Result<String, StoreError> {
        let from_spec = spec_of(agents, req.from)?;
        let from_name = from_spec.name.clone();
        let to_name = spec_of(agents, req.to)?.name.clone();
        let (thread, run) = (req.thread, req.run);
        let row = db.store.thread(thread)?;
        let inputs = policy_inputs(db, &row, Some(from_spec))?;
        match policy::decide(&inputs) {
            Decision::Ask => {
                let id = self.ask_handoff(db, req, false)?;
                let body = handoff_ask_text(&from_name, &to_name);
                self.add_approval_message(db, thread, &body, run, id)?;
                Ok(format!("Asked the user to approve bringing in {to_name}."))
            }
            Decision::Run => {
                db.store.bump_handoffs_used(thread)?;
                self.thread_changed_or_log(db, thread);
                let queued = db.store.create_handoff_run(thread, req.to, run)?;
                let body = format!("{from_name} brought in {to_name}.");
                self.add_message(db, thread, Author::System, &body, Some(run))?;
                self.queue_handoff(state, db, thread, queued, req.to, req.brief);
                Ok(format!("{to_name} will pick this up after you finish."))
            }
            Decision::Pause { budget } => {
                let id = self.ask_handoff(db, req, true)?;
                self.add_approval_message(db, thread, &paused_text(budget), run, id)?;
                Ok("This thread used its handoffs. Asked the user whether to continue.".into())
            }
        }
    }

    fn ask_handoff(
        &self,
        db: &mut Db,
        req: HandoffReq,
        paused: bool,
    ) -> Result<ApprovalId, StoreError> {
        let kind = ApprovalKind::Handoff {
            from: req.from,
            to: req.to,
            brief: req.brief,
            paused,
        };
        let id = db.store.create_approval(req.thread, req.run, &kind)?;
        self.publish_approval(db, id)?;
        Ok(id)
    }

    /// It waits behind whatever runs in the thread now.
    fn queue_handoff(
        &self,
        state: &mut State,
        db: &mut Db,
        thread: ThreadId,
        run: RunId,
        to: AgentId,
        brief: String,
    ) {
        self.publish_status(db, thread, run, RunStatus::Queued);
        state.scheduler.enqueue(Job {
            run,
            thread,
            agent: to,
            prompt: brief,
        });
    }

    pub(crate) fn decide(
        &self,
        id: ApprovalId,
        approve: bool,
        brief: Option<String>,
    ) -> Result<(), String> {
        let asked = self.db().store.approval(id).map_err(store_err)?;
        if matches!(asked.kind, ApprovalKind::Ask { .. }) {
            return self.answer_ask(id, approve, false, brief, None);
        }
        {
            let mut state = self.state();
            let mut db = self.db();
            let current = db.store.approval(id).map_err(store_err)?;
            if current.status != ApprovalStatus::Pending {
                return Err("That request was already answered.".into());
            }
            // A retry may make only the one call. One no rule matches exactly is retried with
            // none: the prompt names it and says the user approved it.
            let rules = match &current.kind {
                ApprovalKind::Blocked { tool, input, .. } if approve => {
                    let runtime = db.store.run(current.run).map_err(store_err)?.runtime;
                    if let Some(why) = crew_core::grok::cant_retry(&runtime, tool, input) {
                        return Err(why.into());
                    }
                    // Grok's adapter splits the command into its own exact rules.
                    let command = input.get("command").and_then(serde_json::Value::as_str);
                    match command {
                        Some(c) if runtime == Runtime::Grok && tool == "Bash" => {
                            Some(vec![format!("Bash({c})")])
                        }
                        _ => Some(retry_rule(tool, input).into_iter().collect()),
                    }
                }
                _ => None,
            };
            let gone = match &current.kind {
                ApprovalKind::Handoff { to, .. } if approve => Some(*to),
                ApprovalKind::Blocked { .. } if approve => {
                    Some(db.store.run(current.run).map_err(store_err)?.agent)
                }
                _ => None,
            };
            if let Some(agent) = gone {
                let agent = db.store.agent(agent).map_err(store_err)?;
                if agent.deleted_at.is_some() {
                    return Err(format!(
                        "{} was deleted. {} this instead.",
                        agent.spec.name,
                        if matches!(current.kind, ApprovalKind::Blocked { .. }) {
                            "Dismiss"
                        } else {
                            "Decline"
                        }
                    ));
                }
            }
            // The handoff's own changes come first, so if one fails the
            // approval stays pending.
            let queued = match &current.kind {
                ApprovalKind::Handoff {
                    from, to, paused, ..
                } if approve => Some(
                    self.approve_handoff(&mut db, &current, *from, *to, *paused)
                        .map_err(store_err)?,
                ),
                ApprovalKind::Blocked { tool, input, .. } if approve => Some(
                    self.queue_retry(
                        &mut state,
                        &mut db,
                        &current,
                        tool,
                        input,
                        rules.unwrap_or_default(),
                    )
                    .map_err(store_err)?,
                ),
                _ => None,
            };
            let status = if approve {
                ApprovalStatus::Approved
            } else {
                ApprovalStatus::Declined
            };
            let decided = db
                .store
                .decide_approval(id, status, brief)
                .map_err(store_err)?;
            self.publish(
                &mut db,
                decided.thread,
                ServerMsg::Approval {
                    thread: decided.thread,
                    approval: decided.clone(),
                },
            );
            match decided.kind {
                ApprovalKind::Blocked { .. } | ApprovalKind::Ask { .. } => {}
                ApprovalKind::Permission { .. } => {
                    if let Some(tx) = state.waiting.remove(&id) {
                        let message = (!approve).then(|| DECLINED.to_string());
                        // The ask may have gone away with its connection.
                        let _ = tx.send(PermissionAnswer {
                            allow: approve,
                            message,
                        });
                    }
                }
                ApprovalKind::Handoff {
                    from, to, brief, ..
                } => {
                    let agents = db.store.agents_with_deleted().map_err(store_err)?;
                    let to_name = spec_of(&agents, to).map_err(store_err)?.name.clone();
                    let body = match queued {
                        Some(run) => {
                            let from_name = spec_of(&agents, from).map_err(store_err)?.name.clone();
                            self.queue_handoff(&mut state, &mut db, decided.thread, run, to, brief);
                            format!("{from_name} brought in {to_name}.")
                        }
                        None => format!("Declined {to_name}."),
                    };
                    let noted =
                        self.add_approval_message(&mut db, decided.thread, &body, decided.run, id);
                    self.answer_ended(&mut state, &mut db, decided.run, false);
                    noted.map_err(store_err)?;
                }
            }
        }
        self.start_ready();
        Ok(())
    }

    /// Closes the card, then posts, as the user, a message asking the stopped call's agent to
    /// find another way. Closing first, under the lock, lets only one answer through.
    pub(crate) fn ask_another_way(&self, id: ApprovalId) -> Result<(), String> {
        let (thread, text) = {
            let mut db = self.db();
            let current = db.store.approval(id).map_err(store_err)?;
            if current.status != ApprovalStatus::Pending {
                return Err("That request was already answered.".into());
            }
            let ApprovalKind::Blocked {
                tool,
                input,
                reason,
                ..
            } = &current.kind
            else {
                return Err("Only a stopped call can be asked about.".into());
            };
            let stopped = db.store.run(current.run).map_err(store_err)?;
            let agent = db.store.agent(stopped.agent).map_err(store_err)?;
            if agent.deleted_at.is_some() {
                return Err(format!(
                    "{} was deleted. Dismiss this instead.",
                    agent.spec.name
                ));
            }
            let text = another_way_text(&stopped.runtime, &agent.spec.name, tool, input, reason);
            let decided = db
                .store
                .ask_another_way(id)
                .map_err(|_| "That request was already answered.".to_string())?;
            let thread = decided.thread;
            self.publish(
                &mut db,
                thread,
                ServerMsg::Approval {
                    thread,
                    approval: decided,
                },
            );
            (thread, text)
        };
        self.post_message(thread, &text, None, None).map(drop)
    }

    /// Saves what an approved handoff changes: one more in the budget if
    /// it was paused, one more used, and a new run of `to`. Returns that run.
    fn approve_handoff(
        &self,
        db: &mut Db,
        approval: &StoredApproval,
        from: AgentId,
        to: AgentId,
        paused: bool,
    ) -> Result<RunId, StoreError> {
        let thread = approval.thread;
        if paused {
            // One more, so exactly this handoff runs.
            let agents = db.store.agents_with_deleted()?;
            let row = db.store.thread(thread)?;
            let inputs = policy_inputs(db, &row, Some(spec_of(&agents, from)?))?;
            let raised = policy::budget(&inputs).saturating_add(1);
            db.store
                .set_thread_handoff(thread, row.handoff_policy, Some(raised))?;
        }
        db.store.bump_handoffs_used(thread)?;
        self.thread_changed_or_log(db, thread);
        db.store.create_handoff_run(thread, to, approval.run)
    }

    pub(crate) fn allow_more_handoffs(&self, thread: ThreadId, n: u32) -> Result<(), StoreError> {
        let mut db = self.db();
        let row = db.store.thread(thread)?;
        let budget = policy::budget(&policy_inputs(&db, &row, None)?);
        db.store
            .set_thread_handoff(thread, row.handoff_policy, Some(budget.saturating_add(n)))?;
        let thread = db.store.thread(thread)?;
        self.publish_global(&mut db, ServerMsg::ThreadChanged { thread });
        Ok(())
    }

    /// Handoff asks stay: they are about work after the run.
    pub(crate) fn cancel_permissions(&self, state: &mut State, db: &mut Db, run: RunId) {
        let pending = match db.store.pending_approvals(None) {
            Ok(pending) => pending,
            Err(e) => {
                crate::service::log(format!("couldn't read the asks of run {run}: {e}"));
                return;
            }
        };
        for approval in pending {
            if approval.run != run || !matches!(approval.kind, ApprovalKind::Permission { .. }) {
                continue;
            }
            match db
                .store
                .decide_approval(approval.id, ApprovalStatus::Cancelled, None)
            {
                Ok(cancelled) => self.publish(
                    db,
                    cancelled.thread,
                    ServerMsg::Approval {
                        thread: cancelled.thread,
                        approval: cancelled,
                    },
                ),
                Err(e) => crate::service::log(format!("couldn't cancel an ask: {e}")),
            }
            if let Some(tx) = state.waiting.remove(&approval.id) {
                let _ = tx.send(stopped_answer());
            }
        }
    }

    /// How long a stopped call waits for you before it is no longer
    /// needed: a day, in units of the time limit's minute.
    pub(crate) fn blocked_ttl(&self) -> std::time::Duration {
        self.minute().saturating_mul(BLOCKED_TTL_MINUTES)
    }

    /// A later run of `agent`, `ended`, went on from where the stopped one left off, so the call is
    /// no longer needed.
    pub(crate) fn expire_blocked_after(
        &self,
        db: &mut Db,
        thread: ThreadId,
        agent: AgentId,
        ended: RunId,
    ) {
        let result = (|| -> Result<(), StoreError> {
            let started = db.store.run(ended)?.started_at;
            for approval in db.store.pending_approvals(Some(thread))? {
                if !matches!(approval.kind, ApprovalKind::Blocked { .. })
                    || approval.run == ended
                    || approval.created_at > started
                    || db.store.run(approval.run)?.agent != agent
                {
                    continue;
                }
                self.cancel_blocked(db, approval.id)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::service::log(format!("couldn't expire stopped calls: {e}"));
        }
    }

    pub(crate) fn expire_old_blocked(&self) {
        let mut db = self.db();
        let ttl = i64::try_from(self.blocked_ttl().as_millis()).unwrap_or(i64::MAX);
        let before = crate::service::now_ms().saturating_sub(ttl);
        let result = (|| -> Result<(), StoreError> {
            for approval in db.store.pending_approvals(None)? {
                if matches!(approval.kind, ApprovalKind::Blocked { .. })
                    && approval.created_at <= before
                {
                    self.cancel_blocked(&mut db, approval.id)?;
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::service::log(format!("couldn't expire old stopped calls: {e}"));
        }
    }

    fn cancel_blocked(&self, db: &mut Db, id: ApprovalId) -> Result<(), StoreError> {
        let cancelled = db
            .store
            .decide_approval(id, ApprovalStatus::Cancelled, None)?;
        let thread = cancelled.thread;
        self.publish(
            db,
            thread,
            ServerMsg::Approval {
                thread,
                approval: cancelled,
            },
        );
        Ok(())
    }

    pub(crate) fn publish_approval(&self, db: &mut Db, id: ApprovalId) -> Result<(), StoreError> {
        let approval = db.store.approval(id)?;
        let thread = approval.thread;
        self.publish(db, thread, ServerMsg::Approval { thread, approval });
        Ok(())
    }
}

pub(crate) fn stopped_answer() -> PermissionAnswer {
    PermissionAnswer {
        allow: false,
        message: Some(RUN_STOPPED.into()),
    }
}

fn policy_inputs(
    db: &Db,
    thread: &StoredThread,
    agent: Option<&AgentSpec>,
) -> Result<PolicyInputs, StoreError> {
    let project = db.store.project_of_thread(thread.id)?;
    let channel = db
        .store
        .channels(project.id)?
        .into_iter()
        .find(|c| c.id == thread.channel)
        .ok_or(StoreError::NotFound("channel"))?;
    // The global limits are the last layer, so they act as the channel's
    // fallback.
    let global = db.store.limits()?;
    Ok(PolicyInputs {
        thread: (thread.handoff_policy, thread.handoff_budget),
        agent: agent.map_or((None, None), |a| (a.handoff_policy, a.handoff_budget)),
        channel: (
            channel.handoff_policy.or(Some(global.handoff_policy)),
            channel.handoff_budget.or(Some(global.handoff_budget)),
        ),
        used: thread.handoffs_used,
    })
}
