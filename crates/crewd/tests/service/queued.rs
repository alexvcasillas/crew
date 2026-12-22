use super::*;

/// The first call writes file.txt, starts its session and waits until stopped. Later calls note
/// whether file.txt is still there and answer with `read_file.jsonl`.
fn first_waits_script(dir: &Path) -> (PathBuf, PathBuf) {
    let path = dir.join("claude-first-waits.sh");
    let log = dir.join("args.log");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             for a in \"$@\"; do printf '%s\\036' \"$a\" >> '{log}'; done\n\
             printf '\\037' >> '{log}'\n\
             if [ ! -e '{mark}' ]; then\n\
             : > '{mark}'\n\
             printf 'written by the agent\\n' > file.txt\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"cwd\":\"/w\",\"session_id\":\"s\",\"model\":\"m\",\"tools\":[]}}'\n\
             exec sleep 60\n\
             fi\n\
             if [ -e file.txt ]; then : > '{kept}'; fi\n\
             exec '{ok}' '{fixture}'\n",
            log = log.display(),
            mark = dir.join("started").display(),
            kept = dir.join("kept").display(),
            ok = fake("claude_ok.sh").display(),
            fixture = fixture("read_file.jsonl").display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    (path, log)
}

struct Queued {
    d: Daemon,
    c: Client,
    dir: TempDir,
    log: PathBuf,
    agent: AgentId,
    thread: ThreadId,
    working: RunId,
}

impl Queued {
    /// Forge is working in the thread and has started its session.
    async fn start() -> Queued {
        let dir = tempfile::tempdir().unwrap();
        let scripts = dir.path().join("scripts");
        std::fs::create_dir(&scripts).unwrap();
        let (script, log) = first_waits_script(&scripts);
        let d = Daemon::start(4, script).await;
        let mut c = d.client().await;
        let (agent, threads) = setup(&mut c, &dir.path().join("repo"), 1).await;
        let thread = threads[0];
        c.call(Request::Subscribe { thread }).await.unwrap();
        c.call(Request::PostMessage {
            thread,
            body: "@Forge wait".into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        })
        .await
        .unwrap();
        let seen = c
            .until(|m| {
                matches!(
                    m,
                    ServerMsg::Event {
                        event: Event::SessionStarted { .. },
                        ..
                    }
                )
            })
            .await;
        let Some(ServerMsg::Event { run: working, .. }) = seen.last().cloned() else {
            unreachable!()
        };
        Queued {
            d,
            c,
            dir,
            log,
            agent,
            thread,
            working,
        }
    }

    async fn queue(&mut self, body: &str) -> (MessageId, RunId) {
        let message: MessageId = self
            .c
            .ok(Request::PostMessage {
                thread: self.thread,
                body: body.into(),
                skill: None,
                model_override: None,
                attachments: vec![],
            })
            .await;
        let seen = self.c.until(|m| is_status(m, RunStatus::Queued)).await;
        let Some(ServerMsg::RunStatus { run, .. }) = seen.last().cloned() else {
            unreachable!()
        };
        (message, run)
    }

    async fn runs(&mut self) -> Vec<StoredRun> {
        self.c.ok(Request::ListRuns { status: None }).await
    }

    /// The thread's messages as a new subscriber gets them, up to `last`.
    async fn backlog(&self, last: &str) -> Vec<StoredMessage> {
        let mut late = self.d.client().await;
        late.call(Request::Subscribe {
            thread: self.thread,
        })
        .await
        .unwrap();
        late.until(|m| matches!(m, ServerMsg::Message { message, .. } if message.body == last))
            .await
            .into_iter()
            .filter_map(|m| match m {
                ServerMsg::Message { message, .. } => Some(message),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_a_queued_message_changes_what_its_run_gets() {
    let mut q = Queued::start().await;
    let (message, run) = q.queue("@Forge first draft").await;

    q.c.call(Request::EditQueued {
        run,
        body: "@Forge second draft".into(),
    })
    .await
    .unwrap();
    let seen =
        q.c.until(|m| matches!(m, ServerMsg::Message { message: got, .. } if got.id == message))
            .await;
    let Some(ServerMsg::Message {
        message: edited, ..
    }) = seen.last()
    else {
        unreachable!()
    };
    assert_eq!(edited.body, "@Forge second draft");
    assert!(edited.edited);

    q.c.call(Request::StopRun { run: q.working }).await.unwrap();
    q.c.until(|m| is_status(m, RunStatus::Done)).await;
    let calls = logged_calls(&q.log);
    assert_eq!(calls.len(), 2);
    let prompt = prompt_of(&calls[1]);
    assert!(prompt.ends_with("@Forge second draft"), "{prompt}");
    assert!(!prompt.contains("first draft"), "{prompt}");
    let stored = q.backlog("@Forge second draft").await;
    assert!(stored.iter().any(|m| m.id == message && m.edited));
}

#[tokio::test(flavor = "multi_thread")]
async fn taking_back_a_queued_message_leaves_no_message_and_no_run() {
    let mut q = Queued::start().await;
    let (message, run) = q.queue("@Forge later").await;

    let body: String = q.c.ok(Request::TakeBack { run }).await;
    assert_eq!(body, "@Forge later");
    let seen =
        q.c.until(|m| matches!(m, ServerMsg::MessageRemoved { message: m, .. } if *m == message))
            .await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMsg::RunRemoved { run: r, .. } if *r == run)),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|m| is_status(m, RunStatus::Stopped)),
        "taken back, not stopped"
    );

    let runs = q.runs().await;
    assert_eq!(runs.iter().map(|r| r.id).collect::<Vec<_>>(), [q.working]);
    q.c.call(Request::StopRun { run: q.working }).await.unwrap();
    q.c.until(|m| is_status(m, RunStatus::Stopped)).await;
    let backlog = q.backlog("Forge stopped.").await;
    assert!(backlog.iter().all(|m| m.id != message), "{backlog:?}");
    assert_eq!(logged_calls(&q.log).len(), 1, "it never ran");
}

#[tokio::test(flavor = "multi_thread")]
async fn steering_stops_the_live_run_and_starts_the_queued_one_in_its_session() {
    let mut q = Queued::start().await;
    let (_, run) = q.queue("@Forge change course").await;

    q.c.call(Request::SteerNow { run }).await.unwrap();
    let seen = q
        .c
        .until(|m| matches!(m, ServerMsg::RunStatus { run: r, status: RunStatus::Done, .. } if *r == run))
        .await;
    assert!(
        seen.iter().any(|m| matches!(
            m,
            ServerMsg::Message { message, .. }
                if message.run == Some(q.working)
                    && message.body == "Stopped to take your new message. Its changes so far are kept."
        )),
        "{seen:?}"
    );
    let runs = q.runs().await;
    let stopped = runs.iter().find(|r| r.id == q.working).unwrap();
    assert_eq!(stopped.status, RunStatus::Stopped);

    let calls = logged_calls(&q.log);
    assert_eq!(calls.len(), 2);
    let session = arg_after(&calls[0], "--session-id").unwrap();
    assert_eq!(arg_after(&calls[1], "--resume"), Some(session));
    let prompt = prompt_of(&calls[1]);
    assert!(prompt.contains(STEERED), "{prompt}");
    assert!(prompt.ends_with("@Forge change course"), "{prompt}");
    assert!(
        q.dir.path().join("scripts/kept").exists(),
        "the stopped run's file is still there"
    );
}

const STEERED: &str = "Your last run was stopped so you could take this message now.";

#[tokio::test(flavor = "multi_thread")]
async fn only_the_next_message_for_the_working_agent_can_steer() {
    let mut q = Queued::start().await;
    let (_, next) = q.queue("@Forge one").await;
    let (_, second) = q.queue("@Forge two").await;

    let refused = q.c.call(Request::SteerNow { run: second }).await;
    assert!(refused.is_err(), "{refused:?}");
    q.c.call(Request::SteerNow { run: next }).await.unwrap();
    q.c.until(|m| matches!(m, ServerMsg::RunStatus { run: r, status: RunStatus::Working, .. } if *r == next))
        .await;
    let runs = q.runs().await;
    let second = runs.iter().find(|r| r.id == second).unwrap();
    assert_eq!(second.status, RunStatus::Queued);
    q.c.call(Request::StopThread { thread: q.thread })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn each_action_refuses_once_the_run_started() {
    let mut q = Queued::start().await;
    let run = q.working;
    for req in [
        Request::EditQueued {
            run,
            body: "@Forge other".into(),
        },
        Request::TakeBack { run },
        Request::SteerNow { run },
    ] {
        assert_eq!(
            q.c.call(req).await,
            Err("Forge already started on this.".to_string())
        );
    }
    let runs = q.runs().await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, RunStatus::Working);
    assert_eq!(runs[0].agent, q.agent);
    q.c.call(Request::StopRun { run }).await.unwrap();
}

impl Queued {
    async fn add_sun(&mut self) {
        let mut sun = forge();
        sun.name = "Sun".into();
        let _: AgentId = self.c.ok(Request::CreateAgent { spec: sun }).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_taken_back_never_reaches_a_later_run() {
    let mut q = Queued::start().await;
    q.add_sun().await;
    let (_, forge_run) = q.queue("@Forge the secret plan").await;
    let (_, sun_run) = q.queue("@Sun look").await;

    let _: String = q.c.ok(Request::TakeBack { run: forge_run }).await;
    q.c.call(Request::StopRun { run: q.working }).await.unwrap();
    q.c.until(|m| matches!(m, ServerMsg::RunStatus { run: r, status: RunStatus::Done, .. } if *r == sun_run))
        .await;
    let calls = logged_calls(&q.log);
    assert_eq!(calls.len(), 2);
    let prompt = prompt_of(&calls[1]);
    assert!(prompt.ends_with("@Sun look"), "{prompt}");
    assert!(!prompt.contains("secret plan"), "{prompt}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_reaches_every_later_run() {
    let mut q = Queued::start().await;
    q.add_sun().await;
    let (_, forge_run) = q.queue("@Forge first draft").await;
    let (_, sun_run) = q.queue("@Sun look").await;

    q.c.call(Request::EditQueued {
        run: forge_run,
        body: "@Forge second draft".into(),
    })
    .await
    .unwrap();
    q.c.call(Request::StopRun { run: q.working }).await.unwrap();
    q.c.until(|m| matches!(m, ServerMsg::RunStatus { run: r, status: RunStatus::Done, .. } if *r == sun_run))
        .await;
    let calls = logged_calls(&q.log);
    assert_eq!(calls.len(), 3);
    let prompt = prompt_of(&calls[2]);
    assert!(prompt.contains("@Forge second draft"), "{prompt}");
    assert!(!prompt.contains("first draft"), "{prompt}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_may_not_change_who_the_message_is_for() {
    let mut q = Queued::start().await;
    q.add_sun().await;
    let (message, run) = q.queue("@Forge first draft").await;

    assert_eq!(
        q.c.call(Request::EditQueued {
            run,
            body: "@Sun first draft".into(),
        })
        .await,
        Err("Take it back to change who it's for.".to_string())
    );
    let stored = q.backlog("@Forge first draft").await;
    assert!(stored.iter().any(|m| m.id == message && !m.edited));
    q.c.call(Request::StopThread { thread: q.thread })
        .await
        .unwrap();
}
