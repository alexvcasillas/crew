//! Settings › Agents › Tools and connectors, with a real crewd that reads a temp Claude home.

use crew_proto::{AgentTools, Request};
use gpui_kit::TestAppContext;

use super::settings::agents::{NOT_FOUND, lean_help};
use super::test_ui::{click, has, open_tall, press, shows, wait_until};
use super::thread_tests::world;
use crate::test_support::{Daemon, fake_claude, short_home};

#[gpui_kit::test]
fn toggling_a_server_saves_it(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let claude_home = tmp.path().join(".claude");
    std::fs::create_dir_all(&claude_home).unwrap();
    std::fs::write(
        tmp.path().join(".claude.json"),
        r#"{"mcpServers": {"linear": {"command": "l", "env": {"TOKEN": "s3cret"}}}}"#,
    )
    .unwrap();
    let home = short_home();
    let _daemon = Daemon::start_with_options(
        home.path().to_path_buf(),
        crewd::ServeOptions {
            no_title_runs: true,
            claude_bin: Some(fake_claude(tmp.path(), "exit 0")),
            claude_home: Some(claude_home),
            ..Default::default()
        },
    );
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let forge = w.agents[0];
    w.ask::<serde_json::Value>(Request::SetAgentTools {
        agent: forge,
        tools: AgentTools {
            mcp_servers: vec!["gone".into()],
            ..AgentTools::default()
        },
    });
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the agents", |cx| {
        ws.read_with(cx, |ws, _| ws.state().agents().len() == 1)
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    click(cx, window, format!("settings-agent-{forge}"));
    wait_until(cx, "the servers", |cx| has(cx, window, "agent-mcp-linear"));
    assert!(shows(cx, window, &lean_help("Forge")));
    assert!(shows(cx, window, NOT_FOUND), "a kept server that's gone");

    click(cx, window, "agent-mcp-linear");
    wait_until(cx, "Linear kept", |_| {
        w.ask::<AgentTools>(Request::AgentTools { agent: forge })
            .mcp_servers
            == ["gone", "linear"]
    });
    click(cx, window, "agent-mcp-gone");
    click(cx, window, "agent-user-plugins");
    wait_until(cx, "gone dropped and plugins on", |_| {
        let tools = w.ask::<AgentTools>(Request::AgentTools { agent: forge });
        tools.mcp_servers == ["linear"] && tools.user_plugins && tools.migrated
    });
}
