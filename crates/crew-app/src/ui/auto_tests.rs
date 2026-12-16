use std::path::{Path, PathBuf};

use crew_core::agent::{AgentSpec, PermissionMode};
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ApprovalId};
use crew_core::store::{ApprovalKind, ApprovalStatus, Author};
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::inspector_tests::{git_repo, run_of};
use super::settings::agents::{AUTO_NEEDS, AUTOSAVE_PAUSE};
use super::test_ui::{
    bounds_of, click, has, label_of, open_tall, press, shows, type_text, wait_until,
};
use super::thread_tests::{World, agent, ask, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, fixture, short_home};

const AUTO_LABEL: &str = "Auto: edit files, ask only before risky commands";
const COMMAND: &str = "rm -rf /work/demo/build";
const REASON: &str = "Reason: Destructive or unwanted actions";

/// A claude whose first run tries `rm -rf /work/demo/build` and is stopped by the safety check.
/// Each run's args go to `args-<n>`, one per line, before the run is counted in `n`.
fn checked_claude(dir: &Path) -> PathBuf {
    let dir_text = dir.display();
    fake_claude(
        dir,
        &format!(
            r#"n=$(cat '{dir_text}/n' 2>/dev/null || echo 0)
n=$((n + 1))
printf '%s\n' "$@" > '{dir_text}/args.tmp'
mv '{dir_text}/args.tmp' '{dir_text}/args-'$n
echo $n > '{dir_text}/n'
if [ $n = 1 ]; then
  cat '{fixture}'
else
  printf '{{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}}\n'
  printf '{{"type":"result","subtype":"success","is_error":false,"result":"Done.","duration_ms":1,"num_turns":1,"permission_denials":[],"session_id":"s"}}\n'
fi"#,
            fixture = fixture("auto_blocked_result.jsonl").display()
        ),
    )
}

fn runs_started(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("n"))
        .ok()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

fn auto_world(home: &Path, root: &Path) -> (World, AgentId) {
    git_repo(root);
    let w = world(home, root, &[]);
    let forge: AgentId = ask(
        &w.client,
        Request::CreateAgent {
            spec: AgentSpec {
                permission_mode: PermissionMode::Auto,
                model: "sonnet".into(),
                ..agent("Forge", "Builds")
            },
        },
    );
    (w, forge)
}

fn blocked_ask(cx: &mut TestAppContext, ws: &Entity<Workspace>, w: &World) -> ApprovalId {
    let mut found = None;
    wait_until(cx, "the blocked call", |cx| {
        found = ws.read_with(cx, |ws, _| {
            ws.state()
                .pending_approvals(w.thread)
                .into_iter()
                .find(|a| matches!(a.kind, ApprovalKind::Blocked { .. }))
                .map(|a| a.id)
        });
        found.is_some()
    });
    found.unwrap()
}

fn status_of(cx: &mut TestAppContext, ws: &Entity<Workspace>, id: ApprovalId) -> ApprovalStatus {
    ws.read_with(cx, |ws, _| ws.state().approval(id).unwrap().status)
}

fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, field: &str, text: &str) {
    click(cx, window, field.to_string());
    press(cx, window, "cmd-a backspace");
    if !text.is_empty() {
        type_text(cx, window, text);
    }
}

fn pick_permission(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    click(cx, window, "agent-permission");
    assert!(shows(cx, window, AUTO_LABEL), "the menu");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within("popup-menu").click(ix, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn form_permission(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> PermissionMode {
    ws.read_with(cx, |ws, _| {
        let form = ws.settings.as_ref().unwrap().agents.form.as_ref().unwrap();
        form.permission.clone()
    })
}

#[gpui_kit::test]
fn auto_is_offered_only_for_models_that_support_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), fake_claude(tmp.path(), "exit 0"));
    // Forge runs on claude-haiku-4-5, which has no auto mode.
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the runtimes", |cx| {
        ws.read_with(cx, |ws, _| {
            !ws.runtimes.is_empty() && ws.state().agent(forge).is_some()
        })
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    assert!(shows(cx, window, "Read only (plan)"));
    assert_eq!(
        label_of(cx, window, "agent-auto-needs").as_deref(),
        Some(AUTO_NEEDS)
    );

    // Disabled: picking it changes nothing.
    pick_permission(cx, window, 1);
    assert_eq!(form_permission(cx, &ws), PermissionMode::ReadOnly);
    press(cx, window, "escape");

    // Sonnet, the current one, has it.
    retype(cx, window, "agent-other-model", "");
    wait_until(cx, "the note to go", |cx| {
        !has(cx, window, "agent-auto-needs")
    });
    pick_permission(cx, window, 1);
    assert_eq!(form_permission(cx, &ws), PermissionMode::Auto);
    assert!(shows(cx, window, AUTO_LABEL), "the picked option");
    wait_until(cx, "Forge in Auto", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().agent(forge).is_some_and(|a| {
                a.spec.permission_mode == PermissionMode::Auto && a.spec.model == "sonnet"
            })
        })
    });

    // Back on an old model, the note comes back and the save says why.
    retype(cx, window, "agent-other-model", "claude-sonnet-4-5");
    wait_until(cx, "the note", |cx| has(cx, window, "agent-auto-needs"));
    cx.executor().advance_clock(AUTOSAVE_PAUSE);
    wait_until(cx, "the error", |cx| {
        label_of(cx, window, "agent-error").as_deref() == Some(AUTO_NEEDS)
    });
}

#[gpui_kit::test]
fn a_blocked_call_shows_a_card_and_allow_retries_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), checked_claude(tmp.path()));
    let (w, forge) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge clean up the build");
    let id = blocked_ask(cx, &ws, &w);
    let card = format!("approval-{id}");
    wait_until(cx, "the card", |cx| has(cx, window, card.clone()));
    assert_eq!(
        label_of(cx, window, card.clone()).as_deref(),
        Some("Needs you · Claude's safety check stopped Forge")
    );
    assert_eq!(
        label_of(cx, window, format!("approval-input-{id}")).as_deref(),
        Some(COMMAND)
    );
    assert_eq!(
        label_of(cx, window, format!("approval-reason-{id}")).as_deref(),
        Some(REASON)
    );
    assert!(has(cx, window, format!("approval-retry-{id}")));
    assert!(has(cx, window, format!("approval-another-{id}")));
    assert!(has(cx, window, format!("approval-decline-{id}")));
    assert_eq!(
        label_of(cx, window, format!("approval-retry-note-{id}")).as_deref(),
        Some("Allows only this exact command, for this one retry.")
    );
    let mut x = |key: &str| {
        bounds_of(cx, window, format!("approval-{key}-{id}"))
            .unwrap()
            .origin
            .x
    };
    let (retry, another, dismiss) = (x("retry"), x("another"), x("decline"));
    assert!(retry < another && another < dismiss, "in this order");

    // In the message column, like the permission card.
    let message = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .find(|m| m.author == Author::You)
            .map(|m| m.id)
            .unwrap()
    });
    let body = bounds_of(cx, window, format!("message-body-{message}")).unwrap();
    let bounds = bounds_of(cx, window, card.clone()).unwrap();
    assert_eq!(bounds.origin.x, body.origin.x);
    assert!(bounds.size.width.as_f32() <= 560.);

    // The run went on and ended; the card still waits, and counts.
    let first = run_of(cx, &ws, w.thread, forge, RunStatus::Done);
    assert!(has(cx, window, card.clone()));
    wait_until(cx, "the counts", |cx| {
        label_of(cx, window, "status-needs").as_deref() == Some("1 need you")
            && label_of(cx, window, "title-running").as_deref() == Some("0 running · 1 need you")
    });

    // ⌘↵ never retries it.
    press(cx, window, "cmd-enter");
    assert_eq!(status_of(cx, &ws, id), ApprovalStatus::Pending);

    click(cx, window, format!("approval-retry-{id}"));
    wait_until(cx, "the folded line", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Approved
            && label_of(cx, window, card.clone())
                .is_some_and(|l| l.starts_with("Allowed and retried by you · "))
    });
    wait_for_run(cx, &ws, &w, forge, first.id);
    wait_until(cx, "the retry to start", |_| runs_started(tmp.path()) == 2);
    let args = std::fs::read_to_string(tmp.path().join("args-2")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    let after = |flag: &str| {
        args.iter()
            .position(|a| *a == flag)
            .and_then(|i| args.get(i + 1))
            .copied()
    };
    assert_eq!(after("--permission-mode"), Some("auto"));
    assert_eq!(
        after("--settings"),
        Some(r#"{"permissions":{"allow":["Bash(rm -rf /work/demo/build)"]}}"#),
        "the rule, as it is"
    );
    assert!(after("--resume").is_some(), "the same session");
    assert!(
        args.last().unwrap().contains("The user approved it:"),
        "{args:?}"
    );
    run_of(cx, &ws, w.thread, forge, RunStatus::Done);
    assert!(!has(cx, window, "status-needs"));
}

fn wait_for_run(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    w: &World,
    agent: AgentId,
    not: crew_core::ids::RunId,
) {
    wait_until(cx, "the retry", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .iter()
                .any(|r| r.agent == agent && r.id != not)
        })
    });
}

#[gpui_kit::test]
fn needs_you_dismisses_a_blocked_call_and_activity_says_why(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), checked_claude(tmp.path()));
    let (w, forge) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge clean up the build");
    let id = blocked_ask(cx, &ws, &w);
    let run = run_of(cx, &ws, w.thread, forge, RunStatus::Done);

    // Activity shows the stopped call as blocked, not failed.
    click(cx, window, "inspector-tab-activity");
    wait_until(cx, "the blocked row", |cx| {
        shows(cx, window, &format!("Run {COMMAND} · Blocked · {REASON}"))
    });

    press(cx, window, "cmd-2");
    wait_until(cx, "the needs you row", |cx| {
        label_of(cx, window, format!("running-ask-state-{id}")).as_deref() == Some("Blocked")
    });
    assert_eq!(
        label_of(cx, window, format!("running-ask-now-{id}")).as_deref(),
        Some(format!("Bash: {COMMAND}").as_str())
    );
    assert!(has(cx, window, format!("running-allow-{id}")));
    click(cx, window, format!("running-deny-{id}"));
    wait_until(cx, "dismissed", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Declined
    });
    wait_until(cx, "the row to go", |cx| {
        !has(cx, window, format!("running-ask-{id}"))
    });

    // Back in the thread it folds into one line, and nothing ran again.
    press(cx, window, "cmd-1");
    super::thread_tests::go_to(cx, window, &ws, w.channel, w.thread);
    wait_until(cx, "the folded line", |cx| {
        label_of(cx, window, format!("approval-{id}"))
            .is_some_and(|l| l.starts_with("Dismissed by you · "))
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(runs_started(tmp.path()), 1);
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.state().thread_runs(w.thread).len(), 1);
        assert_eq!(ws.state().thread_runs(w.thread)[0].id, run.id);
    });
}

/// A claude whose first run is stopped trying `command` with `tool`; later runs end at once.
fn stopped_claude(dir: &Path, tool: &str, command: &str) -> PathBuf {
    let lines = std::fs::read_to_string(fixture("auto_blocked_result.jsonl"))
        .unwrap()
        .replace(COMMAND, command)
        .replace(r#""name":"Bash""#, &format!(r#""name":"{tool}""#))
        .replace(r#""tool_name":"Bash""#, &format!(r#""tool_name":"{tool}""#));
    let stream = dir.join("stream.jsonl");
    std::fs::write(&stream, lines).unwrap();
    let dir_text = dir.display();
    fake_claude(
        dir,
        &format!(
            r#"n=$(cat '{dir_text}/n' 2>/dev/null || echo 0)
n=$((n + 1))
printf '%s\n' "$@" > '{dir_text}/args.tmp'
mv '{dir_text}/args.tmp' '{dir_text}/args-'$n
echo $n > '{dir_text}/n'
if [ $n = 1 ]; then
  cat '{stream}'
else
  printf '{{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}}\n'
  printf '{{"type":"result","subtype":"success","is_error":false,"result":"Done.","duration_ms":1,"num_turns":1,"permission_denials":[],"session_id":"s"}}\n'
fi"#,
            stream = stream.display()
        ),
    )
}

fn args_of(dir: &Path, n: usize) -> Vec<String> {
    std::fs::read_to_string(dir.join(format!("args-{n}")))
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

#[gpui_kit::test]
fn a_call_no_rule_matches_exactly_is_retried_as_it_is(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    // The stopped call has a comma in it, which no rule can allow alone.
    let claude = stopped_claude(tmp.path(), "Bash", "git log --format=%h,%s");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let (w, forge) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge show the log");
    let id = blocked_ask(cx, &ws, &w);
    let first = run_of(cx, &ws, w.thread, forge, RunStatus::Done);
    wait_until(cx, "the card", |cx| {
        has(cx, window, format!("approval-retry-{id}"))
    });
    assert!(has(cx, window, format!("approval-another-{id}")));
    assert!(has(cx, window, format!("approval-decline-{id}")));
    assert_eq!(
        label_of(cx, window, format!("approval-retry-note-{id}")).as_deref(),
        Some("Retries this exact command once. Claude's safety check may stop it again.")
    );
    assert!(!has(cx, window, format!("approval-no-retry-{id}")));

    click(cx, window, format!("approval-retry-{id}"));
    wait_until(cx, "allowed", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Approved
    });
    wait_for_run(cx, &ws, &w, forge, first.id);
    wait_until(cx, "the retry's args", |_| {
        tmp.path().join("args-2").exists()
    });
    let args = args_of(tmp.path(), 2);
    assert_eq!(after(&args, "--settings"), None, "no rule");
    assert!(
        args.last()
            .unwrap()
            .contains("The safety check stopped `git log --format=%h,%s`. The user approved it:"),
        "{args:?}"
    );
}

#[gpui_kit::test]
fn ask_for_another_way_tells_the_agent_in_the_thread(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), checked_claude(tmp.path()));
    let (w, forge) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge clean up the build");
    let id = blocked_ask(cx, &ws, &w);
    let first = run_of(cx, &ws, w.thread, forge, RunStatus::Done);
    wait_until(cx, "the card", |cx| {
        has(cx, window, format!("approval-another-{id}"))
    });
    click(cx, window, format!("approval-another-{id}"));
    let text = format!(
        "@Forge Claude's safety check stopped `{COMMAND}` (Destructive or unwanted actions). Find another way to do this."
    );
    wait_until(cx, "the message", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(w.thread)
                .iter()
                .any(|m| m.author == Author::You && m.body == text)
        })
    });
    wait_until(cx, "closed", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Declined
    });
    wait_until(cx, "the folded line", |cx| {
        label_of(cx, window, format!("approval-{id}"))
            .is_some_and(|l| l.starts_with("You asked Forge for another way · "))
    });
    wait_for_run(cx, &ws, &w, forge, first.id);
    wait_until(cx, "the run's args", |_| tmp.path().join("args-2").exists());
    let args = args_of(tmp.path(), 2);
    assert!(args.last().unwrap().ends_with(&text), "{args:?}");
    assert_eq!(after(&args, "--settings"), None);
}

#[gpui_kit::test]
fn a_stopped_monitor_call_can_only_be_asked_about_or_dismissed(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = stopped_claude(tmp.path(), "Monitor", "tail -f /work/demo/log");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let (w, _) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge watch the log");
    let id = blocked_ask(cx, &ws, &w);
    wait_until(cx, "the card", |cx| {
        has(cx, window, format!("approval-{id}"))
    });
    assert_eq!(
        label_of(cx, window, format!("approval-no-retry-{id}")).as_deref(),
        Some(crew_core::claude::MONITOR_CANT_ALLOW)
    );
    assert!(!has(cx, window, format!("approval-retry-{id}")));
    assert!(!has(cx, window, format!("approval-retry-note-{id}")));
    assert!(has(cx, window, format!("approval-another-{id}")));
    assert!(has(cx, window, format!("approval-decline-{id}")));

    press(cx, window, "cmd-2");
    wait_until(cx, "the needs you row", |cx| {
        has(cx, window, format!("running-deny-{id}"))
    });
    assert!(!has(cx, window, format!("running-allow-{id}")));
    click(cx, window, format!("running-deny-{id}"));
    wait_until(cx, "dismissed", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Declined
    });
}

#[gpui_kit::test]
fn a_monitor_card_can_ask_for_another_way_after_its_run_ends(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = stopped_claude(tmp.path(), "Monitor", "tail -f /work/demo/log");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let (w, forge) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge watch the log");
    let id = blocked_ask(cx, &ws, &w);
    let first = run_of(cx, &ws, w.thread, forge, RunStatus::Done);
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(
        status_of(cx, &ws, id),
        ApprovalStatus::Pending,
        "still yours"
    );
    wait_until(cx, "the card", |cx| {
        has(cx, window, format!("approval-another-{id}"))
    });
    assert!(has(cx, window, "status-needs"));

    click(cx, window, format!("approval-another-{id}"));
    wait_until(cx, "closed", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Declined
    });
    wait_for_run(cx, &ws, &w, forge, first.id);
    wait_until(cx, "the run's args", |_| tmp.path().join("args-2").exists());
    let args = args_of(tmp.path(), 2);
    assert!(
        args.last().unwrap().ends_with(
            "@Forge Claude's safety check stopped `tail -f /work/demo/log` (Destructive or unwanted actions). Find another way to do this."
        ),
        "{args:?}"
    );
}

#[gpui_kit::test]
fn a_later_run_makes_a_stopped_call_go_away(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), checked_claude(tmp.path()));
    let (w, forge) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge clean up the build");
    let id = blocked_ask(cx, &ws, &w);
    let first = run_of(cx, &ws, w.thread, forge, RunStatus::Done);
    wait_until(cx, "the card", |cx| {
        has(cx, window, format!("approval-{id}"))
    });

    w.post("@Forge carry on");
    wait_for_run(cx, &ws, &w, forge, first.id);
    wait_until(cx, "the call to go stale", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Cancelled
    });
    wait_until(cx, "the card to go", |cx| {
        !has(cx, window, format!("approval-{id}"))
    });
    assert!(!has(cx, window, "status-needs"), "nothing needs you");
}

#[gpui_kit::test]
fn a_later_run_makes_a_stopped_monitor_call_go_away_too(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = stopped_claude(tmp.path(), "Monitor", "tail -f /work/demo/log");
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let (w, forge) = auto_world(home.path(), &tmp.path().join("repo"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge watch the log");
    let id = blocked_ask(cx, &ws, &w);
    let first = run_of(cx, &ws, w.thread, forge, RunStatus::Done);
    wait_until(cx, "the card", |cx| {
        has(cx, window, format!("approval-{id}"))
    });

    w.post("@Forge carry on");
    wait_for_run(cx, &ws, &w, forge, first.id);
    wait_until(cx, "the call to go stale", |cx| {
        status_of(cx, &ws, id) == ApprovalStatus::Cancelled
    });
    wait_until(cx, "the card to go", |cx| {
        !has(cx, window, format!("approval-{id}"))
    });
    assert!(!has(cx, window, "status-needs"), "nothing needs you");
}
