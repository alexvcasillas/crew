use super::*;
use crew_core::ids::MessageId;
use crew_core::store::{OriginFiles, StoredMessage};

const GONE: OriginFiles = OriginFiles::Main { lost: true };

fn then(changed: u32) -> OriginFiles {
    OriginFiles::Then {
        changed,
        gone: Vec::new(),
    }
}

struct Setup {
    _scripts: TempDir,
    dir: PathBuf,
    d: Daemon,
    c: Client,
    root: PathBuf,
    channel: ChannelId,
    first: ThreadId,
}

impl Setup {
    /// One repo, `demo`, and an empty thread in it.
    async fn new() -> Setup {
        Self::of(|tmp| {
            repo(&tmp.join("demo"));
            tmp.join("demo")
        })
        .await
    }

    async fn of(make: impl FnOnce(&Path) -> PathBuf) -> Setup {
        Self::in_mode(make, None).await
    }

    async fn in_mode(make: impl FnOnce(&Path) -> PathBuf, mode: Option<WorkMode>) -> Setup {
        let scripts = tempfile::tempdir().unwrap();
        let dir = scripts.path().to_path_buf();
        let d = Daemon::start(fake_claude(&dir)).await;
        let mut c = d.client().await;
        agents(&mut c).await;
        let root = make(d.tmp.path());
        let (_, channel) = add_project(&mut c, &root, mode).await;
        let first = new_thread(&mut c, channel, "First").await;
        Setup {
            _scripts: scripts,
            dir,
            d,
            c,
            root,
            channel,
            first,
        }
    }

    /// Posts, lets the run write `edits` and returns its reply.
    async fn run(&mut self, thread: ThreadId, body: &str, edits: &[(&str, &str)]) -> StoredMessage {
        set_edits(&self.dir, edits);
        post(&mut self.c, thread, body).await;
        self.idle(thread).await;
        self.reply(thread).await
    }

    async fn messages(&mut self, thread: ThreadId) -> Vec<StoredMessage> {
        let mut c = self.d.client().await;
        c.call(Request::Subscribe { thread }).await.unwrap();
        let _: Vec<StoredProject> = c.ok(Request::ListProjects).await;
        c.pending
            .into_iter()
            .filter_map(|m| match m {
                ServerMsg::Message { message, .. } => Some(message),
                _ => None,
            })
            .collect()
    }

    /// The latest reply of an agent.
    async fn reply(&mut self, thread: ThreadId) -> StoredMessage {
        let messages = self.messages(thread).await;
        let mut replies = messages.into_iter().rev();
        replies
            .find(|m| matches!(m.author, Author::Agent(_)))
            .unwrap()
    }

    async fn start(&mut self, from: MessageId, body: &str) -> Result<ThreadId, String> {
        self.start_with(from, body, vec![]).await
    }

    async fn start_with(
        &mut self,
        from: MessageId,
        body: &str,
        attachments: Vec<PathBuf>,
    ) -> Result<ThreadId, String> {
        let thread = self
            .c
            .call(Request::StartFromReply {
                message: from,
                title: "Second".into(),
                body: body.into(),
                skill: None,
                model_override: None,
                attachments,
            })
            .await?;
        let thread = serde_json::from_value(thread).unwrap();
        self.c.call(Request::Subscribe { thread }).await.unwrap();
        Ok(thread)
    }

    /// Starts a thread and waits for its first run, which writes nothing.
    async fn started(&mut self, from: MessageId, body: &str) -> StoredThread {
        set_edits(&self.dir, &[]);
        let thread = self.start(from, body).await.unwrap();
        self.idle(thread).await;
        self.thread(thread).await
    }

    async fn idle(&mut self, thread: ThreadId) {
        timeout(WAIT, async {
            loop {
                let runs: Vec<StoredRun> = self.c.ok(Request::ListRuns { status: None }).await;
                let mut own = runs.iter().filter(|r| r.thread == thread).peekable();
                if own.peek().is_some() && own.all(|r| r.status == RunStatus::Done) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the run did not end");
    }

    async fn thread(&mut self, thread: ThreadId) -> StoredThread {
        stored_thread(&mut self.c, self.channel, thread).await
    }

    async fn files_for(&mut self, reply: MessageId) -> OriginFiles {
        self.c.ok(Request::ReplyFiles { message: reply }).await
    }

    async fn discard(&mut self, thread: ThreadId) {
        self.c
            .call(Request::Discard {
                thread,
                repos: None,
                delete_branch: true,
            })
            .await
            .unwrap();
    }

    fn wt(&self, name: &str) -> PathBuf {
        let project = self.root.file_name().unwrap();
        self.d.home.join("worktrees").join(project).join(name)
    }

    /// What the latest call to the CLI got, prompt included.
    fn last_call(&self) -> String {
        let log = std::fs::read_to_string(self.dir.join("calls.log")).unwrap();
        log.rsplit("cwd=").next().unwrap().to_string()
    }

    fn pins(&self) -> String {
        git(
            &self.root,
            &["for-each-ref", "--format=%(refname)", "refs/crew/starts/"],
        )
    }
}

fn read(path: PathBuf) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_reply_starts_with_the_files_from_then() {
    let mut s = Setup::new().await;
    let old = s
        .run(s.first, "@Forge one", &[("a.txt", "v1"), ("n.txt", "new")])
        .await;
    let wt = s.wt("first");
    git(&wt, &["add", "a.txt"]);
    git(&wt, &["commit", "-q", "-m", "keep v1"]);
    let head = git(&wt, &["rev-parse", "HEAD"]);
    let base = s.thread(s.first).await.worktree.unwrap().base;
    s.run(s.first, "@Forge two", &[("a.txt", "v2")]).await;
    s.run(s.first, "@Forge three", &[("a.txt", "v3")]).await;

    assert_eq!(s.files_for(old.id).await, then(2));
    let second = s.started(old.id, "try it another way").await;

    let origin = second.origin.unwrap();
    assert_eq!((origin.message, origin.thread), (old.id, s.first));
    assert_eq!(origin.at, old.created_at);
    assert_eq!(origin.files, then(2));
    assert!(origin.pins.is_empty(), "the worktree is made");
    assert_eq!(s.pins(), "");
    let made = second.worktree.unwrap();
    assert_eq!((made.branch.as_str(), made.base), ("crew/second", base));
    let new = s.wt("second");
    assert_eq!(read(new.join("a.txt")).as_deref(), Some("v1\n"));
    assert_eq!(git(&new, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&new, &["status", "--porcelain"]), "?? n.txt");
    assert_eq!(read(wt.join("a.txt")).as_deref(), Some("v3\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_latest_reply_starts_with_the_files_as_they_are() {
    let mut s = Setup::new().await;
    let reply = s.run(s.first, "@Forge one", &[("a.txt", "v1")]).await;
    std::fs::write(s.wt("first/mine.txt"), "my edit\n").unwrap();

    assert_eq!(s.files_for(reply.id).await, then(2));
    assert_eq!(s.pins(), "", "looking keeps nothing");
    s.started(reply.id, "go on").await;

    let new = s.wt("second");
    assert_eq!(read(new.join("a.txt")).as_deref(), Some("v1\n"));
    assert_eq!(read(new.join("mine.txt")).as_deref(), Some("my edit\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_gone_with_the_worktree_start_from_main() {
    let mut s = Setup::new().await;
    let reply = s.run(s.first, "@Forge one", &[("a.txt", "v1")]).await;
    s.discard(s.first).await;
    assert_eq!(s.files_for(reply.id).await, GONE);

    // A worktree made since is not the one from then.
    let later = s.run(s.first, "@Forge again", &[("b.txt", "b")]).await;
    assert_eq!(s.files_for(reply.id).await, GONE);
    assert_eq!(s.files_for(later.id).await, then(1));

    let second = s.started(reply.id, "go on").await;
    assert_eq!(second.origin.unwrap().files, GONE);
    assert_eq!(read(s.wt("second/a.txt")).as_deref(), Some("one\n"));
    assert!(!s.wt("second/b.txt").exists());
    assert!(s.last_call().contains("You: @Forge one"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_are_kept_until_the_first_run() {
    let mut s = Setup::new().await;
    let reply = s.run(s.first, "@Forge one", &[("a.txt", "v1")]).await;
    // Nobody is called, so no run makes the worktree yet.
    let second = s.start(reply.id, "@Nobody hi").await.unwrap();
    assert_eq!(s.thread(second).await.origin.unwrap().pins.len(), 1);
    s.discard(s.first).await;

    // A read-only agent has to see those files too.
    s.run(second, "@Scout look", &[]).await;
    let new = s.wt("second");
    assert_eq!(read(new.join("a.txt")).as_deref(), Some("v1\n"));
    let cwd = s.last_call().lines().next().unwrap().to_string();
    assert_eq!(PathBuf::from(cwd), real(&new));
    assert_eq!(s.pins(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_gets_the_conversation_and_a_resumed_one_does_not() {
    let mut s = Setup::new().await;
    let old = s.run(s.first, "@Forge first question", &[]).await;
    s.run(s.first, "@Forge second question", &[]).await;

    let second = s.started(old.id, "another way").await.id;
    let call = s.last_call();
    let earlier = call
        .find("You: @Forge first question\nForge: Done.\n")
        .unwrap();
    assert!(call.rfind("another way").unwrap() > earlier, "{call}");
    assert!(!call.contains("second question"), "{call}");
    assert!(!call.contains("--resume"), "{call}");

    s.run(second, "@Forge more", &[]).await;
    let call = s.last_call();
    assert!(call.contains("--resume"), "{call}");
    assert!(!call.contains("first question"), "{call}");

    s.run(second, "@Quill you too", &[]).await;
    let call = s.last_call();
    assert!(call.contains("You: @Forge first question"), "{call}");
    assert!(call.contains("You: another way"), "{call}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_mention_it_goes_to_the_replys_agent() {
    let mut s = Setup::new().await;
    let reply = s.run(s.first, "@Quill one", &[]).await;
    s.run(s.first, "@Forge two", &[]).await;
    let second = s.started(reply.id, "go on").await.id;
    let answer = s.reply(second).await;
    assert_eq!(answer.author, reply.author);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_started_from_a_started_one_goes_all_the_way_back() {
    let mut s = Setup::new().await;
    let one = s.run(s.first, "@Forge one", &[("a.txt", "v1")]).await;
    let second = s.started(one.id, "two").await.id;
    let two = s.run(second, "@Forge write", &[("b.txt", "b")]).await;

    let earlier: Vec<StoredMessage> =
        s.c.ok(Request::EarlierMessages {
            message: two.id,
            thread: None,
        })
        .await;
    let bodies: Vec<&str> = earlier
        .iter()
        .filter(|m| m.author != Author::System)
        .map(|m| m.body.as_str())
        .collect();
    assert_eq!(
        bodies,
        [
            "@Forge one",
            "Done.",
            "two",
            "Done.",
            "@Forge write",
            "Done."
        ]
    );

    set_edits(&s.dir, &[]);
    let third = s.start(two.id, "three").await.unwrap();
    s.idle(third).await;
    let call = s.last_call();
    assert!(call.contains("You: @Forge one\nForge: Done.\nYou: two"));
    assert_eq!(read(s.wt("second-2/a.txt")).as_deref(), Some("v1\n"));
    assert_eq!(read(s.wt("second-2/b.txt")).as_deref(), Some("b\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn earlier_files_outlive_the_first_thread() {
    let mut s = Setup::new().await;
    set_edits(&s.dir, &[("a.txt", "v1")]);
    let files = post_file(&mut s.c, &s.d, s.first, "@Forge read it").await;
    until_run(&mut s.c, s.first, RunStatus::Done).await;
    let reply = s.reply(s.first).await;
    let second = s.started(reply.id, "go on").await.id;
    std::fs::remove_dir_all(files).unwrap();

    let kept = |messages: Vec<StoredMessage>| messages[0].attachments[0].path.clone();
    let earlier = Request::EarlierMessages {
        message: reply.id,
        thread: Some(second),
    };
    let path = kept(s.c.ok(earlier).await);
    assert_eq!(read(path.clone()).as_deref(), Some("notes"));
    s.run(second, "@Quill you too", &[]).await;
    assert!(s.last_call().contains(&path.display().to_string()));

    let next = s.reply(second).await;
    let third = s.started(next.id, "and on").await.id;
    std::fs::remove_file(path).unwrap();
    let earlier = Request::EarlierMessages {
        message: next.id,
        thread: Some(third),
    };
    assert_eq!(read(kept(s.c.ok(earlier).await)).as_deref(), Some("notes"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_start_leaves_nothing() {
    let mut s = Setup::new().await;
    let reply = s.run(s.first, "@Forge one", &[("a.txt", "v1")]).await;
    let yours = s.messages(s.first).await[0].id;
    let err = s.start(yours, "go on").await.unwrap_err();
    assert_eq!(err, "Only an agent's reply can start a thread.");

    let missing = vec![s.d.tmp.path().join("missing.txt")];
    s.start_with(reply.id, "go on", missing).await.unwrap_err();
    let refused = Request::StartFromReply {
        message: reply.id,
        title: "Second".into(),
        body: "go on".into(),
        skill: None,
        model_override: Some("--bad".into()),
        attachments: vec![],
    };
    s.c.call(refused).await.unwrap_err();

    let threads: Vec<StoredThread> = s.c.ok(Request::ListThreads { channel: s.channel }).await;
    assert_eq!(threads.len(), 1);
    assert_eq!(s.pins(), "");
    let kept = std::fs::read_dir(s.d.home.join("attachments"));
    assert_eq!(kept.map_or(0, |dir| dir.count()), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_in_the_folder_itself_share_the_files() {
    let make = |tmp: &Path| {
        repo(&tmp.join("demo"));
        tmp.join("demo")
    };
    let mut s = Setup::in_mode(make, Some(WorkMode::InPlace)).await;
    let reply = s.run(s.first, "@Forge one", &[("a.txt", "v1")]).await;
    assert_eq!(s.files_for(reply.id).await, OriginFiles::Shared);
    let second = s.started(reply.id, "go on").await;
    assert_eq!(second.origin.unwrap().files, OriginFiles::Shared);
    assert!(second.worktree.is_none());
    assert_eq!(read(s.root.join("a.txt")).as_deref(), Some("v1\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_that_never_had_a_worktree_starts_from_main() {
    let mut s = Setup::new().await;
    let reply = s.run(s.first, "@Scout look", &[]).await;
    let main = OriginFiles::Main { lost: false };
    assert_eq!(s.files_for(reply.id).await, main);
    s.run(s.first, "@Forge one", &[("a.txt", "v1")]).await;
    assert_eq!(s.files_for(reply.id).await, then(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn each_repo_starts_from_its_own_restore_point() {
    let mut s = Setup::of(platform).await;
    let old = s
        .run(
            s.first,
            "@Forge one",
            &[("api/a.txt", "v1"), ("web/n.txt", "n")],
        )
        .await;
    s.run(s.first, "@Forge two", &[("api/a.txt", "v2")]).await;
    assert_eq!(s.files_for(old.id).await, then(2));
    s.c.call(Request::Discard {
        thread: s.first,
        repos: Some(vec!["web".into()]),
        delete_branch: true,
    })
    .await
    .unwrap();
    let files = OriginFiles::Then {
        changed: 1,
        gone: vec!["web".into()],
    };
    assert_eq!(s.files_for(old.id).await, files);

    let second = s.started(old.id, "go on").await;
    assert_eq!(second.origin.unwrap().files, files);
    let made = second.worktree.unwrap();
    let repos: Vec<&str> = made.repos.iter().map(|r| r.repo.as_str()).collect();
    assert_eq!(repos, ["api", "web"]);
    assert_eq!(read(s.wt("second/api/a.txt")).as_deref(), Some("v1\n"));
    assert!(s.wt("second/web/a.txt").exists());
    assert!(!s.wt("second/web/n.txt").exists());
}
