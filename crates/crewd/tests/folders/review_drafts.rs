//! A review's drafts: adding, changing, approving and who may approve.

use crew_core::ids::DraftId;
use crew_proto::{ReviewDraft, ReviewVerdict, Side};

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
