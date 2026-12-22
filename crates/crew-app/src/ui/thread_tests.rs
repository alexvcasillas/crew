use std::path::Path;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ChannelId, MessageId, ProjectId, RunId, ThreadId};
use crew_core::store::Author;
use crew_proto::Request;
use futures::channel::mpsc::UnboundedReceiver;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Role, TestAppContext};
use serde::de::DeserializeOwned;

use super::common::fill_probe::fill_of;
use super::mention_menu::NO_AGENTS;
use super::test_ui::{
    assert_level, bounds_of, click, has, hover, label_of, open, press, shows, shows_within,
    type_text, wait_to_show, wait_until,
};
use super::workspace::{Place, Workspace};
use crate::client::{self, ClientEvent, ClientHandle};
use crate::connection::ConnectionConfig;
use crate::model::ThreadStatus;
use crate::test_support::{Daemon, fake_claude, fixture, short_home};
use crate::theme::color;

pub(super) struct World {
    pub(super) client: ClientHandle,
    _events: UnboundedReceiver<ClientEvent>,
    pub(super) project: ProjectId,
    pub(super) channel: ChannelId,
    pub(super) thread: ThreadId,
    pub(super) agents: Vec<AgentId>,
}

impl World {
    pub(super) fn ask<T: DeserializeOwned>(&self, req: Request) -> T {
        ask(&self.client, req)
    }

    pub(super) fn post(&self, body: &str) {
        let _: MessageId = self.ask(Request::PostMessage {
            thread: self.thread,
            body: body.into(),
            skill: None,
            model_override: None,
            attachments: vec![],
        });
    }
}

pub(super) fn ask<T: DeserializeOwned>(client: &ClientHandle, req: Request) -> T {
    let answer = futures::executor::block_on(client.request(req)).unwrap();
    serde_json::from_value(answer).unwrap()
}

pub(super) fn agent(name: &str, role: &str) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: role.into(),
        runtime: Runtime::ClaudeCode,
        model: "claude-haiku-4-5".into(),
        instructions: String::new(),
        permission_mode: PermissionMode::ReadOnly,
        allowed_tools: vec![],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: crew_core::agent::DEFAULT_MAX_RUN_MINUTES,
        effort: None,
        compact_at: None,
    }
}

pub(super) fn world(home: &Path, root: &Path, agents: &[&str]) -> World {
    world_named(home, root, "demo", None, agents)
}

pub(super) fn world_named(
    home: &Path,
    root: &Path,
    name: &str,
    work_mode: Option<crew_core::project_kind::WorkMode>,
    agents: &[&str],
) -> World {
    std::fs::create_dir_all(root).unwrap();
    let (client, events) = client::spawn(ConnectionConfig {
        crew_home: home.to_path_buf(),
    });
    let project: ProjectId = ask(
        &client,
        Request::CreateProject {
            name: name.into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: if work_mode.is_some() {
                String::new()
            } else {
                "main".into()
            },
            work_mode,
            copy_files: vec![],
            setup_command: None,
        },
    );
    let channel: ChannelId = ask(
        &client,
        Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        },
    );
    let agents = agents
        .iter()
        .map(|name| {
            // Agents list oldest first, by the millisecond: apart, they
            // keep the order named here instead of a random tie-break.
            std::thread::sleep(std::time::Duration::from_millis(2));
            ask(
                &client,
                Request::CreateAgent {
                    spec: agent(name, &format!("{name} things")),
                },
            )
        })
        .collect();
    let thread: ThreadId = ask(
        &client,
        Request::CreateThread {
            channel,
            title: "fix the login".into(),
            first_line: true,
        },
    );
    World {
        client,
        _events: events,
        project,
        channel,
        thread,
        agents,
    }
}

pub(super) fn open_thread(
    cx: &mut TestAppContext,
    home: &Path,
    w: &World,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let (window, ws) = open(cx, home);
    go_to(cx, window, &ws, w.channel, w.thread);
    assert!(shows(cx, window, "fix the login"), "the thread's title");
    (window, ws)
}

pub(super) fn go_to(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    channel: ChannelId,
    thread: ThreadId,
) {
    super::test_ui::open_channel(cx, window, channel);
    let row = format!("thread-{thread}");
    wait_until(cx, "the thread in the list", |cx| {
        has(cx, window, row.clone())
    });
    click(cx, window, row);
    wait_until(cx, "the thread to open", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.open_thread_id() == Some(thread) && ws.state().is_watched(thread)
        })
    });
}

fn busy(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> bool {
    ws.read_with(cx, |ws, cx| ws.composer.read(cx).busy())
}

fn composer_text(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> String {
    ws.read_with(cx, |ws, cx| ws.composer.read(cx).text(cx))
}

fn menu_open(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> bool {
    ws.read_with(cx, |ws, cx| ws.composer.read(cx).menu_open())
}

pub(super) fn live_run(cx: &mut TestAppContext, ws: &Entity<Workspace>, thread: ThreadId) -> RunId {
    let mut run = None;
    wait_until(cx, "a live run", |cx| {
        run = ws.read_with(cx, |ws, _| {
            ws.state().live_runs(thread).first().map(|r| r.id)
        });
        run.is_some()
    });
    run.unwrap()
}

fn reopen(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    thread: ThreadId,
) {
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_place(Place::Thread(thread), window, cx)
        });
    })
    .unwrap();
    wait_until(cx, "the thread", |cx| has(cx, window, "thread-view"));
}

fn leave_by(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    thread: ThreadId,
    id: &'static str,
) {
    reopen(cx, window, ws, thread);
    click(cx, window, id);
}

#[gpui_kit::test]
fn the_breadcrumb_and_thread_header_lead_back(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), fake_claude(tmp.path(), "exit 0"));
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let in_channel = |cx: &mut TestAppContext| {
        has(cx, window, "channel-view") && ws.read_with(cx, |ws, _| ws.open_thread_id().is_none())
    };

    leave_by(cx, window, &ws, w.thread, "title-channel");
    wait_until(cx, "the channel, from the title bar", in_channel);

    leave_by(cx, window, &ws, w.thread, "thread-channel");
    wait_until(cx, "the channel, from the thread header", in_channel);

    reopen(cx, window, &ws, w.thread);
    assert_eq!(
        label_of(cx, window, "thread-back").as_deref(),
        Some("Back to #general")
    );
    click(cx, window, "thread-back");
    wait_until(cx, "the channel, from the back button", in_channel);

    leave_by(cx, window, &ws, w.thread, "composer-input");
    press(cx, window, "cmd-[");
    wait_until(cx, "the channel, from ⌘[", in_channel);

    leave_by(cx, window, &ws, w.thread, "title-project");
    wait_until(cx, "the project page", |cx| {
        has(cx, window, "overview-page")
            && ws.read_with(cx, |ws, _| ws.page_project() == Some(w.project))
    });
}

fn focused(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .try_find(id)
            .is_some_and(|e| format!("{e:?}").contains("focused: Some(true)"))
    })
    .unwrap()
}

fn tab_to(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    for _ in 0..100 {
        if focused(cx, window, id) {
            return;
        }
        press(cx, window, "tab");
    }
    panic!("Tab never reaches {id}");
}

#[gpui_kit::test]
fn the_ways_back_work_from_the_keyboard(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), fake_claude(tmp.path(), "exit 0"));
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let in_channel = |cx: &mut TestAppContext| {
        has(cx, window, "channel-view") && ws.read_with(cx, |ws, _| ws.open_thread_id().is_none())
    };

    for (id, key) in [
        ("title-channel", "enter"),
        ("thread-channel", "space"),
        ("thread-back", "enter"),
    ] {
        reopen(cx, window, &ws, w.thread);
        tab_to(cx, window, id);
        press(cx, window, key);
        wait_until(cx, &format!("the channel, from {id}"), in_channel);
    }

    reopen(cx, window, &ws, w.thread);
    tab_to(cx, window, "title-project");
    press(cx, window, "space");
    wait_until(cx, "the project page", |cx| {
        ws.read_with(cx, |ws, _| ws.page_project() == Some(w.project))
    });
}

#[gpui_kit::test]
fn posting_a_mention_runs_the_agent_and_shows_its_reply(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(
        tmp.path(),
        &format!("cat '{}'", fixture("read_file.jsonl").display()),
    );
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    assert_eq!(
        label_of(cx, window, "title-channel").as_deref(),
        Some("#general"),
        "the title bar names the channel"
    );
    assert_eq!(
        label_of(cx, window, "title-project").as_deref(),
        Some("demo"),
        "and the project"
    );
    assert!(has(cx, window, "title-path"), "and its folder");
    assert!(
        !shows(
            cx,
            window,
            "Replying to Forge. Type @ to bring in someone else, / for a skill."
        ),
        "no one has answered here yet"
    );

    click(cx, window, "composer-input");
    type_text(cx, window, "@Forge read a.txt");
    press(cx, window, "enter");

    wait_to_show(cx, window, "hello");
    assert!(shows(cx, window, "@Forge read a.txt"), "your message");
    assert_eq!(composer_text(cx, &ws), "", "the composer empties on send");
    let reply = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .find(|m| matches!(m.author, Author::Agent(_)))
            .map(|m| m.id)
            .unwrap()
    });
    assert_eq!(
        label_of(cx, window, format!("message-chip-{reply}")).as_deref(),
        Some("claude · haiku"),
        "the reply carries the agent's runtime"
    );
    wait_until(cx, "the run to end", |cx| {
        ws.read_with(cx, |ws, _| ws.state().live_runs(w.thread).is_empty())
    });
    wait_to_show(
        cx,
        window,
        "Replying to Forge. Type @ to bring in someone else, / for a skill.",
    );
}

#[gpui_kit::test]
fn agent_replies_render_markdown_here_and_in_the_activity(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let reply = "**The change:** made it fast\\n\\n- first item\\n- second for @Forge";
    // The run's summary becomes the reply; its text before that shows only
    // in the Activity tab.
    let said = "**Verdict:** ok\\n\\n1. **one step**\\n2. two";
    let session = "\"session_id\":\"00000000-0000-4000-8000-000000000001\"";
    let script = tmp.path().join("reply.jsonl");
    std::fs::write(
        &script,
        format!(
            "{{\"type\":\"system\",\"subtype\":\"init\",\"cwd\":\"/work/demo\",\"model\":\"claude-haiku-4-5\",\"tools\":[],{session}}}\n\
             {{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{said}\"}}]}},{session}}}\n\
             {{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"{reply}\",\"duration_ms\":10,\"num_turns\":1,\"permission_denials\":[],{session}}}\n"
        ),
    )
    .unwrap();
    let claude = fake_claude(tmp.path(), &format!("cat '{}'", script.display()));
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge make it **fast**");
    wait_until(cx, "the reply", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(w.thread)
                .iter()
                .any(|m| matches!(m.author, Author::Agent(_)))
        })
    });
    let reply = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .find(|m| matches!(m.author, Author::Agent(_)))
            .map(|m| m.id)
            .unwrap()
    });
    let body = format!("message-body-{reply}");
    wait_until(cx, "the bold run", |cx| {
        shows_within(cx, window, body.clone(), "bold The change:")
    });
    assert!(shows_within(cx, window, body.clone(), "first item"));
    assert!(shows_within(cx, window, body.clone(), "second for @Forge"));
    let items = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window
                .within(body.clone())
                .find_all_by_role(Role::ListItem)
                .len()
        })
        .unwrap();
    assert_eq!(items, 2, "one row per list item");
    assert!(
        !shows(cx, window, "bold fast"),
        "your own message stays plain"
    );

    // In the Activity tab: what the agent said, then the run's summary
    // row, both parsed once per event.
    click(cx, window, "inspector-tab-activity");
    let said_row = ("activity-row", 0usize);
    let summary_row = ("activity-row", 1usize);
    wait_until(cx, "the activity", |cx| {
        shows_within(cx, window, said_row, "bold Verdict:")
            && shows_within(cx, window, summary_row, "bold The change:")
    });
    assert!(shows_within(cx, window, said_row, "bold one step"));
    assert!(shows_within(cx, window, summary_row, "second for @Forge"));
    let items = |cx: &mut TestAppContext, row: (&'static str, usize)| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.within(row).find_all_by_role(Role::ListItem).len()
        })
        .unwrap()
    };
    assert_eq!(items(cx, said_row), 2, "the numbered list");
    assert_eq!(items(cx, summary_row), 2, "the summary's bullets");
    let parsed = ws.read_with(cx, |ws, _| ws.docs.len());
    assert!(shows_within(cx, window, summary_row, "first item"));
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.docs.len()),
        parsed,
        "no new parses on redraw"
    );
    wait_until(cx, "the run to end", |cx| {
        ws.read_with(cx, |ws, _| ws.state().live_runs(w.thread).is_empty())
    });
}

#[gpui_kit::test]
fn run_card_shows_steps_live_and_stop_stops_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(
        tmp.path(),
        &format!(
            "head -n 4 '{}'\nexec sleep 60",
            fixture("edit_and_test.jsonl").display()
        ),
    );
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    w.post("@Forge fix the tests");
    let run = live_run(cx, &ws, w.thread);
    let card = format!("run-card-{run}");
    wait_until(cx, "the steps", |cx| {
        shows_within(cx, window, card.clone(), "Edited src/lib.rs")
            && shows_within(cx, window, card.clone(), "Running cargo test")
    });
    assert_eq!(
        label_of(cx, window, format!("run-counts-{run}")).as_deref(),
        Some("1 file · +1 −1")
    );
    assert!(has(cx, window, format!("run-elapsed-{run}")), "the timer");
    assert_level(
        cx,
        window,
        format!("run-elapsed-{run}"),
        format!("run-state-{run}"),
    );
    assert!(shows(
        cx,
        window,
        "Forge is working. Replies without @Forge become context for its next turn."
    ));
    assert_eq!(
        label_of(cx, window, format!("run-state-{run}")).as_deref(),
        Some("Working")
    );

    // One run per thread: the next one waits, and doesn't count as running.
    w.post("@Forge then tidy up");
    let mut queued = None;
    wait_until(cx, "the queued run", |cx| {
        queued = ws.read_with(cx, |ws, _| {
            ws.state()
                .live_runs(w.thread)
                .iter()
                .find(|r| r.status == RunStatus::Queued)
                .map(|r| r.id)
        });
        queued.is_some()
    });
    let queued = queued.unwrap();
    wait_until(cx, "the queued line", |cx| {
        has(cx, window, format!("queued-{queued}"))
    });
    assert!(
        !has(cx, window, format!("run-elapsed-{queued}")),
        "no timer yet"
    );
    assert_eq!(
        label_of(cx, window, "sidebar-footer-running").as_deref(),
        Some("Running now, 1 running")
    );

    click(cx, window, format!("run-stop-{run}"));
    wait_to_show(cx, window, "Forge stopped.");
    wait_until(cx, "the card to go", |cx| !has(cx, window, card.clone()));
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.state().run(run).unwrap().status, RunStatus::Stopped);
    });
}

#[gpui_kit::test]
fn mention_menu_filters_and_inserts_the_agent(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    click(cx, window, "composer-input");

    type_text(cx, window, "@");
    assert!(menu_open(cx, &ws));
    assert!(shows_within(cx, window, "mention-menu", "Forge"));
    assert!(shows_within(cx, window, "mention-menu", "Scout"));
    // Agents made in the same millisecond have no set order.
    let last = label_of(cx, window, ("mention-option", 1usize)).unwrap();
    press(cx, window, "up enter");
    assert_eq!(
        composer_text(cx, &ws),
        format!("@{last} "),
        "↑ wraps to the last"
    );
    press(cx, window, "cmd-a backspace");

    type_text(cx, window, "@");

    type_text(cx, window, "sc");
    assert!(shows_within(cx, window, "mention-menu", "Scout"));
    assert!(
        !shows_within(cx, window, "mention-menu", "Forge"),
        "filtered"
    );

    press(cx, window, "backspace backspace");
    let second = label_of(cx, window, ("mention-option", 1usize)).unwrap();
    press(cx, window, "down enter");
    assert_eq!(
        composer_text(cx, &ws),
        format!("@{second} "),
        "↓ chose the second"
    );
    assert!(!menu_open(cx, &ws));

    type_text(cx, window, "@fo");
    assert!(shows_within(cx, window, "mention-menu", "Forge"));
    press(cx, window, "escape");
    assert!(!menu_open(cx, &ws), "esc closes it");
    assert!(!has(cx, window, "mention-menu"));
    type_text(cx, window, "r");
    assert!(!menu_open(cx, &ws), "and it stays closed for that @");
    assert_eq!(composer_text(cx, &ws), format!("@{second} @for"));
}

#[gpui_kit::test]
fn empty_agents_mention_menu_points_to_settings(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    click(cx, window, "composer-input");

    type_text(cx, window, "@");
    assert!(menu_open(cx, &ws));
    assert!(shows_within(cx, window, "mention-menu", NO_AGENTS));
    assert!(has(cx, window, "mention-settings"), "the Settings link");
    press(cx, window, "enter");
    assert!(!menu_open(cx, &ws));
    assert_eq!(composer_text(cx, &ws), "@");

    type_text(cx, window, " @");
    assert!(menu_open(cx, &ws));
    click(cx, window, "mention-settings");
    assert!(has(cx, window, "agent-form"), "a new agent's form");
    ws.read_with(cx, |ws, _| {
        let settings = ws.settings.as_ref().expect("settings open");
        assert_eq!(settings.page, super::settings::Page::Agents);
        assert_eq!(settings.agents.form.as_ref().unwrap().editing, None);
    });
}

#[gpui_kit::test]
fn sidebar_shows_working_dot_while_a_run_is_live(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exec sleep 60");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open(cx, home.path());
    let channel_status = format!("project-live-{}", w.project);
    let unread = format!("project-unread-{}", w.project);
    let forge = w.agents[0];
    wait_until(cx, "the sidebar", |cx| {
        has(cx, window, format!("project-{}", w.project))
    });
    assert_eq!(agent_status(cx, &ws, forge), ThreadStatus::Idle);
    assert!(!has(cx, window, channel_status.clone()));

    w.post("@Forge look around");
    wait_until(cx, "the working dot", |cx| {
        label_of(cx, window, channel_status.clone()).as_deref() == Some("1 working")
    });
    assert_eq!(agent_status(cx, &ws, forge), ThreadStatus::Working);
    assert_eq!(
        label_of(cx, window, "sidebar-footer-running").as_deref(),
        Some("Running now, 1 running")
    );

    let run = live_run(cx, &ws, w.thread);
    let () = w.ask(Request::StopRun { run });
    wait_until(cx, "the unread count", |cx| {
        label_of(cx, window, unread.clone()).as_deref() == Some("1 unread")
    });
    assert_eq!(agent_status(cx, &ws, forge), ThreadStatus::Idle);
}

#[gpui_kit::test]
fn what_you_read_stays_read_after_a_restart(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exec sleep 60");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open(cx, home.path());
    let card = format!("project-{}", w.project);
    wait_until(cx, "the project", |cx| has(cx, window, card.clone()));
    let status = format!("project-unread-{}", w.project);
    w.post("@Forge look around");
    let run = live_run(cx, &ws, w.thread);
    let () = w.ask(Request::StopRun { run });
    wait_until(cx, "the unread count", |cx| {
        label_of(cx, window, status.clone()).as_deref() == Some("1 unread")
    });
    super::test_ui::open_channel(cx, window, w.channel);
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_place(super::workspace::Place::Thread(w.thread), window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    click(cx, window, "sidebar-scheduled");
    wait_until(cx, "it reads as read", |cx| {
        !has(cx, window, status.clone())
    });
    let scheduled = ws.read_with(cx, |ws, _| ws.scheduled_counts());
    cx.run_until_parked();

    let (again, ws) = open(cx, home.path());
    wait_until(cx, "the project", |cx| has(cx, again, card.clone()));
    assert!(!has(cx, again, status));
    assert_eq!(ws.read_with(cx, |ws, _| ws.scheduled_counts()), scheduled);
    ws.read_with(cx, |ws, _| {
        assert!(ws.nav.viewed.contains_key(&w.channel), "the channel");
        assert!(ws.nav.thread_viewed.contains_key(&w.thread), "the thread");
    });
}

#[gpui_kit::test]
fn new_thread_takes_its_title_from_the_first_line(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    press(cx, window, "cmd-n");
    wait_until(cx, "the new thread composer", |cx| {
        ws.read_with(cx, |ws, _| ws.nav.drafting)
    });
    assert_eq!(ws.read_with(cx, |ws, _| ws.open_thread_id()), None);
    type_text(cx, window, "Tidy the README");
    press(cx, window, "shift-enter");
    type_text(cx, window, "It has typos.");
    press(cx, window, "enter");

    let mut created = None;
    wait_until(cx, "the new thread to open", |cx| {
        created = ws.read_with(cx, |ws, _| ws.open_thread_id().filter(|t| *t != w.thread));
        created.is_some()
            && ws.read_with(cx, |ws, _| {
                !ws.state().messages(created.unwrap()).is_empty()
            })
    });
    let thread = created.unwrap();
    ws.read_with(cx, |ws, _| {
        let state = ws.state();
        assert_eq!(state.thread(thread).unwrap().title, "Tidy the README");
        assert_eq!(
            state.messages(thread)[0].body,
            "Tidy the README\nIt has typos."
        );
    });
    wait_to_show(cx, window, "Tidy the README\nIt has typos.");
}

#[gpui_kit::test]
fn drafts_stay_with_their_thread(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let other: ThreadId = w.ask(Request::CreateThread {
        channel: w.channel,
        title: "second".into(),
        first_line: false,
    });
    let (window, ws) = open_thread(cx, home.path(), &w);

    type_text(cx, window, "for the first");
    go_to(cx, window, &ws, w.channel, other);
    assert_eq!(composer_text(cx, &ws), "", "the other thread has its own");
    type_text(cx, window, "for the second");

    go_to(cx, window, &ws, w.channel, w.thread);
    assert_eq!(composer_text(cx, &ws), "for the first");
    press(cx, window, "enter");
    wait_until(cx, "the first thread's message", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .messages(w.thread)
                .iter()
                .any(|m| m.body == "for the first")
        })
    });

    go_to(cx, window, &ws, w.channel, other);
    assert_eq!(composer_text(cx, &ws), "for the second");
    press(cx, window, "cmd-n");
    assert_eq!(composer_text(cx, &ws), "", "a new thread starts empty");
    type_text(cx, window, "an idea");
    go_to(cx, window, &ws, w.channel, other);
    assert_eq!(composer_text(cx, &ws), "for the second");
    press(cx, window, "cmd-n");
    assert_eq!(
        composer_text(cx, &ws),
        "an idea",
        "the new-thread draft stays"
    );
    ws.read_with(cx, |ws, _| {
        assert!(
            ws.state().messages(other).is_empty(),
            "nothing went to the second"
        );
    });
}

#[gpui_kit::test]
fn a_new_thread_send_waits_and_stays_put_if_you_left(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let bugs: ChannelId = w.ask(Request::CreateChannel {
        project: w.project,
        name: "bugs".into(),
        agents: Vec::new(),
        own_agents: false,
    });
    let (window, ws) = open(cx, home.path());
    super::test_ui::open_channel(cx, window, w.channel);
    press(cx, window, "cmd-n");
    type_text(cx, window, "Draft one");

    // Send, then type ahead and leave, before crewd's answer is taken in:
    // nothing here runs the app's tasks.
    cx.update_window(window, |_, window, cx| window.press("enter", cx))
        .unwrap();
    assert!(busy(cx, &ws), "Send waits for the new thread");
    cx.update_window(window, |_, window, cx| {
        window.input("more", cx);
        window.press("enter", cx);
    })
    .unwrap();
    assert_eq!(composer_text(cx, &ws), "more", "↵ is ignored meanwhile");
    // As a click would: no app tasks run.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_place(super::workspace::Place::Channel(bugs), window, cx)
        });
    })
    .unwrap();

    let mut created = None;
    wait_until(cx, "the new thread and its message", |cx| {
        created = ws.read_with(cx, |ws, _| {
            let state = ws.state();
            state
                .threads(w.channel)
                .iter()
                .find(|t| t.title == "Draft one")
                .map(|t| t.id)
                .filter(|t| state.messages(*t).iter().any(|m| m.body == "Draft one"))
        });
        created.is_some() && !busy(cx, &ws)
    });
    ws.read_with(cx, |ws, _| {
        assert_eq!(ws.open_thread_id(), None, "you stayed where you went");
        assert_eq!(ws.nav.channel, Some(bugs));
    });

    super::test_ui::open_channel(cx, window, w.channel);
    press(cx, window, "cmd-n");
    assert_eq!(composer_text(cx, &ws), "more", "the draft you left is kept");
}

#[gpui_kit::test]
fn a_thread_named_at_startup_opens_once_known(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let w = world(home.path(), &tmp.path().join("repo"), &[]);
    let (window, ws) = open(cx, home.path());
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.open_when_known(w.thread, window, cx));
    })
    .unwrap();
    wait_until(cx, "the thread to open", |cx| {
        ws.read_with(cx, |ws, _| ws.open_thread_id() == Some(w.thread))
    });
    assert!(shows(cx, window, "fix the login"));
    ws.read_with(cx, |ws, _| assert_eq!(ws.nav.channel, Some(w.channel)));
}

#[gpui_kit::test]
fn a_queued_agent_shows_queued_not_working(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exec sleep 60");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Scout"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    let names: Vec<String> = ws.read_with(cx, |ws, _| {
        w.agents
            .iter()
            .map(|a| ws.state().agent(*a).unwrap().spec.name.clone())
            .collect()
    });
    let forge = w.agents[names.iter().position(|n| n == "Forge").unwrap()];
    let scout = w.agents[names.iter().position(|n| n == "Scout").unwrap()];

    // One run at a time per thread: Scout waits for Forge.
    w.post("@Forge look around");
    w.post("@Scout then you");
    wait_until(cx, "Scout queued", |cx| {
        agent_status(cx, &ws, scout) == ThreadStatus::Queued
    });
    assert_eq!(agent_status(cx, &ws, forge), ThreadStatus::Working);
    assert_eq!(
        label_of(cx, window, "sidebar-footer-running").as_deref(),
        Some("Running now, 1 running")
    );

    click(cx, window, "composer-input");
    type_text(cx, window, "@");
    assert!(menu_open(cx, &ws));
    let mut words: Vec<(String, String)> = (0..2usize)
        .map(|ix| {
            (
                label_of(cx, window, ("mention-option", ix)).unwrap(),
                label_of(cx, window, ("mention-status", ix)).unwrap(),
            )
        })
        .collect();
    words.sort();
    assert_eq!(
        words,
        [
            ("Forge".to_string(), "Working".to_string()),
            ("Scout".to_string(), "Queued".to_string())
        ]
    );
    for run in ws.read_with(cx, |ws, _| {
        ws.state()
            .live_runs(w.thread)
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>()
    }) {
        let () = w.ask(Request::StopRun { run });
    }
}

#[gpui_kit::test]
fn each_run_sits_under_the_message_that_asked_for_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exec sleep 60");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    let asks: Vec<MessageId> = ["@Forge one", "@Forge two", "@Forge three"]
        .iter()
        .map(|body| {
            w.ask(Request::PostMessage {
                thread: w.thread,
                body: (*body).into(),
                skill: None,
                model_override: None,
                attachments: vec![],
            })
        })
        .collect();
    let run_of = |cx: &mut TestAppContext, m: MessageId| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .iter()
                .find(|r| r.message == Some(m))
                .map(|r| (r.id, r.status.clone()))
        })
    };
    wait_until(cx, "one working and two queued", |cx| {
        run_of(cx, asks[0]).is_some_and(|r| r.1 == RunStatus::Working)
            && asks[1..]
                .iter()
                .all(|m| run_of(cx, *m).is_some_and(|r| r.1 == RunStatus::Queued))
    });
    let runs: Vec<RunId> = asks.iter().map(|m| run_of(cx, *m).unwrap().0).collect();

    let top = |cx: &mut TestAppContext, id: String| bounds_of(cx, window, id).unwrap().top();
    let under = |cx: &mut TestAppContext, ix: usize, row: String| {
        let row = top(cx, row);
        let asked = bounds_of(cx, window, format!("message-body-{}", asks[ix])).unwrap();
        assert!(row >= asked.bottom(), "run {ix} sits under its message");
        if let Some(next) = asks.get(ix + 1) {
            assert!(
                row < top(cx, format!("message-{next}")),
                "run {ix} sits above the next message"
            );
        }
    };
    wait_until(cx, "the queued lines", |cx| {
        has(cx, window, format!("queued-{}", runs[2]))
    });
    under(cx, 0, format!("live-{}", runs[0]));
    under(cx, 1, format!("queued-{}", runs[1]));
    under(cx, 2, format!("queued-{}", runs[2]));
    assert_eq!(
        label_of(cx, window, format!("queued-text-{}", runs[1])).as_deref(),
        Some("Queued · Forge picks this up after its current run")
    );
    assert_eq!(
        label_of(cx, window, format!("queued-text-{}", runs[2])).as_deref(),
        Some("Queued · next for Forge")
    );
    assert!(
        !has(cx, window, format!("run-card-{}", runs[1])),
        "no card yet"
    );
    assert_eq!(
        label_of(cx, window, "thread-live-count").as_deref(),
        Some("1 working · 2 queued")
    );
    assert!(shows(
        cx,
        window,
        "Forge is working · 2 queued. New messages to @Forge queue after them."
    ));

    // The panel shows the working run, not the newest queued one.
    wait_until(cx, "the panel on the working run", |cx| {
        label_of(cx, window, "inspector-run-state").is_some_and(|l| l.starts_with("Working · "))
    });
    assert_eq!(
        label_of(cx, window, "inspector-agent").as_deref(),
        Some("Forge")
    );
    assert_eq!(
        label_of(cx, window, "inspector-queued").as_deref(),
        Some("· 2 queued")
    );

    // The next run starts in its own place, though it started last.
    let () = w.ask(Request::StopRun { run: runs[0] });
    wait_until(cx, "the second run's card", |cx| {
        has(cx, window, format!("live-{}", runs[1]))
    });
    under(cx, 1, format!("live-{}", runs[1]));
    under(cx, 2, format!("queued-{}", runs[2]));
    assert!(!has(cx, window, format!("queued-{}", runs[1])));
    assert_eq!(
        label_of(cx, window, format!("queued-text-{}", runs[2])).as_deref(),
        Some("Queued · Forge picks this up after its current run")
    );
    assert_eq!(
        label_of(cx, window, "thread-live-count").as_deref(),
        Some("1 working · 1 queued")
    );

    // Take back on the queued line removes it before it starts.
    hover(cx, window, format!("queued-{}", runs[2]));
    click(cx, window, format!("queued-take-back-{}", runs[2]));
    wait_until(cx, "the queued line to go", |cx| {
        !has(cx, window, format!("queued-{}", runs[2]))
    });
    let () = w.ask(Request::StopRun { run: runs[1] });
}

#[gpui_kit::test]
fn the_queued_line_sits_close_under_its_message_on_a_tint(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exec sleep 60");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    let asks: Vec<MessageId> = ["@Forge one", "@Forge two"]
        .iter()
        .map(|body| {
            w.ask(Request::PostMessage {
                thread: w.thread,
                body: (*body).into(),
                skill: None,
                model_override: None,
                attachments: vec![],
            })
        })
        .collect();
    let queued = |cx: &mut TestAppContext| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .iter()
                .find(|r| r.message == Some(asks[1]) && r.status == RunStatus::Queued)
                .map(|r| r.id)
        })
    };
    wait_until(cx, "the queued line", |cx| {
        queued(cx).is_some_and(|run| has(cx, window, format!("queued-{run}")))
    });
    let run = queued(cx).unwrap();

    let body = bounds_of(cx, window, format!("message-body-{}", asks[1])).unwrap();
    let line = bounds_of(cx, window, format!("queued-{run}")).unwrap();
    let gap = line.top() - body.bottom();
    assert!(
        gap >= gpui_kit::px(0.) && gap <= gpui_kit::px(4.),
        "the queued line sits just under the message body, {gap:?} below it"
    );
    assert_eq!(line.left(), body.left(), "lined up with the message body");

    assert_eq!(
        fill_of(&format!("queued-{run}")),
        Some(color("surface-100")),
        "the queued line is tinted"
    );

    for ask in &asks {
        let run = ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .iter()
                .find(|r| r.message == Some(*ask))
                .map(|r| r.id)
        });
        if let Some(run) = run {
            let () = w.ask(Request::StopRun { run });
        }
    }
}

#[gpui_kit::test]
fn a_note_between_keeps_the_queued_line_in_its_place(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), "exec sleep 60");
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge", "Sun"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    let both: MessageId = w.ask(Request::PostMessage {
        thread: w.thread,
        body: "@Sun @Forge look at this".into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    });
    let run_of = |cx: &mut TestAppContext, agent: AgentId| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .iter()
                .find(|r| r.message == Some(both) && r.agent == agent)
                .map(|r| (r.id, r.status.clone()))
        })
    };
    let (forge, sun) = (w.agents[0], w.agents[1]);
    wait_until(cx, "Sun working and Forge queued", |cx| {
        run_of(cx, sun).is_some_and(|r| r.1 == RunStatus::Working)
            && run_of(cx, forge).is_some_and(|r| r.1 == RunStatus::Queued)
    });
    let (stopped, queued) = (run_of(cx, sun).unwrap().0, run_of(cx, forge).unwrap().0);
    // Paused, Forge stays queued under Sun's note.
    let () = w.ask(Request::SetLimits {
        limits: crew_proto::Limits {
            paused: true,
            ..Default::default()
        },
    });
    let () = w.ask(Request::StopRun { run: stopped });
    wait_to_show(cx, window, "Sun stopped.");
    wait_until(cx, "Forge's queued line", |cx| {
        has(cx, window, format!("queued-{queued}"))
    });
    let note = ws
        .read_with(cx, |ws, _| {
            ws.state()
                .messages(w.thread)
                .iter()
                .find(|m| m.run == Some(stopped))
                .map(|m| m.id)
        })
        .expect("the stop note");

    let note = bounds_of(cx, window, format!("message-{note}")).unwrap();
    let line = bounds_of(cx, window, format!("queued-{queued}")).unwrap();
    assert!(
        line.top() >= note.bottom(),
        "the queued line overlaps the note by {:?}",
        note.bottom() - line.top()
    );

    let () = w.ask(Request::StopRun { run: queued });
}

#[gpui_kit::test]
fn each_reply_lands_under_the_message_it_answers(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(
        tmp.path(),
        &format!("sleep 1\ncat '{}'", fixture("read_file.jsonl").display()),
    );
    let home = short_home();
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);

    let asks: Vec<MessageId> = ["@Forge one", "@Forge two", "@Forge three"]
        .iter()
        .map(|body| {
            w.ask(Request::PostMessage {
                thread: w.thread,
                body: (*body).into(),
                skill: None,
                model_override: None,
                attachments: vec![],
            })
        })
        .collect();
    wait_until(cx, "two runs queued", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.state()
                .live_runs(w.thread)
                .iter()
                .filter(|r| r.status == RunStatus::Queued)
                .count()
                == 2
        })
    });
    let replies = |cx: &mut TestAppContext| -> Vec<Option<MessageId>> {
        ws.read_with(cx, |ws, _| {
            let state = ws.state();
            asks.iter()
                .map(|ask| {
                    let run = state
                        .thread_runs(w.thread)
                        .into_iter()
                        .find(|r| r.message == Some(*ask))?
                        .id;
                    state
                        .messages(w.thread)
                        .iter()
                        .find(|m| m.run == Some(run))
                        .map(|m| m.id)
                })
                .collect()
        })
    };
    wait_until(cx, "the three replies", |cx| {
        replies(cx).iter().all(Option::is_some)
            && ws.read_with(cx, |ws, _| ws.state().live_runs(w.thread).is_empty())
    });
    let replies: Vec<MessageId> = replies(cx).into_iter().flatten().collect();

    let mut rows = Vec::new();
    for (ask, reply) in asks.iter().zip(&replies) {
        rows.push(format!("message-{ask}"));
        rows.push(format!("message-{reply}"));
    }
    let tops: Vec<_> = rows
        .iter()
        .map(|row| bounds_of(cx, window, row.clone()).unwrap().top())
        .collect();
    assert!(
        tops.windows(2).all(|pair| pair[0] < pair[1]),
        "each reply right under its message, in order: {rows:?} at {tops:?}"
    );
}

fn agent_status(cx: &mut TestAppContext, ws: &Entity<Workspace>, agent: AgentId) -> ThreadStatus {
    ws.read_with(cx, |ws, _| ws.state().agent_status(agent))
}
