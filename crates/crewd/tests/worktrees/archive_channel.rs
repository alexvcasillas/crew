use super::*;

async fn channel(c: &mut Client, project: ProjectId, name: &str) -> ChannelId {
    c.ok(Request::CreateChannel {
        project,
        name: name.into(),
        agents: Vec::new(),
        own_agents: false,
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
    let ops = channel(&mut c, s.project, "ops").await;
    let elsewhere = thread(&mut c, ops, "Elsewhere").await;
    let others = post_file(&mut c, &d, elsewhere, "").await;
    let tidy = thread(&mut c, s.channel, "Tidy").await;
    let notes = thread(&mut c, s.channel, "Notes").await;
    let mut files = Vec::new();
    for t in [s.thread, tidy, notes] {
        files.push(post_file(&mut c, &d, t, "@Forge fix it").await);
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
    assert!(files.iter().all(|dir| !dir.exists()));
    assert!(others.is_dir(), "another channel's files stay");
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
    let files = post_file(&mut c, &d, s.thread, "@Forge wait").await;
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

    assert!(files.is_dir());

    archive(&mut c, s.channel, true).await.unwrap();
    until_gone(&files).await;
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
    assert!(d.home.join("removing").is_dir(), "it was moved first");
    assert!(has_branch(&d.root(), "crew/fix-login"));
}

async fn freed_or_kept(c: &mut Client, d: &Daemon, s: &Setup, setup_wt: impl FnOnce(&Path)) {
    channel(c, s.project, "ops").await;
    post(c, s.thread, "@Forge fix it").await;
    c.until_status(RunStatus::Done).await;
    let wt = d.home.join("worktrees/demo/fix-login");
    std::fs::remove_file(wt.join("file.txt")).unwrap();
    setup_wt(&wt);
    archive(c, s.channel, false).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_off_the_branch_keeps_the_worktree() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    let mut sha = String::new();
    freed_or_kept(&mut c, &d, &s, |wt| {
        git(wt, &["checkout", "-q", "--detach"]);
        std::fs::write(wt.join("lost.txt"), "work\n").unwrap();
        git(wt, &["add", "lost.txt"]);
        git(wt, &["commit", "-q", "-m", "detached work"]);
        sha = git(wt, &["rev-parse", "HEAD"]);
    })
    .await;
    let wt = d.home.join("worktrees/demo/fix-login");
    assert!(stored(&mut c, s.channel, s.thread).await.worktree.is_some());
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), sha);
}

/// Its other branches may hold commits that are nowhere else.
#[tokio::test(flavor = "multi_thread")]
async fn a_clone_where_the_worktree_was_is_kept() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    let root = d.root();
    freed_or_kept(&mut c, &d, &s, |wt| {
        std::fs::remove_dir_all(wt).unwrap();
        let (from, to) = (root.to_str().unwrap(), wt.to_str().unwrap());
        git(&root, &["clone", "-q", "-b", "crew/fix-login", from, to]);
    })
    .await;
    assert!(d.home.join("worktrees/demo/fix-login/.git").is_dir());
    assert!(stored(&mut c, s.channel, s.thread).await.worktree.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ignored_file_keeps_the_worktree_but_copied_files_dont() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    std::fs::write(d.root().join(".git/info/exclude"), "*.local\n.env\n").unwrap();
    std::fs::write(d.root().join(".env"), "KEY=1\n").unwrap();
    c.call(Request::UpdateProject {
        project: s.project,
        setup_command: None,
        copy_files: vec![".env".into()],
    })
    .await
    .unwrap();
    freed_or_kept(&mut c, &d, &s, |wt| {
        assert!(wt.join(".env").is_file());
        std::fs::write(wt.join("notes.local"), "mine\n").unwrap();
    })
    .await;
    let wt = d.home.join("worktrees/demo/fix-login");
    assert!(stored(&mut c, s.channel, s.thread).await.worktree.is_some());
    assert_eq!(
        std::fs::read_to_string(wt.join("notes.local")).unwrap(),
        "mine\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_copied_files_still_free_the_worktree() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    std::fs::write(d.root().join(".git/info/exclude"), ".env\n").unwrap();
    std::fs::write(d.root().join(".env"), "KEY=1\n").unwrap();
    c.call(Request::UpdateProject {
        project: s.project,
        setup_command: None,
        copy_files: vec![".env".into()],
    })
    .await
    .unwrap();
    freed_or_kept(&mut c, &d, &s, |wt| assert!(wt.join(".env").is_file())).await;
    assert!(stored(&mut c, s.channel, s.thread).await.worktree.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn threads_archived_before_are_left_alone() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    channel(&mut c, s.project, "ops").await;
    post(&mut c, s.thread, "@Forge fix it").await;
    c.until_status(RunStatus::Done).await;
    let wt = d.home.join("worktrees/demo/fix-login");
    std::fs::remove_file(wt.join("file.txt")).unwrap();
    c.call(Request::ArchiveThread {
        thread: s.thread,
        archived: true,
    })
    .await
    .unwrap();

    archive(&mut c, s.channel, false).await.unwrap();
    assert!(stored(&mut c, s.channel, s.thread).await.worktree.is_some());
    assert!(wt.is_dir());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_channel_takes_no_new_work() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    channel(&mut c, s.project, "ops").await;
    archive(&mut c, s.channel, false).await.unwrap();

    let err = c
        .call(Request::CreateThread {
            channel: s.channel,
            title: "More".into(),
            first_line: false,
        })
        .await
        .unwrap_err();
    assert_eq!(err, "That channel is archived.");
    let err = c
        .call(Request::UpdateChannel {
            channel: s.channel,
            name: "general".into(),
            description: "x".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(err, "That channel is archived.");
    let forge = agent_id(&mut c, "Forge").await;
    let err = c
        .call(Request::CreateJob {
            job: new_job(forge, s.channel),
        })
        .await
        .unwrap_err();
    assert_eq!(err, "That channel is archived.");
    let err = c
        .call(Request::PostMessage {
            thread: s.thread,
            body: "@Forge go".into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        })
        .await
        .unwrap_err();
    assert_eq!(err, "That channel is archived.");
}

fn new_job(agent: AgentId, channel: ChannelId) -> crew_core::store::NewJob {
    crew_core::store::NewJob {
        name: "Nightly".into(),
        body: "check".into(),
        skill: None,
        model_override: None,
        agent,
        channel,
        repeat: crew_core::schedule::Repeat::Every {
            minutes: 15,
            days: None,
            window: None,
        },
        tell: crew_core::store::Tell::Changes,
        on_ask: crew_core::store::OnAsk::Wait,
        missed: crew_core::store::Missed::OnceOnWake,
        enabled: true,
    }
}

async fn job_change(app: &mut Client, done: impl Fn(&crew_core::store::StoredJob) -> bool) {
    app.until(|m| matches!(m, ServerMsg::JobChanged { job } if done(job)))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_jobs_pause_with_the_channel_and_come_back_with_it() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    channel(&mut c, s.project, "ops").await;
    let forge = agent_id(&mut c, "Forge").await;
    let mut app = app_client(&d).await;
    let job: crew_core::ids::JobId = c
        .ok(Request::CreateJob {
            job: new_job(forge, s.channel),
        })
        .await;
    // One you paused yourself stays paused.
    let mine: crew_core::ids::JobId = c
        .ok(Request::CreateJob {
            job: crew_core::store::NewJob {
                name: "Weekly".into(),
                enabled: false,
                ..new_job(forge, s.channel)
            },
        })
        .await;

    archive(&mut c, s.channel, false).await.unwrap();
    job_change(&mut app, |j| {
        j.id == job && !j.enabled && j.paused_reason.as_deref() == Some("Channel archived")
    })
    .await;

    c.call(Request::RestoreChannel { channel: s.channel })
        .await
        .unwrap();
    let seen = app
        .until(|m| {
            matches!(m, ServerMsg::JobChanged { job: j }
                if j.id == job && j.enabled && j.paused_reason.is_none() && j.next_due.is_some())
        })
        .await;
    assert!(!seen.iter().any(|m| matches!(m,
        ServerMsg::JobChanged { job: j } if j.id == mine && j.enabled)));
    let ServerMsg::JobChanged { job: back } = seen.last().unwrap() else {
        unreachable!()
    };
    // Its thread comes back with it, so its runs show.
    assert!(
        stored(&mut c, s.channel, back.thread)
            .await
            .archived_at
            .is_none()
    );
}

/// Ignores SIGINT and SIGTERM, so a stop waits for the kill.
fn stubborn_script(dir: &Path) -> PathBuf {
    let path = dir.join("claude-stubborn.sh");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ntrap '' INT TERM\nhead -n 1 '{}'\nsleep 60\n",
            fixture("read_file.jsonl").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_archive_doesnt_hold_up_the_connection() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(stubborn_script(scripts.path())).await;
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

    let started = std::time::Instant::now();
    let id = c
        .send(Request::ArchiveChannel {
            channel: s.channel,
            stop_runs: true,
        })
        .await;
    let answered = timeout(Duration::from_secs(2), c.call(Request::ListProjects)).await;
    assert!(answered.is_ok(), "the connection waited for the archive");
    c.response(id).await.unwrap();
    assert!(
        started.elapsed() > Duration::from_secs(3),
        "the stop wasn't slow"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn uncommitted_work_in_a_build_folder_keeps_the_worktree() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    std::fs::create_dir_all(d.root().join("vendor")).unwrap();
    std::fs::write(d.root().join("vendor/lib.txt"), "v1\n").unwrap();
    git(&d.root(), &["add", "vendor/lib.txt"]);
    git(&d.root(), &["commit", "-q", "-m", "vendor"]);
    c.call(Request::SetBuildFolders {
        project: s.project,
        folders: Some(vec!["vendor".into()]),
    })
    .await
    .unwrap();
    freed_or_kept(&mut c, &d, &s, |wt| {
        std::fs::write(wt.join("vendor/lib.txt"), "patched\n").unwrap();
        std::fs::write(wt.join("vendor/new.txt"), "mine\n").unwrap();
    })
    .await;
    let wt = d.home.join("worktrees/demo/fix-login");
    assert!(stored(&mut c, s.channel, s.thread).await.worktree.is_some());
    assert_eq!(
        std::fs::read_to_string(wt.join("vendor/lib.txt")).unwrap(),
        "patched\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("vendor/new.txt")).unwrap(),
        "mine\n"
    );
}

async fn job_thread(app: &mut Client, job: crew_core::ids::JobId) -> ThreadId {
    let seen = app
        .until(|m| matches!(m, ServerMsg::JobChanged { job: j } if j.id == job))
        .await;
    match seen.last() {
        Some(ServerMsg::JobChanged { job }) => job.thread,
        _ => unreachable!(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_you_paused_comes_back_with_its_thread_but_stays_off() {
    let scripts = tempfile::tempdir().unwrap();
    let d = Daemon::start(writing_script(scripts.path())).await;
    let mut c = d.client().await;
    let s = setup(&d, &mut c).await;
    channel(&mut c, s.project, "ops").await;
    let forge = agent_id(&mut c, "Forge").await;
    let mut app = app_client(&d).await;
    let weekly: crew_core::ids::JobId = c
        .ok(Request::CreateJob {
            job: crew_core::store::NewJob {
                name: "Weekly".into(),
                enabled: false,
                ..new_job(forge, s.channel)
            },
        })
        .await;
    let thread = job_thread(&mut app, weekly).await;

    archive(&mut c, s.channel, false).await.unwrap();
    assert!(
        stored(&mut c, s.channel, thread)
            .await
            .archived_at
            .is_some()
    );
    // Turning a job on in an archived channel is refused.
    let err = c
        .call(Request::SetJobEnabled {
            job: weekly,
            enabled: true,
        })
        .await
        .unwrap_err();
    assert_eq!(err, "That channel is archived.");

    c.call(Request::RestoreChannel { channel: s.channel })
        .await
        .unwrap();
    assert!(
        stored(&mut c, s.channel, thread)
            .await
            .archived_at
            .is_none()
    );
    let seen = app
        .until(|m| matches!(m, ServerMsg::ChannelRestored { .. }))
        .await;
    assert!(!seen.iter().any(|m| matches!(m,
        ServerMsg::JobChanged { job } if job.id == weekly && job.enabled)));
}
