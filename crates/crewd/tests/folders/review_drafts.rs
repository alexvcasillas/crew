//! A review's drafts: adding, changing, approving and who may approve.

use crew_core::ids::DraftId;
use crew_proto::{ReviewDraft, ReviewVerdict, Side};
use serde_json::json;

use super::review::Rv;
use super::*;

/// A review of #1766, which adds `sync.txt` with one line.
async fn reviewing() -> (Rv, ThreadId) {
    let mut w = Rv::start().await;
    w.open_pr(1766, "sync.txt");
    let thread = w.start_review("#1766", "").await.unwrap();
    (w, thread)
}

/// What a client connecting now is told about pull requests.
async fn pulls(d: &Daemon) -> crew_proto::PrSnapshot {
    let mut c = d.client().await;
    c.call(Request::SubscribeAll).await.unwrap();
    loop {
        if let ServerMsg::Snapshot { pulls, .. } = c.recv().await {
            return *pulls;
        }
    }
}

fn add(thread: ThreadId, line: u32, body: &str) -> Request {
    Request::AddDraft {
        thread,
        repo: String::new(),
        path: "sync.txt".into(),
        line,
        side: Side::Right,
        reply_to: None,
        body: body.into(),
    }
}

async fn drafts(w: &mut Rv, thread: ThreadId) -> Vec<ReviewDraft> {
    let seen =
        w.c.until(|m| matches!(m, ServerMsg::DraftsChanged { thread: t, .. } if *t == thread))
            .await;
    match seen.last() {
        Some(ServerMsg::DraftsChanged { drafts, .. }) => drafts.clone(),
        _ => unreachable!(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn drafts_are_added_edited_and_dropped() {
    let (mut w, thread) = reviewing().await;
    let id: DraftId =
        serde_json::from_value(w.c.call(add(thread, 1, "  Why this?  ")).await.unwrap()).unwrap();
    let list = drafts(&mut w, thread).await;
    assert_eq!(list.len(), 1);
    let d = &list[0];
    assert_eq!((d.id, d.line, d.body.as_str()), (id, 1, "Why this?"));
    assert_eq!(d.agent, None, "yours");
    assert!(!d.approved);
    assert!(!d.head_sha.is_empty(), "placed on the head it was read at");

    w.c.call(Request::ApproveDraft {
        draft: id,
        approved: true,
        seen: None,
    })
    .await
    .unwrap();
    assert!(drafts(&mut w, thread).await[0].approved);
    // Changed after approving: a draft again.
    w.c.call(Request::EditDraft {
        draft: id,
        body: "Why that?".into(),
    })
    .await
    .unwrap();
    let d = drafts(&mut w, thread).await.remove(0);
    assert_eq!(d.body, "Why that?");
    assert!(!d.approved);
    assert!(!d.changed_by_agent, "you changed it");

    w.c.call(Request::DropDraft { draft: id }).await.unwrap();
    assert!(drafts(&mut w, thread).await.is_empty());
    // It stays known after a restart of the app.
    w.c.call(add(thread, 1, "Again")).await.unwrap();
    drafts(&mut w, thread).await;
    let pulls = pulls(&w.d).await;
    assert_eq!(pulls.drafts.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_must_be_on_a_changed_line() {
    let (mut w, thread) = reviewing().await;
    assert_eq!(
        w.c.call(add(thread, 40, "Here")).await.unwrap_err(),
        "That line isn't part of #1766's changes."
    );
    assert_eq!(
        w.c.call(add(thread, 1, "   ")).await.unwrap_err(),
        "Write the comment first."
    );
    // A reply goes to its thread on GitHub, wherever that is.
    w.c.call(Request::AddDraft {
        thread,
        repo: String::new(),
        path: "sync.txt".into(),
        line: 40,
        side: Side::Right,
        reply_to: Some("T1".into()),
        body: "Agreed".into(),
    })
    .await
    .unwrap();
    // Not a review thread: no drafts.
    let channel = w.channel;
    let task = new_thread(&mut w.c, channel, "a task").await;
    assert_eq!(
        w.c.call(add(task, 1, "Hm")).await.unwrap_err(),
        "This thread reviews no pull request."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_verdict_and_summary_are_approved_apart() {
    let (mut w, thread) = reviewing().await;
    w.c.call(Request::SetReviewVerdict {
        thread,
        verdict: ReviewVerdict::RequestChanges,
        summary: "Two things.".into(),
    })
    .await
    .unwrap();
    w.c.call(Request::ApproveReview {
        thread,
        approved: true,
    })
    .await
    .unwrap();
    let verdict = |m: &ServerMsg| match m {
        ServerMsg::DraftsChanged { verdict, .. } => verdict.clone(),
        _ => None,
    };
    let seen = w.c.until(|m| verdict(m).is_some_and(|v| v.approved)).await;
    let v = verdict(seen.last().unwrap()).unwrap();
    assert_eq!(v.verdict, ReviewVerdict::RequestChanges);
    // Changing it takes the approval back.
    w.c.call(Request::SetReviewVerdict {
        thread,
        verdict: ReviewVerdict::RequestChanges,
        summary: "Three things.".into(),
    })
    .await
    .unwrap();
    let seen =
        w.c.until(|m| verdict(m).is_some_and(|v| v.summary == "Three things."))
            .await;
    assert!(!verdict(seen.last().unwrap()).unwrap().approved);
}

#[tokio::test(flavor = "multi_thread")]
async fn approving_is_yours_unless_ai_may() {
    let (mut w, thread) = reviewing().await;
    let id: DraftId =
        serde_json::from_value(w.c.call(add(thread, 1, "Hm")).await.unwrap()).unwrap();
    w.c.call(Request::SetControl { on: true }).await.unwrap();
    // An AI tool connected through Crew's MCP server.
    let mut ai = w.d.client().await;
    ai.call(Request::ControlHello).await.unwrap();
    let approve = Request::ApproveDraft {
        draft: id,
        approved: true,
        seen: None,
    };
    assert_eq!(
        ai.call(approve.clone()).await.unwrap_err(),
        "Only you can approve, in Crew."
    );
    assert_eq!(
        ai.call(Request::ApproveReview {
            thread,
            approved: true
        })
        .await
        .unwrap_err(),
        "Only you can approve, in Crew."
    );
    // It may draft, all the same.
    ai.call(add(thread, 1, "Also")).await.unwrap();
    // Nor can it let itself.
    assert_eq!(
        ai.call(Request::SetAiApproval { on: true })
            .await
            .unwrap_err(),
        "Only you can let AI approve, in Crew."
    );
    // You can.
    w.c.call(Request::SetAiApproval { on: true }).await.unwrap();
    w.c.until(|m| matches!(m, ServerMsg::AiApprovalChanged { on: true }))
        .await;
    ai.call(approve).await.unwrap();
    // And the switch still isn't the AI's to turn off.
    assert!(ai.call(Request::SetAiApproval { on: false }).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn ai_approval_is_off_until_turned_on_in_crew() {
    let (mut w, _thread) = reviewing().await;
    assert!(!pulls(&w.d).await.ai_approval);
    w.c.call(Request::SetAiApproval { on: true }).await.unwrap();
    assert!(pulls(&w.d).await.ai_approval);
}

/// A draft on line 1 of sync.txt, approved.
async fn approved(w: &mut Rv, thread: ThreadId, body: &str) -> DraftId {
    let id: DraftId =
        serde_json::from_value(w.c.call(add(thread, 1, body)).await.unwrap()).unwrap();
    w.c.call(Request::ApproveDraft {
        draft: id,
        approved: true,
        seen: None,
    })
    .await
    .unwrap();
    id
}

async fn verdict(w: &mut Rv, thread: ThreadId, verdict: ReviewVerdict, summary: &str) {
    w.c.call(Request::SetReviewVerdict {
        thread,
        verdict,
        summary: summary.into(),
    })
    .await
    .unwrap();
    w.c.call(Request::ApproveReview {
        thread,
        approved: true,
    })
    .await
    .unwrap();
}

/// The GraphQL operations the fake gh was asked, in order.
fn ops(w: &Rv) -> Vec<String> {
    let calls = std::fs::read_to_string(w.state().join("calls")).unwrap_or_default();
    calls
        .lines()
        .filter_map(|l| {
            let at = l.find("mutation ").or_else(|| l.find("query "))?;
            let name = l[at..].split_whitespace().nth(1)?;
            Some(name.split('(').next()?.to_string())
        })
        .collect()
}

fn calls(w: &Rv) -> String {
    std::fs::read_to_string(w.state().join("calls")).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_is_sent_whole() {
    let (mut w, thread) = reviewing().await;
    approved(&mut w, thread, "Why this?").await;
    let reply: DraftId = serde_json::from_value(
        w.c.call(Request::AddDraft {
            thread,
            repo: String::new(),
            path: "sync.txt".into(),
            line: 1,
            side: Side::Right,
            reply_to: Some("T9".into()),
            body: "Agreed".into(),
        })
        .await
        .unwrap(),
    )
    .unwrap();
    w.c.call(Request::ApproveDraft {
        draft: reply,
        approved: true,
        seen: None,
    })
    .await
    .unwrap();
    // Not approved: stays in Crew.
    w.c.call(add(thread, 1, "Not this one")).await.unwrap();
    verdict(&mut w, thread, ReviewVerdict::RequestChanges, "Two things.").await;

    w.c.call(Request::SendReview { thread }).await.unwrap();
    let sent: Vec<_> = ops(&w)
        .into_iter()
        .filter(|o| o != "reviewThreads")
        .collect();
    assert_eq!(
        sent,
        [
            "pendingReviews",
            "addPullRequestReview",
            "addPullRequestReviewThreadReply",
            "submitPullRequestReview"
        ]
    );
    let calls = calls(&w);
    assert!(calls.contains(r#""path":"sync.txt""#), "{calls}");
    assert!(calls.contains(r#""line":1"#), "{calls}");
    assert!(calls.contains(r#""side":"RIGHT""#), "{calls}");
    assert!(calls.contains("Why this?"));
    assert!(!calls.contains("Not this one"), "only approved drafts go");
    assert!(calls.contains(r#""pullRequestReviewThreadId":"T9""#));
    assert!(calls.contains(r#""event":"REQUEST_CHANGES""#));
    assert!(calls.contains("Two things."));
    // What went is gone from Crew; what didn't stays.
    let left = pulls(&w.d).await.drafts;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].body, "Not this one");
    w.noted(
        thread,
        "You sent a review of #1766 on GitHub: changes requested, 2 comments.",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_step_sends_nothing() {
    let (mut w, thread) = reviewing().await;
    approved(&mut w, thread, "Why this?").await;
    std::fs::write(
        w.state().join("graphql_fail_submitPullRequestReview"),
        "Something went wrong",
    )
    .unwrap();
    let err = w.c.call(Request::SendReview { thread }).await.unwrap_err();
    assert!(err.contains("Something went wrong"), "{err}");
    assert!(
        ops(&w).contains(&"deletePullRequestReview".to_string()),
        "the half-made review is taken back"
    );
    assert_eq!(drafts(&mut w, thread).await.len(), 1, "the drafts stay");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_review_on_github_is_left_alone() {
    let (mut w, thread) = reviewing().await;
    approved(&mut w, thread, "Why this?").await;
    std::fs::write(
        w.state().join("graphql_pendingReviews.json"),
        r#"{"data":{"repository":{"pullRequest":{"id":"PR1","reviews":{"nodes":[{"id":"R0"}]}}}}}"#,
    )
    .unwrap();
    assert_eq!(
        w.c.call(Request::SendReview { thread }).await.unwrap_err(),
        "You have a review in progress on #1766 on GitHub. Submit or discard it there first."
    );
    assert!(
        !ops(&w)
            .iter()
            .any(|o| o.starts_with("add") || o.starts_with("delete"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn new_commits_stop_the_send() {
    let (mut w, thread) = reviewing().await;
    approved(&mut w, thread, "Why this?").await;
    // Nick pushes again.
    w.open_pr(1766, "more.txt");
    assert_eq!(
        w.c.call(Request::SendReview { thread }).await.unwrap_err(),
        "#1766 has new commits. Update to latest, then send."
    );
    assert!(!ops(&w).iter().any(|o| o.starts_with("add")));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_approved_drafts_go() {
    let (mut w, thread) = reviewing().await;
    w.c.call(add(thread, 1, "Draft")).await.unwrap();
    assert_eq!(
        w.c.call(Request::SendReview { thread }).await.unwrap_err(),
        "Nothing approved to send."
    );
    approved(&mut w, thread, "Ok").await;
    w.c.call(Request::SetReviewVerdict {
        thread,
        verdict: ReviewVerdict::Approve,
        summary: String::new(),
    })
    .await
    .unwrap();
    assert_eq!(
        w.c.call(Request::SendReview { thread }).await.unwrap_err(),
        "Approve the verdict and summary first."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_send_goes_once_everything_is_approved() {
    let (mut w, thread) = reviewing().await;
    let id: DraftId =
        serde_json::from_value(w.c.call(add(thread, 1, "Why?")).await.unwrap()).unwrap();
    w.c.call(Request::SetAutoSend { thread, on: true })
        .await
        .unwrap();
    assert!(!ops(&w).iter().any(|o| o == "submitPullRequestReview"));
    w.c.call(Request::ApproveDraft {
        draft: id,
        approved: true,
        seen: None,
    })
    .await
    .unwrap();
    w.noted(
        thread,
        "You sent a review of #1766 on GitHub: comment, 1 comment.",
    )
    .await;
    assert_eq!(
        ops(&w)
            .iter()
            .filter(|o| *o == "submitPullRequestReview")
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn your_own_pr_takes_a_comment_only() {
    let (mut w, thread) = reviewing().await;
    // gh is signed in as nick, who opened it.
    std::fs::write(w.state().join("viewer"), "nick").unwrap();
    approved(&mut w, thread, "Note to self").await;
    verdict(&mut w, thread, ReviewVerdict::Approve, "").await;
    assert_eq!(
        w.c.call(Request::SendReview { thread }).await.unwrap_err(),
        "You can't approve or request changes on your own pull request. Send it as a comment."
    );
}

/// What `run` is answered when it calls review `tool` with `args`.
async fn tool(
    w: &mut Rv,
    run: crew_core::ids::RunId,
    tool: &str,
    args: serde_json::Value,
) -> Result<String, String> {
    w.c.call(Request::ReviewTool {
        run,
        tool: tool.into(),
        args,
    })
    .await
    .map(|v| v.as_str().unwrap_or_default().to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_drafts_through_its_run() {
    let (mut w, thread) = reviewing().await;
    post(&mut w.c, thread, "@Sleeper wait").await;
    let run = until_run(&mut w.c, thread, RunStatus::Working).await.id;

    let files = tool(&mut w, run, "pr_files", json!({})).await.unwrap();
    assert!(files.contains("sync.txt"), "{files}");
    let said = tool(
        &mut w,
        run,
        "draft_comment",
        json!({"path": "sync.txt", "line": 1, "body": "Why?"}),
    )
    .await
    .unwrap();
    assert!(said.starts_with("Drafted "), "{said}");
    let d = drafts(&mut w, thread).await.remove(0);
    assert_eq!(d.agent.as_deref(), Some("Sleeper"));
    // A line outside the changes is refused, as for you.
    assert_eq!(
        tool(
            &mut w,
            run,
            "draft_comment",
            json!({"path": "sync.txt", "line": 9, "body": "x"})
        )
        .await
        .unwrap_err(),
        "That line isn't part of #1766's changes."
    );
    // You approve; the agent changes it: back to a draft, and it says who.
    w.c.call(Request::ApproveDraft {
        draft: d.id,
        approved: true,
        seen: None,
    })
    .await
    .unwrap();
    tool(
        &mut w,
        run,
        "edit_draft",
        json!({"id": d.id.to_string(), "body": "Why not?"}),
    )
    .await
    .unwrap();
    let seen = w
        .c
        .until(|m| matches!(m, ServerMsg::DraftsChanged { drafts, .. } if drafts.iter().any(|d| d.body == "Why not?")))
        .await;
    let Some(ServerMsg::DraftsChanged { drafts: list, .. }) = seen.last() else {
        unreachable!()
    };
    assert!(!list[0].approved);
    assert!(list[0].changed_by_agent);
    let listed = tool(&mut w, run, "drafts", json!({})).await.unwrap();
    assert!(listed.contains("Why not?"), "{listed}");
    // Approving is yours.
    assert_eq!(
        tool(
            &mut w,
            run,
            "approve_draft",
            json!({"id": d.id.to_string()})
        )
        .await
        .unwrap_err(),
        "Only you can approve, in Crew."
    );
    // Not another run's thread.
    let channel = w.channel;
    let task = new_thread(&mut w.c, channel, "a task").await;
    post(&mut w.c, task, "@Sleeper wait").await;
    let other = until_run(&mut w.c, task, RunStatus::Working).await.id;
    assert_eq!(
        tool(&mut w, other, "drafts", json!({})).await.unwrap_err(),
        "This thread reviews no pull request."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_run_is_told_what_it_reviews() {
    let mut w = Rv::start_with(None, true).await;
    w.open_pr(1766, "sync.txt");
    let thread = w
        .start_review("#1766", "@Forge review this PR")
        .await
        .unwrap();
    until_run(&mut w.c, thread, RunStatus::Done).await;
    let log = std::fs::read_to_string(w.scripts.path().join("calls.log")).unwrap();
    assert!(
        log.contains(
            "You are reviewing pull request #1766 (Fix flaky sync) by nick, nick/fix-sync → main."
        ),
        "{log}"
    );
    assert!(log.contains("handoff,approve,review"), "{log}");
    assert!(log.contains("mcp__crew_run__draft_comment"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_from_an_older_commit_isnt_sent_after_update() {
    let (mut w, thread) = reviewing().await;
    approved(&mut w, thread, "Why this?").await;
    // Nick pushes again, and you update.
    w.open_pr(1766, "more.txt");
    w.c.call(Request::UpdateReview { thread }).await.unwrap();
    let all = pulls(&w.d).await.drafts;
    assert!(all[0].outdated, "{all:?}");
    assert_eq!(
        w.c.call(Request::SendReview { thread }).await.unwrap_err(),
        "1 draft was written on an older commit of #1766. Read it again and save it, or drop it."
    );
    assert!(!ops(&w).iter().any(|o| o.starts_with("add")));
    // Saving it again puts it on the new commit, and it waits for approval.
    w.c.call(Request::EditDraft {
        draft: all[0].id,
        body: "Why this, still?".into(),
    })
    .await
    .unwrap();
    let all = pulls(&w.d).await.drafts;
    assert!(!all[0].outdated && !all[0].approved, "{all:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_diff_stays_on_the_commit_under_review() {
    let (mut w, thread) = reviewing().await;
    // Nick pushes again; crewd notices, and you haven't updated.
    w.open_pr(1766, "more.txt");
    w.check().await;
    let changes: crew_proto::ThreadChanges = w.c.ok(Request::ThreadDiff { thread }).await;
    let paths: Vec<&str> = changes.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["sync.txt"], "what is checked out, not the newest");
}

#[tokio::test(flavor = "multi_thread")]
async fn approving_names_the_version_you_saw() {
    let (mut w, thread) = reviewing().await;
    let id: DraftId =
        serde_json::from_value(w.c.call(add(thread, 1, "Why?")).await.unwrap()).unwrap();
    let seen = drafts(&mut w, thread).await[0].updated_at;
    // Changed after you looked.
    std::thread::sleep(Duration::from_millis(5));
    w.c.call(Request::EditDraft {
        draft: id,
        body: "Why, really?".into(),
    })
    .await
    .unwrap();
    assert_eq!(
        w.c.call(Request::ApproveDraft {
            draft: id,
            approved: true,
            seen: Some(seen),
        })
        .await
        .unwrap_err(),
        "That draft changed since you read it. Read it again."
    );
    assert!(!drafts(&mut w, thread).await[0].approved);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_during_a_send_is_kept() {
    let (mut w, thread) = reviewing().await;
    let id = approved(&mut w, thread, "Why this?").await;
    // GitHub is slow to answer.
    std::fs::write(w.state().join("delay"), "1").unwrap();
    let mut other = w.d.client().await;
    let sending = tokio::spawn(async move { other.call(Request::SendReview { thread }).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    w.c.call(Request::EditDraft {
        draft: id,
        body: "Why this? Said better.".into(),
    })
    .await
    .unwrap();
    sending.await.unwrap().unwrap();
    let left = w.d.client().await;
    drop(left);
    let all: Vec<ReviewDraft> = pulls(&w.d)
        .await
        .drafts
        .into_iter()
        .filter(|d| d.thread == thread)
        .collect();
    assert_eq!(all.len(), 1, "the newer text stays: {all:?}");
    assert_eq!(all[0].body, "Why this? Said better.");
    assert!(!all[0].approved);
}
