use std::path::{Path, PathBuf};

use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ChannelId, MessageId, ProjectId, RunId, ThreadId};
use crew_proto::Request;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::inspector_tests::{answer_of, ask_permission};
use super::settings::Page;
use super::test_ui::{
    click, description_of, has, label_of, label_on_screen, open, press, wait_to_show, wait_until,
};
use super::thread_tests::{World, open_thread, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, fixture, recording_proxy, short_home};

fn busy_claude(dir: &Path) -> PathBuf {
    fake_claude(
        dir,
        &format!(
            "head -n 4 '{}'\nexec sleep 60",
            fixture("edit_and_test.jsonl").display()
        ),
    )
}

struct Shop {
    project: ProjectId,
    thread: ThreadId,
}

fn shop(w: &World, root: &Path) -> Shop {
    std::fs::create_dir_all(root).unwrap();
    let project: ProjectId = w.ask(Request::CreateProject {
        name: "shop".into(),
        root: root.to_string_lossy().into_owned(),
        main_branch: "main".into(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    });
    let channel: ChannelId = w.ask(Request::CreateChannel {
        project,
        name: "general".into(),
        agents: Vec::new(),
        own_agents: false,
    });
    let thread: ThreadId = w.ask(Request::CreateThread {
        channel,
        title: "add search".into(),
        first_line: false,
    });
    Shop { project, thread }
}

fn post(w: &World, thread: ThreadId, body: &str) {
    let _: MessageId = w.ask(Request::PostMessage {
        thread,
        body: body.into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    });
}

fn run_in(
    cx: &mut TestAppContext,
    ws: &Entity<Workspace>,
    thread: ThreadId,
    agent: AgentId,
    status: RunStatus,
) -> RunId {
    let mut found = None;
    wait_until(cx, &format!("a {status:?} run"), |cx| {
        found = ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(thread)
                .into_iter()
                .find(|r| r.agent == agent && r.status == status)
                .map(|r| r.id)
        });
        found.is_some()
    });
    found.unwrap()
}

fn wait_label(cx: &mut TestAppContext, window: AnyWindowHandle, id: String, want: &str) {
    let mut last = None;
    wait_until(cx, &format!("{id} to read {want:?}"), |cx| {
        last = label_of(cx, window, id.clone());
        last.as_deref() == Some(want)
    });
}

fn wait_gone(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) {
    wait_until(cx, &format!("{id} to go"), |cx| {
        !has(cx, window, id.clone())
    });
}

#[gpui_kit::test]
fn running_now_lists_runs_from_two_projects(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let shop = shop(&w, &tmp.path().join("shop"));
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let forge_run = run_in(cx, &ws, w.thread, forge, RunStatus::Working);
    post(&w, shop.thread, "@Scout look around");
    let scout_run = run_in(cx, &ws, shop.thread, scout, RunStatus::Working);

    wait_label(cx, window, "title-running".into(), "2 running · 0 need you");
    wait_label(
        cx,
        window,
        "status-working".into(),
        "Forge and Scout working",
    );
    assert!(!has(cx, window, "status-needs"), "nobody waits on you");
    assert!(
        !has(cx, window, "status-connection"),
        "connected says nothing"
    );
    wait_label(
        cx,
        window,
        "status-runtimes".into(),
        "Claude Code signed in",
    );
    assert!(has(cx, window, "status-stop-all"));

    press(cx, window, "cmd-2");
    assert!(has(cx, window, "running"));
    assert!(has(cx, window, "sidebar"), "the sidebar stays beside it");
    wait_label(cx, window, "running-group-working".into(), "WORKING · 2");
    assert!(!has(cx, window, "running-group-needs"));
    assert!(!has(cx, window, "running-group-queued"));
    assert_eq!(
        label_of(cx, window, "running-summary").as_deref(),
        Some("2 agents working across 2 projects.")
    );
    assert_eq!(
        label_of(cx, window, format!("running-run-{forge_run}")).as_deref(),
        Some("Forge · demo · #general · fix the login")
    );
    assert_eq!(
        label_of(cx, window, format!("running-run-{scout_run}")).as_deref(),
        Some("Scout · shop · #general · add search")
    );
    assert_eq!(
        label_of(cx, window, format!("running-chip-{forge_run}")).as_deref(),
        Some("claude · haiku")
    );
    wait_label(
        cx,
        window,
        format!("running-now-{forge_run}"),
        "Running cargo test",
    );
    assert_eq!(
        label_of(cx, window, format!("running-now-{scout_run}")).as_deref(),
        Some("Working")
    );
    assert!(has(cx, window, format!("running-state-{forge_run}")));
    assert_eq!(
        label_of(cx, window, "running-tab-all").as_deref(),
        Some("Running now 2")
    );

    assert!(!has(cx, window, "running-nav"), "no nav column");
    assert_eq!(
        label_of(cx, window, "running-filter").as_deref(),
        Some("All projects")
    );
    click(cx, window, "running-filter");
    assert!(has(cx, window, "running-filter-menu"));
    click(cx, window, format!("running-project-{}", shop.project));
    assert!(!has(cx, window, "running-filter-menu"), "picking closes it");
    assert_eq!(
        label_of(cx, window, "running-filter").as_deref(),
        Some("shop")
    );
    wait_gone(cx, window, format!("running-run-{forge_run}"));
    assert!(has(cx, window, format!("running-run-{scout_run}")));
    assert_eq!(
        label_of(cx, window, "running-group-working").as_deref(),
        Some("WORKING · 1")
    );
    click(cx, window, "running-tab-history");
    click(cx, window, "running-tab-all");
    assert_eq!(
        label_of(cx, window, "running-filter").as_deref(),
        Some("shop")
    );
    click(cx, window, "running-filter");
    click(cx, window, "running-all-projects");
    assert_eq!(
        label_of(cx, window, "running-filter").as_deref(),
        Some("All projects")
    );
    assert!(has(cx, window, format!("running-run-{forge_run}")));

    press(cx, window, "escape");
    assert!(!has(cx, window, "running"));
    assert!(has(cx, window, "sidebar"));
    press(cx, window, "cmd-2");
    assert!(has(cx, window, "running"));
    press(cx, window, "cmd-1");
    assert!(!has(cx, window, "running"));
    click(cx, window, "title-running");
    assert!(has(cx, window, "running"));

    click(cx, window, format!("running-watch-{scout_run}"));
    assert!(!has(cx, window, "running"));
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.open_thread_id(), Some(shop.thread));
    });
}

#[gpui_kit::test]
fn stop_all_shortcut_stops_everything(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let shop = shop(&w, &tmp.path().join("shop"));
    let (window, ws) = open(cx, home.path());

    w.post("@Forge fix the tests");
    let forge_run = run_in(cx, &ws, w.thread, forge, RunStatus::Working);
    post(&w, shop.thread, "@Scout look around");
    let scout_run = run_in(cx, &ws, shop.thread, scout, RunStatus::Working);
    wait_label(cx, window, "title-running".into(), "2 running · 0 need you");

    press(cx, window, "cmd-shift-.");
    run_in(cx, &ws, w.thread, forge, RunStatus::Stopped);
    run_in(cx, &ws, shop.thread, scout, RunStatus::Stopped);
    wait_label(cx, window, "title-running".into(), "Nothing running");
    wait_gone(cx, window, "status-working".into());

    press(cx, window, "cmd-2");
    wait_label(
        cx,
        window,
        "running-group-finished".into(),
        "FINISHED IN THE LAST HOUR · 2",
    );
    assert!(!has(cx, window, "running-group-working"));
    for run in [forge_run, scout_run] {
        let state = label_of(cx, window, format!("running-state-{run}")).unwrap_or_default();
        assert!(state.starts_with("Stopped · "), "{state}");
        assert!(has(cx, window, format!("running-open-{run}")));
        assert!(!has(cx, window, format!("running-stop-{run}")));
    }
    assert_eq!(
        label_of(cx, window, "running-summary").as_deref(),
        Some("Nothing is running.")
    );
    click(cx, window, format!("running-open-{forge_run}"));
    assert!(!has(cx, window, "running"));
    ws.read_with(cx, |ws, _| assert_eq!(ws.open_thread_id(), Some(w.thread)));
}

#[gpui_kit::test]
fn queued_run_shows_in_queued_group(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            max_runs: 1,
            claude_bin: Some(busy_claude(tmp.path())),
            ..Default::default()
        },
    );
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (forge, scout) = (w.agents[0], w.agents[1]);
    let shop = shop(&w, &tmp.path().join("shop"));
    let (window, ws) = open(cx, home.path());

    w.post("@Forge fix the tests");
    let working = run_in(cx, &ws, w.thread, forge, RunStatus::Working);
    post(&w, shop.thread, "@Scout look around");
    let queued = run_in(cx, &ws, shop.thread, scout, RunStatus::Queued);

    wait_label(cx, window, "title-running".into(), "1 running · 0 need you");
    click(cx, window, "title-running");
    wait_label(cx, window, "running-group-queued".into(), "QUEUED · 1");
    assert_eq!(
        label_of(cx, window, "running-group-working").as_deref(),
        Some("WORKING · 1")
    );
    assert_eq!(
        label_of(cx, window, format!("running-state-{queued}")).as_deref(),
        Some("Queued")
    );
    assert_eq!(
        label_of(cx, window, format!("running-now-{queued}")).as_deref(),
        Some("Waiting: 1 agent is already working")
    );
    assert_eq!(
        label_of(cx, window, "running-tab-all").as_deref(),
        Some("Running now 1")
    );
    assert!(has(cx, window, format!("running-run-{working}")));

    click(cx, window, format!("running-stop-{queued}"));
    run_in(cx, &ws, shop.thread, scout, RunStatus::Stopped);
    wait_gone(cx, window, "running-group-queued".into());
    wait_label(
        cx,
        window,
        "running-group-finished".into(),
        "FINISHED IN THE LAST HOUR · 1",
    );

    assert!(!has(cx, window, "status-stop-all"));
    click(cx, window, "running-stop-all");
    run_in(cx, &ws, w.thread, forge, RunStatus::Stopped);
    wait_gone(cx, window, "running-group-working".into());
    wait_label(
        cx,
        window,
        "running-group-finished".into(),
        "FINISHED IN THE LAST HOUR · 2",
    );
}

#[gpui_kit::test]
fn needs_you_row_approves_inline(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open(cx, home.path());

    w.post("@Forge fix the tests");
    let run = run_in(cx, &ws, w.thread, forge, RunStatus::Working);
    let answer = ask_permission(&w, run, serde_json::json!({ "command": "npm test" }));
    let mut asked = None;
    wait_until(cx, "the permission ask", |cx| {
        asked = ws.read_with(cx, |ws, _| {
            ws.state().needs_you().first().map(|n| n.approval.id)
        });
        asked.is_some()
    });
    let id = asked.unwrap();

    wait_label(cx, window, "title-running".into(), "1 running · 1 need you");
    wait_label(cx, window, "status-needs".into(), "1 need you");
    assert!(has(cx, window, "status-working"));
    wait_label(
        cx,
        window,
        "sidebar-footer-running".into(),
        "Running now, 1 running",
    );
    press(cx, window, "cmd-2");
    wait_label(cx, window, "running-group-needs".into(), "NEEDS YOU · 1");
    assert!(!has(cx, window, "running-group-working"), "it waits on you");
    assert_eq!(
        label_of(cx, window, "running-tab-needs").as_deref(),
        Some("Needs you 1")
    );
    assert_eq!(
        label_of(cx, window, "running-tab-all").as_deref(),
        Some("Running now 0")
    );
    assert_eq!(
        label_of(cx, window, format!("running-ask-{id}")).as_deref(),
        Some("Forge · demo · #general · fix the login")
    );
    assert_eq!(
        label_of(cx, window, format!("running-ask-state-{id}")).as_deref(),
        Some("Permission")
    );
    assert_eq!(
        label_of(cx, window, format!("running-ask-now-{id}")).as_deref(),
        Some("Bash: npm test")
    );
    assert!(!has(cx, window, format!("running-ask-sandbox-{id}")));
    assert_eq!(
        label_of(cx, window, "running-summary").as_deref(),
        Some("1 agent is waiting on you.")
    );
    assert!(has(cx, window, format!("running-ask-open-{id}")));

    click(cx, window, format!("running-allow-{id}"));
    assert!(answer_of(cx, &answer).allow);
    wait_gone(cx, window, format!("running-ask-{id}"));
    wait_label(cx, window, "running-group-working".into(), "WORKING · 1");
    assert!(has(cx, window, format!("running-run-{run}")));
    wait_label(cx, window, "title-running".into(), "1 running · 0 need you");
    assert_eq!(
        label_of(cx, window, "running-tab-all").as_deref(),
        Some("Running now 1")
    );
    press(cx, window, "escape");
    assert!(!has(cx, window, "status-needs"));
    assert_eq!(
        label_of(cx, window, "status-working").as_deref(),
        Some("Forge working")
    );
}

#[gpui_kit::test]
fn stop_all_is_sent_once_while_in_flight(cx: &mut TestAppContext) {
    use gpui_kit::{Action as _, AppContext as _};
    let crewd_home = short_home();
    let _daemon = Daemon::start(crewd_home.path().to_path_buf());
    let home = short_home();
    let seen = recording_proxy(
        &home.path().join("crewd.sock"),
        crewd_home.path().join("crewd.sock"),
    );
    let stop_alls = || {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|r| matches!(r, Request::StopAll))
            .count()
    };
    let (window, ws) = open(cx, home.path());
    wait_until(cx, "the connection", |cx| {
        ws.read_with(cx, |ws, _| ws.connected())
    });

    cx.update_window(window, |_, window, cx| {
        window.dispatch_action(crate::app::StopAll.boxed_clone(), cx);
        window.dispatch_action(crate::app::StopAll.boxed_clone(), cx);
    })
    .unwrap();
    wait_until(cx, "the answer", |cx| {
        ws.read_with(cx, |ws, _| !ws.stopping_all)
    });
    assert_eq!(stop_alls(), 1);

    press(cx, window, "cmd-shift-.");
    wait_until(cx, "the second Stop all", |_| stop_alls() == 2);
}

#[gpui_kit::test]
fn status_bar_names_a_claude_that_wont_say_its_version(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("claude.sh");
    std::fs::write(&bin, "#!/bin/sh\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), bin);
    let (window, _) = open(cx, home.path());
    wait_label(
        cx,
        window,
        "status-runtimes".into(),
        "Claude Code installed",
    );
}

fn quick_claude(dir: &Path) -> PathBuf {
    fake_claude(dir, &format!("cat '{}'", fixture("usage.jsonl").display()))
}

#[gpui_kit::test]
fn pausing_new_runs_holds_new_runs_in_the_queue(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open(cx, home.path());
    wait_until(cx, "the connection", |cx| {
        ws.read_with(cx, |ws, _| ws.connected())
    });

    press(cx, window, "cmd-2");
    wait_label(cx, window, "running-pause".into(), "Pause new runs");
    assert!(!has(cx, window, "running-paused"));
    assert_eq!(
        label_of(cx, window, "status-running-hint").as_deref(),
        Some("Stop ends the agent process and keeps every file change for review.")
    );
    assert_eq!(
        label_of(cx, window, "status-max-runs").as_deref(),
        Some("Max 2 agents at once · change")
    );

    click(cx, window, "running-pause");
    wait_label(cx, window, "running-pause".into(), "Resume new runs");
    wait_label(
        cx,
        window,
        "running-paused".into(),
        "New runs are paused. Nothing queued.",
    );
    w.post("@Forge fix the tests");
    let queued = run_in(cx, &ws, w.thread, forge, RunStatus::Queued);
    wait_label(
        cx,
        window,
        "running-paused".into(),
        "New runs are paused. 1 queued.",
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.state().run(queued).unwrap().status, RunStatus::Queued);
    });

    click(cx, window, "running-pause");
    wait_label(cx, window, "running-pause".into(), "Pause new runs");
    run_in(cx, &ws, w.thread, forge, RunStatus::Working);
    wait_gone(cx, window, "running-paused".into());

    click(cx, window, "status-limits-change");
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.settings.as_ref().map(|s| s.page), Some(Page::Limits));
    });
    click(cx, window, "limits-runs-paused");
    press(cx, window, "cmd-2");
    wait_label(cx, window, "running-pause".into(), "Resume new runs");
}

#[gpui_kit::test]
fn todays_runs_and_history_show_a_finished_run(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), quick_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open(cx, home.path());
    wait_until(cx, "the connection", |cx| {
        ws.read_with(cx, |ws, _| ws.connected())
    });

    press(cx, window, "cmd-2");
    wait_label(
        cx,
        window,
        "running-usage-none".into(),
        "No runs yet today.",
    );
    assert_eq!(
        description_of(cx, window, "running-usage").as_deref(),
        Some(super::running_view::PLAN_NOTE)
    );

    click(cx, window, "running-tab-history");
    wait_to_show(cx, window, "No ended runs yet.");
    w.post("@Forge read the file");
    let run = run_in(cx, &ws, w.thread, forge, RunStatus::Done);
    wait_until(cx, "the history row", |cx| {
        has(cx, window, format!("history-run-{run}"))
    });
    wait_until(cx, "today's Claude Code runs", |cx| {
        label_of(cx, window, "running-usage-claude-count")
            .is_some_and(|l| l.starts_with("1 run · "))
    });
    assert_eq!(
        label_of(cx, window, "running-usage-claude").as_deref(),
        Some("Claude Code")
    );
    assert_eq!(
        description_of(cx, window, "running-usage-claude").as_deref(),
        Some("81.6k in · 65% cached · 0 out")
    );
    assert!(!has(cx, window, "running-usage-none"));
    assert!(!has(cx, window, "running-usage-codex"), "no Codex runs");

    click(cx, window, "running-tab-history");
    assert!(has(cx, window, format!("history-run-{run}")));
    assert!(!has(cx, window, "history-empty"));
    assert_eq!(
        label_of(cx, window, format!("history-run-{run}")).as_deref(),
        Some("Forge · demo · #general · fix the login")
    );
    let state = label_of(cx, window, format!("history-state-{run}")).unwrap_or_default();
    assert!(state.starts_with("Done · "), "{state}");
    assert!(!has(cx, window, "history-older"), "one page only");
    assert!(
        !has(cx, window, format!("history-open-{run}")),
        "the row opens it"
    );
    assert!(
        !has(cx, window, format!("history-resume-{run}")),
        "it is done"
    );
    click(cx, window, format!("history-run-{run}"));
    assert!(!has(cx, window, "running"));
    ws.read_with(cx, |ws, _| assert_eq!(ws.open_thread_id(), Some(w.thread)));
}

#[gpui_kit::test]
fn resume_asks_a_stopped_agent_to_continue(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let daemon = Daemon::start_with(home.path().to_path_buf(), busy_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open(cx, home.path());

    w.post("@Forge fix the tests");
    let run = run_in(cx, &ws, w.thread, forge, RunStatus::Working);
    let _: serde_json::Value = w.ask(Request::StopRun { run });
    run_in(cx, &ws, w.thread, forge, RunStatus::Stopped);

    press(cx, window, "cmd-2");
    click(cx, window, "running-tab-history");
    wait_until(cx, "the history resume", |cx| {
        has(cx, window, format!("history-resume-{run}"))
    });
    click(cx, window, "running-tab-all");
    wait_until(cx, "the finished row", |cx| {
        has(cx, window, format!("running-resume-{run}"))
    });
    click(cx, window, format!("running-resume-{run}"));
    assert!(!has(cx, window, "running"));
    ws.read_with(cx, |ws, _| assert_eq!(ws.open_thread_id(), Some(w.thread)));
    wait_until(cx, "the resume message", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(w.thread)
                .iter()
                .any(|m| m.body == "@Forge continue where you stopped.")
        })
    });
    let mut again = None;
    wait_until(cx, "a new run", |cx| {
        again = ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .iter()
                .find(|r| r.id != run && r.agent == forge && r.status == RunStatus::Working)
                .map(|r| r.id)
        });
        again.is_some()
    });
    let again = again.unwrap();

    let _: serde_json::Value = w.ask(Request::StopRun { run: again });
    run_in(cx, &ws, w.thread, forge, RunStatus::Stopped);
    wait_until(cx, "both stopped", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state().run(again).unwrap().status == RunStatus::Stopped
        })
    });
    press(cx, window, "cmd-2");
    click(cx, window, "running-tab-history");
    wait_until(cx, "the history resume", |cx| {
        has(cx, window, format!("history-resume-{again}"))
    });
    click(cx, window, format!("history-resume-{again}"));
    assert!(!has(cx, window, "running"));
    ws.read_with(cx, |ws, _| assert_eq!(ws.open_thread_id(), Some(w.thread)));
    let resumes = |cx: &mut TestAppContext| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(w.thread)
                .iter()
                .filter(|m| m.body == "@Forge continue where you stopped.")
                .count()
        })
    };
    wait_until(cx, "the second resume", |cx| resumes(cx) == 2);
    let _: serde_json::Value = w.ask(Request::StopAll);
    assert_eq!(resumes(cx), 2, "posted once");

    drop(daemon);
    wait_until(cx, "the lost connection", |cx| {
        ws.read_with(cx, |ws, _| !ws.connected())
    });
    press(cx, window, "cmd-2");
    click(cx, window, "running-tab-history");
    wait_until(cx, "the history error", |cx| {
        label_of(cx, window, "history-error")
            .is_some_and(|l| l.starts_with("Couldn't load history. "))
    });
    assert!(!has(cx, window, "history-empty"));
}

fn is_selected(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id).and_then(|e| e.selected()) == Some(true)
    })
    .unwrap()
}

#[gpui_kit::test]
fn running_now_sits_beside_the_sidebar(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, _ws) = open(cx, home.path());
    let channel_row = format!("project-{}", w.project);
    wait_until(cx, "the sidebar", |cx| has(cx, window, channel_row.clone()));

    press(cx, window, "cmd-2");
    assert!(has(cx, window, "running"));
    assert!(has(cx, window, "sidebar"), "the sidebar stays");
    assert!(is_selected(cx, window, "sidebar-footer-running"));

    click(cx, window, "sidebar-footer-running");
    assert!(has(cx, window, "running"));

    click(cx, window, channel_row.clone());
    assert!(!has(cx, window, "running"));
    assert!(has(cx, window, "overview-page"));
    assert!(!is_selected(cx, window, "sidebar-footer-running"));

    press(cx, window, "cmd-2");
    click(cx, window, "sidebar-scheduled");
    assert!(!has(cx, window, "running"));

    click(cx, window, "sidebar-switch");
    press(cx, window, "cmd-2");
    assert!(has(cx, window, "running"));
    assert!(has(cx, window, "sidebar"));
    assert!(is_selected(cx, window, "sidebar-footer-running"));
}

#[gpui_kit::test]
fn a_removed_project_drops_out_of_the_filter(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let shop = shop(&w, &tmp.path().join("shop"));
    let (window, ws) = open(cx, home.path());
    wait_until(cx, "the connection", |cx| {
        ws.read_with(cx, |ws, _| ws.connected())
    });
    press(cx, window, "cmd-2");
    click(cx, window, "running-filter");
    click(cx, window, format!("running-project-{}", shop.project));
    assert_eq!(
        label_of(cx, window, "running-filter").as_deref(),
        Some("shop")
    );

    let () = w.ask(Request::RemoveProject {
        project: shop.project,
    });
    wait_label(cx, window, "running-filter".into(), "All projects");
}

#[gpui_kit::test]
fn the_filter_button_closes_its_own_menu(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let _w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open(cx, home.path());
    wait_until(cx, "the connection", |cx| {
        ws.read_with(cx, |ws, _| ws.connected())
    });
    press(cx, window, "cmd-2");
    click(cx, window, "running-filter");
    assert!(has(cx, window, "running-filter-menu"));
    click(cx, window, "running-filter");
    assert!(!has(cx, window, "running-filter-menu"));
}

#[gpui_kit::test]
fn the_tabs_sit_as_far_below_the_title_in_history(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let _w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open(cx, home.path());
    wait_until(cx, "the connection", |cx| {
        ws.read_with(cx, |ws, _| ws.connected())
    });
    let gap = |cx: &mut TestAppContext, above: &'static str| {
        let above = super::test_ui::bounds_of(cx, window, above).unwrap();
        let tab = super::test_ui::bounds_of(cx, window, "running-tab-all").unwrap();
        f32::from(tab.origin.y) - f32::from(above.origin.y + above.size.height)
    };
    press(cx, window, "cmd-2");
    let running = gap(cx, "running-summary");
    click(cx, window, "running-tab-history");
    let history = gap(cx, "history-title");
    assert!(
        (running - history).abs() < 0.5,
        "{running} under the summary, {history} under History"
    );
}

/// A run that says how much of the plan is used and costs $0.25.
fn costly_claude(dir: &Path) -> PathBuf {
    // Windows that already reset aren't shown, so these reset later.
    let now = crate::ui::common::now_ms() / 1000;
    let limits = format!(
        r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"allowed","unifiedWindows":{{"five_hour":{{"utilization":0.37,"resetsAt":{}}},"seven_day":{{"utilization":0.86,"resetsAt":{}}}}}}}}}"#,
        now + 3600,
        now + 3 * 86400
    );
    let lines = [
        r#"{"type":"system","subtype":"init","session_id":"s-1","model":"m","cwd":"/work/demo"}"#,
        limits.as_str(),
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done."}],"usage":{"input_tokens":1000,"output_tokens":500}}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"Done.","duration_ms":1,"num_turns":1,"total_cost_usd":0.25,"modelUsage":{"m":{"inputTokens":1000,"outputTokens":500,"contextWindow":200000}},"session_id":"s-1"}"#,
    ];
    let quoted: Vec<String> = lines.iter().map(|l| format!("'{l}'")).collect();
    fake_claude(dir, &format!("printf '%s\\n' {}", quoted.join(" ")))
}

#[gpui_kit::test]
fn clicking_the_plan_chip_opens_usage(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), costly_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    w.post("@Forge read the file");
    run_in(cx, &ws, w.thread, w.agents[0], RunStatus::Done);
    wait_label(cx, window, "status-plan".into(), "Claude 86% · 7d");
    click(cx, window, "status-plan");
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.running.as_ref().map(|v| v.section)),
        Some(super::running_view::Section::Usage)
    );
}

#[gpui_kit::test]
fn plan_chip_and_reply_cost_still_show(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), costly_claude(tmp.path()));
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    let (window, ws) = open_thread(cx, home.path(), &w);
    w.post("@Forge read the file");
    let run = run_in(cx, &ws, w.thread, forge, RunStatus::Done);

    // The fullest window, in amber.
    wait_label(cx, window, "status-plan".into(), "Claude 86% · 7d");
    let reply = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .find(|m| m.run == Some(run) && matches!(m.author, crew_core::store::Author::Agent(_)))
            .map(|m| m.id)
    });
    let reply = reply.expect("Forge's reply");
    wait_until(cx, "the reply's spend", |cx| {
        label_of(cx, window, format!("message-time-{reply}"))
            .is_some_and(|t| t.ends_with(" · 1.5k tokens · $0.25"))
    });

    press(cx, window, "cmd-2");
    wait_label(
        cx,
        window,
        "plan-limits-claude-300".into(),
        "Claude Code 5-hour",
    );
    let five = description_of(cx, window, "plan-limits-claude-300").unwrap_or_default();
    assert!(five.starts_with("37% · resets "), "{five}");
    let week = description_of(cx, window, "plan-limits-claude-10080").unwrap_or_default();
    assert!(week.starts_with("86% · resets "), "{week}");
    assert_eq!(
        label_of(cx, window, "plan-limits-claude-warning").as_deref(),
        Some("Close to the limit: new runs may wait")
    );
}

#[gpui_kit::test]
fn a_runs_next_step_shows_as_soon_as_it_arrives(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let events = fixture("edit_and_test.jsonl");
    let claude = fake_claude(
        tmp.path(),
        &format!(
            "head -n 3 '{0}'\nwhile [ ! -e '{1}/go' ]; do sleep 0.02; done\nsed -n 4p '{0}'\nexec sleep 60",
            events.display(),
            tmp.path().display()
        ),
    );
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    // The main window follows a thread it doesn't have open while that has its own window.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.open_in_window(w.thread, window, cx));
    })
    .unwrap();
    super::test_ui::open_channel(cx, window, w.channel);
    let go = tmp.path().join("go");
    let steps =
        |cx: &mut TestAppContext| ws.read_with(cx, |ws, _| ws.state().events(w.thread).len());

    let next_step = |cx: &mut TestAppContext, id: String, before: &str| {
        wait_until(cx, "the first step", |cx| {
            steps(cx) >= 4 && label_of(cx, window, id.clone()).is_some_and(|l| l.contains(before))
        });
        let had = steps(cx);
        std::fs::write(&go, "").unwrap();
        wait_until(cx, "the next step", |cx| steps(cx) > had);
        let shown = label_on_screen(cx, window, id).unwrap();
        assert!(shown.contains("cargo test"), "{shown}");
    };

    w.post("@Forge fix the tests");
    let run = run_in(cx, &ws, w.thread, w.agents[0], RunStatus::Working);
    next_step(cx, format!("thread-excerpt-{}", w.thread), "is working");

    let () = w.ask(Request::StopThread { thread: w.thread });
    wait_until(cx, "the run to end", |cx| {
        ws.read_with(cx, |ws, _| ws.state().working_runs().is_empty())
    });
    std::fs::remove_file(&go).unwrap();
    w.post("@Forge once more");
    let mut second = None;
    wait_until(cx, "the second run", |cx| {
        second = ws.read_with(cx, |ws, _| ws.state().working_runs().first().map(|r| r.id));
        second.is_some_and(|r| r != run)
    });
    press(cx, window, "cmd-2");
    next_step(cx, format!("running-now-{}", second.unwrap()), "lib.rs");
}
