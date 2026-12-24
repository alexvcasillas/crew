//! One project's agent asking another project. An ask ends once: `end_ask` and the asker's next run
//! are saved together. Same lock order as the rest of the service: `state` before `db`.

use std::path::PathBuf;

use crew_core::agent::{AgentSpec, Runtime};
use crew_core::ask::{
    self, AskDecision, AskInputs, AskState, FREE_ASKS, NewAsk, Reads, StoredAsk, can_answer,
};
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ApprovalId, AskId, ChannelId, ProjectId, RunId, ThreadId};
use crew_core::scheduler::Job;
use crew_core::store::{
    ApprovalKind, ApprovalStatus, Author, Store, StoreError, StoredMessage, StoredProject,
    StoredRun,
};
use crew_proto::{ProjectAsks, Request, ServerMsg};

use crate::mcp_sources::{codex_reads_only, codex_servers, grok_servers};
use crate::service::{Db, Pending, Reply, Service, State, json, log, same_folder};

const OFF: &str = "Asking other projects is off for this project.";
const CHAIN: &str = "You're already working for another project, so you can't ask a further one.";
const CANT: &str = "That agent can't do this. Pick another.";
const ANSWERED: &str = "That request was already answered.";
const TURNED_OFF: &str = "The user turned asking other projects off.";
const PROJECT_GONE: &str = "The project was removed.";
/// How many project names an error lists.
const LISTED: usize = 10;

type Member = (AgentId, AgentSpec, ChannelId);

fn err(e: StoreError) -> String {
    e.to_string()
}

/// What an ask needs of the agent that gets it.
#[derive(Clone, Copy)]
struct Need {
    work: bool,
    reads: Reads,
}

fn able(need: Need, spec: &AgentSpec) -> bool {
    if need.work {
        spec.permission_mode.edits()
    } else {
        can_answer(&spec.runtime, need.reads)
    }
}

fn members(store: &Store, project: ProjectId, need: Need) -> Result<Vec<Member>, StoreError> {
    let mut all = store.project_agents(project)?;
    all.retain(|(_, spec, _)| able(need, spec));
    Ok(all)
}

fn names<'a>(all: impl Iterator<Item = &'a str>) -> String {
    all.collect::<Vec<_>>().join(", ")
}

fn find_project(
    open: &[StoredProject],
    from: ProjectId,
    wanted: &str,
    folder: Option<&PathBuf>,
) -> Result<StoredProject, String> {
    let is = |p: &&StoredProject| match folder {
        Some(folder) => p.root == *folder || same_folder(&p.root) == *folder,
        None => p.name.eq_ignore_ascii_case(wanted),
    };
    let found: Vec<_> = open.iter().filter(is).collect();
    let others: Vec<_> = found.iter().filter(|p| p.id != from).collect();
    match (others.as_slice(), found.is_empty()) {
        ([one], _) => Ok((**one).clone()),
        ([], false) => Err(format!("You're working in {wanted} already.")),
        ([], true) => {
            let low = wanted.to_lowercase();
            let rest = || {
                open.iter()
                    .filter(|p| p.id != from)
                    .map(|p| p.name.as_str())
            };
            let close = names(rest().filter(|n| {
                let n = n.to_lowercase();
                n.contains(&low) || low.contains(&n)
            }));
            let hint = if close.is_empty() {
                let more = rest().count().saturating_sub(LISTED);
                let more = if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                };
                format!("There are: {}{more}.", names(rest().take(LISTED)))
            } else {
                format!("Close: {close}.")
            };
            Err(format!("There's no other project named {wanted}. {hint}"))
        }
        (many, _) => {
            let roots: Vec<_> = many.iter().map(|p| p.root.display().to_string()).collect();
            Err(format!(
                "Several projects are named {wanted}. Give its folder: {}.",
                roots.join(", ")
            ))
        }
    }
}

fn find_agent(all: &[Member], wanted: &str, need: Need, project: &str) -> Result<AgentId, String> {
    let wanted = wanted.trim().trim_start_matches('@');
    let every = || all.iter().map(|(_, s, _)| s.name.as_str());
    let Some((id, spec, _)) = all
        .iter()
        .find(|(_, s, _)| s.name.eq_ignore_ascii_case(wanted))
    else {
        return Err(format!(
            "There's no agent named {wanted} in {project}. There are: {}.",
            names(every())
        ));
    };
    if able(need, spec) {
        return Ok(*id);
    }
    let can = names(
        all.iter()
            .filter(|(_, s, _)| able(need, s))
            .map(|(_, s, _)| s.name.as_str()),
    );
    Err(if need.work {
        format!("{} can't change files. These can: {can}.", spec.name)
    } else if spec.runtime == Runtime::Codex {
        format!(
            "{} can't answer questions: with the rules and config in ~/.codex, Crew can't hold it to reading. These can answer: {can}.",
            spec.name
        )
    } else if spec.runtime == Runtime::Grok {
        format!(
            "{} can't answer questions: with the config in ~/.grok, Crew can't hold it to reading. These can answer: {can}.",
            spec.name
        )
    } else {
        format!(
            "{} can't answer questions, only work. These can answer: {can}.",
            spec.name
        )
    })
}

fn default_agent(
    store: &Store,
    to: ProjectId,
    need: Need,
    asker: AgentId,
) -> Result<Option<AgentId>, StoreError> {
    if need.work {
        store.worker(to, asker)
    } else {
        store.answerer(to, need.reads)
    }
}

/// How an ask ended, for the asker.
enum End {
    Answer(String),
    Failed(String),
    Denied(&'static str),
}

/// A sent ask, and what is new because of it.
struct Sent {
    channel: Option<ChannelId>,
    thread: ThreadId,
    message: crew_core::ids::MessageId,
    run: RunId,
}

fn send(store: &Store, id: AskId, need: Need) -> Result<Sent, StoreError> {
    let ask = store.ask(id)?;
    store.ensure_project_open(ask.to_project)?;
    let member = members(store, ask.to_project, need)?
        .into_iter()
        .find(|(a, ..)| *a == ask.to_agent);
    let Some((_, _, channel)) = member else {
        return Err(StoreError::Invalid(CANT.into()));
    };
    let old = match ask.work {
        true => None,
        false => store.ask_thread(ask.from_thread, ask.to_project, ask.to_agent)?,
    };
    let (thread, new) = match old {
        Some(thread) => (thread, None),
        None => {
            let what = if ask.work { "Work" } else { "Question" };
            let title = format!("{what} from {}", ask.from_name);
            let thread = store.create_thread_titled(channel, &title, true)?;
            (thread, Some(channel))
        }
    };
    let message = store.add_message(thread, Author::Agent(ask.from_agent), &ask.body, None)?;
    store.set_message_ask(message, id)?;
    let run = store.create_run(thread, ask.to_agent)?;
    store.set_run_request(run, message, None)?;
    if !store.send_ask(id, thread, run)? {
        return Err(StoreError::Invalid(ANSWERED.into()));
    }
    Ok(Sent {
        channel: new,
        thread,
        message,
        run,
    })
}

impl Service {
    pub(crate) fn handle_ask(&self, req: Request) -> Reply {
        match req {
            Request::AskProject {
                run,
                project,
                text,
                changes_files,
                agent,
            } => json(self.ask_project(run, &project, &text, changes_files, agent.as_deref())?),
            Request::AnswerAsk {
                approval,
                allow,
                always,
                text,
                agent,
            } => json(self.answer_ask(approval, allow, always, text, agent)?),
            Request::RetryAsk { ask } => json(self.retry_ask(ask)?),
            Request::ProjectAsks { project } => {
                json(self.project_asks(&self.db(), project).map_err(err)?)
            }
            Request::SetAsksOn { project, on } => json(self.set_asks_on(project, on)?),
            Request::ForgetAllowed { project, to } => {
                let mut db = self.db();
                db.store.allow_asks(project, to, false).map_err(err)?;
                json(self.asks_changed(&mut db, project).map_err(err)?)
            }
            Request::SetAnswerer { project, agent } => {
                let need = self.need(false);
                let mut db = self.db();
                let can = members(&db.store, project, need).map_err(err)?;
                if !can.iter().any(|(a, ..)| *a == agent) {
                    return Err(CANT.into());
                }
                db.store.set_answerer(project, agent).map_err(err)?;
                json(self.asks_changed(&mut db, project).map_err(err)?)
            }
            _ => Err("That isn't about asking a project.".into()),
        }
    }

    fn ask_project(
        &self,
        run: RunId,
        project: &str,
        text: &str,
        work: bool,
        agent: Option<&str>,
    ) -> Result<String, String> {
        let (wanted, text) = (project.trim(), text.trim());
        if text.is_empty() {
            return Err("Write something first.".into());
        }
        // Reads the disk, so before the locks.
        let folder = wanted
            .starts_with('/')
            .then(|| same_folder(&PathBuf::from(wanted)));
        let open = self.db().store.projects().map_err(err)?;
        let from = {
            let db = self.db();
            let thread = db.store.run(run).map_err(err)?.thread;
            db.store.project_of_thread(thread).map_err(err)?
        };
        let need = self.need(work);
        let found = find_project(&open, from.id, wanted, folder.as_ref());
        let told = {
            let mut state = self.state();
            let live = state.live.get(&run);
            if live.is_none_or(|(_, handle)| handle.is_stopped()) {
                return Err("That run isn't running.".into());
            }
            let mut db = self.db();
            let stored = db.store.run(run).map_err(err)?;
            let mut inputs = AskInputs {
                on: db.store.asks_on(from.id).map_err(err)?,
                within_ask: stored.ask.is_some(),
                work,
                sent: db.store.asks_sent(stored.thread).map_err(err)?,
                default_agent: true,
                allowed: false,
            };
            match ask::decide(&inputs) {
                AskDecision::Off => return Err(OFF.into()),
                AskDecision::Chain => return Err(CHAIN.into()),
                AskDecision::Card | AskDecision::Go => {}
            }
            let to = found?;
            db.store.ensure_project_open(to.id).map_err(err)?;
            let default = default_agent(&db.store, to.id, need, stored.agent).map_err(err)?;
            let to_agent = match agent.map(str::trim).filter(|a| !a.is_empty()) {
                Some(name) => {
                    let all = db.store.project_agents(to.id).map_err(err)?;
                    find_agent(&all, name, need, &to.name)?
                }
                None => default.ok_or_else(|| format!("No agent in {} can do this.", to.name))?,
            };
            inputs.default_agent = Some(to_agent) == default;
            inputs.allowed = db
                .store
                .asks_allowed(from.id)
                .map_err(err)?
                .contains(&to.id);
            let new = NewAsk {
                run,
                to_project: to.id,
                to_agent,
                work,
                body: text.to_string(),
                retry_of: None,
            };
            if ask::decide(&inputs) == AskDecision::Go {
                self.ask_now(&mut state, &mut db, &new, need).map_err(err)?;
                format!("Asked {}.", to.name)
            } else if crate::jobs::denies_asks(&db, &stored) {
                return Err(crate::jobs::JOB_DENIED.into());
            } else {
                self.ask_first(&mut db, &new, need).map_err(err)?;
                "Asked the user first.".to_string()
            }
        };
        self.start_ready();
        Ok(format!(
            "{told} End your turn now: the answer starts your next one."
        ))
    }

    /// With a card.
    fn ask_first(&self, db: &mut Db, new: &NewAsk, need: Need) -> Result<(), StoreError> {
        let (id, message) = db.store.in_transaction(|s| {
            let id = s.create_ask(new)?;
            let ask = s.ask(id)?;
            let sent = s.asks_sent(ask.from_thread)?;
            let kind = ApprovalKind::Ask {
                ask: id,
                from: ask.from_agent,
                to: ask.to_agent,
                project: ask.to_name.clone(),
                body: ask.body.clone(),
                work: ask.work,
                asked: if sent >= FREE_ASKS { sent } else { 0 },
                agents: members(s, ask.to_project, need)?
                    .into_iter()
                    .map(|(a, ..)| a)
                    .collect(),
            };
            let approval = s.create_approval(ask.from_thread, ask.from_run, &kind)?;
            s.set_ask_approval(id, approval)?;
            let name = s.agent(ask.from_agent)?.spec.name;
            let body = ask::ask_text(&name, &ask.to_name, ask.work);
            let message =
                s.add_ask_message(ask.from_thread, &body, ask.from_run, Some(approval), id)?;
            Ok((id, message))
        })?;
        let ask = self.publish_ask(db, id)?;
        if let Some(approval) = ask.approval {
            self.publish_approval(db, approval)?;
        }
        self.publish_message(db, ask.from_thread, message)?;
        Ok(())
    }

    /// Without a card.
    fn ask_now(
        &self,
        state: &mut State,
        db: &mut Db,
        new: &NewAsk,
        need: Need,
    ) -> Result<(), StoreError> {
        let (id, message, sent) = db.store.in_transaction(|s| {
            let id = s.create_ask(new)?;
            let ask = s.ask(id)?;
            let name = s.agent(ask.from_agent)?.spec.name;
            let body = format!("{name} asked {}.", ask.to_name);
            let message = s.add_ask_message(ask.from_thread, &body, ask.from_run, None, id)?;
            Ok((id, message, send(s, id, need)?))
        })?;
        let ask = self.start_answer(state, db, id, sent)?;
        self.publish_message(db, ask.from_thread, message)?;
        Ok(())
    }

    fn start_answer(
        &self,
        state: &mut State,
        db: &mut Db,
        id: AskId,
        sent: Sent,
    ) -> Result<StoredAsk, StoreError> {
        let Sent {
            channel,
            thread,
            message,
            run,
        } = sent;
        if let Some(channel) = channel {
            let thread = db.store.thread(thread)?;
            self.publish_global(db, ServerMsg::ThreadCreated { channel, thread });
        }
        let ask = self.publish_ask(db, id)?;
        self.publish_message(db, thread, message)?;
        self.publish_status(db, thread, run, RunStatus::Queued);
        let name = db.store.agent(ask.from_agent)?.spec.name;
        state.scheduler.enqueue(Job {
            run,
            thread,
            agent: ask.to_agent,
            prompt: ask::asked_prompt(
                &name,
                &ask.from_name,
                ask.work,
                &ask.body,
                &db.store.agent(ask.to_agent)?.spec.runtime,
            ),
        });
        let pending = Pending {
            skill: None,
            model_override: None,
            message,
        };
        state.pending.insert(run, pending);
        Ok(ask)
    }

    /// The user's answer to the card.
    pub(crate) fn answer_ask(
        &self,
        approval: ApprovalId,
        allow: bool,
        always: bool,
        text: Option<String>,
        agent: Option<AgentId>,
    ) -> Result<(), String> {
        {
            let mut state = self.state();
            let mut db = self.db();
            let current = db.store.approval(approval).map_err(err)?;
            let ApprovalKind::Ask { ask: id, .. } = current.kind else {
                return Err("That isn't about asking a project.".into());
            };
            if current.status != ApprovalStatus::Pending {
                return Err(ANSWERED.into());
            }
            if !allow {
                self.settle(&mut state, &mut db, id, End::Denied("The user said no."))
                    .map_err(err)?;
            } else {
                let ask = db.store.ask(id).map_err(err)?;
                let need = self.need(ask.work);
                let text = text.map_or(ask.body.clone(), |t| t.trim().to_string());
                if text.is_empty() {
                    return Err("Write something first.".into());
                }
                let agent = agent.unwrap_or(ask.to_agent);
                let can = members(&db.store, ask.to_project, need).map_err(err)?;
                if !can.iter().any(|(a, ..)| *a == agent) {
                    return Err(CANT.into());
                }
                let always = always && !ask.work;
                let sent = db
                    .store
                    .in_transaction(|s| {
                        s.edit_ask(id, agent, &text)?;
                        s.decide_approval(approval, ApprovalStatus::Approved, Some(text.clone()))?;
                        if always {
                            s.allow_asks(ask.from_project, ask.to_project, true)?;
                        }
                        send(s, id, need)
                    })
                    .map_err(err)?;
                self.publish_approval(&mut db, approval).map_err(err)?;
                self.start_answer(&mut state, &mut db, id, sent)
                    .map_err(err)?;
                if always {
                    self.asks_changed(&mut db, ask.from_project).map_err(err)?;
                }
            }
        }
        self.start_ready();
        Ok(())
    }

    /// For a question the click is the user's yes; work shows its card again.
    fn retry_ask(&self, id: AskId) -> Result<(), String> {
        {
            let mut state = self.state();
            let mut db = self.db();
            let ask = db.store.ask(id).map_err(err)?;
            let need = self.need(ask.work);
            if ask.retried {
                return Err("That was asked again already.".into());
            }
            if ask.state != AskState::Failed {
                return Err("Only one that got no answer can be asked again.".into());
            }
            db.store.ensure_thread_live(ask.from_thread).map_err(err)?;
            db.store.ensure_project_open(ask.to_project).map_err(err)?;
            if !db.store.asks_on(ask.from_project).map_err(err)? {
                return Err(OFF.into());
            }
            let asker = db.store.agent(ask.from_agent).map_err(err)?;
            if asker.deleted_at.is_some() {
                return Err(format!("{} was deleted.", asker.spec.name));
            }
            let can = members(&db.store, ask.to_project, need).map_err(err)?;
            let to_agent = match can.iter().any(|(a, ..)| *a == ask.to_agent) {
                true => Some(ask.to_agent),
                false => {
                    default_agent(&db.store, ask.to_project, need, ask.from_agent).map_err(err)?
                }
            };
            let new = NewAsk {
                run: ask.from_run,
                to_project: ask.to_project,
                to_agent: to_agent
                    .ok_or_else(|| format!("No agent in {} can do this.", ask.to_name))?,
                work: ask.work,
                body: ask.body,
                retry_of: Some(id),
            };
            if ask.work {
                self.ask_first(&mut db, &new, need).map_err(err)?;
            } else {
                self.ask_now(&mut state, &mut db, &new, need).map_err(err)?;
            }
            self.publish_ask(&mut db, id).map_err(err)?;
        }
        self.start_ready();
        Ok(())
    }

    /// Ends an ask and starts the asker's next run with the outcome. Does nothing if it had ended.
    fn settle(
        &self,
        state: &mut State,
        db: &mut Db,
        id: AskId,
        end: End,
    ) -> Result<(), StoreError> {
        let ask = db.store.ask(id)?;
        let (ended, reason, body) = match &end {
            End::Answer(reply) => (AskState::Answered, None, reply.clone()),
            End::Failed(why) => (
                AskState::Failed,
                Some(why.as_str()),
                format!("{} didn't answer: {why}", ask.to_name),
            ),
            End::Denied(why) => {
                let name = db.store.agent(ask.from_agent)?.spec.name;
                let body = format!("You didn't let {name} ask {}.", ask.to_name);
                (AskState::Denied, Some(*why), body)
            }
        };
        let saved = db.store.in_transaction(|s| {
            if !s.end_ask(id, ended, reason)? {
                return Ok(None);
            }
            let card = close_card(s, &ask, matches!(end, End::Denied("The user said no.")))?;
            let message =
                s.add_ask_message(ask.from_thread, &body, ask.from_run, ask.approval, id)?;
            let reply = match goes_on(s, &ask)? {
                true => Some(reply_run(s, &ask, message)?),
                false => None,
            };
            s.set_ask_outcome(id, message, reply)?;
            Ok(Some((card, message, reply)))
        })?;
        let Some((card, message, reply)) = saved else {
            return Ok(());
        };
        if let Some(card) = card {
            self.publish_approval(db, card)?;
        }
        self.publish_ask(db, id)?;
        self.publish_message(db, ask.from_thread, message)?;
        if let Some(run) = reply {
            self.queue_reply(state, db, id, run)?;
        }
        Ok(())
    }

    fn queue_reply(
        &self,
        state: &mut State,
        db: &mut Db,
        id: AskId,
        run: RunId,
    ) -> Result<(), StoreError> {
        let ask = db.store.ask(id)?;
        let Some(message) = ask.outcome else {
            return Err(StoreError::NotFound("message"));
        };
        let prompt = match ask.state {
            AskState::Answered => {
                let name = db.store.agent(ask.to_agent)?.spec.name;
                let answer = db.store.message(message)?.body;
                ask::answered_prompt(&ask.to_name, &name, ask.work, &answer)
            }
            _ => ask::unanswered_prompt(&ask.to_name, ask.reason.as_deref().unwrap_or_default()),
        };
        self.publish_status(db, ask.from_thread, run, RunStatus::Queued);
        state.scheduler.enqueue(Job {
            run,
            thread: ask.from_thread,
            agent: ask.from_agent,
            prompt,
        });
        let model_override = db.store.run(run)?.model_override.map(String::from);
        let pending = Pending {
            skill: None,
            model_override,
            message,
        };
        state.pending.insert(run, pending);
        Ok(())
    }

    /// Call when a run ended, or a card to hand it on was answered: ends the ask `run` was on once
    /// nothing goes on with it. `timed_out`: its time limit stopped `run`.
    pub(crate) fn answer_ended(&self, state: &mut State, db: &mut Db, run: RunId, timed_out: bool) {
        let result = db.store.run(run).and_then(|r| match r.ask {
            Some(id) => self.conclude(state, db, id, timed_out.then_some(run)),
            None => Ok(()),
        });
        if let Err(e) = result {
            log(format!("couldn't pass on how run {run} ended: {e}"));
        }
    }

    fn conclude(
        &self,
        state: &mut State,
        db: &mut Db,
        id: AskId,
        timed_out: Option<RunId>,
    ) -> Result<(), StoreError> {
        let ask = db.store.ask(id)?;
        if ask.state != AskState::Waiting {
            return Ok(());
        }
        let runs = db.store.ask_runs(id)?;
        let going = runs
            .iter()
            .find(|r| matches!(r.status, RunStatus::Queued | RunStatus::Working));
        let handing_on = going.is_none() && db.store.ask_handing_on(id)?;
        let last = runs.iter().max_by_key(|r| (r.ended_at, r.ord));
        let Some(mut last) = going.or(last) else {
            return self.settle(state, db, id, End::Failed("Crew restarted.".into()));
        };
        let mut reply = None;
        if going.is_none() && !handing_on {
            reply = good_reply(&db.store, last)?;
            if reply.is_none() {
                // One that handed the work on speaks only for its part.
                let mut beside: Vec<_> = runs
                    .iter()
                    .filter(|r| !runs.iter().any(|next| next.after == Some(r.id)))
                    .collect();
                beside.sort_by_key(|r| std::cmp::Reverse((r.ended_at, r.ord)));
                for run in beside {
                    if let Some(good) = good_reply(&db.store, run)? {
                        (last, reply) = (run, Some(good));
                        break;
                    }
                }
            }
        }
        let on_it = (!handing_on).then_some(last.id);
        if (ask.to_agent, ask.to_run) != (last.agent, on_it) {
            db.store.set_ask_run(id, last.agent, on_it)?;
            if going.is_some() || handing_on {
                self.publish_ask(db, id)?;
            }
        }
        if going.is_some() || handing_on {
            return Ok(());
        }
        let name = db.store.agent(last.agent)?.spec.name;
        let end = match last.status {
            RunStatus::Done => match reply {
                Some(reply) => End::Answer(reply),
                None => End::Failed(format!("{name} gave no answer.")),
            },
            RunStatus::Stopped if timed_out == Some(last.id) => {
                End::Failed(format!("{name} hit its time limit."))
            }
            RunStatus::Stopped => End::Failed(format!("{name} was stopped.")),
            RunStatus::Failed => End::Failed(format!("{name} stopped with an error.")),
            RunStatus::Interrupted | RunStatus::Queued | RunStatus::Working => {
                End::Failed("Crew restarted.".into())
            }
        };
        self.settle(state, db, id, end)
    }

    pub(crate) fn asked_of(&self, run: RunId) -> Option<StoredAsk> {
        let db = self.db();
        let id = db.store.run(run).ok()?.ask?;
        db.store.ask(id).ok()
    }

    /// For runs dropped from the queue. Call `start_ready` once the locks are free.
    pub(crate) fn answers_dropped(&self, state: &mut State, dropped: &[Job]) {
        let mut db = self.db();
        for job in dropped {
            self.answer_ended(state, &mut db, job.run, false);
        }
    }

    /// For cards that were closed in `thread`. Call `start_ready` once the locks are free.
    pub(crate) fn conclude_in(&self, state: &mut State, db: &mut Db, thread: ThreadId) {
        for ask in db.store.open_asks().unwrap_or_default() {
            if ask.to_thread == Some(thread)
                && let Err(e) = self.conclude(state, db, ask.id, None)
            {
                log(format!("couldn't end ask {}: {e}", ask.id));
            }
        }
    }

    /// Ends asks without telling the asker, and stops the questions under way. Work goes on in its
    /// own thread.
    pub(crate) fn close_asks(&self, state: &mut State, which: impl Fn(&StoredAsk) -> bool) {
        let mut stop = Vec::new();
        {
            let mut db = self.db();
            let open = db.store.open_asks().unwrap_or_else(|e| {
                log(format!("couldn't read the open asks: {e}"));
                Vec::new()
            });
            for ask in open.into_iter().filter(|a| which(a)) {
                let closed = db.store.in_transaction(|s| {
                    s.end_ask(ask.id, AskState::Closed, None)?;
                    close_card(s, &ask, false)
                });
                let told = closed.and_then(|card| {
                    if let Some(card) = card {
                        self.publish_approval(&mut db, card)?;
                    }
                    self.publish_ask(&mut db, ask.id)
                });
                if let Err(e) = told {
                    log(format!("couldn't close ask {}: {e}", ask.id));
                }
                stop.extend(ask.to_run.filter(|_| !ask.work));
            }
        }
        for run in stop {
            if state.live.contains_key(&run) {
                self.stop_live(state, run);
            } else if let Some(job) = state.scheduler.remove(run) {
                state.pending.remove(&run);
                if let Err(e) = self.note_dropped(&[job], RunStatus::Stopped) {
                    log(format!("couldn't drop run {run}: {e}"));
                }
            }
        }
    }

    pub(crate) fn asks_of_removed(&self, project: ProjectId) {
        self.asks_gone(
            |a| a.from_project == project,
            |a| a.to_project == project,
            PROJECT_GONE,
        );
    }

    pub(crate) fn asks_of_deleted(&self, agent: AgentId, name: &str) {
        self.asks_gone(
            |a| a.from_agent == agent,
            // Work handed on goes on without it.
            |a| a.to_agent == agent && a.state == AskState::Pending,
            &format!("{name} was deleted."),
        );
    }

    fn asks_gone(
        &self,
        close: impl Fn(&StoredAsk) -> bool,
        fail: impl Fn(&StoredAsk) -> bool,
        why: &str,
    ) {
        {
            let mut state = self.state();
            self.close_asks(&mut state, close);
            let mut db = self.db();
            for ask in db.store.open_asks().unwrap_or_default() {
                if fail(&ask) {
                    let end = End::Failed(why.to_string());
                    self.settle_or_log(&mut state, &mut db, ask.id, end);
                }
            }
        }
        self.start_ready();
    }

    fn settle_or_log(&self, state: &mut State, db: &mut Db, id: AskId, end: End) {
        if let Err(e) = self.settle(state, db, id, end) {
            log(format!("couldn't end ask {id}: {e}"));
        }
    }

    /// After a start: what the last crewd left open is ended, and an outcome no run ever read gets
    /// a new run.
    pub(crate) fn recover_asks(&self) {
        let result = {
            let mut state = self.state();
            let mut db = self.db();
            self.recover(&mut state, &mut db)
        };
        if let Err(e) = result {
            log(format!("couldn't go on with what agents asked: {e}"));
        }
        self.start_ready();
    }

    fn recover(&self, state: &mut State, db: &mut Db) -> Result<(), StoreError> {
        // First, as those ended now get their runs below.
        for ask in db.store.undelivered_asks()? {
            let (Some(message), Some(old)) = (ask.outcome, ask.reply_run) else {
                continue;
            };
            let run = db.store.in_transaction(|s| {
                let run = match goes_on(s, &ask)? {
                    true => Some(reply_run(s, &ask, message)?),
                    false => None,
                };
                s.set_ask_outcome(ask.id, message, run)?;
                Ok(run)
            })?;
            match run {
                Some(run) => self.queue_reply(state, db, ask.id, run)?,
                None => log(format!("run {old} has no thread to go on in")),
            }
        }
        for ask in db.store.open_asks()? {
            match (ask.state, ask.approval) {
                (AskState::Waiting, _) => self.conclude(state, db, ask.id, None)?,
                (AskState::Pending, Some(card))
                    if db.store.approval(card)?.status == ApprovalStatus::Pending => {}
                _ => {
                    db.store.end_ask(ask.id, AskState::Closed, None)?;
                }
            }
        }
        Ok(())
    }

    fn set_asks_on(&self, project: ProjectId, on: bool) -> Result<(), String> {
        {
            let mut state = self.state();
            let mut db = self.db();
            db.store.set_asks_on(project, on).map_err(err)?;
            self.asks_changed(&mut db, project).map_err(err)?;
            let open = if on {
                Vec::new()
            } else {
                db.store.open_asks().map_err(err)?
            };
            for ask in open {
                if ask.from_project == project && ask.state == AskState::Pending {
                    self.settle_or_log(&mut state, &mut db, ask.id, End::Denied(TURNED_OFF));
                }
            }
        }
        self.start_ready();
        Ok(())
    }

    fn project_asks(&self, db: &Db, project: ProjectId) -> Result<ProjectAsks, StoreError> {
        let need = self.need(false);
        Ok(ProjectAsks {
            on: db.store.asks_on(project)?,
            allowed: db.store.asks_allowed(project)?,
            answerer: db.store.answerer(project, need.reads)?,
            agents: members(&db.store, project, need)?
                .into_iter()
                .map(|(a, ..)| a)
                .collect(),
        })
    }

    fn asks_changed(&self, db: &mut Db, project: ProjectId) -> Result<(), StoreError> {
        let asks = self.project_asks(db, project)?;
        self.publish_global(db, ServerMsg::ProjectAsksChanged { project, asks });
        Ok(())
    }

    fn publish_ask(&self, db: &mut Db, id: AskId) -> Result<StoredAsk, StoreError> {
        let ask = db.store.ask(id)?;
        for thread in [Some(ask.from_thread), ask.to_thread].into_iter().flatten() {
            let ask = Box::new(ask.clone());
            self.publish(db, thread, ServerMsg::Ask { ask });
        }
        Ok(ask)
    }

    fn need(&self, work: bool) -> Need {
        let homes = self.cli_homes();
        let reads = if work {
            Reads::ALL
        } else {
            Reads {
                codex: codex_reads_only(&homes) && codex_servers(&homes).unsure.is_none(),
                grok: grok_servers(&[], &homes).unsure.is_none(),
            }
        };
        Need { work, reads }
    }

    /// Whether a run gets the tool. In a job that denies asks, only a question that needs no card
    /// can get through.
    pub(crate) fn can_ask(
        &self,
        db: &Db,
        project: ProjectId,
        run: &StoredRun,
    ) -> Result<bool, StoreError> {
        if run.compact || run.ask.is_some() || !db.store.asks_on(project)? {
            return Ok(false);
        }
        if !crate::jobs::denies_asks(db, run) {
            return Ok(db.store.projects()?.len() > 1);
        }
        if db.store.asks_sent(run.thread)? >= FREE_ASKS {
            return Ok(false);
        }
        let need = self.need(false);
        for to in db.store.asks_allowed(project)? {
            if db.store.answerer(to, need.reads)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn last_reply(store: &Store, run: &StoredRun) -> Result<Option<String>, StoreError> {
    let messages = store.messages(run.thread)?;
    Ok(messages
        .into_iter()
        .rev()
        .find(|m| m.run == Some(run.id) && m.author == Author::Agent(run.agent))
        .map(|m| m.body)
        .filter(|body| !body.trim().is_empty()))
}

fn good_reply(store: &Store, run: &StoredRun) -> Result<Option<String>, StoreError> {
    match run.status {
        RunStatus::Done => last_reply(store, run),
        _ => Ok(None),
    }
}

/// A question's run only reads, whoever answers.
pub(crate) fn only_answers(store: &Store, run: RunId) -> bool {
    let ask = store.run(run).ok().and_then(|r| r.ask);
    ask.is_some_and(|id| store.ask(id).is_ok_and(|a| !a.work))
}

/// The messages as `agent` may read them: what another project's agent wrote is marked, and what the agent
/// was told in the session it goes on in is left out.
pub(crate) fn asks_told(
    store: &Store,
    messages: Vec<StoredMessage>,
    agent: AgentId,
    resuming: bool,
) -> Result<Vec<StoredMessage>, StoreError> {
    let mut out = Vec::with_capacity(messages.len());
    for mut m in messages {
        if let Some(id) = m.ask {
            let ask = store.ask(id)?;
            let outcome = ask.outcome == Some(m.id);
            if m.author != Author::System {
                let from = store.agent(ask.from_agent)?.spec.name;
                let to = store.agent(ask.to_agent)?.spec.name;
                m.body = ask::asked_before(&from, &ask.from_name, &to, ask.work, &m.body);
                m.author = Author::System;
                out.push(m);
                continue;
            }
            if resuming && ask.from_agent == agent {
                let unread = outcome
                    && ask.reply_run.is_some_and(|run| {
                        store.run(run).is_ok_and(|r| {
                            r.session_id.is_empty()
                                && matches!(r.status, RunStatus::Stopped | RunStatus::Failed)
                        })
                    });
                if !unread {
                    continue;
                }
            }
            if outcome && ask.state == AskState::Answered {
                let to = store.agent(ask.to_agent)?.spec.name;
                let from = store.agent(ask.from_agent)?.spec.name;
                m.body = format!(
                    "{to} in the project {} answered {from}. {}",
                    ask.to_name,
                    ask::marked(&m.body)
                );
            }
        }
        out.push(m);
    }
    Ok(out)
}

fn close_card(
    store: &Store,
    ask: &StoredAsk,
    declined: bool,
) -> Result<Option<ApprovalId>, StoreError> {
    let Some(card) = ask.approval else {
        return Ok(None);
    };
    if store.approval(card)?.status != ApprovalStatus::Pending {
        return Ok(None);
    }
    let status = if declined {
        ApprovalStatus::Declined
    } else {
        ApprovalStatus::Cancelled
    };
    store.decide_approval(card, status, None)?;
    Ok(Some(card))
}

fn goes_on(store: &Store, ask: &StoredAsk) -> Result<bool, StoreError> {
    Ok(store.ensure_thread_live(ask.from_thread).is_ok()
        && store.agent(ask.from_agent)?.deleted_at.is_none())
}

/// The asker's next run, on the model it asked with.
fn reply_run(
    store: &Store,
    ask: &StoredAsk,
    message: crew_core::ids::MessageId,
) -> Result<RunId, StoreError> {
    let model = store.run(ask.from_run)?.model_override;
    let run = store.create_run(ask.from_thread, ask.from_agent)?;
    store.set_run_request(run, message, model.as_deref())?;
    Ok(run)
}
