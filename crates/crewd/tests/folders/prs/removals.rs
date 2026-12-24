//! Cleanups that a stopped crewd left halfway.

use crew_core::store::Store;

use super::*;

/// How far the stopped crewd got, each step after the ones before it.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
enum Got {
    Noted,
    FolderMoved,
    RecordPruned,
    BranchDeleted,
    ThreadCleared,
}

const STEPS: [Got; 5] = [
    Got::Noted,
    Got::FolderMoved,
    Got::RecordPruned,
    Got::BranchDeleted,
    Got::ThreadCleared,
];

/// A stopped crewd's home, with its thread's pull request merged and the cleanup begun.
struct Stopped {
    _tmp: TempDir,
    home: PathBuf,
    scripts: TempDir,
    root: PathBuf,
    thread: ThreadId,
    wt: ThreadWorktree,
}

impl Stopped {
    async fn at(got: Got) -> Stopped {
        Self::with(got, |_| {}).await
    }

    /// `prepare` runs before the cleanup begins.
    async fn with(got: Got, prepare: impl FnOnce(&World)) -> Stopped {
        let mut w = World::start().await;
        w.push();
        w.set_pr(7, "OPEN", "development", &w.head());
        w.check().await;
        assert_eq!(w.told().await.state, PrState::Open);
        prepare(&w);
        let tip = w.head();
        let World {
            d,
            scripts,
            root,
            thread,
            wt,
            ..
        } = w;
        let Daemon { tmp, home, served } = d;
        served.stop().await;
        let s = Stopped {
            _tmp: tmp,
            home,
            scripts,
            root,
            thread,
            wt,
        };
        let mut pr = s.pr();
        pr.state = PrState::Merged;
        pr.watch.removing = Some(tip);
        s.store().upsert_thread_pr(&pr).unwrap();
        if got >= Got::FolderMoved {
            let moved = s.home.join("removing/half");
            std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
            std::fs::rename(&s.wt.path, &moved).unwrap();
            std::fs::remove_file(moved.join("a.txt")).unwrap();
        }
        if got >= Got::RecordPruned {
            git(&s.root, &["worktree", "prune"]);
        }
        if got >= Got::BranchDeleted {
            git(&s.root, &["branch", "-q", "-D", &s.wt.branch]);
        }
        if got >= Got::ThreadCleared {
            s.store().set_thread_worktree(s.thread, None).unwrap();
        }
        s
    }

    fn store(&self) -> Store {
        Store::open(&self.home.join("crew.db")).unwrap()
    }

    fn pr(&self) -> ThreadPr {
        self.store().thread_prs_of(self.thread).unwrap().remove(0)
    }

    fn removed_notes(&self) -> usize {
        let messages = self.store().messages(self.thread).unwrap();
        messages.iter().filter(|m| m.body == REMOVED).count()
    }

    async fn serve(&self) -> Served {
        let gh = self.scripts.path().join("gh.sh");
        Served::start(&self.home, World::opts(self.scripts.path(), gh)).await
    }

    /// Runs crewd until it is through with the cleanup.
    async fn next_crewd(&self) -> ThreadPr {
        let served = self.serve().await;
        timeout(WAIT, async {
            while self.pr().watch.removing.is_some() || self.pr().cleanup.is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the cleanup wasn't finished");
        served.stop().await;
        self.pr()
    }

    async fn trash_is_emptied(&self) {
        let left = || std::fs::read_dir(self.home.join("removing")).map_or(0, |d| d.count());
        timeout(WAIT, async {
            while left() > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a moved folder was left");
    }

    async fn assert_finished(&self, pr: &ThreadPr, got: Got) {
        assert!(
            matches!(pr.cleanup, Some(Cleanup::Done { .. })),
            "{got:?}: {pr:?}"
        );
        assert!(!self.wt.path.exists(), "{got:?}");
        let list = git(&self.root, &["worktree", "list", "--porcelain"]);
        assert!(!list.contains(&self.wt.branch), "{got:?}: {list}");
        let branches = git(&self.root, &["branch", "-a"]);
        assert!(!branches.contains(&self.wt.branch), "{got:?}: {branches}");
        let thread = self.store().thread(self.thread).unwrap();
        assert_eq!(thread.worktree, None, "{got:?}");
        assert_eq!(self.removed_notes(), 1, "{got:?}");
        self.trash_is_emptied().await;
    }

    async fn assert_left(&self, reason: &str) {
        let pr = self.next_crewd().await;
        assert_eq!(
            pr.cleanup,
            Some(Cleanup::Skipped {
                reason: reason.into()
            })
        );
        assert_eq!(self.removed_notes(), 0);
        assert!(git(&self.root, &["branch"]).contains(&self.wt.branch));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_cleanup_is_finished_from_any_step() {
    for got in STEPS {
        let s = Stopped::at(got).await;
        let pr = s.next_crewd().await;
        s.assert_finished(&pr, got).await;
        // And the one after that has nothing to do.
        let served = s.serve().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        served.stop().await;
        assert_eq!(s.pr().cleanup, pr.cleanup);
        s.assert_finished(&s.pr(), got).await;
    }
}

/// Where the folder couldn't be moved, git deletes it in place.
#[tokio::test(flavor = "multi_thread")]
async fn missing_files_alone_are_no_work() {
    let s = Stopped::at(Got::Noted).await;
    std::fs::remove_file(s.wt.path.join("a.txt")).unwrap();
    let pr = s.next_crewd().await;
    s.assert_finished(&pr, Got::Noted).await;
}

/// As with "Clean up anyway" after a refusal: what was agreed to is still agreed to.
#[tokio::test(flavor = "multi_thread")]
async fn a_forced_cleanup_is_finished_with_the_setting_off() {
    let s = Stopped::with(Got::FolderMoved, |w| {
        std::fs::write(w.wt.path.join("later.txt"), "later\n").unwrap();
        git(&w.wt.path, &["add", "-A"]);
        git(&w.wt.path, &["commit", "-q", "-m", "later"]);
    })
    .await;
    s.store().set_auto_cleanup(false).unwrap();
    let mut pr = s.pr();
    pr.cleanup = Some(Cleanup::Skipped {
        reason: "commits the PR doesn't have".into(),
    });
    s.store().upsert_thread_pr(&pr).unwrap();
    let pr = s.next_crewd().await;
    s.assert_finished(&pr, Got::FolderMoved).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_files_where_the_folder_was_are_left() {
    let s = Stopped::at(Got::FolderMoved).await;
    std::fs::create_dir_all(s.wt.path.join("src")).unwrap();
    std::fs::write(s.wt.path.join("src/new.rs"), "mine\n").unwrap();
    s.assert_left("1 uncommitted file").await;
    let kept = std::fs::read_to_string(s.wt.path.join("src/new.rs")).unwrap();
    assert_eq!(kept, "mine\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn work_done_before_the_folder_was_moved_is_left() {
    let s = Stopped::at(Got::Noted).await;
    std::fs::write(s.wt.path.join("a.txt"), "mine\n").unwrap();
    s.assert_left("1 uncommitted file").await;
    assert!(s.wt.path.join("a.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_made_since_is_left() {
    let s = Stopped::at(Got::RecordPruned).await;
    let tree = format!("{}^{{tree}}", s.wt.branch);
    let new = git(
        &s.root,
        &["commit-tree", &tree, "-p", &s.wt.branch, "-m", "later"],
    );
    git(&s.root, &["branch", "-f", &s.wt.branch, &new]);
    s.assert_left("commits the PR doesn't have").await;
    assert_eq!(git(&s.root, &["rev-parse", &s.wt.branch]), new);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_cleanup_leaves_no_mark_or_folder() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    w.check().await;
    let (pr, _) = w.settled().await;
    assert_eq!(pr.watch.removing, None);
    assert!(w.d.home.join("removing").is_dir(), "it was moved first");
    let left = || {
        std::fs::read_dir(w.d.home.join("removing"))
            .unwrap()
            .count()
    };
    timeout(WAIT, async {
        while left() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the moved folder was left");
}

/// A refusal by git, such as a locked worktree, still leaves everything.
#[tokio::test(flavor = "multi_thread")]
async fn a_locked_worktree_is_left_whole() {
    let mut w = World::start().await;
    w.push();
    let head = w.head();
    w.open_then_merged("development", &head).await;
    git(&w.root, &["worktree", "lock", w.wt.path.to_str().unwrap()]);
    w.check().await;
    let (pr, _) = w.settled().await;
    assert!(
        matches!(pr.cleanup, Some(Cleanup::Skipped { .. })),
        "{pr:?}"
    );
    assert_eq!(pr.watch.removing, None);
    assert!(w.wt.path.join("fix.txt").exists());
    assert_ne!(w.branches(), "");
}

/// Both repos' cleanups had begun: one repo was moved away, the last still takes the folder along.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_of_repos_is_finished() {
    let Folder {
        d,
        mut c,
        scripts,
        root,
        channel,
        thread,
    } = folder().await;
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
    for repo in ["api", "web"] {
        let dir = wt.path.join(repo);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "fix login"]);
        git(&dir, &["push", "-q", "-u", "origin", &wt.branch]);
        let head = git(&dir, &["rev-parse", "HEAD"]);
        let state = scripts.path().join("state");
        set_pr_in(&state, repo, &wt.branch, 7, "OPEN", "development", &head);
    }
    c.call(Request::CheckPrs).await.unwrap();
    let Daemon { tmp, home, served } = d;
    served.stop().await;
    let db = home.join("crew.db");
    {
        let store = Store::open(&db).unwrap();
        let prs = store.thread_prs_of(thread).unwrap();
        assert_eq!(prs.len(), 2);
        for mut pr in prs {
            pr.state = PrState::Merged;
            pr.watch.removing = Some(pr.head_sha.clone());
            store.upsert_thread_pr(&pr).unwrap();
        }
    }
    std::fs::create_dir_all(home.join("removing")).unwrap();
    std::fs::rename(wt.path.join("api"), home.join("removing/half")).unwrap();

    let gh = scripts.path().join("gh.sh");
    let served = Served::start(&home, World::opts(scripts.path(), gh)).await;
    let done = |pr: &ThreadPr| matches!(pr.cleanup, Some(Cleanup::Done { .. }));
    let store = Store::open(&db).unwrap();
    timeout(WAIT, async {
        while !store.thread_prs_of(thread).unwrap().iter().all(done) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the cleanups weren't finished");
    served.stop().await;
    assert!(!wt.path.exists());
    for repo in ["api", "web"] {
        let src = root.join(repo);
        assert!(!git(&src, &["branch", "-a"]).contains(&wt.branch));
        assert!(!git(&src, &["worktree", "list"]).contains(&wt.branch));
    }
    let messages = store.messages(thread).unwrap();
    assert_eq!(messages.iter().filter(|m| m.body == REMOVED).count(), 2);
    drop(tmp);
}
