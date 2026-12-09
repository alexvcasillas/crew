//! Pull requests of threads: finding them through a fake `gh`, opening
//! them, and cleaning up once they are merged.

use crew_core::store::{PrState, ThreadPr, ThreadWorktree};
use crew_proto::{GhStatus, PrSnapshot};

use super::*;

/// The fake `gh`, copied into `dir` so its state is this test's own.
fn fake_gh(dir: &Path) -> PathBuf {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake/gh.sh");
    let bin = dir.join("gh.sh");
    std::fs::copy(src, &bin).unwrap();
    std::fs::create_dir_all(dir.join("state")).unwrap();
    bin
}

struct World {
    d: Daemon,
    c: Client,
    scripts: TempDir,
    root: PathBuf,
    origin: PathBuf,
    channel: ChannelId,
    thread: ThreadId,
    wt: ThreadWorktree,
}

impl World {
    /// A repo project with a bare `origin`, and a thread whose worktree
    /// holds one committed change on its own branch.
    async fn start() -> World {
        Self::start_with(|_| {}).await
    }

    /// Like [`World::start`]; `prepare` sees the fake gh's state folder
    /// before crewd starts.
    async fn start_with(prepare: impl FnOnce(&Path)) -> World {
        let scripts = tempfile::tempdir().unwrap();
        let gh = fake_gh(scripts.path());
        prepare(&scripts.path().join("state"));
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let opts = ServeOptions {
            no_title_runs: true,
            claude_bin: Some(fake_claude(scripts.path())),
            crew_mcp_bin: None,
            gh_bin: Some(gh),
            gh_timeout: Some(Duration::from_millis(500)),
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
        let (_project, channel) = add_project(&mut c, &root, None).await;
        c.call(Request::SubscribeAll).await.unwrap();
        let thread = new_thread(&mut c, channel, "fix login").await;
        set_edits(scripts.path(), &[("fix.txt", "fixed")]);
        post(&mut c, thread, "@Forge fix it").await;
        until_run(&mut c, thread, RunStatus::Done).await;
        let wt = stored_thread(&mut c, channel, thread)
            .await
            .worktree
            .expect("the run made a worktree");
        git(&wt.path, &["add", "-A"]);
        git(&wt.path, &["commit", "-q", "-m", "fix login"]);
        World {
            d,
            c,
            scripts,
            root,
            origin,
            channel,
            thread,
            wt,
        }
    }

    fn state(&self) -> PathBuf {
        self.scripts.path().join("state")
    }

    fn push(&self) {
        git(
            &self.wt.path,
            &["push", "-q", "-u", "origin", &self.wt.branch],
        );
    }

    fn head(&self) -> String {
        git(&self.root, &["rev-parse", &self.wt.branch])
    }

    /// What the fake gh answers for the thread's branch from now on.
    fn set_pr(&self, number: u64, state: &str, base: &str, sha: &str) {
        let key = format!("demo__{}", self.wt.branch.replace('/', "_"));
        let json = format!(
            r#"[{{"number":{number},"url":"https://github.com/demo/demo/pull/{number}","state":"{state}","baseRefName":"{base}","title":"Fix login","headRefOid":"{sha}"}}]"#
        );
        std::fs::write(self.state().join(format!("{key}.json")), json).unwrap();
    }

    fn gh_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.state().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    async fn check(&mut self) {
        self.c.call(Request::CheckPrs).await.unwrap();
    }

    /// The thread's pull request as crewd last told of it.
    async fn told(&mut self) -> ThreadPr {
        let seen = self
            .c
            .until(|m| matches!(m, ServerMsg::ThreadPrChanged { .. }))
            .await;
        match seen.into_iter().last() {
            Some(ServerMsg::ThreadPrChanged { pr }) => *pr,
            _ => unreachable!(),
        }
    }

    /// What a client connecting now is told about pull requests.
    async fn snapshot(&self) -> PrSnapshot {
        let mut c = self.d.client().await;
        c.call(Request::SubscribeAll).await.unwrap();
        loop {
            if let ServerMsg::Snapshot { pulls, .. } = c.recv().await {
                return *pulls;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pushed_branch_with_a_pr_is_found() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "OPEN", "development", &w.head());
    w.check().await;
    let pr = w.told().await;
    assert_eq!(pr.thread, w.thread);
    assert_eq!(pr.repo, "");
    assert_eq!(pr.branch, w.wt.branch);
    assert_eq!(pr.number, 7);
    assert_eq!(pr.url, "https://github.com/demo/demo/pull/7");
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.base, "development");
    assert_eq!(pr.head_sha, w.head());
    assert!(pr.seen_open);
    assert_eq!(pr.cleanup, None);
    let snapshot = w.snapshot().await;
    assert_eq!(snapshot.prs, vec![pr]);
    assert_eq!(snapshot.gh, GhStatus::Ready);
    assert!(snapshot.pr_settings.auto_cleanup);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_that_was_not_pushed_is_not_asked_about() {
    let mut w = World::start().await;
    w.check().await;
    assert!(
        !w.gh_calls().iter().any(|c| c.starts_with("pr list")),
        "{:?}",
        w.gh_calls()
    );
    assert!(w.snapshot().await.prs.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_first_seen_merged_was_not_seen_open() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "MERGED", "main", &w.head());
    w.check().await;
    let pr = w.told().await;
    assert_eq!(pr.state, PrState::Merged);
    assert!(!pr.seen_open);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_pr_on_the_branch_starts_over() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "CLOSED", "main", &w.head());
    w.check().await;
    assert_eq!(w.told().await.state, PrState::Closed);
    w.set_pr(9, "OPEN", "main", &w.head());
    w.check().await;
    let pr = w.told().await;
    assert_eq!(pr.number, 9);
    assert!(pr.seen_open);
    assert_eq!(pr.cleanup, None);
    assert_eq!(w.snapshot().await.prs.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_gh_nothing_is_checked() {
    let mut w = World::start_with(|state| std::fs::write(state.join("auth"), "1").unwrap()).await;
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.check().await;
    let snapshot = w.snapshot().await;
    assert_eq!(snapshot.gh, GhStatus::SignedOut);
    assert!(snapshot.prs.is_empty());
    assert!(!w.gh_calls().iter().any(|c| c.starts_with("pr list")));

    // Signing in is noticed on the next check.
    std::fs::remove_file(w.state().join("auth")).unwrap();
    w.check().await;
    let seen =
        w.c.until(|m| matches!(m, ServerMsg::GhStatusChanged { .. }))
            .await;
    assert!(matches!(
        seen.last(),
        Some(ServerMsg::GhStatusChanged {
            status: GhStatus::Ready
        })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_gh_is_told() {
    let scripts = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("crew");
    let opts = ServeOptions {
        no_title_runs: true,
        claude_bin: Some(fake_claude(scripts.path())),
        crew_mcp_bin: None,
        gh_bin: Some(PathBuf::from("/nonexistent/gh")),
        ..ServeOptions::default()
    };
    let d = Daemon::start_opts(tmp, home, opts).await;
    let mut c = d.client().await;
    c.call(Request::CheckPrs).await.unwrap();
    c.call(Request::SubscribeAll).await.unwrap();
    loop {
        if let ServerMsg::Snapshot { pulls, .. } = c.recv().await {
            assert_eq!(pulls.gh, GhStatus::Missing);
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hanging_gh_times_out() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    std::fs::write(w.state().join("delay"), "20").unwrap();
    let started = std::time::Instant::now();
    // Two clients asking at once make one round.
    let mut other = w.d.client().await;
    let first = w.c.send(Request::CheckPrs).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = other.send(Request::CheckPrs).await;
    w.c.response(first).await.unwrap();
    other.response(second).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5), "it gave up");
    let lists = w
        .gh_calls()
        .iter()
        .filter(|c| c.starts_with("pr list"))
        .count();
    assert_eq!(lists, 1);
    assert!(w.snapshot().await.prs.is_empty());
}

fn created(w: &World) -> String {
    std::fs::read_to_string(w.state().join("created")).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn open_pr_commits_pushes_and_opens() {
    let mut w = World::start().await;
    w.check().await;
    std::fs::write(w.wt.path.join("more.txt"), "more\n").unwrap();
    let prs: Vec<ThreadPr> =
        w.c.ok(Request::OpenPr {
            thread: w.thread,
            title: "Fix login".into(),
            base: "main".into(),
            repos: None,
        })
        .await;
    assert_eq!(prs.len(), 1);
    let pr = &prs[0];
    assert_eq!(pr.number, 1);
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.base, "main");
    assert_eq!(pr.branch, w.wt.branch);
    assert!(pr.seen_open);
    assert_eq!(pr.head_sha, w.head());
    // What wasn't committed went in under the title, and it is pushed.
    assert_eq!(
        git(&w.origin, &["log", "-1", "--format=%s", &w.wt.branch]),
        "Fix login"
    );
    assert_eq!(git(&w.wt.path, &["status", "--porcelain"]), "");
    let created = created(&w);
    assert!(created.contains("title=Fix login\n"), "{created}");
    assert!(created.contains("base=main\n"), "{created}");
    assert!(
        created.contains(&format!("head={}\n", w.wt.branch)),
        "{created}"
    );
    assert!(
        created.contains("body=- fix login\n- Fix login\n"),
        "{created}"
    );
    assert_eq!(w.told().await, *pr);
    assert_eq!(w.snapshot().await.prs, prs);
}

#[tokio::test(flavor = "multi_thread")]
async fn open_pr_is_refused_while_a_run_is_live() {
    let mut w = World::start().await;
    w.check().await;
    post(&mut w.c, w.thread, "@Sleeper wait").await;
    until_run(&mut w.c, w.thread, RunStatus::Working).await;
    let refused =
        w.c.call(Request::OpenPr {
            thread: w.thread,
            title: "Fix login".into(),
            base: "main".into(),
            repos: None,
        })
        .await;
    assert_eq!(refused, Err("Stop Sleeper first.".to_string()));
    assert_eq!(created(&w), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn open_pr_twice_is_refused() {
    let mut w = World::start().await;
    w.check().await;
    let open = Request::OpenPr {
        thread: w.thread,
        title: "Fix login".into(),
        base: "main".into(),
        repos: None,
    };
    let _: Vec<ThreadPr> = w.c.ok(open.clone()).await;
    assert_eq!(
        w.c.call(open).await,
        Err("This thread already has an open PR.".to_string())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_create_keeps_the_push() {
    let mut w = World::start().await;
    w.check().await;
    std::fs::write(w.state().join("fail"), "boom\n").unwrap();
    let failed =
        w.c.call(Request::OpenPr {
            thread: w.thread,
            title: "Fix login".into(),
            base: "main".into(),
            repos: None,
        })
        .await;
    assert!(
        failed.as_ref().is_err_and(|e| e.contains("boom")),
        "{failed:?}"
    );
    assert_eq!(
        git(&w.origin, &["branch", "--list", &w.wt.branch]),
        w.wt.branch
    );
    assert!(w.snapshot().await.prs.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn open_pr_needs_gh_and_something_to_open() {
    let mut w = World::start_with(|state| std::fs::write(state.join("auth"), "1").unwrap()).await;
    let open = Request::OpenPr {
        thread: w.thread,
        title: "Fix login".into(),
        base: "main".into(),
        repos: None,
    };
    assert_eq!(
        w.c.call(open).await,
        Err("GitHub's gh isn't ready.".to_string())
    );
    // A thread without a worktree has nothing to open one for.
    std::fs::remove_file(w.state().join("auth")).unwrap();
    w.check().await;
    let empty = new_thread(&mut w.c, w.channel, "empty").await;
    assert_eq!(
        w.c.call(Request::OpenPr {
            thread: empty,
            title: "Nothing".into(),
            base: "main".into(),
            repos: None,
        })
        .await,
        Err("This thread has no worktree.".to_string())
    );
    assert_eq!(
        w.c.call(Request::OpenPr {
            thread: w.thread,
            title: "  ".into(),
            base: "main".into(),
            repos: None,
        })
        .await,
        Err("Write a title.".to_string())
    );
}
