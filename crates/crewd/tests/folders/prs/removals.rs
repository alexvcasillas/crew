//! Cleanups that a stopped crewd left halfway.

use crew_core::store::Store;

use super::*;

/// A folder an earlier crewd had moved away.
const HALF: &str = "removing/6f1c1b1e-3c5a-4b7e-9a39-0d6b3b0c7a11";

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
            let moved = s.home.join(HALF);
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

/// A stopped crewd's folder of repos with both cleanups begun.
struct Repos {
    d: Daemon,
    scripts: TempDir,
    root: PathBuf,
    thread: ThreadId,
    wt: ThreadWorktree,
}

impl Repos {
    async fn begun(slow: bool) -> Repos {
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
        let store = Store::open(&home.join("crew.db")).unwrap();
        store.set_auto_cleanup(false).unwrap();
        let prs = store.thread_prs_of(thread).unwrap();
        assert_eq!(prs.len(), 2);
        for mut pr in prs {
            pr.state = PrState::Merged;
            pr.watch.removing = Some(pr.head_sha.clone());
            store.upsert_thread_pr(&pr).unwrap();
        }
        let gh = scripts.path().join("gh.sh");
        // Moved away before the next crewd is up.
        std::fs::create_dir_all(home.join("removing")).unwrap();
        std::fs::rename(wt.path.join("api"), home.join(HALF)).unwrap();
        if slow {
            // Git runs it for every ref it changes.
            let hook = root.join("api/.git/hooks/reference-transaction");
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            std::fs::write(&hook, "#!/bin/sh\nsleep 0.1\n").unwrap();
            let run = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(&hook, run).unwrap();
        }
        let served = Served::start(&home, World::opts(scripts.path(), gh)).await;
        Repos {
            d: Daemon { tmp, home, served },
            scripts,
            root,
            thread,
            wt,
        }
    }

    async fn finished(&self) -> Store {
        let store = Store::open(&self.d.home.join("crew.db")).unwrap();
        let done = |pr: &ThreadPr| matches!(pr.cleanup, Some(Cleanup::Done { .. }));
        timeout(WAIT, async {
            while !store.thread_prs_of(self.thread).unwrap().iter().all(done) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{:?}", store.thread_prs_of(self.thread)));
        store
    }
}

/// One repo was moved away; the last still takes the folder along.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_of_repos_is_finished() {
    let r = Repos::begun(false).await;
    let store = r.finished().await;
    r.d.served.stop().await;
    assert!(!r.wt.path.exists());
    for repo in ["api", "web"] {
        let src = r.root.join(repo);
        assert!(!git(&src, &["branch", "-a"]).contains(&r.wt.branch));
        assert!(!git(&src, &["worktree", "list"]).contains(&r.wt.branch));
    }
    let messages = store.messages(r.thread).unwrap();
    assert_eq!(messages.iter().filter(|m| m.body == REMOVED).count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_waits_for_all_of_a_threads_cleanups() {
    let r = Repos::begun(true).await;
    std::fs::write(r.scripts.path().join("edits"), "").unwrap();
    let mut c = r.d.client().await;
    post(&mut c, r.thread, "@Forge again").await;
    r.finished().await;
}

/// A check that read the pull request before the cleanup was done saves it after.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_under_way_keeps_the_cleanup_done() {
    let s = Stopped::at(Got::Noted).await;
    let mut pr = s.pr();
    let tree = format!("{}^{{tree}}", s.wt.branch);
    let args = ["commit-tree", &tree, "-p", &s.wt.branch, "-m", "Update"];
    pr.head_sha = git(&s.root, &args);
    pr.checked_at = 0;
    s.store().upsert_thread_pr(&pr).unwrap();
    let state = s.scripts.path().join("state");
    set_pr_in(
        &state,
        "demo",
        &s.wt.branch,
        7,
        "MERGED",
        "development",
        &pr.head_sha,
    );
    std::fs::write(state.join("delay"), "0.2").unwrap();
    let served = s.serve().await;
    timeout(WAIT, async {
        while s.pr().checked_at == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the check didn't save");
    // The rest of the same round.
    tokio::time::sleep(Duration::from_millis(500)).await;
    served.stop().await;
    s.assert_finished(&s.pr(), Got::Noted).await;
}

/// `main`'s git refuses it: its other branches may hold commits that are nowhere else.
#[tokio::test(flavor = "multi_thread")]
async fn a_clone_where_the_worktree_was_is_left() {
    let s = Stopped::at(Got::Noted).await;
    std::fs::remove_dir_all(&s.wt.path).unwrap();
    let (from, to) = (s.root.to_str().unwrap(), s.wt.path.to_str().unwrap());
    git(&s.root, &["clone", "-q", "-b", &s.wt.branch, from, to]);
    let pr = s.next_crewd().await;
    assert!(
        matches!(pr.cleanup, Some(Cleanup::Skipped { .. })),
        "{pr:?}"
    );
    assert!(s.wt.path.join(".git").is_dir());
    assert!(git(&s.root, &["branch"]).contains(&s.wt.branch));
}

/// A dev server wrote its output back, and git no longer knows the folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_leftover_folder_is_named_and_trying_again_finishes() {
    for got in [Got::FolderMoved, Got::RecordPruned, Got::BranchDeleted] {
        for discard in [false, true] {
            let s = Stopped::at(got).await;
            let output = s.wt.path.join("target/out");
            std::fs::create_dir_all(output.parent().unwrap()).unwrap();
            std::fs::write(&output, "").unwrap();
            s.next_crewd().await;
            let served = s.serve().await;
            let mut c = connect(&s.home).await;
            let ask = |force| match discard {
                true => Request::Discard {
                    thread: s.thread,
                    repos: None,
                    delete_branch: false,
                },
                false => Request::CleanUp {
                    thread: s.thread,
                    force,
                },
            };
            let told = c.call(ask(true)).await.unwrap_err();
            let path = s.wt.path.display();
            let plain = format!(
                "The folder {path} is no longer a worktree git knows. Check it for files you \
                 want to keep, delete it by hand, then try again to finish."
            );
            assert_eq!(told, plain, "{got:?}");
            assert!(output.exists());
            assert_eq!(s.removed_notes(), 0);

            std::fs::remove_dir_all(&s.wt.path).unwrap();
            c.call(ask(false)).await.unwrap();
            if discard {
                let thread = s.store().thread(s.thread).unwrap();
                assert_eq!(thread.worktree, None, "{got:?}");
                let list = git(&s.root, &["worktree", "list", "--porcelain"]);
                assert!(!list.contains(&s.wt.branch), "{got:?}: {list}");
                c.call(Request::CleanUp {
                    thread: s.thread,
                    force: false,
                })
                .await
                .unwrap();
            }
            s.assert_finished(&s.pr(), got).await;
            served.stop().await;
        }
    }
}

/// Git was stopped halfway through a folder that couldn't be moved.
#[tokio::test(flavor = "multi_thread")]
async fn a_half_removed_folder_git_refuses_is_finished_later() {
    let s = Stopped::at(Got::Noted).await;
    std::fs::remove_file(s.wt.path.join("a.txt")).unwrap();
    let path = s.wt.path.to_str().unwrap();
    git(&s.root, &["worktree", "lock", path]);
    let served = s.serve().await;
    timeout(WAIT, async {
        while s.pr().cleanup.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the cleanup wasn't tried");
    served.stop().await;
    git(&s.root, &["worktree", "unlock", path]);
    let served = s.serve().await;
    timeout(WAIT, async {
        while !matches!(s.pr().cleanup, Some(Cleanup::Done { .. })) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{:?}", s.pr()));
    served.stop().await;
    s.assert_finished(&s.pr(), Got::Noted).await;
}

const FOLDERS: usize = 150;

fn crewd_process(s: &Stopped) -> tokio::process::Child {
    let none = s.scripts.path().join("none");
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_crewd"));
    for cli in ["CLAUDE", "CODEX", "GROK", "AGY"] {
        cmd.env(format!("CREW_{cli}_BIN"), &none);
    }
    for home in ["HOME", "CREW_CLAUDE_HOME", "CODEX_HOME", "GROK_HOME"] {
        cmd.env(home, &none);
    }
    cmd.env("CREW_HOME", &s.home)
        .env("CREW_USAGE_SCAN", "off")
        .env("CREW_LIVE_LIMITS", "off")
        // No real `gh` there.
        .env("PATH", "/usr/bin:/bin")
        .current_dir(&s.home)
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crewd_killed_while_deleting_is_finished_by_the_next() {
    let s = Stopped::with(Got::Noted, |w| {
        std::fs::write(w.root.join(".git/info/exclude"), "big/\n").unwrap();
        for dir in 0..FOLDERS {
            let dir = w.wt.path.join(format!("big/{dir}"));
            std::fs::create_dir_all(&dir).unwrap();
            for file in 0..100 {
                std::fs::write(dir.join(file.to_string()), "").unwrap();
            }
        }
    })
    .await;
    let left = || -> Option<usize> {
        let moved = std::fs::read_dir(s.home.join("removing")).ok()?.next()?;
        let big = moved.ok()?.path().join("big");
        Some(std::fs::read_dir(big).ok()?.count())
    };
    let mut crewd = crewd_process(&s);
    timeout(WAIT, async {
        while left().is_none_or(|n| n == FOLDERS) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("nothing was being deleted");
    // SIGKILL.
    crewd.kill().await.unwrap();
    let halfway = left().unwrap_or(0);
    assert!(0 < halfway && halfway < FOLDERS, "{halfway} left");
    assert!(!s.wt.path.exists());

    let mut crewd = crewd_process(&s);
    timeout(WAIT, async {
        while !matches!(s.pr().cleanup, Some(Cleanup::Done { .. })) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the cleanup wasn't finished");
    s.assert_finished(&s.pr(), Got::FolderMoved).await;
    crewd.kill().await.unwrap();
}
