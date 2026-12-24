use std::path::Path;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::ask::{AskState, NewAsk, Reads};
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, AskId, ProjectId, RunId, ThreadId};
use crew_core::store::{ApprovalKind, ApprovalStatus, Author, Store};

fn spec(name: &str, runtime: Runtime, mode: PermissionMode) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: String::new(),
        runtime,
        model: String::new(),
        instructions: String::new(),
        permission_mode: mode,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 20,
        effort: None,
        compact_at: None,
    }
}

struct Two {
    store: Store,
    here: ProjectId,
    there: ProjectId,
    thread: ThreadId,
    forge: AgentId,
    scout: AgentId,
    run: RunId,
}

fn two() -> Two {
    let store = Store::open_in_memory().unwrap();
    let here = store
        .create_project("supapulse", Path::new("/work/a"), "main")
        .unwrap();
    let there = store
        .create_project("supakit", Path::new("/work/b"), "main")
        .unwrap();
    let c = store.create_channel(here, "general").unwrap();
    store.create_channel(there, "general").unwrap();
    let forge = store
        .create_agent(&spec("Forge", Runtime::ClaudeCode, PermissionMode::Auto))
        .unwrap();
    let scout = store
        .create_agent(&spec(
            "Scout",
            Runtime::ClaudeCode,
            PermissionMode::ReadOnly,
        ))
        .unwrap();
    let thread = store.create_thread(c, "Wrong day").unwrap();
    let run = store.create_run(thread, forge).unwrap();
    Two {
        store,
        here,
        there,
        thread,
        forge,
        scout,
        run,
    }
}

impl Two {
    fn ask(&self, work: bool) -> AskId {
        self.store
            .create_ask(&NewAsk {
                run: self.run,
                to_project: self.there,
                to_agent: self.scout,
                work,
                body: "What day?".into(),
                retry_of: None,
            })
            .unwrap()
    }

    fn send(&self, ask: AskId, to: Option<ThreadId>) -> (ThreadId, RunId) {
        let c = self.store.channels(self.there).unwrap()[0].id;
        let t = to.unwrap_or_else(|| self.store.create_thread(c, "Question").unwrap());
        let r = self.store.create_run(t, self.scout).unwrap();
        assert!(self.store.send_ask(ask, t, r).unwrap());
        (t, r)
    }
}

#[test]
fn an_ask_is_kept_with_both_ends() {
    let w = two();
    let id = w.ask(false);
    let ask = w.store.ask(id).unwrap();
    assert_eq!(ask.state, AskState::Pending);
    assert_eq!((ask.from_thread, ask.from_run), (w.thread, w.run));
    assert_eq!((ask.from_agent, ask.to_agent), (w.forge, w.scout));
    assert_eq!((ask.from_project, ask.to_project), (w.here, w.there));
    assert_eq!(ask.from_name, "supapulse");
    assert_eq!(ask.from_title, "Wrong day");
    assert_eq!(ask.to_name, "supakit");
    assert_eq!(ask.body, "What day?");
    assert!(!ask.work && ask.sent_at.is_none() && !ask.retried);

    let (t, r) = w.send(id, None);
    let ask = w.store.ask(id).unwrap();
    assert_eq!(ask.state, AskState::Waiting);
    assert_eq!((ask.to_thread, ask.to_run), (Some(t), Some(r)));
    assert!(ask.sent_at.is_some());
    assert_eq!(w.store.run(r).unwrap().ask, Some(id));
    assert_eq!(w.store.thread(t).unwrap().ask, Some(id));
    assert_eq!(w.store.run(w.run).unwrap().ask, None);
    assert_eq!(w.store.asks(w.thread).unwrap(), vec![ask]);
}

#[test]
fn an_ask_ends_only_once() {
    let w = two();
    let id = w.ask(false);
    let (_, r) = w.send(id, None);
    assert!(w.store.end_ask(id, AskState::Answered, None).unwrap());
    assert!(!w.store.end_ask(id, AskState::Failed, Some("late")).unwrap());
    assert!(
        !w.store.send_ask(id, w.thread, r).unwrap(),
        "an ended ask can't be sent"
    );
    let ask = w.store.ask(id).unwrap();
    assert_eq!((ask.state, ask.reason), (AskState::Answered, None));
    assert!(ask.ended_at.is_some());
}

#[test]
fn runs_that_follow_from_an_asked_run_belong_to_the_ask() {
    let w = two();
    let id = w.ask(true);
    let (t, r) = w.send(id, None);
    let handed = w.store.create_handoff_run(t, w.forge, r).unwrap();
    let retried = w.store.create_retry_run(t, w.forge, handed).unwrap();
    assert_eq!(w.store.run(handed).unwrap().ask, Some(id));
    assert_eq!(w.store.run(retried).unwrap().ask, Some(id));
    let own = w.store.create_run(t, w.forge).unwrap();
    assert_eq!(w.store.run(own).unwrap().ask, None);
}

#[test]
fn a_follow_up_goes_to_the_same_agents_question_thread() {
    let w = two();
    let find = || w.store.ask_thread(w.thread, w.there, w.scout).unwrap();
    assert_eq!(find(), None);
    w.send(w.ask(true), None);
    assert_eq!(find(), None, "work has a thread of its own");
    let (t, _) = w.send(w.ask(false), None);
    assert_eq!(find(), Some(t));
    assert_eq!(
        w.store.ask_thread(w.thread, w.there, w.forge).unwrap(),
        None
    );
    w.store.set_thread_archived(t, true).unwrap();
    assert_eq!(find(), None);
}

#[test]
fn only_sent_questions_and_work_count() {
    let w = two();
    let denied = w.ask(false);
    w.store.end_ask(denied, AskState::Denied, None).unwrap();
    assert_eq!(w.store.asks_sent(w.thread).unwrap(), 0);
    w.send(w.ask(false), None);
    w.send(w.ask(true), None);
    assert_eq!(w.store.asks_sent(w.thread).unwrap(), 2);
}

#[test]
fn open_asks_are_the_unfinished_ones() {
    let w = two();
    let (a, b, c) = (w.ask(false), w.ask(false), w.ask(false));
    w.send(b, None);
    w.store.end_ask(c, AskState::Denied, None).unwrap();
    let open: Vec<_> = w.store.open_asks().unwrap().iter().map(|a| a.id).collect();
    assert_eq!(open, [a, b]);
}

#[test]
fn an_outcome_whose_run_never_started_is_undelivered() {
    let w = two();
    let id = w.ask(false);
    w.send(id, None);
    w.store.end_ask(id, AskState::Answered, None).unwrap();
    let message = w
        .store
        .add_ask_message(w.thread, "Monday.", w.run, None, id)
        .unwrap();
    assert_eq!(w.store.message(message).unwrap().ask, Some(id));
    assert_eq!(w.store.message(message).unwrap().author, Author::System);
    let reply = w.store.create_run(w.thread, w.forge).unwrap();
    w.store.set_ask_outcome(id, message, Some(reply)).unwrap();
    let undelivered = || w.store.undelivered_asks().unwrap().len();
    assert_eq!(undelivered(), 0, "it still waits its turn");
    w.store
        .set_run_status(reply, RunStatus::Interrupted)
        .unwrap();
    assert_eq!(undelivered(), 1);
    let again = w.store.create_run(w.thread, w.forge).unwrap();
    w.store.set_ask_outcome(id, message, Some(again)).unwrap();
    w.store
        .start_run(again, &Runtime::ClaudeCode, "s1")
        .unwrap();
    w.store
        .set_run_status(again, RunStatus::Interrupted)
        .unwrap();
    assert_eq!(undelivered(), 0, "its session read it");
}

#[test]
fn trying_again_marks_the_first_ask() {
    let w = two();
    let first = w.ask(false);
    let again = w
        .store
        .create_ask(&NewAsk {
            run: w.run,
            to_project: w.there,
            to_agent: w.scout,
            work: false,
            body: "What day?".into(),
            retry_of: Some(first),
        })
        .unwrap();
    assert!(w.store.ask(first).unwrap().retried);
    assert!(!w.store.ask(again).unwrap().retried);
}

#[test]
fn asking_is_on_until_turned_off_which_clears_the_list() {
    let w = two();
    assert!(w.store.asks_on(w.here).unwrap());
    w.store.allow_asks(w.here, w.there, true).unwrap();
    w.store.allow_asks(w.here, w.there, true).unwrap();
    assert_eq!(w.store.asks_allowed(w.here).unwrap(), [w.there]);
    assert_eq!(w.store.asks_allowed(w.there).unwrap(), [], "one direction");
    w.store.allow_asks(w.here, w.there, false).unwrap();
    assert_eq!(w.store.asks_allowed(w.here).unwrap(), []);

    w.store.allow_asks(w.here, w.there, true).unwrap();
    w.store.set_asks_on(w.here, false).unwrap();
    assert!(!w.store.asks_on(w.here).unwrap());
    w.store.set_asks_on(w.here, true).unwrap();
    assert!(w.store.asks_on(w.here).unwrap());
    assert_eq!(w.store.asks_allowed(w.here).unwrap(), []);
}

#[test]
fn a_removed_project_is_no_longer_allowed() {
    let w = two();
    w.store.allow_asks(w.here, w.there, true).unwrap();
    w.store.remove_project(w.there).unwrap();
    assert_eq!(w.store.asks_allowed(w.here).unwrap(), []);
}

#[test]
fn a_read_only_agent_answers_until_one_is_chosen() {
    let w = two();
    let answerer = || w.store.answerer(w.there, Reads::ALL).unwrap();
    assert_eq!(answerer(), Some(w.scout));
    w.store.set_answerer(w.there, w.forge).unwrap();
    assert_eq!(answerer(), Some(w.forge));
    w.store.delete_agent(w.forge).unwrap();
    assert_eq!(answerer(), Some(w.scout), "a deleted one doesn't answer");
    w.store.delete_agent(w.scout).unwrap();
    assert_eq!(answerer(), None);
}

#[test]
fn an_agent_that_cant_be_held_to_reading_never_answers() {
    let w = two();
    let gem = w
        .store
        .create_agent(&spec("Gem", Runtime::Gemini, PermissionMode::ReadOnly))
        .unwrap();
    w.store.set_answerer(w.there, gem).unwrap();
    assert_eq!(
        w.store.answerer(w.there, Reads::ALL).unwrap(),
        Some(w.scout)
    );
    w.store.delete_agent(w.scout).unwrap();
    assert_eq!(
        w.store.answerer(w.there, Reads::ALL).unwrap(),
        Some(w.forge)
    );
}

#[test]
fn a_grok_agent_answers_only_while_its_config_can_be_read() {
    let w = two();
    let grace = w
        .store
        .create_agent(&spec("Grace", Runtime::Grok, PermissionMode::ReadOnly))
        .unwrap();
    w.store.set_answerer(w.there, grace).unwrap();
    assert_eq!(w.store.answerer(w.there, Reads::ALL).unwrap(), Some(grace));
    let no_grok = Reads {
        grok: false,
        ..Reads::ALL
    };
    assert_eq!(w.store.answerer(w.there, no_grok).unwrap(), Some(w.scout));
}

#[test]
fn a_codex_agent_answers_only_while_its_sandbox_holds() {
    let w = two();
    let cody = w
        .store
        .create_agent(&spec("Cody", Runtime::Codex, PermissionMode::ReadOnly))
        .unwrap();
    w.store.set_answerer(w.there, cody).unwrap();
    let no_codex = Reads {
        codex: false,
        ..Reads::ALL
    };
    assert_eq!(w.store.answerer(w.there, Reads::ALL).unwrap(), Some(cody));
    assert_eq!(w.store.answerer(w.there, no_codex).unwrap(), Some(w.scout));
}

#[test]
fn work_starts_on_an_agent_that_may_change_files() {
    let w = two();
    let nova = w
        .store
        .create_agent(&spec("Nova", Runtime::Codex, PermissionMode::EditFiles))
        .unwrap();
    let worker = |asker| w.store.worker(w.there, asker).unwrap();
    assert_eq!(worker(w.forge), Some(w.forge));
    assert_eq!(worker(nova), Some(nova));
    assert_eq!(worker(w.scout), Some(w.forge));
    w.store.set_answerer(w.there, nova).unwrap();
    assert_eq!(worker(w.forge), Some(nova));
}

#[test]
fn a_card_keeps_the_text_the_user_changed() {
    let t = two();
    let ask = t.ask(false);
    let kind = ApprovalKind::Ask {
        ask,
        from: t.forge,
        to: t.scout,
        project: "supakit".into(),
        body: "Why?".into(),
        work: false,
        asked: 0,
        agents: vec![t.scout],
    };
    let card = t.store.create_approval(t.thread, t.run, &kind).unwrap();
    assert_eq!(t.store.approval(card).unwrap().kind, kind);
    let decided = t
        .store
        .decide_approval(card, ApprovalStatus::Approved, Some("Which day?".into()))
        .unwrap();
    let ApprovalKind::Ask { body, .. } = decided.kind else {
        panic!("not an ask");
    };
    assert_eq!(body, "Which day?");
}

#[test]
fn steered_and_handed_on_runs_count_as_one_ask() {
    let w = two();
    let c = w.store.channels(w.there).unwrap()[0].id;
    let thread = w.store.create_thread(c, "Work").unwrap();
    let first = w.store.create_run(thread, w.scout).unwrap();
    let ask = w.ask(true);
    w.store.send_ask(ask, thread, first).unwrap();
    let next = w.store.create_run(thread, w.scout).unwrap();
    w.store.pass_ask(first, next).unwrap();
    let handed = w.store.create_handoff_run(thread, w.forge, next).unwrap();
    let ids: Vec<RunId> = w
        .store
        .ask_runs(ask)
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, [first, next, handed]);
    for (run, cost) in [(first, 10), (next, 20), (handed, 30)] {
        let spend = crew_core::event::Spend {
            cost_micros: Some(cost),
            ..Default::default()
        };
        w.store.save_reported_spend(run, &spend).unwrap();
    }
    assert_eq!(w.store.ask(ask).unwrap().cost_micros, Some(60));

    w.store.end_ask(ask, AskState::Closed, None).unwrap();
    let own = w.store.create_run(thread, w.scout).unwrap();
    w.store.pass_ask(next, own).unwrap();
    assert_eq!(w.store.run(own).unwrap().ask, None, "it had ended");
}
