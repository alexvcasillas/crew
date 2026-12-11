//! Reviews of other people's pull requests: looking one up, starting a
//! thread that reviews it, and keeping its checkout on the right commit.

use crew_proto::PrLookup;

use super::prs::fake_gh;
use super::*;

/// A repo project with a bare `origin` and a channel, crewd asking a
/// fake `gh`.
pub(super) struct Rv {
    pub(super) d: Daemon,
    pub(super) c: Client,
    pub(super) scripts: TempDir,
    #[allow(dead_code)]
    pub(super) root: PathBuf,
    pub(super) origin: PathBuf,
    pub(super) channel: ChannelId,
}

impl Rv {
    pub(super) async fn start() -> Rv {
        Self::start_in(None).await
    }

    /// [`Rv::start`] with the project working in `mode`.
    pub(super) async fn start_in(mode: Option<WorkMode>) -> Rv {
        Self::start_with(mode, false).await
    }

    /// [`Rv::start_in`], with runs given crew-mcp when `wired`.
    pub(super) async fn start_with(mode: Option<WorkMode>, wired: bool) -> Rv {
        let scripts = tempfile::tempdir().unwrap();
        let gh = fake_gh(scripts.path());
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let opts = ServeOptions {
            no_title_runs: true,
            claude_bin: Some(fake_claude(scripts.path())),
            crew_mcp_bin: wired.then(|| {
                // Never run: crewd only names it to the agent.
                let bin = scripts.path().join("crew-mcp");
                std::fs::write(&bin, "#!/bin/sh\n").unwrap();
                bin
            }),
            gh_bin: Some(gh),
            gh_timeout: Some(Duration::from_secs(5)),
            ..ServeOptions::default()
        };
        let d = Daemon::start_opts(tmp, home, opts).await;
        let mut c = d.client().await;
        agents(&mut c).await;
        let root = d.tmp.path().join("demo");
        repo(&root);
        let origin = d.tmp.path().join("origin.git");
        git(
            d.tmp.path(),
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root, &["push", "-q", "-u", "origin", "main"]);
        let (_project, channel) = add_project(&mut c, &root, mode).await;
        c.call(Request::SubscribeAll).await.unwrap();
        Rv {
            d,
            c,
            scripts,
            root,
            origin,
            channel,
        }
    }

    pub(super) fn state(&self) -> PathBuf {
        self.scripts.path().join("state")
    }

    /// Pull request `number` on GitHub: a commit of nick's pushed to
    /// `refs/pull/<number>/head`, and what `gh pr view` says of it.
    /// Returns its head.
    pub(super) fn open_pr(&self, number: u64, file: &str) -> String {
        let other = self.d.tmp.path().join(format!("nick-{number}-{file}"));
        git(
            self.d.tmp.path(),
            &[
                "clone",
                "-q",
                self.origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        git(&other, &["config", "user.name", "Nick"]);
        git(&other, &["config", "user.email", "nick@example.com"]);
        std::fs::write(other.join(file), "nick's change\n").unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "-qm", "fix sync"]);
        let refspec = format!("HEAD:refs/pull/{number}/head");
        git(&other, &["push", "-q", "-f", "origin", &refspec]);
        let head = git(&other, &["rev-parse", "HEAD"]);
        self.set_view("demo", number, "OPEN", &head);
        head
    }

    /// What `gh pr view <number>` answers in the repo folder `folder`.
    pub(super) fn set_view(&self, folder: &str, number: u64, state: &str, head: &str) {
        let json = format!(
            r#"{{"number":{number},"title":"Fix flaky sync","state":"{state}","isDraft":false,
            "url":"https://github.com/demo/{folder}/pull/{number}","author":{{"login":"nick"}},
            "baseRefName":"main","headRefName":"nick/fix-sync","headRefOid":"{head}",
            "additions":142,"deletions":38,"changedFiles":6,"mergeable":"MERGEABLE",
            "statusCheckRollup":[{{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS"}}]}}"#
        );
        std::fs::write(
            self.state().join(format!("{folder}__view_{number}.json")),
            json,
        )
        .unwrap();
    }

    pub(super) async fn look_up(&mut self, pr: &str) -> Result<PrLookup, String> {
        let channel = self.channel;
        self.c
            .call(Request::LookUpPr {
                channel,
                pr: pr.into(),
            })
            .await
            .map(|v| serde_json::from_value(v).unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pull_request_is_looked_up() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    for named in [
        "#1766",
        "1766",
        " https://github.com/demo/demo/pull/1766 ",
        "https://github.com/demo/demo/pull/1766/files",
    ] {
        let found = w.look_up(named).await.unwrap();
        assert_eq!(found.number, 1766, "{named}");
        assert_eq!(found.repo, "");
        assert_eq!(found.title, "Fix flaky sync");
        assert_eq!(found.author, "nick");
        assert_eq!(found.state, "open");
        assert_eq!(
            (found.base.as_str(), found.head_ref.as_str()),
            ("main", "nick/fix-sync")
        );
        assert_eq!(
            (found.changed_files, found.additions, found.deletions),
            (6, 142, 38)
        );
        assert_eq!(found.checks, "1 passed");
        assert_eq!(found.url, "https://github.com/demo/demo/pull/1766");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_issue_is_not_a_pull_request() {
    let mut w = Rv::start().await;
    std::fs::write(w.state().join("demo__issue_1765"), "").unwrap();
    assert_eq!(
        w.look_up("#1765").await.unwrap_err(),
        "#1765 is an issue, not a pull request."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_pull_request_says_where_it_looked() {
    let mut w = Rv::start().await;
    assert_eq!(
        w.look_up("#9999").await.unwrap_err(),
        "No pull request #9999 in demo/demo."
    );
    assert_eq!(
        w.look_up("the login one").await.unwrap_err(),
        "Paste a GitHub pull request link or #number."
    );
    assert_eq!(
        w.look_up("https://gitlab.com/demo/demo/-/merge_requests/4")
            .await
            .unwrap_err(),
        "GitLab isn't supported yet."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_to_another_repo_is_refused() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    assert_eq!(
        w.look_up("https://github.com/someone/else/pull/1766")
            .await
            .unwrap_err(),
        "That pull request isn't in this project's repo (demo/demo)."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_gh_looking_up_says_why() {
    let mut w = Rv::start().await;
    std::fs::write(w.state().join("auth"), "1").unwrap();
    assert_eq!(
        w.look_up("#1766").await.unwrap_err(),
        "GitHub's gh isn't signed in. Run gh auth login."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_number_in_two_repos_asks_for_the_link() {
    let scripts = tempfile::tempdir().unwrap();
    let gh = fake_gh(scripts.path());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let opts = ServeOptions {
        no_title_runs: true,
        claude_bin: Some(fake_claude(scripts.path())),
        crew_mcp_bin: None,
        gh_bin: Some(gh),
        ..ServeOptions::default()
    };
    let d = Daemon::start_opts(tmp, home, opts).await;
    let mut c = d.client().await;
    agents(&mut c).await;
    let root = platform(d.tmp.path());
    let (_, channel) = add_project(&mut c, &root, None).await;
    let state = scripts.path().join("state");
    let view = |folder: &str| {
        let json = format!(
            r#"{{"number":12,"title":"T","state":"OPEN","url":"https://github.com/demo/{folder}/pull/12","author":{{"login":"nick"}},"baseRefName":"main","headRefName":"x","headRefOid":"abc"}}"#
        );
        std::fs::write(state.join(format!("{folder}__view_12.json")), json).unwrap();
    };
    let look = |pr: &str| Request::LookUpPr {
        channel,
        pr: pr.into(),
    };
    view("api");
    let found: PrLookup = serde_json::from_value(c.call(look("#12")).await.unwrap()).unwrap();
    assert_eq!(found.repo, "api");
    view("web");
    assert_eq!(
        c.call(look("#12")).await.unwrap_err(),
        "#12 is a pull request in api and web. Paste its link."
    );
    let found: PrLookup = serde_json::from_value(
        c.call(look("https://github.com/demo/web/pull/12"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(found.repo, "web");
}

impl Rv {
    /// What a client connecting now is told about reviews.
    pub(super) async fn reviews(&self) -> Vec<crew_core::store::ThreadReview> {
        let mut c = self.d.client().await;
        c.call(Request::SubscribeAll).await.unwrap();
        loop {
            if let ServerMsg::Snapshot { pulls, .. } = c.recv().await {
                return pulls.reviews;
            }
        }
    }

    pub(super) async fn start_review(
        &mut self,
        pr: &str,
        message: &str,
    ) -> Result<ThreadId, String> {
        let channel = self.channel;
        self.c
            .call(Request::StartReview {
                channel,
                pr: pr.into(),
                message: message.into(),
            })
            .await
            .map(|v| serde_json::from_value(v).unwrap())
    }

    /// Reads on until the thread gets a note saying `body`.
    pub(super) async fn noted(&mut self, thread: ThreadId, body: &str) {
        self.c
            .until(|m| {
                matches!(m, ServerMsg::Message { thread: t, message }
                    if *t == thread && message.body == body)
            })
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_a_review_checks_the_pr_out() {
    let mut w = Rv::start().await;
    let head = w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let sha7 = &head[..7];
    w.noted(thread, &format!("Checked out #1766 at {sha7}, read-only."))
        .await;
    let stored = stored_thread(&mut w.c, w.channel, thread).await;
    assert_eq!(stored.title, "Review #1766 · Fix flaky sync");
    assert_eq!(stored.worktree, None, "a review has no worktree of its own");

    let reviews = w.reviews().await;
    assert_eq!(reviews.len(), 1);
    let review = &reviews[0];
    assert_eq!((review.thread, review.number), (thread, 1766));
    assert_eq!(review.head_sha, head);
    assert_eq!(
        (review.author.as_str(), review.base.as_str()),
        ("nick", "main")
    );
    assert_eq!(review.head_ref, "nick/fix-sync");
    assert!(review.checked_out);
    assert!(review.path.ends_with("review-1766"), "{:?}", review.path);
    assert_eq!(git(&review.path, &["rev-parse", "HEAD"]), head);
    assert!(review.path.join("sync.txt").exists());
    assert_eq!(git(&w.root, &["branch", "--list", "crew/*"]), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_run_works_in_the_checkout() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    set_edits(w.scripts.path(), &[("notes.txt", "looked")]);
    // Forge may write, and the project gives each thread its own copy:
    // still no worktree of its own.
    let thread = w
        .start_review("#1766", "@Forge review this PR")
        .await
        .unwrap();
    until_run(&mut w.c, thread, RunStatus::Done).await;
    let review = w.reviews().await.remove(0);
    let (cwd, _) = calls(w.scripts.path()).pop().unwrap();
    assert_eq!(
        std::fs::canonicalize(&cwd).unwrap(),
        std::fs::canonicalize(&review.path).unwrap()
    );
    assert!(review.path.join("notes.txt").exists());
    assert!(!w.root.join("notes.txt").exists());
    assert_eq!(
        stored_thread(&mut w.c, w.channel, thread).await.worktree,
        None
    );
    assert_eq!(git(&w.root, &["branch", "--list", "crew/*"]), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_in_place_project_reviews_in_its_checkout_too() {
    let mut w = Rv::start_in(Some(WorkMode::InPlace)).await;
    w.open_pr(1766, "sync.txt");
    set_edits(w.scripts.path(), &[("notes.txt", "looked")]);
    let thread = w
        .start_review("#1766", "@Forge review this PR")
        .await
        .unwrap();
    until_run(&mut w.c, thread, RunStatus::Done).await;
    let review = w.reviews().await.remove(0);
    assert!(review.path.join("notes.txt").exists());
    assert!(
        !w.root.join("notes.txt").exists(),
        "the project folder isn't touched"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_start_leaves_no_thread() {
    let mut w = Rv::start().await;
    assert_eq!(
        w.start_review("#9999", "@Scout review this PR")
            .await
            .unwrap_err(),
        "No pull request #9999 in demo/demo."
    );
    let channel = w.channel;
    let threads: Vec<StoredThread> = w.c.ok(Request::ListThreads { channel }).await;
    assert!(threads.is_empty(), "{threads:?}");
    assert!(w.reviews().await.is_empty());
}

impl Rv {
    pub(super) async fn check(&mut self) {
        self.c.call(Request::CheckPrs).await.unwrap();
    }

    /// Reads on until crewd tells of the thread's review where `want`
    /// holds, and gives it.
    async fn review_where(
        &mut self,
        want: impl Fn(&crew_core::store::ThreadReview) -> bool,
    ) -> crew_core::store::ThreadReview {
        let seen = self
            .c
            .until(|m| matches!(m, ServerMsg::ThreadReviewChanged { review } if want(review)))
            .await;
        match seen.into_iter().last() {
            Some(ServerMsg::ThreadReviewChanged { review }) => *review,
            _ => unreachable!(),
        }
    }

    /// Nick pushes one more commit on top of pull request `number`.
    fn push_more(&self, number: u64, file: &str) -> String {
        let other = self.d.tmp.path().join(format!("nick-more-{number}-{file}"));
        git(
            self.d.tmp.path(),
            &[
                "clone",
                "-q",
                self.origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        git(&other, &["config", "user.name", "Nick"]);
        git(&other, &["config", "user.email", "nick@example.com"]);
        let pull = format!("refs/pull/{number}/head");
        git(&other, &["fetch", "-q", "origin", &pull]);
        git(&other, &["checkout", "-q", "FETCH_HEAD"]);
        std::fs::write(other.join(file), "more\n").unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "-qm", "more"]);
        let refspec = format!("HEAD:{pull}");
        git(&other, &["push", "-q", "-f", "origin", &refspec]);
        let head = git(&other, &["rev-parse", "HEAD"]);
        self.set_view("demo", number, "OPEN", &head);
        head
    }

    fn messages_saying(&self, needle: &str) -> usize {
        let db = rusqlite::Connection::open(self.d.home.join("crew.db")).unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM messages WHERE body = ?1",
            [needle],
            |r| r.get::<_, i64>(0),
        )
        .unwrap() as usize
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn new_commits_are_told_once() {
    let mut w = Rv::start().await;
    let first = w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let newer = w.push_more(1766, "retry.txt");
    w.check().await;
    let review = w.review_where(|r| r.latest_sha.is_some()).await;
    assert_eq!(review.latest_sha.as_deref(), Some(newer.as_str()));
    assert_eq!(
        review.head_sha, first,
        "the checkout doesn't move by itself"
    );
    assert_eq!(git(&review.path, &["rev-parse", "HEAD"]), first);
    w.noted(thread, "1 new commit on #1766.").await;
    w.check().await;
    w.check().await;
    assert_eq!(w.messages_saying("1 new commit on #1766."), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn update_to_latest_follows_a_force_push() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    // Nick rewrites the branch: the new head doesn't follow the old one.
    let rewritten = w.open_pr(1766, "other.txt");
    w.check().await;
    w.review_where(|r| r.latest_sha.is_some()).await;
    w.c.call(Request::UpdateReview { thread }).await.unwrap();
    let review = w
        .review_where(|r| r.latest_sha.is_none() && r.head_sha == rewritten)
        .await;
    assert_eq!(git(&review.path, &["rev-parse", "HEAD"]), rewritten);
    assert!(review.path.join("other.txt").exists());
    assert!(!review.path.join("sync.txt").exists());
    w.noted(thread, &format!("Updated to {}.", &rewritten[..7]))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn update_is_refused_while_a_run_is_live() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "@Sleeper wait").await.unwrap();
    let run = until_run(&mut w.c, thread, RunStatus::Working).await;
    assert_eq!(
        w.c.call(Request::UpdateReview { thread })
            .await
            .unwrap_err(),
        "Stop Sleeper first."
    );
    w.c.call(Request::StopRun { run: run.id }).await.unwrap();
    until_run(&mut w.c, thread, RunStatus::Stopped).await;
    w.c.call(Request::UpdateReview { thread }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merged_review_loses_its_checkout_only() {
    let mut w = Rv::start().await;
    let head = w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let path = w.reviews().await.remove(0).path;
    let branches = git(&w.root, &["branch", "-a"]);
    w.set_view("demo", 1766, "MERGED", &head);
    w.check().await;
    let review = w.review_where(|r| !r.checked_out).await;
    assert_eq!(review.state, crew_core::store::PrState::Merged);
    assert!(!path.exists());
    assert_eq!(
        git(&w.root, &["branch", "-a"]),
        branches,
        "no branch touched"
    );
    w.noted(thread, "#1766 merged · checkout removed").await;
    // Nick's branch on GitHub is still there.
    assert_eq!(git(&w.origin, &["rev-parse", "refs/pull/1766/head"]), head);
}

#[tokio::test(flavor = "multi_thread")]
async fn archiving_a_review_removes_its_checkout() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let path = w.reviews().await.remove(0).path;
    w.c.call(Request::ArchiveThread {
        thread,
        archived: true,
    })
    .await
    .unwrap();
    let review = w.review_where(|r| !r.checked_out).await;
    assert_eq!(review.state, crew_core::store::PrState::Open);
    assert!(!path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_run_checks_it_out_again() {
    let mut w = Rv::start().await;
    let head = w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let path = w.reviews().await.remove(0).path;
    w.c.call(Request::ArchiveThread {
        thread,
        archived: true,
    })
    .await
    .unwrap();
    w.review_where(|r| !r.checked_out).await;
    w.c.call(Request::ArchiveThread {
        thread,
        archived: false,
    })
    .await
    .unwrap();
    post(&mut w.c, thread, "@Scout look again").await;
    until_run(&mut w.c, thread, RunStatus::Done).await;
    let (cwd, _) = calls(w.scripts.path()).pop().unwrap();
    assert_eq!(
        std::fs::canonicalize(&cwd).unwrap(),
        std::fs::canonicalize(&path).unwrap(),
        "never the project folder"
    );
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), head);
    assert!(w.reviews().await[0].checked_out);
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_details_work_for_a_reviewed_pr() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let details: crew_proto::PrDetails = serde_json::from_value(
        w.c.call(Request::PrDetails {
            thread,
            repo: String::new(),
        })
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!((details.number, details.author.as_str()), (1766, "nick"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_never_touches_a_worktree_that_took_its_folder_name() {
    let mut w = Rv::start().await;
    let head = w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let old = w.reviews().await.remove(0).path;
    // The PR merges and its checkout goes.
    w.set_view("demo", 1766, "MERGED", &head);
    w.check().await;
    w.review_where(|r| !r.checked_out).await;
    assert!(!old.exists());

    // A task thread's worktree takes the same folder, with work in it.
    git(
        &w.root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "crew/review-1766",
            old.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(old.join("mine.txt"), "uncommitted work\n").unwrap();

    // Archiving the review leaves it alone.
    w.c.call(Request::ArchiveThread {
        thread,
        archived: true,
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        old.join("mine.txt").exists(),
        "the task's work is still there"
    );

    // So does using the review again: it checks out somewhere else.
    w.c.call(Request::ArchiveThread {
        thread,
        archived: false,
    })
    .await
    .unwrap();
    post(&mut w.c, thread, "@Scout look again").await;
    until_run(&mut w.c, thread, RunStatus::Done).await;
    let review = w.reviews().await.remove(0);
    assert_ne!(review.path, old, "a folder of its own");
    assert!(review.checked_out);
    assert!(old.join("mine.txt").exists());
    assert_eq!(git(&old, &["branch", "--show-current"]), "crew/review-1766");
    assert_eq!(git(&review.path, &["rev-parse", "HEAD"]), head);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_thread_never_takes_a_review_s_folder() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    w.start_review("#1766", "").await.unwrap();
    let review = w.reviews().await.remove(0).path;
    // A task named like the review's folder, with a writing agent.
    let channel = w.channel;
    let task = new_thread(&mut w.c, channel, "review 1766").await;
    post(&mut w.c, task, "@Forge do it").await;
    until_run(&mut w.c, task, RunStatus::Done).await;
    let wt = stored_thread(&mut w.c, channel, task)
        .await
        .worktree
        .unwrap();
    assert_ne!(wt.path, review);
    assert_eq!(
        git(&review, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "HEAD",
        "still detached"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_during_a_run_is_noted_once_the_checkout_goes() {
    let mut w = Rv::start().await;
    let head = w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "@Sleeper wait").await.unwrap();
    let run = until_run(&mut w.c, thread, RunStatus::Working).await;
    let path = w.reviews().await.remove(0).path;
    w.set_view("demo", 1766, "MERGED", &head);
    w.check().await;
    let review = w
        .review_where(|r| r.state == crew_core::store::PrState::Merged)
        .await;
    assert!(review.checked_out, "not while Sleeper works there");
    assert!(path.exists());
    w.check().await;
    w.check().await;
    assert_eq!(
        w.messages_saying("#1766 merged · checkout removed"),
        0,
        "not yet true"
    );

    w.c.call(Request::StopRun { run: run.id }).await.unwrap();
    until_run(&mut w.c, thread, RunStatus::Stopped).await;
    w.check().await;
    w.review_where(|r| !r.checked_out).await;
    assert!(!path.exists());
    w.noted(thread, "#1766 merged · checkout removed").await;
    w.check().await;
    assert_eq!(w.messages_saying("#1766 merged · checkout removed"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_in_place_review_is_not_the_project_folders_work() {
    let mut w = Rv::start_in(Some(WorkMode::InPlace)).await;
    w.open_pr(1766, "sync.txt");
    let review = w.start_review("#1766", "").await.unwrap();
    // Another thread writes in the project folder meanwhile.
    let channel = w.channel;
    let task = new_thread(&mut w.c, channel, "a task").await;
    post(&mut w.c, task, "@Sleeper wait").await;
    let run = until_run(&mut w.c, task, RunStatus::Working).await;

    // The review's own business isn't held up by it.
    w.c.call(Request::UpdateReview { thread: review })
        .await
        .unwrap();
    // Nor does it see the folder's changes as its own.
    std::fs::write(w.root.join("theirs.txt"), "the task's\n").unwrap();
    let changes: crew_proto::ThreadChanges = serde_json::from_value(
        w.c.call(Request::ThreadDiff { thread: review })
            .await
            .unwrap(),
    )
    .unwrap();
    // Only the pull request's own.
    let paths: Vec<_> = changes.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["sync.txt"]);
    w.c.call(Request::StopRun { run: run.id }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_run_is_not_told_to_edit_the_project_folder() {
    let mut w = Rv::start_in(Some(WorkMode::InPlace)).await;
    // A task in this project is told so.
    let channel = w.channel;
    let task = new_thread(&mut w.c, channel, "a task").await;
    post(&mut w.c, task, "@Forge do it").await;
    until_run(&mut w.c, task, RunStatus::Done).await;
    // The system prompt spans lines: read the log as it is.
    let file = w.scripts.path().join("calls.log");
    let log = || std::fs::read_to_string(&file).unwrap();
    let before = log();
    assert!(before.contains("project folder itself"));

    w.open_pr(1766, "sync.txt");
    let thread = w
        .start_review("#1766", "@Forge review this PR")
        .await
        .unwrap();
    until_run(&mut w.c, thread, RunStatus::Done).await;
    let review = log()[before.len()..].to_string();
    assert!(review.contains("cwd="), "the review's run is logged");
    assert!(
        !review.contains("project folder itself"),
        "a review works in its checkout: {review}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_leaves_the_authors_branch_alone() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    for action in [
        crew_proto::PrAction::UpdateBranch { rebase: false },
        crew_proto::PrAction::Ready,
        crew_proto::PrAction::Draft,
    ] {
        let refused =
            w.c.call(Request::PrAct {
                thread,
                repo: String::new(),
                action,
            })
            .await;
        assert_eq!(
            refused.unwrap_err(),
            "That's for the author of #1766 to do."
        );
    }
    let calls = std::fs::read_to_string(w.state().join("calls")).unwrap_or_default();
    assert!(!calls.contains("update-branch"), "{calls}");
    assert!(!calls.contains("pr ready"), "{calls}");
}

impl Rv {
    /// A second remote `name` at `<tmp>/github/<path>.git` whose
    /// `refs/pull/<number>/head` is a commit of its own. Returns its head.
    fn remote_with_pr(&self, name: &str, path: &str, number: u64) -> String {
        let bare = self.d.tmp.path().join("github").join(format!("{path}.git"));
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            self.d.tmp.path(),
            &[
                "clone",
                "-q",
                "--bare",
                self.origin.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        git(&self.root, &["remote", "add", name, bare.to_str().unwrap()]);
        let other = self.d.tmp.path().join(format!("{name}-work"));
        git(
            self.d.tmp.path(),
            &[
                "clone",
                "-q",
                bare.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        git(&other, &["config", "user.name", "Nick"]);
        git(&other, &["config", "user.email", "nick@example.com"]);
        std::fs::write(other.join("upstream.txt"), "the real PR\n").unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "-qm", "the real one"]);
        git(
            &other,
            &[
                "push",
                "-q",
                "origin",
                &format!("HEAD:refs/pull/{number}/head"),
            ],
        );
        git(&other, &["rev-parse", "HEAD"])
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_clone_reviews_the_pr_github_names() {
    let mut w = Rv::start().await;
    // origin is a fork with a PR #7 of its own; GitHub's demo/demo is
    // the `upstream` remote, and its #7 is what `gh` describes.
    w.open_pr(7, "fork.txt");
    let real = w.remote_with_pr("upstream", "demo/demo", 7);
    w.set_view("demo", 7, "OPEN", &real);
    w.start_review("#7", "").await.unwrap();
    let review = w.reviews().await.remove(0);
    assert_eq!(review.head_sha, real);
    assert_eq!(git(&review.path, &["rev-parse", "HEAD"]), real);
    assert!(review.path.join("upstream.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn code_that_isnt_the_prs_head_is_not_reviewed() {
    let mut w = Rv::start().await;
    w.open_pr(7, "fork.txt");
    // GitHub says the head is a commit origin doesn't have as #7.
    w.set_view(
        "demo",
        7,
        "OPEN",
        "0123456789abcdef0123456789abcdef01234567",
    );
    assert_eq!(
        w.start_review("#7", "").await.unwrap_err(),
        "The code fetched for #7 isn't its head on GitHub. Is a remote of this repo demo/demo?"
    );
    let channel = w.channel;
    let threads: Vec<StoredThread> = w.c.ok(Request::ListThreads { channel }).await;
    assert!(threads.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_round_doesnt_undo_an_update() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let newer = w.push_more(1766, "retry.txt");
    w.check().await;
    w.review_where(|r| r.latest_sha.is_some()).await;

    // A round asks GitHub, slowly; an Update lands meanwhile.
    std::fs::write(w.state().join("delay"), "1.5").unwrap();
    let mut other = w.d.client().await;
    let round = other.send(Request::CheckPrs).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    w.c.call(Request::UpdateReview { thread }).await.unwrap();
    other.response(round).await.unwrap();

    let review = w.reviews().await.remove(0);
    assert_eq!(review.head_sha, newer);
    assert_eq!(review.latest_sha, None, "the round didn't put it back");
    assert_eq!(review.new_commits, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_done_on_github_is_told_in_the_thread() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let act = |action| Request::PrAct {
        thread,
        repo: String::new(),
        action,
    };
    let review = |verdict, body: &str| crew_proto::PrAction::Review {
        verdict,
        body: body.into(),
    };
    for (action, said) in [
        (
            review(crew_proto::ReviewVerdict::Approve, ""),
            "You approved #1766 on GitHub.",
        ),
        (
            review(crew_proto::ReviewVerdict::RequestChanges, "Fix it"),
            "You requested changes on #1766 on GitHub.",
        ),
        (
            review(crew_proto::ReviewVerdict::Comment, "Nice"),
            "You commented on #1766 on GitHub.",
        ),
        (
            crew_proto::PrAction::Comment { body: "Hi".into() },
            "You commented on #1766 on GitHub.",
        ),
        (
            crew_proto::PrAction::Merge {
                method: crew_proto::MergeMethod::Squash,
                auto: false,
                head: String::new(),
            },
            "You merged #1766 on GitHub (squash).",
        ),
        (
            crew_proto::PrAction::Merge {
                method: crew_proto::MergeMethod::Rebase,
                auto: true,
                head: String::new(),
            },
            "You set #1766 to merge on GitHub once it's ready (rebase).",
        ),
    ] {
        w.c.call(act(action)).await.unwrap();
        w.noted(thread, said).await;
    }
    // What GitHub refuses says nothing in the thread.
    std::fs::write(w.state().join("refuse"), "no").unwrap();
    let before = w.messages_saying("You approved #1766 on GitHub.");
    assert!(
        w.c.call(act(review(crew_proto::ReviewVerdict::Approve, "")))
            .await
            .is_err()
    );
    assert_eq!(w.messages_saying("You approved #1766 on GitHub."), before);
}

async fn changes(w: &mut Rv, thread: ThreadId) -> crew_proto::ThreadChanges {
    let v = w.c.call(Request::ThreadDiff { thread }).await.unwrap();
    serde_json::from_value(v).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_threads_changes_are_the_prs() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let c = changes(&mut w, thread).await;
    assert_eq!(c.review, Some(1766));
    let paths: Vec<_> = c.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["sync.txt"]);
    assert!(c.patch.contains("sync.txt"), "{}", c.patch);
    assert!(c.committed.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_prs_changes_outlive_its_checkout() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    w.c.call(Request::ArchiveThread {
        thread,
        archived: true,
    })
    .await
    .unwrap();
    w.review_where(|r| !r.checked_out).await;
    let c = changes(&mut w, thread).await;
    let paths: Vec<_> = c.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["sync.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn review_threads_come_from_github() {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    let node = |id: &str, line: &str, outdated: bool| {
        format!(
            r#"{{"id":"{id}","isResolved":false,"isOutdated":{outdated},"path":"sync.txt","line":{line},"originalLine":3,"diffSide":"RIGHT","comments":{{"nodes":[{{"id":"C{id}","author":{{"login":"nick"}},"body":"Hm","createdAt":"2026-12-10T14:31:27Z","url":"u"}}]}}}}"#
        )
    };
    let page = |nodes: String, next: Option<&str>| {
        format!(
            r#"{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"pageInfo":{{"hasNextPage":{},"endCursor":{}}},"nodes":[{nodes}]}}}}}}}}}}"#,
            next.is_some(),
            next.map(|c| format!("\"{c}\"")).unwrap_or("null".into())
        )
    };
    std::fs::write(
        w.state().join("graphql_reviewThreads.json"),
        page(node("T1", "1", false), Some("c1")),
    )
    .unwrap();
    std::fs::write(
        w.state().join("graphql_reviewThreads_c1.json"),
        page(node("T2", "null", true), None),
    )
    .unwrap();
    let v =
        w.c.call(Request::PrThreads {
            thread,
            repo: String::new(),
        })
        .await
        .unwrap();
    let threads: Vec<crew_proto::PrThread> = serde_json::from_value(v).unwrap();
    let got: Vec<_> = threads
        .iter()
        .map(|t| (t.id.as_str(), t.line, t.outdated))
        .collect();
    assert_eq!(got, [("T1", Some(1), false), ("T2", Some(3), true)]);
    // Asked of the repo GitHub names, for the pull request by its number.
    let calls = std::fs::read_to_string(w.state().join("calls")).unwrap();
    assert!(calls.contains("owner=demo"), "{calls}");
    assert!(calls.contains("number=1766"), "{calls}");
}
