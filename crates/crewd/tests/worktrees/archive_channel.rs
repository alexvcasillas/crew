use super::*;

async fn channel(c: &mut Client, project: ProjectId, name: &str) -> ChannelId {
    c.ok(Request::CreateChannel {
        project,
        name: name.into(),
        agents: Vec::new(),
    })
    .await
}

async fn thread(c: &mut Client, channel: ChannelId, title: &str) -> ThreadId {
    let thread: ThreadId = c
        .ok(Request::CreateThread {
            channel,
            title: title.into(),
            first_line: false,
        })
        .await;
    c.call(Request::Subscribe { thread }).await.unwrap();
    thread
}

async fn stored(c: &mut Client, channel: ChannelId, thread: ThreadId) -> StoredThread {
    let threads: Vec<StoredThread> = c.ok(Request::ListThreads { channel }).await;
    threads.into_iter().find(|t| t.id == thread).unwrap()
}

async fn stored_channel(c: &mut Client, project: ProjectId, channel: ChannelId) -> StoredChannel {
    let channels: Vec<StoredChannel> = c.ok(Request::ListChannels { project }).await;
    channels.into_iter().find(|ch| ch.id == channel).unwrap()
}

async fn archive(c: &mut Client, channel: ChannelId, stop_runs: bool) -> Result<(), String> {
    c.call(Request::ArchiveChannel { channel, stop_runs })
        .await
        .map(drop)
}

fn has_branch(root: &Path, branch: &str) -> bool {
    !git(root, &["branch", "--list", branch]).is_empty()
}

#[tokio::test(flavor = "multi_thread")]
async fn archiving_a_channel_frees_clean_worktrees_and_keeps_every_branch() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    let mut app = app_client(&d).await;
    channel(&mut c, s.project, "ops").await;
    let tidy = thread(&mut c, s.channel, "Tidy").await;
    let notes = thread(&mut c, s.channel, "Notes").await;
    for t in [s.thread, tidy, notes] {
        post(&mut c, t, "@Forge fix it").await;
        c.until_status(RunStatus::Done).await;
    }
    let wts = d.home.join("worktrees/demo");
    // Committed: clean, with a commit on its branch.
    git(&wts.join("fix-login"), &["add", "file.txt"]);
    git(&wts.join("fix-login"), &["commit", "-q", "-m", "work"]);
    // Clean with no commits: a discard would delete its branch.
    std::fs::remove_file(wts.join("tidy/file.txt")).unwrap();
    // `notes` keeps its uncommitted file.

    archive(&mut c, s.channel, false).await.unwrap();
    let seen = app
        .until(|m| matches!(m, ServerMsg::ChannelArchived { channel } if channel.id == s.channel))
        .await;
    let Some(ServerMsg::ChannelArchived { channel: sent }) = seen.last() else {
        unreachable!()
    };
    assert!(sent.archived_at.is_some());
    assert!(
        stored_channel(&mut c, s.project, s.channel)
            .await
            .archived_at
            .is_some()
    );

    for (t, dir) in [(s.thread, "fix-login"), (tidy, "tidy")] {
        let got = stored(&mut c, s.channel, t).await;
        assert!(got.archived_at.is_some());
        assert!(got.worktree.is_none(), "{dir} kept its worktree");
        assert!(!wts.join(dir).exists(), "{dir} is still on disk");
        assert!(
            has_branch(&d.root(), &format!("crew/{dir}")),
            "{dir} lost its branch"
        );
    }
    let dirty = stored(&mut c, s.channel, notes).await;
    assert!(dirty.archived_at.is_some());
    assert!(dirty.worktree.is_some());
    assert_eq!(
        std::fs::read_to_string(wts.join("notes/file.txt")).unwrap(),
        "written by the agent\n"
    );
    assert!(has_branch(&d.root(), "crew/notes"));

    c.call(Request::RestoreChannel { channel: s.channel })
        .await
        .unwrap();
    app.until(|m| {
        matches!(m, ServerMsg::ChannelRestored { channel }
            if channel.id == s.channel && channel.archived_at.is_none())
    })
    .await;
    assert!(
        stored_channel(&mut c, s.project, s.channel)
            .await
            .archived_at
            .is_none()
    );
    for t in [s.thread, tidy, notes] {
        assert!(stored(&mut c, s.channel, t).await.archived_at.is_some());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_projects_last_channel_cant_be_archived() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;

    let err = archive(&mut c, s.channel, false).await.unwrap_err();
    assert_eq!(err, "A project needs at least one channel.");

    let ops = channel(&mut c, s.project, "ops").await;
    archive(&mut c, s.channel, false).await.unwrap();
    let err = archive(&mut c, ops, false).await.unwrap_err();
    assert_eq!(err, "A project needs at least one channel.");
    assert!(
        stored_channel(&mut c, s.project, ops)
            .await
            .archived_at
            .is_none()
    );
    // Restoring one makes room again.
    c.call(Request::RestoreChannel { channel: s.channel })
        .await
        .unwrap();
    archive(&mut c, ops, false).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_working_run_is_stopped_only_when_asked() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(session_then_sleep_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    channel(&mut c, s.project, "ops").await;
    post(&mut c, s.thread, "@Forge wait").await;
    c.until(|m| {
        matches!(
            m,
            ServerMsg::Event {
                event: Event::SessionStarted { .. },
                ..
            }
        )
    })
    .await;

    let err = archive(&mut c, s.channel, false).await.unwrap_err();
    assert_eq!(err, "1 run is still working here.");
    assert!(
        stored_channel(&mut c, s.project, s.channel)
            .await
            .archived_at
            .is_none()
    );
    assert!(
        stored(&mut c, s.channel, s.thread)
            .await
            .archived_at
            .is_none()
    );

    archive(&mut c, s.channel, true).await.unwrap();
    let working: Vec<crew_core::store::StoredRun> = c
        .ok(Request::ListRuns {
            status: Some(RunStatus::Working),
        })
        .await;
    assert!(working.is_empty());
    let t = stored(&mut c, s.channel, s.thread).await;
    assert!(t.archived_at.is_some());
    // Stopped first, so its clean worktree is freed too.
    assert!(t.worktree.is_none());
    assert!(!d.home.join("worktrees/demo/fix-login").exists());
    assert!(has_branch(&d.root(), "crew/fix-login"));
}
