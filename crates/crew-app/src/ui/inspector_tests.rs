//! Approvals are asked over the test's own socket, the way crew-mcp asks them.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crew_core::agent::PermissionMode;
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ApprovalId, MessageId, RunId, ThreadId};
use crew_core::policy::HandoffPolicy;
use crew_core::store::{ApprovalStatus, StoredRun};
use crew_proto::{PermissionAnswer, Request};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, ListOffset, TestAppContext, px};

use super::test_ui::{
    WAIT, assert_level, bounds_of, click, click_quickly, has, label_of, notifications, open_sized,
    press, rolled_on, shows, type_text, wait_to_show, wait_until,
};
use super::thread_tests::{World, agent, ask, go_to, live_run, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, short_home};

/// A claude that logs each prompt to `prompts.log` (each ends with byte
/// 0x1f). A prompt ending in `WAIT` waits for the file `go`. Then it
/// replies "ok".
pub(super) fn waiting_claude(dir: &Path) -> PathBuf {
    let at = dir.display();
    let run = [
        "for last in \"$@\"; do :; done".to_string(),
        format!("printf '%s\\037' \"$last\" >> '{at}/prompts.log'"),
        format!("case \"$last\" in *WAIT) while [ ! -e '{at}/go' ]; do sleep 0.02; done;; esac"),
        r#"printf '{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}\n'"#.to_string(),
        r#"printf '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"permission_denials":[],"session_id":"s"}\n'"#.to_string(),
    ]
    .join("\n");
    fake_claude(dir, &run)
}

fn prompts(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("prompts.log"))
        .unwrap_or_default()
        .split_terminator('\u{1f}')
        .map(String::from)
        .collect()
}

pub(super) fn pending(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    thread: ThreadId,
) -> ApprovalId {
    let mut found = None;
    wait_until(cx, "a pending approval", |cx| {
        found = ws.read_with(cx, |ws, _| {
            ws.state().pending_approvals(thread).last().map(|a| a.id)
        });
        found.is_some()
    });
    found.unwrap()
}

fn status_of(cx: &mut TestAppContext, ws: &Entity<Workspace>, a: ApprovalId) -> ApprovalStatus {
    ws.read_with(cx, |ws, _| ws.state().approval(a).unwrap().status)
}

pub(super) fn run_of(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    thread: ThreadId,
    agent: AgentId,
    status: RunStatus,
) -> StoredRun {
    let mut found = None;
    wait_until(cx, &format!("a {status:?} run"), |cx| {
        found = ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(thread)
                .into_iter()
                .rev()
                .find(|r| r.agent == agent && r.status == status)
                .cloned()
        });
        found.is_some()
    });
    found.unwrap()
}

pub(super) fn start_forge(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    w: &World,
    body: &str,
) -> RunId {
    w.post(body);
    live_run(cx, ws, w.thread)
}

pub(super) fn hand_off(w: &World, run: RunId, to: &str, brief: &str) -> String {
    w.ask(Request::Handoff {
        run,
        agent: to.into(),
        brief: brief.into(),
    })
}

pub(super) fn ask_permission(
    w: &World,
    run: RunId,
    input: serde_json::Value,
) -> mpsc::Receiver<PermissionAnswer> {
    let (tx, rx) = mpsc::channel();
    let client = w.client.clone();
    std::thread::spawn(move || {
        let answer = futures::executor::block_on(client.request(Request::PermissionAsk {
            run,
            tool: "Bash".into(),
            input,
            tool_use_id: None,
        }))
        .unwrap();
        let _ = tx.send(serde_json::from_value(answer).unwrap());
    });
    rx
}

pub(super) fn answer_of(
    cx: &mut TestAppContext,
    rx: &mpsc::Receiver<PermissionAnswer>,
) -> PermissionAnswer {
    let mut got = None;
    wait_until(cx, "the permission answer", |_| {
        got = rx.try_recv().ok();
        got.is_some()
    });
    got.unwrap()
}

fn starts(cx: &mut TestAppContext, window: AnyWindowHandle, id: String, prefix: &str) -> bool {
    label_of(cx, window, id).is_some_and(|l| l.starts_with(prefix))
}

#[gpui_kit::test]
fn a_handoff_run_and_its_reply_sit_under_the_message_that_started_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let post = |body: &str| -> MessageId {
        w.ask(Request::PostMessage {
            thread: w.thread,
            body: body.into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        })
    };
    let first = post("@Forge one WAIT");
    let run = live_run(cx, &ws, w.thread);
    let second = post("@Forge two");
    run_of(cx, &ws, w.thread, forge, RunStatus::Queued);

    hand_off(&w, run, "Scout", "check it");
    let id = pending(cx, &ws, w.thread);
    wait_until(cx, "the handoff card", |cx| {
        has(cx, window, format!("approval-approve-{id}"))
    });
    click(cx, window, format!("approval-approve-{id}"));
    let handed = run_of(cx, &ws, w.thread, scout, RunStatus::Queued).id;

    let top = |cx: &mut TestAppContext, id: String| bounds_of(cx, window, id).unwrap().top();
    let between = |cx: &mut TestAppContext, row: String| {
        let at = top(cx, row.clone());
        assert!(
            at > top(cx, format!("message-{first}")) && at < top(cx, format!("message-{second}")),
            "{row} sits under the message that started it"
        );
    };
    wait_until(cx, "Scout's queued line", |cx| {
        has(cx, window, format!("queued-{handed}"))
    });
    between(cx, format!("queued-{handed}"));

    std::fs::write(tmp.path().join("go"), "").unwrap();
    run_of(cx, &ws, w.thread, scout, RunStatus::Done);
    let reply = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .find(|m| m.run == Some(handed))
            .map(|m| m.id)
    });
    let reply = reply.expect("Scout's reply");
    wait_until(cx, "Scout's reply", |cx| {
        has(cx, window, format!("message-{reply}"))
    });
    between(cx, format!("message-{reply}"));
}

#[gpui_kit::test]
fn handoff_card_approves_and_target_runs(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");
    click(cx, window, "inspector-tab-thread");
    wait_until(cx, "the run limits", |cx| {
        label_of(cx, window, "thread-run-limits").as_deref() == Some("Forge: No limit")
    });

    assert_eq!(
        hand_off(&w, run, "Scout", "check the edit"),
        "Asked the user to approve bringing in Scout."
    );
    let id = pending(cx, &ws, w.thread);
    let card = format!("approval-{id}");
    wait_until(cx, "the handoff card", |cx| has(cx, window, card.clone()));
    assert_eq!(
        label_of(cx, window, card.clone()).as_deref(),
        Some("Needs you · Forge wants to bring in Scout")
    );
    assert_eq!(
        label_of(cx, window, format!("approval-brief-{id}")).as_deref(),
        Some("check the edit")
    );
    assert!(shows(
        cx,
        window,
        "This thread: 0 of 3 handoffs used · Scout runs read-only"
    ));
    assert_eq!(
        label_of(cx, window, format!("participant-{forge}")).as_deref(),
        Some("Forge Waiting for you")
    );

    click(cx, window, format!("approval-approve-{id}"));
    wait_until(cx, "the card to fold", |cx| {
        starts(
            cx,
            window,
            card.clone(),
            "Handoff to Scout approved by you · ",
        )
    });
    assert!(!has(cx, window, format!("approval-approve-{id}")));
    wait_until(cx, "one handoff used", |cx| {
        label_of(cx, window, "handoffs-used").as_deref() == Some("1 / 3")
    });
    wait_until(cx, "Forge working", |cx| {
        label_of(cx, window, format!("participant-{forge}"))
            .is_some_and(|l| l.starts_with("Forge Working · "))
    });
    let counter = format!("participant-elapsed-{forge}");
    let (from, to) = rolled_on(cx, window, &ws, &counter, 60_000).expect("the time rolls");
    assert!(to.starts_with("1m "), "a minute later: {to}");
    assert_ne!(from, to);
    assert_level(cx, window, counter, format!("participant-lead-{forge}"));

    std::fs::write(tmp.path().join("go"), "").unwrap();
    run_of(cx, &ws, w.thread, scout, RunStatus::Done);
    let sent = prompts(tmp.path());
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].ends_with("check the edit"), "{sent:?}");
    assert_eq!(status_of(cx, &ws, id), ApprovalStatus::Approved);
    wait_until(cx, "Scout in the inspector", |cx| {
        label_of(cx, window, "inspector-agent").as_deref() == Some("Scout")
    });

    wait_until(cx, "Scout's run time", |cx| {
        label_of(cx, window, format!("participant-{scout}"))
            .is_some_and(|l| l.starts_with("Scout ") && l.ends_with('s'))
    });
    click(cx, window, "inspector-tab-activity");
    assert!(has(cx, window, "inspector-run-picker"));
}

#[gpui_kit::test]
fn edit_brief_changes_the_targets_prompt(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let scout = w.agents[1];
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");

    hand_off(&w, run, "Scout", "check the edit");
    let id = pending(cx, &ws, w.thread);
    wait_until(cx, "the handoff card", |cx| {
        has(cx, window, format!("approval-edit-{id}"))
    });
    click(cx, window, format!("approval-edit-{id}"));
    assert!(has(cx, window, format!("approval-brief-editor-{id}")));
    assert!(has(cx, window, format!("approval-save-{id}")));
    assert!(has(cx, window, format!("approval-decline-{id}")));
    press(cx, window, "cmd-a");
    type_text(cx, window, "look at file.txt only");
    press(cx, window, "cmd-enter");

    wait_until(cx, "the card to fold", |cx| {
        starts(
            cx,
            window,
            format!("approval-{id}"),
            "Handoff to Scout approved",
        )
    });
    std::fs::write(tmp.path().join("go"), "").unwrap();
    run_of(cx, &ws, w.thread, scout, RunStatus::Done);
    let sent = prompts(tmp.path());
    assert!(sent[1].ends_with("look at file.txt only"), "{sent:?}");
    assert!(!sent[1].contains("check the edit"), "{sent:?}");
}

#[gpui_kit::test]
fn permission_card_allows_the_command(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");

    let answer = ask_permission(&w, run, serde_json::json!({"command": "touch x.txt"}));
    let id = pending(cx, &ws, w.thread);
    let card = format!("approval-{id}");
    wait_until(cx, "the permission card", |cx| {
        has(cx, window, card.clone())
    });
    assert_eq!(
        label_of(cx, window, card.clone()).as_deref(),
        Some("Needs you · Forge wants to run Bash")
    );
    assert_eq!(
        label_of(cx, window, format!("approval-input-{id}")).as_deref(),
        Some("touch x.txt")
    );
    assert!(!has(cx, window, format!("approval-sandbox-{id}")));
    click(cx, window, format!("approval-allow-{id}"));
    let got = answer_of(cx, &answer);
    assert!(got.allow, "{got:?}");
    wait_until(cx, "the card to go", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Approved && !has(cx, window, card.clone())
    });

    let fields: serde_json::Map<String, serde_json::Value> = (0..10)
        .map(|i| (format!("key{i}"), serde_json::json!(i)))
        .collect();
    let answer = ask_permission(&w, run, serde_json::Value::Object(fields));
    let id = pending(cx, &ws, w.thread);
    wait_until(cx, "the second card", |cx| {
        has(cx, window, format!("approval-input-more-{id}"))
    });
    let shown = label_of(cx, window, format!("approval-input-{id}")).unwrap();
    assert_eq!(shown.lines().count(), 6, "{shown}");
    click(cx, window, format!("approval-input-more-{id}"));
    let shown = label_of(cx, window, format!("approval-input-{id}")).unwrap();
    assert_eq!(shown.lines().count(), 12, "{shown}");
    click(cx, window, "composer-input");
    press(cx, window, "cmd-enter");
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert!(answer.try_recv().is_err(), "not allowed from the composer");
    assert_eq!(status_of(cx, &ws, id), ApprovalStatus::Pending);
    assert_eq!(
        ws.read_with(cx, |ws, cx| ws.composer.read(cx).text(cx)),
        "",
        "⌘↵ sent nothing"
    );
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.focus_window(window, cx));
    })
    .unwrap();
    press(cx, window, "cmd-enter");
    assert!(answer_of(cx, &answer).allow);
    wait_until(cx, "the second card to go", |cx| {
        !has(cx, window, format!("approval-{id}"))
    });
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(notifications(cx, window), 0, "approved once");

    let answer = ask_permission(&w, run, serde_json::json!({"command": "rm -rf build"}));
    let id = pending(cx, &ws, w.thread);
    wait_until(cx, "the third card", |cx| {
        has(cx, window, format!("approval-decline-{id}"))
    });
    click(cx, window, format!("approval-decline-{id}"));
    let got = answer_of(cx, &answer);
    assert!(!got.allow);
    assert_eq!(got.message.as_deref(), Some("The user declined this."));
    wait_until(cx, "the denied card to go", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Declined
            && !has(cx, window, format!("approval-{id}"))
    });
    std::fs::write(tmp.path().join("go"), "").unwrap();
}

#[gpui_kit::test]
fn an_ask_outside_the_sandbox_is_flagged(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");

    let input =
        serde_json::json!({"command": "curl example.com", "dangerouslyDisableSandbox": true});
    let answer = ask_permission(&w, run, input);
    let id = pending(cx, &ws, w.thread);
    let line = format!("approval-sandbox-{id}");
    wait_until(cx, "the warning", |cx| has(cx, window, line.clone()));
    assert_eq!(
        label_of(cx, window, line).as_deref(),
        Some(super::approval_card::OUTSIDE_SANDBOX)
    );

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.focus_window(window, cx));
    })
    .unwrap();
    press(cx, window, "cmd-enter");
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert!(answer.try_recv().is_err(), "⌘↵ leaves it alone");
    assert_eq!(status_of(cx, &ws, id), ApprovalStatus::Pending);

    press(cx, window, "cmd-2");
    wait_until(cx, "the Running now row", |cx| {
        has(cx, window, format!("running-ask-sandbox-{id}"))
    });
    click(cx, window, format!("running-allow-{id}"));
    assert!(answer_of(cx, &answer).allow);
    std::fs::write(tmp.path().join("go"), "").unwrap();
}

#[gpui_kit::test]
fn a_pending_ask_stands_under_its_runs_card(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");

    let answer = ask_permission(&w, run, serde_json::json!({"command": "touch x.txt"}));
    let id = pending(cx, &ws, w.thread);
    let card = format!("approval-{id}");
    wait_until(cx, "the permission card", |cx| {
        has(cx, window, card.clone())
    });
    let run_card = bounds_of(cx, window, format!("run-card-{run}")).expect("the run card");
    let ask = bounds_of(cx, window, card.clone()).unwrap();
    assert!(
        ask.top() >= run_card.bottom(),
        "the ask {ask:?} is under the run card {run_card:?}"
    );

    click(cx, window, format!("approval-allow-{id}"));
    assert!(answer_of(cx, &answer).allow);
    wait_until(cx, "the card to go", |cx| !has(cx, window, card.clone()));
    assert!(has(cx, window, format!("run-card-{run}")));
    std::fs::write(tmp.path().join("go"), "").unwrap();
}

#[gpui_kit::test]
fn cmd_enter_in_the_composer_approves_handoffs_only(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");

    hand_off(&w, run, "Scout", "check the edit");
    let handoff = pending(cx, &ws, w.thread);
    let answer = ask_permission(&w, run, serde_json::json!({"command": "touch x.txt"}));
    let mut ask = None;
    wait_until(cx, "the permission ask", |cx| {
        ask = ws.read_with(cx, |ws, _| {
            ws.state()
                .pending_approvals(w.thread)
                .iter()
                .map(|a| a.id)
                .find(|id| *id != handoff)
        });
        ask.is_some()
    });
    let ask = ask.unwrap();
    wait_until(cx, "both cards", |cx| {
        has(cx, window, format!("approval-{ask}")) && has(cx, window, format!("approval-{handoff}"))
    });

    // The permission ask is newer, but the composer only approves handoffs.
    click(cx, window, "composer-input");
    press(cx, window, "cmd-enter");
    wait_until(cx, "the handoff approved", |cx| {
        status_of(cx, &ws, handoff) == ApprovalStatus::Approved
    });
    assert_eq!(status_of(cx, &ws, ask), ApprovalStatus::Pending);
    press(cx, window, "cmd-enter");
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(status_of(cx, &ws, ask), ApprovalStatus::Pending);
    assert!(answer.try_recv().is_err());
    std::fs::write(tmp.path().join("go"), "").unwrap();
}

#[gpui_kit::test]
fn policy_switch_to_budget_runs_without_asking(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    // A repo, so threads get a worktree of their own.
    git_repo(&tmp.path().join("repo"));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    click(cx, window, "inspector-tab-thread");
    assert!(shows(cx, window, "Ask first (selected)"));
    assert!(shows(
        cx,
        window,
        "No working copy yet. One is made when an agent first edits files."
    ));
    click(cx, window, "policy-budget");
    wait_until(cx, "the thread's policy", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().thread(w.thread).unwrap().handoff_policy == Some(HandoffPolicy::Budget)
        })
    });
    assert!(shows(cx, window, "Run with budget (selected)"));
    assert!(
        shows(cx, window, "Handoffs: Run with budget"),
        "the header follows"
    );

    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");
    assert_eq!(
        hand_off(&w, run, "Scout", "look"),
        "Scout will pick this up after you finish."
    );
    wait_to_show(cx, window, "Forge brought in Scout.");
    wait_until(cx, "one handoff used", |cx| {
        label_of(cx, window, "handoffs-used").as_deref() == Some("1 / 3")
    });
    ws.read_with(cx, |ws, _| {
        assert!(
            ws.state().pending_approvals(w.thread).is_empty(),
            "nothing asked"
        );
    });
    run_of(cx, &ws, w.thread, scout, RunStatus::Queued);

    click(cx, window, "budget-up");
    wait_until(cx, "the budget to rise", |cx| {
        label_of(cx, window, "budget-value").as_deref() == Some("4")
            && ws.read_with(cx, |ws, _| {
                ws.state().thread(w.thread).unwrap().handoff_budget == Some(4)
            })
    });
    ws.read_with(cx, |ws, _| {
        let t = ws.state().thread(w.thread).unwrap();
        assert_eq!(t.handoff_budget, Some(4));
        assert_eq!(t.handoff_policy, Some(HandoffPolicy::Budget), "kept");
    });
    assert_eq!(
        label_of(cx, window, "handoffs-used").as_deref(),
        Some("1 / 4")
    );

    click(cx, window, "stop-thread");
    run_of(cx, &ws, w.thread, forge, RunStatus::Stopped);
    run_of(cx, &ws, w.thread, scout, RunStatus::Stopped);
}

#[gpui_kit::test]
fn quick_handoff_clicks_build_on_each_other(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    click(cx, window, "inspector-tab-thread");
    assert_eq!(label_of(cx, window, "budget-value").as_deref(), Some("3"));

    // No waiting for crewd between clicks.
    click_quickly(
        cx,
        window,
        &[
            "policy-budget".into(),
            "budget-up".into(),
            "budget-up".into(),
        ],
    );
    assert_eq!(
        label_of(cx, window, "budget-value").as_deref(),
        Some("5"),
        "each click shows at once"
    );
    wait_until(cx, "crewd to have both", |cx| {
        ws.read_with(cx, |ws, _| {
            let t = ws.state().thread(w.thread).unwrap();
            (t.handoff_policy, t.handoff_budget) == (Some(HandoffPolicy::Budget), Some(5))
        })
    });
    assert!(shows(cx, window, "Run with budget (selected)"));
    assert_eq!(label_of(cx, window, "budget-value").as_deref(), Some("5"));
}

/// The first output has 20 lines.
fn long_session(path: &Path, n: usize) {
    let mut out = String::from(
        r#"{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":["Bash"]}"#,
    );
    out.push('\n');
    for i in 0..n {
        let call = serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": format!("t{i}"), "name": "Bash", "input": {"command": format!("step {i}")}}
            ]},
            "session_id": "s"
        });
        let text = if i == 0 {
            (1..=20)
                .map(|l| format!("line {l}"))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            format!("done {i}")
        };
        let result = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": format!("t{i}"), "content": text}
            ]},
            "session_id": "s"
        });
        out.push_str(&format!("{call}\n{result}\n"));
    }
    out.push_str(r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"permission_denials":[],"session_id":"s"}"#);
    out.push('\n');
    std::fs::write(path, out).unwrap();
}

#[gpui_kit::test]
fn activity_list_handles_5000_events(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let session = tmp.path().join("long.jsonl");
    long_session(&session, 2500);
    let claude = fake_claude(tmp.path(), &format!("cat '{}'", session.display()));
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    // Let the run finish first: opening the thread then brings its events
    // as one backlog.
    w.post("@Forge go");
    let started = Instant::now();
    loop {
        let done: Vec<StoredRun> = w.ask(Request::ListRuns {
            status: Some(RunStatus::Done),
        });
        if !done.is_empty() {
            break;
        }
        assert!(started.elapsed() < WAIT, "the run never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
    let (window, ws) = open_thread(cx, home.path(), &w);
    wait_until(cx, "all events", |cx| {
        ws.read_with(cx, |ws, _| ws.state().events(w.thread).len() >= 5002)
    });
    wait_until(cx, "the rows", |cx| {
        ws.read_with(cx, |ws, _| ws.inspector.rows.len() == 2501)
    });

    let started = Instant::now();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "a frame took {took:?}");
    assert!(has(cx, window, ("activity-row", 2500usize)), "the end");
    assert!(
        !has(cx, window, ("activity-row", 100usize)),
        "rows out of view aren't drawn"
    );

    ws.read_with(cx, |ws, _| {
        ws.inspector.list.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        })
    });
    let started = Instant::now();
    assert!(has(cx, window, ("activity-row", 0usize)));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!has(cx, window, ("activity-row", 2400usize)));
    assert_eq!(
        label_of(cx, window, ("activity-row", 1usize)).as_deref(),
        Some("Run step 1")
    );

    let output = label_of(cx, window, ("activity-output", 0usize)).unwrap();
    assert_eq!(output.lines().count(), 12);
    click(cx, window, ("activity-show-all", 0usize));
    let output = label_of(cx, window, ("activity-output", 0usize)).unwrap();
    assert_eq!(output.lines().count(), 20);
}

#[gpui_kit::test]
fn inspector_shows_activity_changes_and_the_working_copy(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    git_repo(&root);
    let claude = fake_claude(
        tmp.path(),
        &format!(
            "echo one > new.txt\ncat '{}'",
            crate::test_support::fixture("edit_and_test.jsonl").display()
        ),
    );
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &root, &[]);
    let forge: AgentId = ask(
        &w.client,
        Request::CreateAgent {
            spec: crew_core::agent::AgentSpec {
                permission_mode: PermissionMode::EditFiles,
                ..agent("Forge", "Builds")
            },
        },
    );
    let (window, ws) = open_thread(cx, home.path(), &w);
    assert!(shows(
        cx,
        window,
        "No runs yet. Mention an agent to start one."
    ));
    click(cx, window, "inspector-tab-thread");
    w.post("@Forge fix it");
    run_of(cx, &ws, w.thread, forge, RunStatus::Done);

    wait_until(cx, "the working copy", |cx| {
        label_of(cx, window, "working-branch").as_deref() == Some("crew/fix-the-login")
            && label_of(cx, window, "working-uncommitted").as_deref() == Some("1 file · +1 −0")
    });
    assert_eq!(
        label_of(cx, window, "inspector-agent").as_deref(),
        Some("Forge")
    );
    assert!(starts(cx, window, "inspector-run-state".into(), "Done · "));

    click(cx, window, "inspector-tab-activity");
    wait_until(cx, "the activity", |cx| {
        shows(cx, window, "Edit src/lib.rs") && shows(cx, window, "Run cargo test")
    });
    assert!(shows(cx, window, "test failed"), "the failed run's output");

    click(cx, window, "inspector-tab-changes");
    assert_eq!(
        label_of(cx, window, ("change-file", 0usize)).as_deref(),
        Some("new.txt")
    );
    assert!(!has(cx, window, ("change-file", 1usize)));
    assert!(has(cx, window, "changes-review"));
}

pub(super) fn git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
    }
}

fn handoffs(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    thread: ThreadId,
) -> (u32, Option<u32>) {
    ws.read_with(cx, |ws, _| {
        let t = ws.state().thread(thread).unwrap();
        (t.handoffs_used, t.handoff_budget)
    })
}

#[gpui_kit::test]
fn budget_pause_allows_three_more_then_pauses_again(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(
        home.path(),
        &tmp.path().join("repo"),
        &["Forge", "Scout", "Triage"],
    );
    let () = w.ask(Request::SetThreadHandoff {
        thread: w.thread,
        policy: Some(HandoffPolicy::Budget),
        budget: Some(1),
    });
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");
    assert_eq!(
        hand_off(&w, run, "Scout", "one"),
        "Scout will pick this up after you finish."
    );
    assert_eq!(
        hand_off(&w, run, "Triage", "two"),
        "This thread used its handoffs. Asked the user whether to continue."
    );
    let id = pending(cx, &ws, w.thread);
    let card = format!("approval-{id}");
    wait_until(cx, "the pause card", |cx| {
        label_of(cx, window, card.clone()).as_deref()
            == Some("Paused. This thread used its 1 handoffs.")
    });

    let more = format!("approval-more-{id}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(more.clone(), cx);
        window.render_frame(cx);
        window.click(more.clone(), cx);
    })
    .unwrap();
    wait_until(cx, "the card to fold", |cx| {
        starts(
            cx,
            window,
            card.clone(),
            "Handoff to Triage approved by you",
        )
    });
    wait_until(cx, "the held-back handoff to count", |cx| {
        handoffs(cx, &ws, w.thread) == (2, Some(4))
    });
    assert_eq!(notifications(cx, window), 0);

    for brief in ["three", "four"] {
        assert_eq!(
            hand_off(&w, run, "Scout", brief),
            "Scout will pick this up after you finish."
        );
    }
    assert_eq!(
        hand_off(&w, run, "Scout", "five"),
        "This thread used its handoffs. Asked the user whether to continue."
    );
    wait_until(cx, "four used of four", |cx| {
        label_of(cx, window, "inspector-tab-thread").is_some()
            && handoffs(cx, &ws, w.thread) == (4, Some(4))
    });
    click(cx, window, "inspector-tab-thread");
    assert_eq!(
        label_of(cx, window, "handoffs-used").as_deref(),
        Some("4 / 4")
    );
    std::fs::write(tmp.path().join("go"), "").unwrap();
    let () = w.ask(Request::StopThread { thread: w.thread });
}

#[gpui_kit::test]
fn budget_pause_end_thread_declines_and_stops(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let forge = w.agents[0];
    let () = w.ask(Request::SetThreadHandoff {
        thread: w.thread,
        policy: Some(HandoffPolicy::Budget),
        budget: Some(0),
    });
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");
    hand_off(&w, run, "Scout", "look");
    let id = pending(cx, &ws, w.thread);
    wait_until(cx, "the pause card", |cx| {
        has(cx, window, format!("approval-end-{id}"))
    });
    click(cx, window, format!("approval-end-{id}"));
    let stopped = run_of(cx, &ws, w.thread, forge, RunStatus::Stopped);
    assert_eq!(stopped.id, run);
    wait_until(cx, "the declined line", |cx| {
        starts(
            cx,
            window,
            format!("approval-{id}"),
            "Handoff to Scout declined by you",
        )
    });
    assert_eq!(status_of(cx, &ws, id), ApprovalStatus::Declined);
    assert_eq!(handoffs(cx, &ws, w.thread).0, 0);
}

#[gpui_kit::test]
fn decline_and_save_and_approve_buttons(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = waiting_claude(tmp.path());
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let scout = w.agents[1];
    let (window, ws) = open_thread(cx, home.path(), &w);
    let run = start_forge(cx, &ws, &w, "@Forge do it WAIT");

    hand_off(&w, run, "Scout", "not this");
    let id = pending(cx, &ws, w.thread);
    wait_until(cx, "the first card", |cx| {
        has(cx, window, format!("approval-decline-{id}"))
    });
    click(cx, window, format!("approval-decline-{id}"));
    wait_until(cx, "the declined line", |cx| {
        starts(
            cx,
            window,
            format!("approval-{id}"),
            "Handoff to Scout declined by you",
        )
    });
    assert_eq!(status_of(cx, &ws, id), ApprovalStatus::Declined);

    hand_off(&w, run, "Scout", "check the edit");
    let id = pending(cx, &ws, w.thread);
    wait_until(cx, "the second card", |cx| {
        has(cx, window, format!("approval-edit-{id}"))
    });
    click(cx, window, format!("approval-edit-{id}"));
    press(cx, window, "cmd-a");
    type_text(cx, window, "only the README");
    click(cx, window, format!("approval-save-{id}"));
    wait_until(cx, "the approved line", |cx| {
        starts(
            cx,
            window,
            format!("approval-{id}"),
            "Handoff to Scout approved by you",
        )
    });
    std::fs::write(tmp.path().join("go"), "").unwrap();
    run_of(cx, &ws, w.thread, scout, RunStatus::Done);
    let sent = prompts(tmp.path());
    assert_eq!(sent.len(), 2, "one Scout run: {sent:?}");
    assert!(sent[1].ends_with("only the README"), "{sent:?}");
}

#[gpui_kit::test]
fn narrow_windows_hide_the_inspector_until_asked(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_sized(cx, home.path(), 1100.);
    go_to(cx, window, &ws, w.channel, w.thread);
    assert!(!has(cx, window, "inspector"), "hidden below 1200 px");
    assert_eq!(
        label_of(cx, window, "toggle-activity").as_deref(),
        Some("Show activity")
    );
    click(cx, window, "toggle-activity");
    assert!(has(cx, window, "inspector"));
    assert_eq!(
        label_of(cx, window, "toggle-activity").as_deref(),
        Some("Hide activity")
    );
    click(cx, window, "toggle-activity");
    assert!(!has(cx, window, "inspector"));
}

#[gpui_kit::test]
fn wide_windows_show_the_inspector_until_hidden(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_sized(cx, home.path(), 1200.);
    go_to(cx, window, &ws, w.channel, w.thread);
    assert!(has(cx, window, "inspector"), "shown from 1200 px");
    assert_eq!(
        label_of(cx, window, "toggle-activity").as_deref(),
        Some("Hide activity")
    );
    click(cx, window, "toggle-activity");
    assert!(!has(cx, window, "inspector"));
    assert_eq!(
        label_of(cx, window, "toggle-activity").as_deref(),
        Some("Show activity")
    );
}

#[gpui_kit::test]
fn footer_shows_how_full_the_context_is(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let run = [
        r#"printf '{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"claude-opus-5-1","tools":[]}\n'"#,
        r#"printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":28472,"cache_read_input_tokens":12333,"output_tokens":8}}}\n'"#,
        r#"printf '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"num_turns":1,"permission_denials":[],"session_id":"s","modelUsage":{"claude-opus-5-1":{"contextWindow":200000}}}\n'"#,
    ]
    .join("\n");
    let claude = fake_claude(tmp.path(), &run);
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    w.post("@Forge look");
    run_of(cx, &ws, w.thread, w.agents[0], RunStatus::Done);
    click(cx, window, "inspector-tab-activity");
    // Haiku's Compact at, not its window.
    wait_until(cx, "the context in the footer", |cx| {
        label_of(cx, window, "context-usage").as_deref() == Some("Context 41k of 120k")
    });
}
