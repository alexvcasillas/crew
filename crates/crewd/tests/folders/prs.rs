use crew_core::store::{Cleanup, PrState, ThreadPr, ThreadWorktree};
use crew_proto::{
    CheckState, CleanUpAnswer, GhStatus, MergeMethod, PrAction, PrDetails, PrSettings, PrSnapshot,
    ReviewVerdict,
};

use super::*;

pub(super) fn fake_gh(dir: &Path) -> PathBuf {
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
    project: ProjectId,
    channel: ChannelId,
    thread: ThreadId,
    wt: ThreadWorktree,
}

impl World {
    async fn start() -> World {
        Self::start_with(|_| {}).await
    }

    /// `prepare` sees the fake gh's state folder before crewd starts.
    async fn start_with(prepare: impl FnOnce(&Path)) -> World {
        let scripts = tempfile::tempdir().unwrap();
        let gh = fake_gh(scripts.path());
        prepare(&scripts.path().join("state"));
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let d = Daemon::start_opts(tmp, home, World::opts(scripts.path(), gh)).await;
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
        let (project, channel) = add_project(&mut c, &root, None).await;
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
            project,
            channel,
            thread,
            wt,
        }
    }

    fn opts(scripts: &Path, gh: PathBuf) -> ServeOptions {
        ServeOptions {
            no_title_runs: true,
            claude_bin: Some(fake_claude(scripts)),
            crew_mcp_bin: None,
            gh_bin: Some(gh),
            gh_timeout: Some(Duration::from_millis(500)),
            ..ServeOptions::default()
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

    fn set_pr(&self, number: u64, state: &str, base: &str, sha: &str) {
        set_pr_in(
            &self.state(),
            "demo",
            &self.wt.branch,
            number,
            state,
            base,
            sha,
        );
    }

    async fn settled(&mut self) -> (ThreadPr, Vec<ServerMsg>) {
        let seen = self
            .c
            .until(|m| matches!(m, ServerMsg::ThreadPrChanged { pr } if pr.cleanup.is_some()))
            .await;
        match seen.last() {
            Some(ServerMsg::ThreadPrChanged { pr }) => ((**pr).clone(), seen),
            _ => unreachable!(),
        }
    }

    async fn open_then_merged(&mut self, base: &str, sha: &str) {
        self.set_pr(7, "OPEN", base, sha);
        self.check().await;
        assert_eq!(self.told().await.state, PrState::Open);
        self.set_pr(7, "MERGED", base, sha);
    }

    fn branches(&self) -> String {
        git(
            &self.root,
            &["branch", "-a", "--list", &format!("*{}", self.wt.branch)],
        )
    }

    fn lists(&self) -> usize {
        self.gh_calls()
            .iter()
            .filter(|c| c.starts_with("pr list"))
            .count()
    }

    fn set_listed(&self, json: &str) {
        let key = format!("demo__{}", self.wt.branch.replace('/', "_"));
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

    std::fs::remove_file(w.state().join("auth")).unwrap();
    w.check().await;
    let seen =
        w.c.until(|m| {
            matches!(
                m,
                ServerMsg::GhStatusChanged {
                    status: GhStatus::Ready
                }
            )
        })
        .await;
    assert!(seen.iter().any(|m| matches!(
        m,
        ServerMsg::GhStatusChanged {
            status: GhStatus::SignedOut
        }
    )));
    assert_eq!(w.snapshot().await.gh, GhStatus::Ready);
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

fn set_pr_in(
    state: &Path,
    folder: &str,
    branch: &str,
    number: u64,
    pr_state: &str,
    base: &str,
    sha: &str,
) {
    let key = format!("{folder}__{}", branch.replace('/', "_"));
    let json = format!(
        r#"[{{"number":{number},"url":"https://github.com/demo/{folder}/pull/{number}","state":"{pr_state}","baseRefName":"{base}","title":"Fix login","headRefOid":"{sha}"}}]"#
    );
    std::fs::write(state.join(format!("{key}.json")), json).unwrap();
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
            body: None,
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
async fn a_rebased_branch_lists_only_its_own_commits() {
    let mut w = World::start().await;
    std::fs::write(w.root.join("main.txt"), "main\n").unwrap();
    git(&w.root, &["add", "main.txt"]);
    git(
        &w.root,
        &["commit", "-q", "-m", "chore: trim comments (#31)"],
    );
    git(&w.root, &["push", "-q", "origin", "main"]);
    git(&w.wt.path, &["rebase", "-q", "main"]);
    let _: Vec<ThreadPr> =
        w.c.ok(Request::OpenPr {
            thread: w.thread,
            title: "Fix login".into(),
            base: "main".into(),
            repos: None,
            body: None,
        })
        .await;
    let created = created(&w);
    assert!(created.contains("body=- fix login\n"), "{created}");
    assert!(!created.contains("trim comments"), "{created}");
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
            body: None,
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
        body: None,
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
            body: None,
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
        body: None,
    };
    assert_eq!(
        w.c.call(open).await,
        Err("GitHub's gh isn't ready.".to_string())
    );
    std::fs::remove_file(w.state().join("auth")).unwrap();
    w.check().await;
    let empty = new_thread(&mut w.c, w.channel, "empty").await;
    assert_eq!(
        w.c.call(Request::OpenPr {
            thread: empty,
            title: "Nothing".into(),
            base: "main".into(),
            repos: None,
            body: None,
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
            body: None,
        })
        .await,
        Err("Write a title.".to_string())
    );
}

const REMOVED: &str = "PR #7 merged into development · worktree and branch removed";

#[tokio::test(flavor = "multi_thread")]
async fn a_watched_merge_cleans_up() {
    let mut w = World::start().await;
    let files = post_file(&mut w.c, &w.d, w.thread, "").await;
    until_run(&mut w.c, w.thread, RunStatus::Done).await;
    let other = new_thread(&mut w.c, w.channel, "other").await;
    let others = post_file(&mut w.c, &w.d, other, "").await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    w.check().await;
    let (pr, seen) = w.settled().await;
    assert_eq!(pr.state, PrState::Merged);
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })), "{pr:?}");
    // The thread is told first, so nothing newer follows the cleanup.
    assert!(
        system_notes(&seen).iter().any(|n| n == REMOVED),
        "{:?}",
        system_notes(&seen)
    );
    assert!(!w.wt.path.exists());
    assert!(!files.exists());
    assert!(others.is_dir(), "another thread's files stay");
    assert_eq!(w.branches(), "", "the branch and what is remembered of it");
    assert_eq!(
        stored_thread(&mut w.c, w.channel, w.thread).await.worktree,
        None
    );
    assert_eq!(
        git(&w.origin, &["branch", "--list", &w.wt.branch]),
        w.wt.branch
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_first_seen_merged_is_left() {
    let mut w = World::start().await;
    let files = post_file(&mut w.c, &w.d, w.thread, "").await;
    until_run(&mut w.c, w.thread, RunStatus::Done).await;
    w.push();
    w.set_pr(7, "MERGED", "development", &w.head());
    w.check().await;
    let pr = w.told().await;
    assert_eq!(pr.cleanup, None);
    assert!(w.wt.path.exists());
    assert!(files.is_dir());

    let answer: CleanUpAnswer =
        w.c.ok(Request::CleanUp {
            thread: w.thread,
            force: false,
        })
        .await;
    assert_eq!(answer.blocked, None);
    assert!(!w.wt.path.exists());
    assert!(!files.exists());
    assert_eq!(w.branches(), "");
    let (pr, _) = w.settled().await;
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn unsaved_work_blocks_the_automatic_cleanup() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    std::fs::write(w.wt.path.join("notes.txt"), "mine\n").unwrap();
    w.check().await;
    let (pr, _) = w.settled().await;
    assert_eq!(
        pr.cleanup,
        Some(Cleanup::Skipped {
            reason: "1 uncommitted file".into()
        })
    );
    assert!(w.wt.path.join("notes.txt").exists());

    let answer: CleanUpAnswer =
        w.c.ok(Request::CleanUp {
            thread: w.thread,
            force: false,
        })
        .await;
    assert_eq!(answer.blocked.as_deref(), Some("1 uncommitted file"));
    assert!(w.wt.path.exists());

    let answer: CleanUpAnswer =
        w.c.ok(Request::CleanUp {
            thread: w.thread,
            force: true,
        })
        .await;
    assert_eq!(answer.blocked, None);
    assert!(!w.wt.path.exists());
    assert_eq!(w.branches(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn ignored_files_do_not_block() {
    let mut w = World::start().await;
    std::fs::write(w.wt.path.join(".gitignore"), "build/\n").unwrap();
    git(&w.wt.path, &["add", "-A"]);
    git(&w.wt.path, &["commit", "-q", "-m", "ignore build"]);
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    std::fs::create_dir_all(w.wt.path.join("build")).unwrap();
    std::fs::write(w.wt.path.join("build/out.bin"), "x").unwrap();
    w.check().await;
    let (pr, _) = w.settled().await;
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })), "{pr:?}");
    assert!(!w.wt.path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn extra_local_commits_block() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    std::fs::write(w.wt.path.join("later.txt"), "later\n").unwrap();
    git(&w.wt.path, &["add", "-A"]);
    git(&w.wt.path, &["commit", "-q", "-m", "later"]);
    w.check().await;
    let (pr, _) = w.settled().await;
    assert_eq!(
        pr.cleanup,
        Some(Cleanup::Skipped {
            reason: "commits the PR doesn't have".into()
        })
    );
    assert!(w.wt.path.exists());
    assert_ne!(w.branches(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn commits_added_on_github_do_not_block() {
    let mut w = World::start().await;
    w.push();
    let other = w.d.tmp.path().join("other");
    git(
        w.d.tmp.path(),
        &["clone", "-q", w.origin.to_str().unwrap(), "other"],
    );
    git(&other, &["config", "user.name", "Test"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    git(&other, &["checkout", "-q", &w.wt.branch]);
    std::fs::write(other.join("theirs.txt"), "theirs\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "update branch"]);
    git(&other, &["push", "-q"]);
    let theirs = git(&other, &["rev-parse", "HEAD"]);
    assert_ne!(theirs, w.head());

    w.open_then_merged("development", &theirs).await;
    w.check().await;
    let (pr, _) = w.settled().await;
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })), "{pr:?}");
    assert!(!w.wt.path.exists());
    assert_eq!(w.branches(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_github_deleted_after_its_own_commits_does_not_block() {
    let mut w = World::start().await;
    w.push();
    // A commit added on GitHub, merged, and the branch deleted there:
    // only the pull request's own ref still has it.
    let other = w.d.tmp.path().join("other");
    git(
        w.d.tmp.path(),
        &["clone", "-q", w.origin.to_str().unwrap(), "other"],
    );
    git(&other, &["config", "user.name", "Test"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    git(&other, &["checkout", "-q", &w.wt.branch]);
    std::fs::write(other.join("theirs.txt"), "theirs\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "update branch"]);
    git(&other, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
    let theirs = git(&other, &["rev-parse", "HEAD"]);
    let head = w.head();
    w.set_pr(7, "OPEN", "development", &head);
    w.check().await;
    w.told().await;
    git(&w.origin, &["branch", "-q", "-D", &w.wt.branch]);
    w.set_pr(7, "MERGED", "development", &theirs);
    w.check().await;
    let (pr, _) = w.settled().await;
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })), "{pr:?}");
    assert!(!w.wt.path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_run_postpones_it() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    post(&mut w.c, w.thread, "@Sleeper wait").await;
    let run = until_run(&mut w.c, w.thread, RunStatus::Working).await;
    w.check().await;
    let pr = w.told().await;
    assert_eq!(pr.state, PrState::Merged);
    assert_eq!(pr.cleanup, None, "not while Sleeper works there");
    assert!(w.wt.path.exists());

    w.c.call(Request::StopRun { run: run.id }).await.unwrap();
    until_run(&mut w.c, w.thread, RunStatus::Stopped).await;
    w.check().await;
    let (pr, _) = w.settled().await;
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })), "{pr:?}");
    assert!(!w.wt.path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_setting_off_leaves_it() {
    let mut w = World::start().await;
    w.c.call(Request::SetPrSettings {
        settings: PrSettings {
            auto_cleanup: false,
        },
    })
    .await
    .unwrap();
    let seen =
        w.c.until(|m| matches!(m, ServerMsg::PrSettingsChanged { .. }))
            .await;
    assert!(matches!(
        seen.last(),
        Some(ServerMsg::PrSettingsChanged { settings }) if !settings.auto_cleanup
    ));
    assert!(!w.snapshot().await.pr_settings.auto_cleanup);

    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    w.check().await;
    let pr = w.told().await;
    assert_eq!(pr.state, PrState::Merged);
    assert_eq!(pr.cleanup, None);
    w.check().await;
    assert!(w.wt.path.exists());
    assert_ne!(w.branches(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worktree_removed_by_hand_still_loses_its_branch() {
    let mut w = World::start().await;
    let files = post_file(&mut w.c, &w.d, w.thread, "").await;
    until_run(&mut w.c, w.thread, RunStatus::Done).await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    w.c.call(Request::Discard {
        thread: w.thread,
        repos: None,
        delete_branch: false,
    })
    .await
    .unwrap();
    assert!(!w.wt.path.exists());
    assert!(files.is_dir(), "the work goes on after a discard");
    assert_ne!(w.branches(), "");

    w.check().await;
    let (pr, seen) = w.settled().await;
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })), "{pr:?}");
    assert_eq!(w.branches(), "");
    assert!(!files.exists());
    assert!(system_notes(&seen).iter().any(|n| n == REMOVED));
}

struct Folder {
    d: Daemon,
    c: Client,
    scripts: TempDir,
    root: PathBuf,
    channel: ChannelId,
    thread: ThreadId,
}

async fn folder() -> Folder {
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
    for repo in ["api", "web"] {
        let bare = format!("{repo}.git");
        git(d.tmp.path(), &["init", "-q", "--bare", "-b", "main", &bare]);
        let origin = d.tmp.path().join(&bare);
        git(
            &root.join(repo),
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root.join(repo), &["push", "-q", "-u", "origin", "main"]);
    }
    let (_, channel) = add_project(&mut c, &root, None).await;
    c.call(Request::SubscribeAll).await.unwrap();
    let thread = new_thread(&mut c, channel, "Fix login").await;
    Folder {
        d,
        c,
        scripts,
        root,
        channel,
        thread,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn open_pr_for_a_folder_leaves_out_a_repo_with_nothing_to_push() {
    let Folder {
        d,
        mut c,
        scripts,
        thread,
        ..
    } = folder().await;
    set_edits(scripts.path(), &[("api/a.txt", "api change")]);
    post(&mut c, thread, "@Forge fix it").await;
    until_run(&mut c, thread, RunStatus::Done).await;
    c.call(Request::CheckPrs).await.unwrap();
    let prs: Vec<ThreadPr> = c
        .ok(Request::OpenPr {
            thread,
            title: "Fix login".into(),
            base: "main".into(),
            repos: Some(vec!["api".into(), "web".into()]),
            body: None,
        })
        .await;
    let repos: Vec<&str> = prs.iter().map(|pr| pr.repo.as_str()).collect();
    assert_eq!(repos, ["api"]);
    assert_eq!(
        git(
            &d.tmp.path().join("web.git"),
            &["branch", "--list", "crew/*"]
        ),
        ""
    );
    assert_eq!(
        c.call(Request::OpenPr {
            thread,
            title: "Fix login".into(),
            base: "main".into(),
            repos: Some(vec!["web".into()]),
            body: None,
        })
        .await,
        Err("Nothing to open a PR for.".to_string())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_repo_of_a_folder_is_cleaned_alone() {
    let Folder {
        d,
        mut c,
        scripts,
        root,
        channel,
        thread,
    } = folder().await;
    let state = scripts.path().join("state");
    set_edits(
        scripts.path(),
        &[("api/a.txt", "api change"), ("web/new.txt", "web file")],
    );
    let files = post_file(&mut c, &d, thread, "@Forge fix it").await;
    until_run(&mut c, thread, RunStatus::Done).await;
    let wt = stored_thread(&mut c, channel, thread)
        .await
        .worktree
        .unwrap();
    let mut heads = Vec::new();
    for repo in ["api", "web"] {
        let dir = wt.path.join(repo);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "fix login"]);
        git(&dir, &["push", "-q", "-u", "origin", &wt.branch]);
        let head = git(&dir, &["rev-parse", "HEAD"]);
        set_pr_in(&state, repo, &wt.branch, 7, "OPEN", "development", &head);
        heads.push(head);
    }
    c.call(Request::CheckPrs).await.unwrap();
    set_pr_in(
        &state,
        "api",
        &wt.branch,
        7,
        "MERGED",
        "development",
        &heads[0],
    );
    c.call(Request::CheckPrs).await.unwrap();
    let seen = c
        .until(|m| matches!(m, ServerMsg::ThreadPrChanged { pr } if pr.cleanup.is_some()))
        .await;
    let Some(ServerMsg::ThreadPrChanged { pr }) = seen.last() else {
        unreachable!()
    };
    assert_eq!(pr.repo, "api");
    assert!(matches!(pr.cleanup, Some(Cleanup::Done { .. })), "{pr:?}");
    assert!(!wt.path.join("api").exists());
    assert!(wt.path.join("web").exists(), "web's is still open");
    assert!(files.is_dir(), "web still needs them");
    let left = stored_thread(&mut c, channel, thread)
        .await
        .worktree
        .unwrap();
    let repos: Vec<&str> = left.repos.iter().map(|r| r.repo.as_str()).collect();
    assert_eq!(repos, ["web"]);
    assert_eq!(
        git(&root.join("api"), &["branch", "-a", "--list", "*crew/*"]),
        ""
    );
    assert_ne!(
        git(&root.join("web"), &["branch", "--list", &wt.branch]),
        ""
    );

    set_pr_in(
        &state,
        "web",
        &wt.branch,
        7,
        "MERGED",
        "development",
        &heads[1],
    );
    c.call(Request::CheckPrs).await.unwrap();
    c.until(
        |m| matches!(m, ServerMsg::ThreadPrChanged { pr } if pr.repo == "web" && pr.cleanup.is_some()),
    )
    .await;
    assert!(!wt.path.exists());
    assert!(!files.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn clean_up_needs_a_merged_pr() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.check().await;
    assert_eq!(
        w.c.call(Request::CleanUp {
            thread: w.thread,
            force: true,
        })
        .await,
        Err("This thread has no merged PR.".to_string())
    );
    assert!(w.wt.path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn gh_is_left_alone_until_there_is_something_to_ask() {
    let w = World::start().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.gh_calls(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_check_does_not_hold_the_connection() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    std::fs::write(w.state().join("delay"), "20").unwrap();
    let check = w.c.send(Request::CheckPrs).await;
    let settings = PrSettings { auto_cleanup: true };
    w.c.call(Request::SetPrSettings { settings }).await.unwrap();
    let answered =
        w.c.pending
            .iter()
            .any(|m| matches!(m, ServerMsg::Response { id, .. } if *id == check));
    assert!(!answered, "the check was answered first");
    w.c.response(check).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_that_is_not_this_threads_is_ignored() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    let listed = |extra: &str| {
        format!(
            r#"[{{"number":3,"url":"https://github.com/demo/demo/pull/3","state":"MERGED","baseRefName":"main","title":"Old","headRefOid":"{head}",{extra}}}]"#
        )
    };
    w.set_listed(&listed(r#""createdAt":"2020-01-01T00:00:00Z""#));
    w.check().await;
    assert!(w.snapshot().await.prs.is_empty());
    w.set_listed(&listed(r#""isCrossRepository":true"#));
    w.check().await;
    assert!(w.snapshot().await.prs.is_empty());
    assert_eq!(w.lists(), 2);

    let soon = chrono::Utc::now() + chrono::Duration::minutes(1);
    let own = format!(
        r#""isCrossRepository":false,"createdAt":"{}""#,
        soon.to_rfc3339()
    );
    w.set_listed(&listed(&own));
    w.check().await;
    assert_eq!(w.told().await.number, 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merged_pr_is_only_asked_about_again_once_its_branch_moves() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "MERGED", "main", &w.head());
    w.check().await;
    assert_eq!(w.told().await.state, PrState::Merged);
    assert_eq!(w.lists(), 1);
    w.check().await;
    w.check().await;
    assert_eq!(w.lists(), 1, "nothing changed");

    std::fs::write(w.wt.path.join("more.txt"), "more\n").unwrap();
    git(&w.wt.path, &["add", "-A"]);
    git(&w.wt.path, &["commit", "-q", "-m", "more"]);
    w.check().await;
    assert_eq!(w.lists(), 2, "the branch moved");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_project_is_left_alone() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    let lists = w.lists();
    w.c.call(Request::RemoveProject { project: w.project })
        .await
        .unwrap();
    w.check().await;
    assert_eq!(w.lists(), lists, "not asked about");
    assert_ne!(w.branches(), "", "nothing removed");
    let pr = &w.snapshot().await.prs;
    assert!(pr.iter().all(|pr| pr.cleanup.is_none()), "{pr:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn commits_on_a_detached_head_block() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    // The agent left the branch and committed: only the worktree's HEAD
    // has it.
    git(&w.wt.path, &["checkout", "-q", "--detach"]);
    std::fs::write(w.wt.path.join("late.txt"), "late\n").unwrap();
    git(&w.wt.path, &["add", "-A"]);
    git(&w.wt.path, &["commit", "-q", "-m", "late"]);
    w.check().await;
    let (pr, _) = w.settled().await;
    assert_eq!(
        pr.cleanup,
        Some(Cleanup::Skipped {
            reason: "commits the PR doesn't have".into()
        })
    );
    assert!(w.wt.path.join("late.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn files_outside_the_repos_block_the_last_cleanup() {
    let Folder {
        d: _d,
        mut c,
        scripts,
        root: _root,
        channel,
        thread,
    } = folder().await;
    let state = scripts.path().join("state");
    set_edits(
        scripts.path(),
        &[("api/a.txt", "api change"), ("web/new.txt", "web file")],
    );
    post(&mut c, thread, "@Forge fix it").await;
    until_run(&mut c, thread, RunStatus::Done).await;
    let wt = stored_thread(&mut c, channel, thread)
        .await
        .worktree
        .unwrap();
    let mut heads = Vec::new();
    for repo in ["api", "web"] {
        let dir = wt.path.join(repo);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "fix login"]);
        git(&dir, &["push", "-q", "-u", "origin", &wt.branch]);
        let head = git(&dir, &["rev-parse", "HEAD"]);
        set_pr_in(&state, repo, &wt.branch, 7, "OPEN", "development", &head);
        heads.push(head);
    }
    c.call(Request::CheckPrs).await.unwrap();
    std::fs::write(wt.path.join("PLAN.md"), "the plan\n").unwrap();
    for (repo, head) in ["api", "web"].iter().zip(&heads) {
        set_pr_in(&state, repo, &wt.branch, 7, "MERGED", "development", head);
    }
    c.call(Request::CheckPrs).await.unwrap();
    let mut cleanups = Vec::new();
    while cleanups.len() < 2 {
        let seen = c
            .until(|m| matches!(m, ServerMsg::ThreadPrChanged { pr } if pr.cleanup.is_some()))
            .await;
        let Some(ServerMsg::ThreadPrChanged { pr }) = seen.last() else {
            unreachable!()
        };
        cleanups.push(pr.cleanup.clone().unwrap());
    }
    // The first repo goes; the last would take the folder with it.
    assert!(matches!(cleanups[0], Cleanup::Done { .. }), "{cleanups:?}");
    assert_eq!(
        cleanups[1],
        Cleanup::Skipped {
            reason: "1 file outside the repos".into()
        }
    );
    assert!(wt.path.join("PLAN.md").exists());

    let answer: CleanUpAnswer = serde_json::from_value(
        c.call(Request::CleanUp {
            thread,
            force: false,
        })
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        answer
            .blocked
            .as_deref()
            .map(|b| b.contains("1 file outside the repos")),
        Some(true)
    );
    let answer: CleanUpAnswer = serde_json::from_value(
        c.call(Request::CleanUp {
            thread,
            force: true,
        })
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(answer.blocked, None);
    assert!(!wt.path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_details_come_from_github() {
    let mut w = World::start().await;
    let details = Request::PrDetails {
        thread: w.thread,
        repo: String::new(),
    };
    assert_eq!(
        w.c.call(details.clone()).await.unwrap_err(),
        "This thread has no pull request."
    );

    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.check().await;
    assert_eq!(w.told().await.number, 7);
    std::fs::write(
        w.state().join("demo__view_7.json"),
        r#"{"number":7,"title":"Fix login","state":"OPEN","url":"https://github.com/demo/demo/pull/7",
            "author":{"login":"alex"},"baseRefName":"main","headRefName":"crew/fix-login",
            "additions":3,"deletions":1,"changedFiles":2,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN",
            "statusCheckRollup":[{"__typename":"CheckRun","name":"check","status":"COMPLETED","conclusion":"SUCCESS","workflowName":"CI"}]}"#,
    )
    .unwrap();
    let got: PrDetails = serde_json::from_value(w.c.call(details.clone()).await.unwrap()).unwrap();
    assert_eq!((got.number, got.title.as_str()), (7, "Fix login"));
    assert_eq!(got.author, "alex");
    assert_eq!(got.checks[0].state, CheckState::Passed);
    assert!(got.fetched_at > 0);
    assert!(
        w.gh_calls()
            .iter()
            .any(|c| c.starts_with("pr view 7 --json ")),
        "{:?}",
        w.gh_calls()
    );

    std::fs::remove_file(w.state().join("demo__view_7.json")).unwrap();
    assert_eq!(
        w.c.call(details).await.unwrap_err(),
        "no pull requests found"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn committed_work_is_told_apart_from_uncommitted() {
    let mut w = World::start().await;
    std::fs::write(w.wt.path.join("draft.txt"), "draft\n").unwrap();
    let changes: crew_proto::ThreadChanges = serde_json::from_value(
        w.c.call(Request::ThreadDiff { thread: w.thread })
            .await
            .unwrap(),
    )
    .unwrap();
    let paths = |files: &[crew_core::worktree::FileChange]| -> Vec<String> {
        files.iter().map(|f| f.path.clone()).collect()
    };
    assert_eq!(paths(&changes.files), ["draft.txt"]);
    assert_eq!(paths(&changes.committed), ["fix.txt"]);
    assert_eq!(changes.committed[0].added, 1);
}

async fn act(w: &mut World, action: PrAction) -> Result<serde_json::Value, String> {
    let thread = w.thread;
    w.c.call(Request::PrAct {
        thread,
        repo: String::new(),
        action,
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_actions_run_gh() {
    let mut w = World::start().await;
    let comment = PrAction::Comment { body: "Hi".into() };
    assert_eq!(
        act(&mut w, comment.clone()).await.unwrap_err(),
        "This thread has no pull request."
    );
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.check().await;
    assert_eq!(w.told().await.number, 7);
    let said = |w: &World, call: &str| w.gh_calls().iter().any(|c| c == call);

    act(
        &mut w,
        PrAction::Merge {
            method: MergeMethod::Squash,
            auto: true,
            head: "abc123".into(),
        },
    )
    .await
    .unwrap();
    assert!(
        said(&w, "pr merge 7 --squash --auto --match-head-commit abc123"),
        "{:?}",
        w.gh_calls()
    );
    let merge = PrAction::Merge {
        method: MergeMethod::Rebase,
        auto: false,
        head: String::new(),
    };
    act(&mut w, merge).await.unwrap();
    assert!(said(&w, "pr merge 7 --rebase"));

    act(&mut w, PrAction::UpdateBranch { rebase: false })
        .await
        .unwrap();
    assert!(said(&w, "pr update-branch 7"));
    act(&mut w, PrAction::Ready).await.unwrap();
    assert!(said(&w, "pr ready 7"));
    act(&mut w, PrAction::Draft).await.unwrap();
    assert!(said(&w, "pr ready 7 --undo"));

    let review = |verdict, body: &str| PrAction::Review {
        verdict,
        body: body.into(),
    };
    act(&mut w, review(ReviewVerdict::Approve, " "))
        .await
        .unwrap();
    assert!(said(&w, "pr review 7 --approve"));
    act(
        &mut w,
        review(ReviewVerdict::RequestChanges, "Fix the loop"),
    )
    .await
    .unwrap();
    assert!(said(
        &w,
        "pr review 7 --request-changes --body Fix the loop"
    ));
    act(&mut w, comment).await.unwrap();
    assert!(said(&w, "pr comment 7 --body Hi"));

    for empty in [
        review(ReviewVerdict::RequestChanges, " "),
        review(ReviewVerdict::Comment, ""),
        PrAction::Comment { body: "\n".into() },
    ] {
        assert_eq!(
            act(&mut w, empty).await.unwrap_err(),
            "Write what you have to say first."
        );
    }

    std::fs::write(
        w.state().join("refuse"),
        "Can not approve your own pull request",
    )
    .unwrap();
    assert_eq!(
        act(&mut w, review(ReviewVerdict::Approve, ""))
            .await
            .unwrap_err(),
        "Can not approve your own pull request"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_checks_are_run_again_by_their_runs() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.check().await;
    assert_eq!(w.told().await.number, 7);
    let view =
        |checks: &str| format!(r#"{{"number":7,"state":"OPEN","statusCheckRollup":[{checks}]}}"#);
    let check = |name: &str, conclusion: &str, run: u32| {
        format!(
            r#"{{"__typename":"CheckRun","name":"{name}","status":"COMPLETED","conclusion":"{conclusion}","detailsUrl":"https://github.com/demo/demo/actions/runs/{run}/job/1"}}"#
        )
    };
    let path = w.state().join("demo__view_7.json");
    std::fs::write(&path, view(&check("build", "SUCCESS", 5))).unwrap();
    assert_eq!(
        act(&mut w, PrAction::RerunFailed).await.unwrap_err(),
        "No failed check to run again."
    );
    let checks = [
        check("build", "SUCCESS", 5),
        check("test", "FAILURE", 6),
        check("lint", "FAILURE", 6),
        check("docs", "FAILURE", 9),
    ]
    .join(",");
    std::fs::write(&path, view(&checks)).unwrap();
    act(&mut w, PrAction::RerunFailed).await.unwrap();
    let reruns: Vec<String> = w
        .gh_calls()
        .into_iter()
        .filter(|c| c.starts_with("run rerun"))
        .collect();
    assert_eq!(reruns, ["run rerun 6 --failed", "run rerun 9 --failed"]);

    let details: PrDetails = serde_json::from_value(
        w.c.call(Request::PrDetails {
            thread: w.thread,
            repo: String::new(),
        })
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(details.viewer, "alex");
}

#[tokio::test(flavor = "multi_thread")]
async fn controlling_crew_is_off_until_turned_on() {
    let mut w = World::start().await;
    assert!(!w.snapshot().await.control);
    assert_eq!(
        w.c.call(Request::ControlHello).await.unwrap_err(),
        "Controlling Crew through MCP is turned off. Turn it on in Crew: Settings › General › AI control."
    );
    w.c.call(Request::SetControl { on: true }).await.unwrap();
    let seen =
        w.c.until(|m| matches!(m, ServerMsg::ControlChanged { .. }))
            .await;
    assert!(matches!(
        seen.last(),
        Some(ServerMsg::ControlChanged { on: true })
    ));
    w.c.call(Request::ControlHello).await.unwrap();
    assert!(w.snapshot().await.control);
    w.c.call(Request::SetControl { on: false }).await.unwrap();
    assert!(w.c.call(Request::ControlHello).await.is_err());
}

impl World {
    /// Review #`number` of this thread's own PR, started in the same channel.
    async fn review_own_pr(&mut self, number: u64) -> ThreadId {
        let refspec = format!("HEAD:refs/pull/{number}/head");
        git(&self.wt.path, &["push", "-q", "-f", "origin", &refspec]);
        let head = self.head();
        let json = format!(
            r#"{{"number":{number},"title":"Fix login","state":"OPEN","isDraft":false,
            "url":"https://github.com/demo/demo/pull/{number}","author":{{"login":"me"}},
            "baseRefName":"main","headRefName":"{}","headRefOid":"{head}"}}"#,
            self.wt.branch
        );
        std::fs::write(self.state().join(format!("demo__view_{number}.json")), json).unwrap();
        let review: ThreadId = serde_json::from_value(
            self.c
                .call(Request::StartReview {
                    channel: self.channel,
                    pr: format!("#{number}"),
                    message: String::new(),
                })
                .await
                .unwrap(),
        )
        .unwrap();
        for (line, body) in [
            (1, "This drops the error.\n\nSecond paragraph."),
            (1, "Typo here."),
        ] {
            self.c
                .call(Request::AddDraft {
                    thread: review,
                    repo: String::new(),
                    path: "fix.txt".into(),
                    line,
                    side: crew_proto::Side::Right,
                    reply_to: None,
                    body: body.into(),
                })
                .await
                .unwrap();
        }
        review
    }

    /// Quill worked here before Forge, and its session is compacted now.
    async fn compact_quill(&mut self) {
        let thread = self.thread;
        for body in ["@Quill look", "@Forge go on"] {
            post(&mut self.c, thread, body).await;
            until_run(&mut self.c, thread, RunStatus::Done).await;
        }
        let agents: Vec<crew_core::store::StoredAgent> = self
            .c
            .ok(Request::ListAgents {
                include_deleted: false,
            })
            .await;
        let agent = agents.iter().find(|a| a.spec.name == "Quill").unwrap().id;
        self.c
            .call(Request::CompactContext { thread, agent })
            .await
            .unwrap();
        assert!(
            until_run(&mut self.c, thread, RunStatus::Done)
                .await
                .compact
        );
    }

    async fn said(&mut self, thread: ThreadId, starts: &str) -> crew_core::store::StoredMessage {
        let seen = self
            .c
            .until(|m| {
                matches!(m, ServerMsg::Message { thread: t, message }
                    if *t == thread && message.body.starts_with(starts))
            })
            .await;
        match seen.into_iter().last() {
            Some(ServerMsg::Message { message, .. }) => message,
            _ => unreachable!(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn findings_go_to_the_thread_that_opened_the_pr() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.check().await;
    w.told().await;
    let review = w.review_own_pr(7).await;
    w.compact_quill().await;

    w.c.call(Request::SendFindings { thread: review })
        .await
        .unwrap();

    let sent = w.said(w.thread, "@Forge").await;
    assert_eq!(sent.author, Author::You);
    assert_eq!(
        sent.body,
        "@Forge findings from the review of #7 in “Review #7 · Fix login”. Fix what holds up, push, \
         and say what you left and why:\n\n1. `fix.txt:1` This drops the error.\n2. `fix.txt:1` Typo here."
    );
    let note = w.said(review, "Sent 2 findings").await;
    assert_eq!(note.author, Author::System);
    assert_eq!(note.body, "Sent 2 findings to Forge in “fix login”.");
    until_run(&mut w.c, w.thread, RunStatus::Done).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn findings_of_a_pr_crew_did_not_open_have_nowhere_to_go() {
    let mut w = World::start().await;
    let review = w.review_own_pr(9).await;
    let err =
        w.c.call(Request::SendFindings { thread: review })
            .await
            .unwrap_err();
    assert_eq!(
        err,
        "#9 wasn't opened from a Crew thread, so there's no agent to send to."
    );
}

impl World {
    /// What `gh pr view 7` answers: the checks as (name, conclusion), comments as (author, body,
    /// ISO time), and whether it conflicts.
    fn set_view7(&self, checks: &[(&str, &str)], comments: &[(&str, &str, &str)], conflicts: bool) {
        let checks: Vec<String> = checks
            .iter()
            .map(|(name, c)| {
                format!(r#"{{"__typename":"CheckRun","name":"{name}","status":"COMPLETED","conclusion":"{c}"}}"#)
            })
            .collect();
        let comments: Vec<String> = comments
            .iter()
            .map(|(who, body, at)| {
                format!(r#"{{"author":{{"login":"{who}"}},"body":{body:?},"createdAt":"{at}","url":"u"}}"#)
            })
            .collect();
        let json = format!(
            r#"{{"number":7,"title":"Fix login","state":"OPEN","isDraft":false,
            "url":"https://github.com/demo/demo/pull/7","author":{{"login":"alex"}},
            "baseRefName":"main","headRefName":"{}","headRefOid":"{}",
            "mergeable":"{}","statusCheckRollup":[{}],"comments":[{}]}}"#,
            self.wt.branch,
            self.head(),
            if conflicts {
                "CONFLICTING"
            } else {
                "MERGEABLE"
            },
            checks.join(","),
            comments.join(",")
        );
        std::fs::write(self.state().join("demo__view_7.json"), json).unwrap();
    }

    /// Rewrites the fake view of #7 with `from` changed to `to`.
    fn edit_view7(&self, from: &str, to: &str) {
        let path = self.state().join("demo__view_7.json");
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(json.contains(from), "{from} not in the view");
        std::fs::write(path, json.replacen(from, to, 1)).unwrap();
    }

    async fn watched_pr(&mut self) {
        self.push();
        self.set_pr(7, "OPEN", "main", &self.head());
        self.set_view7(
            &[("check", "SUCCESS")],
            &[("mara", "Old news.", "2026-12-01T10:00:00Z")],
            false,
        );
        self.check().await;
        self.told().await;
    }

    fn notes(&self) -> Vec<String> {
        let db = rusqlite::Connection::open(self.d.home.join("crew.db")).unwrap();
        let mut stmt = db
            .prepare("SELECT body FROM messages WHERE thread_id = ?1 AND author_kind = 'system' ORDER BY ord")
            .unwrap();
        stmt.query_map([self.thread.0.to_string()], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_watch_notes_failed_checks_comments_and_conflicts_once() {
    let mut w = World::start().await;
    w.watched_pr().await;
    let before = w.notes();

    w.set_view7(
        &[("check", "FAILURE"), ("lint", "SUCCESS")],
        &[
            ("mara", "Old news.", "2026-12-01T10:00:00Z"),
            (
                "nick",
                "Could we keep the old name?\nIt's in the docs.",
                "2026-12-15T10:00:00Z",
            ),
            ("alex", "My own note.", "2026-12-15T10:05:00Z"),
        ],
        true,
    );
    w.check().await;
    let sha7 = w.head()[..7].to_string();
    w.said(w.thread, "#7 conflicts").await;
    let new: Vec<String> = w.notes()[before.len()..].to_vec();
    assert_eq!(
        new,
        [
            format!("Checks failed on #7 at {sha7}: check."),
            "nick commented on #7: “Could we keep the old name?”".to_string(),
            "#7 conflicts with main now.".to_string(),
        ]
    );

    w.check().await;
    w.check().await;
    assert_eq!(w.notes().len(), before.len() + 3, "told once");
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_fix_wakes_the_agent_and_stops_after_three_tries() {
    let mut w = World::start().await;
    w.watched_pr().await;
    w.c.call(Request::SetAutoFix {
        thread: w.thread,
        repo: String::new(),
        on: true,
    })
    .await
    .unwrap();
    w.c.until(|m| matches!(m, ServerMsg::ThreadPrChanged { pr } if pr.watch.auto_fix))
        .await;

    w.compact_quill().await;
    w.set_view7(&[("check", "FAILURE")], &[], false);
    w.check().await;
    let sha7 = w.head()[..7].to_string();
    let woke = w.said(w.thread, "@Forge").await;
    assert_eq!(woke.author, Author::System);
    assert_eq!(
        woke.body,
        format!(
            "@Forge checks failed on #7 at {sha7}: check. Read the failing job with \
             `gh run view --log-failed`, fix it and push."
        )
    );
    until_run(&mut w.c, w.thread, RunStatus::Done).await;

    for i in 0..3 {
        let at = format!("2026-12-15T11:0{i}:00Z");
        w.set_view7(
            &[("check", "FAILURE")],
            &[("nick", "Still broken.", &at)],
            false,
        );
        w.check().await;
        if i < 2 {
            w.said(w.thread, "@Forge nick commented").await;
            until_run(&mut w.c, w.thread, RunStatus::Done).await;
        }
    }
    w.said(w.thread, "Auto-fix stopped").await;
    assert_eq!(
        w.notes().last().unwrap(),
        "Auto-fix stopped after 3 tries on #7. Over to you: nick commented on #7: “Still broken.”"
    );
    // Said once: after that, news comes as plain notes.
    w.set_view7(
        &[("check", "FAILURE")],
        &[("nick", "Any news?", "2026-12-15T11:30:00Z")],
        false,
    );
    w.check().await;
    w.said(w.thread, "nick commented on #7: “Any news?”").await;
    assert_eq!(
        w.notes()
            .iter()
            .filter(|n| n.starts_with("Auto-fix stopped"))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_merge_state_does_not_retell_a_conflict() {
    let mut w = World::start().await;
    w.watched_pr().await;
    w.set_view7(&[("check", "SUCCESS")], &[], true);
    w.check().await;
    w.said(w.thread, "#7 conflicts").await;
    w.edit_view7("\"CONFLICTING\"", "\"UNKNOWN\"");
    w.check().await;
    w.set_view7(&[("check", "SUCCESS")], &[], true);
    w.check().await;
    w.check().await;
    let told = w
        .notes()
        .iter()
        .filter(|n| n.contains("conflicts with"))
        .count();
    assert_eq!(told, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn comments_wait_until_your_login_is_known() {
    let mut w = World::start().await;
    std::fs::write(w.state().join("viewer_fails"), "").unwrap();
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.set_view7(
        &[("check", "SUCCESS")],
        &[
            ("alex", "My own note.", "2026-12-15T10:05:00Z"),
            ("nick", "Looks close.", "2026-12-15T10:06:00Z"),
        ],
        false,
    );
    w.check().await;
    w.told().await;
    w.check().await;
    assert!(!w.notes().iter().any(|n| n.contains("commented")));

    std::fs::remove_file(w.state().join("viewer_fails")).unwrap();
    w.check().await;
    w.said(w.thread, "nick commented on #7").await;
    assert!(!w.notes().iter().any(|n| n.starts_with("alex commented")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_crew_opens_tells_its_first_failure() {
    let mut w = World::start().await;
    w.push();
    w.set_pr(7, "OPEN", "main", &w.head());
    w.set_view7(&[("check", "FAILURE")], &[], false);
    w.check().await;
    w.said(w.thread, "Checks failed on #7").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_asking_for_changes_is_told() {
    let mut w = World::start().await;
    w.watched_pr().await;
    w.set_view7(&[("check", "SUCCESS")], &[], false);
    w.edit_view7(
        "\"comments\":[",
        r#""latestReviews":[{"author":{"login":"nick"},"state":"CHANGES_REQUESTED","body":"Please split this.","submittedAt":"2026-12-15T12:00:00Z"}],"comments":["#,
    );
    w.check().await;
    w.said(
        w.thread,
        "nick asked for changes on #7: “Please split this.”",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mention_in_a_quoted_comment_wakes_nobody_else() {
    let mut w = World::start().await;
    w.watched_pr().await;
    w.c.call(Request::SetAutoFix {
        thread: w.thread,
        repo: String::new(),
        on: true,
    })
    .await
    .unwrap();
    w.c.until(|m| matches!(m, ServerMsg::ThreadPrChanged { pr } if pr.watch.auto_fix))
        .await;
    w.set_view7(
        &[("check", "SUCCESS")],
        &[(
            "nick",
            "LGTM, but @Luna and @types/node should look.",
            "2026-12-15T12:00:00Z",
        )],
        false,
    );
    w.check().await;
    let woke = w.said(w.thread, "@Forge nick commented").await;
    let (known, unknown) = crew_core::mention::parse_mentions(&woke.body, &["Forge", "Luna"]);
    assert_eq!(known, ["Forge"]);
    assert!(unknown.is_empty());
    assert!(!w.notes().iter().any(|n| n.starts_with("No agent")));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_pr_does_not_replay_its_comments_after_an_unknown_login() {
    let mut w = World::start().await;
    std::fs::write(w.state().join("viewer_fails"), "").unwrap();
    w.watched_pr().await;
    // As a pull request watched before the watch existed.
    let db = rusqlite::Connection::open(w.d.home.join("crew.db")).unwrap();
    db.execute("UPDATE thread_prs SET watch = NULL", [])
        .unwrap();
    w.set_view7(
        &[("check", "SUCCESS")],
        &[
            ("mara", "Old news.", "2026-12-01T10:00:00Z"),
            ("nick", "Older still.", "2026-12-02T10:00:00Z"),
        ],
        false,
    );
    w.check().await;
    std::fs::remove_file(w.state().join("viewer_fails")).unwrap();
    w.check().await;
    w.check().await;
    assert!(
        !w.notes().iter().any(|n| n.contains("commented")),
        "{:?}",
        w.notes()
    );
}

#[path = "prs/removals.rs"]
mod removals;
