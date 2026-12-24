use super::*;
use crew_core::ids::JobId;
use crew_core::schedule::Repeat;
use crew_core::store::{Missed, NewJob, OnAsk, StoredChannel, Tell};

#[tokio::test(flavor = "multi_thread")]
async fn no_answer_says_why_and_can_be_asked_again() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    for (text, why) in [
        ("BREAK it", "Scout stopped with an error."),
        ("MUTE it", "Scout gave no answer."),
    ] {
        let asked = ask(&d, &mut c, &chat, text).await;
        c.call(answer(asked.approval.unwrap(), true)).await.unwrap();
        let failed = c.until_state(AskState::Failed).await;
        assert_eq!(failed.reason.as_deref(), Some(why));
        until_ended(&mut c, failed.reply_run.unwrap()).await;
        assert_eq!(
            d.prompts().pop().unwrap(),
            format!("No answer from the project supakit: {why} Go on without it.")
        );
    }
    let (messages, asks) = backlog(&d, chat.thread).await;
    let said = messages
        .iter()
        .find(|m| Some(m.id) == asks[0].outcome)
        .unwrap();
    assert_eq!(
        said.body,
        "supakit didn't answer: Scout stopped with an error."
    );

    let sent = asks.len();
    c.call(Request::RetryAsk { ask: asks[1].id }).await.unwrap();
    let again = c
        .until_ask("the second try", |a| !asks.iter().any(|b| b.id == a.id))
        .await;
    assert_eq!((again.state, again.approval), (AskState::Waiting, None));
    assert_eq!(again.body, "MUTE it");
    c.until_state(AskState::Failed).await;
    assert_eq!(
        c.call(Request::RetryAsk { ask: asks[1].id })
            .await
            .unwrap_err(),
        "That was asked again already."
    );
    assert_eq!(backlog(&d, chat.thread).await.1.len(), sent + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn trying_work_again_shows_its_card() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let asked = ask_with(&d, &mut c, &chat, |run| work(run, "BREAK it")).await;
    c.call(answer(asked.approval.unwrap(), true)).await.unwrap();
    let failed = c.until_state(AskState::Failed).await;
    c.call(Request::RetryAsk { ask: failed.id }).await.unwrap();
    let again = c.until_state(AskState::Pending).await;
    assert_eq!(pending(&mut c).await[0].id, again.approval.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_answer_tells_the_asker() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let asked = ask(&d, &mut c, &chat, "When? HOLD-b").await;
    c.call(answer(asked.approval.unwrap(), true)).await.unwrap();
    let waiting = c.until_state(AskState::Waiting).await;
    d.until_calls(2).await;
    c.call(Request::StopRun {
        run: waiting.to_run.unwrap(),
    })
    .await
    .unwrap();
    let failed = c.until_state(AskState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some("Scout was stopped."));
    until_ended(&mut c, failed.reply_run.unwrap()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_or_archiving_the_asking_thread_ends_the_question() {
    for archive in [false, true] {
        let d = Daemon::start().await;
        let mut c = d.client().await;
        let chat = setup(&d, &mut c).await;
        let waiting = under_way(&d, &mut c, &chat).await;
        let thread = chat.thread;
        c.call(match archive {
            true => Request::ArchiveThread {
                thread,
                archived: true,
            },
            false => Request::StopThread { thread },
        })
        .await
        .unwrap();
        let closed = c.until_state(AskState::Closed).await;
        assert_eq!(closed.reply_run, None);
        let ended = until_ended(&mut c, waiting.to_run.unwrap()).await;
        assert_eq!(ended.status, RunStatus::Stopped);
        assert_eq!(runs(&mut c).await.len(), 2, "archive {archive}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_asking_run_closes_its_card() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let run = post(&mut c, chat.thread, "@Forge go HOLD-a").await;
    c.call(question(run, "When?")).await.unwrap();
    c.call(Request::StopRun { run }).await.unwrap();
    c.until_state(AskState::Closed).await;
    assert_eq!(pending(&mut c).await, []);
    until_ended(&mut c, run).await;
    assert_eq!(runs(&mut c).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_all_leaves_nothing_waiting() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let waiting = under_way(&d, &mut c, &chat).await;
    c.call(Request::StopAll).await.unwrap();
    c.until_state(AskState::Closed).await;
    until_ended(&mut c, waiting.to_run.unwrap()).await;
    assert_eq!(runs(&mut c).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn writing_while_it_waits_changes_nothing() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    under_way(&d, &mut c, &chat).await;
    let run = post(&mut c, chat.thread, "Anything yet?").await;
    until_ended(&mut c, run).await;
    d.release("b");
    let done = c.until_state(AskState::Answered).await;
    until_ended(&mut c, done.reply_run.unwrap()).await;
    let prompts = d.prompts();
    assert_eq!(prompts.len(), 4);
    assert!(prompts[2].ends_with("Anything yet?"));
    assert!(!prompts[2].contains("asks this"));
    assert!(prompts[3].starts_with("Scout in the project supakit answered"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_card_survives_a_restart() {
    let mut d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let asked = ask(&d, &mut c, &chat, "When?").await;
    d.stop().await;
    d.serve().await;
    let mut c = d.client().await;
    c.call(Request::Subscribe {
        thread: chat.thread,
    })
    .await
    .unwrap();
    c.call(answer(asked.approval.unwrap(), true)).await.unwrap();
    let done = c.until_state(AskState::Answered).await;
    until_ended(&mut c, done.reply_run.unwrap()).await;
    assert_eq!(d.calls().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_during_the_answer_tells_the_asker_once() {
    let mut d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let waiting = under_way(&d, &mut c, &chat).await;
    d.stop().await;
    for _ in 0..2 {
        d.serve().await;
        d.until_calls(3).await;
        let mut c = d.client().await;
        let (_, asks) = backlog(&d, chat.thread).await;
        assert_eq!(asks[0].state, AskState::Failed);
        assert_eq!(asks[0].reason.as_deref(), Some("Crew restarted."));
        until_ended(&mut c, asks[0].reply_run.unwrap()).await;
        let old = until_ended(&mut c, waiting.to_run.unwrap()).await;
        assert_eq!(old.status, RunStatus::Interrupted);
        d.stop().await;
    }
    assert_eq!(d.calls().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_given_just_before_a_crash_is_passed_on_once() {
    let mut d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let waiting = under_way(&d, &mut c, &chat).await;
    d.stop().await;
    {
        let store = d.store();
        let run = waiting.to_run.unwrap();
        store.set_run_status(run, RunStatus::Done).unwrap();
        let by = Author::Agent(chat.scout);
        store
            .add_message(waiting.to_thread.unwrap(), by, "Monday!", Some(run))
            .unwrap();
    }
    for _ in 0..2 {
        d.serve().await;
        let calls = d.until_calls(3).await;
        assert!(calls[2].last().unwrap().contains("Monday!"));
        let mut c = d.client().await;
        let (_, asks) = backlog(&d, chat.thread).await;
        assert_eq!(asks[0].state, AskState::Answered);
        until_ended(&mut c, asks[0].reply_run.unwrap()).await;
        d.stop().await;
    }
    assert_eq!(d.calls().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_the_asker_never_started_on_is_given_again() {
    let mut d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    under_way(&d, &mut c, &chat).await;
    // Forge is busy with something else when the answer comes, so its next run is only queued.
    std::fs::remove_file(d.dir().join("a")).unwrap();
    post(&mut c, chat.thread, "@Forge more HOLD-a").await;
    d.until_calls(3).await;
    d.release("b");
    let done = c.until_state(AskState::Answered).await;
    d.stop().await;
    d.serve().await;
    let calls = d.until_calls(4).await;
    assert!(calls[3].last().unwrap().contains("Monday, see config.toml"));
    let mut c = d.client().await;
    let (_, asks) = backlog(&d, chat.thread).await;
    assert_ne!(asks[0].reply_run, done.reply_run);
    until_ended(&mut c, asks[0].reply_run.unwrap()).await;
    d.stop().await;
    let store = d.store();
    let filter = RunFilter {
        status: None,
        thread: Some(chat.thread),
    };
    assert_eq!(store.runs(filter).unwrap().len(), 4);
    d.serve().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(d.calls().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_agent_or_removed_project_is_said() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let first = ask(&d, &mut c, &chat, "When?").await;
    c.call(Request::DeleteAgent { agent: chat.scout })
        .await
        .unwrap();
    let failed = c.until_state(AskState::Failed).await;
    assert_eq!(
        (failed.id, failed.reason.as_deref()),
        (first.id, Some("Scout was deleted."))
    );
    until_ended(&mut c, failed.reply_run.unwrap()).await;
    assert_eq!(pending(&mut c).await, []);

    let second = ask(&d, &mut c, &chat, "Now?").await;
    c.call(Request::RemoveProject { project: chat.kit })
        .await
        .unwrap();
    let failed = c.until_state(AskState::Failed).await;
    assert_eq!(
        (failed.id, failed.reason.as_deref()),
        (second.id, Some("The project was removed."))
    );
    until_ended(&mut c, failed.reply_run.unwrap()).await;
    let cards: Vec<StoredApproval> = c
        .ok(Request::ListApprovals {
            thread: Some(chat.thread),
        })
        .await;
    assert!(cards.iter().all(|a| a.status != ApprovalStatus::Pending));
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_the_asking_project_ends_its_question() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let waiting = under_way(&d, &mut c, &chat).await;
    c.call(Request::RemoveProject {
        project: chat.pulse,
    })
    .await
    .unwrap();
    c.until_state(AskState::Closed).await;
    let ended = until_ended(&mut c, waiting.to_run.unwrap()).await;
    assert_eq!(ended.status, RunStatus::Stopped);
    assert_eq!(runs(&mut c).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_agent_reads_an_answer_as_information_too() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    answered(&d, &mut c, &chat, "When?").await;
    let run = post(&mut c, chat.thread, "@Luna what now?").await;
    until_ended(&mut c, run).await;
    let prompt = d.prompts().pop().unwrap();
    assert!(
        prompt.contains(&format!(
            "{NOTE}\n<answer>\nMonday, see config.toml\n</answer>"
        )),
        "{prompt}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_goes_on_in_the_session_of_the_job_that_asked() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    let job = nightly(&mut c, &chat, OnAsk::Wait).await;
    c.call(Request::RunJobNow { job }).await.unwrap();
    d.until_calls(1).await;
    let run = runs(&mut c).await[0].clone();
    c.call(Request::Subscribe { thread: run.thread })
        .await
        .unwrap();
    c.call(question(run.id, "Which day?")).await.unwrap();
    let ask = c.until_ask("the ask", |a| a.from_run == run.id).await;
    d.release("a");
    let run = until_ended(&mut c, run.id).await;
    c.call(answer(ask.approval.unwrap(), true)).await.unwrap();
    let done = c.until_state(AskState::Answered).await;
    let reply = until_ended(&mut c, done.reply_run.unwrap()).await;
    assert_eq!(reply.session_id, run.session_id);
}

async fn nightly(c: &mut Client, chat: &Chat, on_ask: OnAsk) -> JobId {
    let channels: Vec<StoredChannel> = c
        .ok(Request::ListChannels {
            project: chat.pulse,
        })
        .await;
    c.ok(Request::CreateJob {
        job: NewJob {
            name: "Nightly".into(),
            body: "check it HOLD-a".into(),
            skill: None,
            model_override: None,
            agent: chat.forge,
            channel: channels[0].id,
            repeat: Repeat::Daily {
                at: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            },
            tell: Tell::EveryRun,
            on_ask,
            missed: Missed::Skip,
            enabled: false,
        },
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_denies_asks_gets_the_tool_only_when_no_card_would_come() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let chat = setup(&d, &mut c).await;
    d.release("a");
    let job = nightly(&mut c, &chat, OnAsk::Deny).await;
    let has = async |c: &mut Client, n: usize| {
        c.call(Request::RunJobNow { job }).await.unwrap();
        let calls = d.until_calls(n).await;
        timeout(WAIT, async {
            while runs(c).await.iter().any(|r| r.ended_at.is_none()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        ["--allowedTools", "--mcp-config", "--append-system-prompt"]
            .map(|flag| after(&calls[n - 1], flag).contains("ask_project"))
    };
    assert_eq!(has(&mut c, 1).await, [false; 3]);

    let asked = ask(&d, &mut c, &chat, "When?").await;
    c.call(Request::AnswerAsk {
        approval: asked.approval.unwrap(),
        allow: true,
        always: true,
        text: None,
        agent: None,
    })
    .await
    .unwrap();
    let done = c.until_state(AskState::Answered).await;
    until_ended(&mut c, done.reply_run.unwrap()).await;
    let n = d.calls().len() + 1;
    assert_eq!(has(&mut c, n).await, [true; 3]);
}
