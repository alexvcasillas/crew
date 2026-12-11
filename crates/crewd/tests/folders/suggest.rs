use crew_core::store::{ThreadPr, ThreadWorktree};
use crew_proto::{SuggestedMessage, SuggestedPr, TitleMode, TitleModel, TitleSettings};

use super::prs::fake_gh;
use super::*;

/// A thread whose worktree has `fix.txt` uncommitted, in a repo whose history is Conventional Commits.
struct World {
    _d: Daemon,
    c: Client,
    scripts: TempDir,
    root: PathBuf,
    thread: ThreadId,
    wt: Option<ThreadWorktree>,
}

impl World {
    async fn start() -> World {
        Self::start_with(None, |_| {}).await
    }

    /// `before` sees the repo before the thread's run.
    async fn start_with(mode: Option<WorkMode>, before: impl FnOnce(&Path)) -> World {
        let scripts = tempfile::tempdir().unwrap();
        let gh = fake_gh(scripts.path());
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("crew");
        let opts = ServeOptions {
            claude_bin: Some(fake_claude(scripts.path())),
            codex_bin: Some(PathBuf::from("/nonexistent/codex")),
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
        for subject in ["feat(app): show the review", "fix(core): keep the branch"] {
            git(&root, &["commit", "-q", "--allow-empty", "-m", subject]);
        }
        before(&root);
        let (_, channel) = add_project(&mut c, &root, mode).await;
        let thread = new_thread(&mut c, channel, "Fix the login").await;
        set_edits(scripts.path(), &[("fix.txt", "fixed")]);
        post(&mut c, thread, "@Forge the login drops the email").await;
        until_run(&mut c, thread, RunStatus::Done).await;
        let wt = stored_thread(&mut c, channel, thread).await.worktree;
        World {
            _d: d,
            c,
            scripts,
            root,
            thread,
            wt,
        }
    }

    fn wt(&self) -> &ThreadWorktree {
        self.wt.as_ref().expect("the run made a worktree")
    }

    async fn first_lines(&mut self) {
        self.c
            .call(Request::SetTitleSettings {
                titles: TitleSettings {
                    mode: TitleMode::FirstLine,
                    model: TitleModel::Haiku,
                },
            })
            .await
            .unwrap();
    }

    fn answer(&self, text: &str) {
        let json = serde_json::json!({"type": "result", "is_error": false, "result": text});
        std::fs::write(self.scripts.path().join("suggest.json"), json.to_string()).unwrap();
    }

    /// What the cheap-model runs were given, prompts included.
    fn prompt(&self) -> String {
        let log =
            std::fs::read_to_string(self.scripts.path().join("calls.log")).unwrap_or_default();
        match log.rfind("arg=--no-session-persistence") {
            Some(at) => log[at..].to_string(),
            None => String::new(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_message_follows_the_repos_own_subjects() {
    let mut w = World::start().await;
    w.answer("feat(app): keep the email on login\n\nThe form dropped it on submit.");
    let got: Vec<SuggestedMessage> =
        w.c.ok(Request::SuggestCommitMessage { thread: w.thread })
            .await;
    assert_eq!(
        got,
        vec![SuggestedMessage {
            repo: String::new(),
            text: "feat(app): keep the email on login\n\nThe form dropped it on submit.".into(),
        }]
    );
    let prompt = w.prompt();
    for part in [
        "feat(app): show the review",
        "fix(core): keep the branch",
        "Fix the login",
        "@Forge the login drops the email",
        "fix.txt",
    ] {
        assert!(prompt.contains(part), "{part:?} isn't in {prompt}");
    }
    let run = calls(w.scripts.path())
        .into_iter()
        .rev()
        .find(|(_, args)| args.iter().any(|a| a == "--no-session-persistence"))
        .unwrap();
    assert_eq!(
        real(Path::new(&run.0)),
        real(&std::env::temp_dir()),
        "it runs away from the project"
    );
    assert!(run.1.windows(2).any(|a| a == ["--tools", ""]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_suggestion_is_plain_text_and_never_cut_mid_word() {
    let mut w = World::start().await;
    let long = "fix(app): the fix isn't committed because the review drafts a message from chat";
    w.answer(&format!(
        "```\n**{long}**\n\n## Why\n- It used `the reply`.\n```"
    ));
    let got: Vec<SuggestedMessage> =
        w.c.ok(Request::SuggestCommitMessage { thread: w.thread })
            .await;
    let text = &got[0].text;
    let subject = text.lines().next().unwrap();
    assert!(subject.chars().count() <= 72, "{subject}");
    assert!(long.starts_with(subject), "{subject}");
    assert!(
        long[subject.len()..].starts_with(' '),
        "cut mid-word: {subject}"
    );
    assert_eq!(&text[subject.len()..], "\n\nWhy\n- It used the reply.");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_model_nothing_is_suggested() {
    let mut w = World::start().await;
    // No answer: the run fails.
    let got: Vec<SuggestedMessage> =
        w.c.ok(Request::SuggestCommitMessage { thread: w.thread })
            .await;
    assert_eq!(got, vec![]);
    let pr: Option<SuggestedPr> = w.c.ok(Request::SuggestPr { thread: w.thread }).await;
    assert_eq!(pr, None);

    // Codex picked, and there is none.
    w.answer("feat: never asked");
    w.c.call(Request::SetTitleSettings {
        titles: TitleSettings {
            mode: TitleMode::Generated,
            model: TitleModel::CodexCheapest,
        },
    })
    .await
    .unwrap();
    let got: Vec<SuggestedMessage> =
        w.c.ok(Request::SuggestCommitMessage { thread: w.thread })
            .await;
    assert_eq!(got, vec![]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_follows_the_repos_merged_titles_and_its_commits() {
    let mut w = World::start().await;
    git(&w.wt().path, &["add", "-A"]);
    git(
        &w.wt().path,
        &["commit", "-q", "-m", "fix(app): keep the email"],
    );
    std::fs::write(
        w.scripts.path().join("state/demo__.json"),
        r#"[{"title":"feat(app): threads get titles (#30)"}]"#,
    )
    .unwrap();
    w.answer("fix(app): keep the email on login\n\nThe form dropped it.\n\n- Keeps it");
    let pr: Option<SuggestedPr> = w.c.ok(Request::SuggestPr { thread: w.thread }).await;
    assert_eq!(
        pr,
        Some(SuggestedPr {
            title: "fix(app): keep the email on login".into(),
            body: "The form dropped it.\n\n- Keeps it".into(),
        })
    );
    let prompt = w.prompt();
    for part in [
        "feat(app): threads get titles (#30)",
        "fix(app): keep the email",
        "fix.txt",
        "Fix the login",
    ] {
        assert!(prompt.contains(part), "{part:?} isn't in {prompt}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_opens_with_the_description_you_give() {
    let mut w = World::start().await;
    let origin = w.scripts.path().join("origin.git");
    git(
        w.scripts.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    git(
        &w.wt().path,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    let prs: Vec<ThreadPr> =
        w.c.ok(Request::OpenPr {
            thread: w.thread,
            title: "fix(app): keep the email".into(),
            base: "main".into(),
            repos: None,
            body: Some("The form dropped it.".into()),
        })
        .await;
    assert_eq!(prs.len(), 1);
    let created = std::fs::read_to_string(w.scripts.path().join("state/created")).unwrap();
    assert!(created.contains("body=The form dropped it.\n"), "{created}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_on_a_rebased_branch_reads_only_its_own_commits() {
    let mut w = World::start().await;
    git(&w.wt().path, &["add", "-A"]);
    git(
        &w.wt().path,
        &["commit", "-q", "-m", "fix(app): keep the email"],
    );
    let root = git(
        &w.wt().path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let root = Path::new(&root).parent().unwrap().to_path_buf();
    std::fs::write(root.join("main.txt"), "main\n").unwrap();
    git(&root, &["add", "main.txt"]);
    git(&root, &["commit", "-q", "-m", "chore: trim comments (#31)"]);
    git(&w.wt().path, &["rebase", "-q", "main"]);
    std::fs::write(
        w.scripts.path().join("state/demo__.json"),
        r#"[{"title":"feat(app): threads get titles (#30)"}]"#,
    )
    .unwrap();
    w.answer("fix(app): keep the email on login");
    let _: Option<SuggestedPr> = w.c.ok(Request::SuggestPr { thread: w.thread }).await;
    let prompt = w.prompt();
    assert!(prompt.contains("fix(app): keep the email"), "{prompt}");
    assert!(!prompt.contains("trim comments"), "{prompt}");
    assert!(!prompt.contains("main.txt"), "{prompt}");
}

#[tokio::test(flavor = "multi_thread")]
async fn in_place_the_prompt_has_only_the_threads_own_changes() {
    let mut w = World::start_with(Some(WorkMode::InPlace), |root| {
        std::fs::write(root.join("a.txt"), "someone else's edit\n").unwrap();
        std::fs::write(root.join("stray.txt"), "not the thread's\n").unwrap();
    })
    .await;
    w.answer("fix(app): keep the email");
    let got: Vec<SuggestedMessage> =
        w.c.ok(Request::SuggestCommitMessage { thread: w.thread })
            .await;
    assert_eq!(got.len(), 1);
    let prompt = w.prompt();
    assert!(prompt.contains("fix.txt"), "{prompt}");
    for other in ["a.txt", "someone else's edit", "stray.txt"] {
        assert!(!prompt.contains(other), "{other:?} is in {prompt}");
    }
    assert!(w.root.join("stray.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn first_line_titles_mean_no_model_runs() {
    let mut w = World::start().await;
    w.answer("feat: never asked");
    w.first_lines().await;
    let got: Vec<SuggestedMessage> =
        w.c.ok(Request::SuggestCommitMessage { thread: w.thread })
            .await;
    assert_eq!(got, vec![]);
    let pr: Option<SuggestedPr> = w.c.ok(Request::SuggestPr { thread: w.thread }).await;
    assert_eq!(pr, None);
    assert_eq!(w.prompt(), "", "no cheap-model run started");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_description_is_neither_wrapped_nor_cut() {
    let mut w = World::start().await;
    let long =
        "This line of the description runs well past seventy-two characters, as GitHub wraps it.";
    let many: Vec<String> = (1..=30).map(|i| format!("- step {i}")).collect();
    let body = format!("{long}\n\n{}", many.join("\n"));
    w.answer(&format!("fix(app): keep the email\n\n{body}"));
    let pr: Option<SuggestedPr> = w.c.ok(Request::SuggestPr { thread: w.thread }).await;
    assert_eq!(
        pr,
        Some(SuggestedPr {
            title: "fix(app): keep the email".into(),
            body,
        })
    );
}
