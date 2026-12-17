//! The Runtimes page and its dialogs, with a real crewd and fake CLIs.

use std::path::{Path, PathBuf};

use crew_core::agent::Runtime;
use crew_proto::ConnectScopes;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::settings::Page;
use super::test_ui::{
    bounds_of, click, has, label_of, open_sized_tall, press, shows, wait_to_show, wait_until,
};
use super::thread_tests::{live_run, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, short_home};

const KEYS: [&str; 4] = ["claude", "codex", "grok", "agy"];

/// Copies crewd's fake `name` into a folder of its own.
fn fake_cli(dir: &Path, name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../crewd/tests/fake/{name}.sh"));
    let folder = dir.join(name);
    std::fs::create_dir_all(folder.join("state")).unwrap();
    let bin = folder.join(name);
    std::fs::copy(src, &bin).unwrap();
    bin
}

struct Setup {
    _daemon: Daemon,
    _home: tempfile::TempDir,
    tmp: tempfile::TempDir,
    crew_mcp: PathBuf,
}

fn start(claude_run: &str) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let crew_mcp = tmp.path().join("crew-mcp");
    std::fs::write(&crew_mcp, "").unwrap();
    let opts = crewd::ServeOptions {
        no_title_runs: true,
        claude_bin: Some(fake_claude(tmp.path(), claude_run)),
        grok_bin: Some(fake_cli(tmp.path(), "grok")),
        agy_bin: Some(fake_cli(tmp.path(), "agy")),
        ..Default::default()
    };
    let daemon = Daemon::start_with_crew_mcp(home.path().to_path_buf(), opts, crew_mcp.clone());
    Setup {
        _daemon: daemon,
        _home: home,
        tmp,
        crew_mcp,
    }
}

fn open_page(
    cx: &mut TestAppContext,
    s: &Setup,
    width: f32,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let (window, ws) = open_sized_tall(cx, s._home.path(), width, 1200.);
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.open_settings(Page::Runtimes, window, cx));
    })
    .unwrap();
    wait_until(cx, "the four CLIs", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.runtimes.len() == 4 && ws.runtimes[2].version.is_some()
        })
    });
    (window, ws)
}

#[gpui_kit::test]
fn four_runtime_cards_render(cx: &mut TestAppContext) {
    let s = start("exit 0");
    let (window, _ws) = open_page(cx, &s, 1440.);
    for key in KEYS {
        assert!(has(cx, window, format!("runtime-card-{key}")), "{key}");
    }
    assert!(shows(
        cx,
        window,
        "The coding CLIs on this Mac. Crew runs them for your agents and never reads their sign-in."
    ));
    wait_to_show(cx, window, "Grok Signed in");
    assert!(shows(cx, window, "Codex Not installed"));
    assert!(has(cx, window, "runtime-codex-install"));
    assert_eq!(
        label_of(cx, window, "runtime-agy-models").as_deref(),
        Some(
            "Gemini 4 Hydrogen (High), Gemini 4 Hydrogen (XHigh), Gemini 4 Hydrogen (Medium), Gemini 4 Hydrogen (Low)"
        )
    );
    assert_eq!(
        label_of(cx, window, "runtime-agy-pill"),
        None,
        "Gemini has a feed to check, and no check has run yet"
    );
}

#[gpui_kit::test]
fn upgrade_button_only_when_available(cx: &mut TestAppContext) {
    let s = start("exit 0");
    let (window, ws) = open_page(cx, &s, 1440.);
    assert!(!has(cx, window, "runtime-grok-upgrade"), "not checked yet");
    click(cx, window, "runtimes-refresh");
    wait_until(cx, "the check", |cx| {
        has(cx, window, "runtime-grok-upgrade")
    });
    assert_eq!(
        label_of(cx, window, "runtime-grok-pill").as_deref(),
        Some("Update available 1.0.112")
    );
    for key in ["claude", "agy"] {
        assert!(!has(cx, window, format!("runtime-{key}-upgrade")), "{key}");
    }
    let checked = label_of(cx, window, "runtimes-checked").unwrap_or_default();
    assert!(checked.starts_with("Checked for updates"), "{checked}");
    click(cx, window, "runtime-grok-upgrade");
    wait_to_show(
        cx,
        window,
        "Crew runs grok's own updater and shows what it prints. Nothing else changes on your Mac.",
    );
    assert_eq!(
        label_of(cx, window, "cli-command").as_deref(),
        Some("grok update")
    );
    let _ = ws;
}

#[gpui_kit::test]
fn connect_dialog_shows_exact_command(cx: &mut TestAppContext) {
    let s = start("exit 0");
    let (window, _ws) = open_page(cx, &s, 1440.);
    wait_to_show(cx, window, "Grok Crew MCP: Not connected");
    click(cx, window, "runtime-grok-connect");
    let argv = crewd::cli_connect::connect_argv(
        &Runtime::Grok,
        &s.crew_mcp.canonicalize().unwrap(),
        Some(&s._home.path().canonicalize().unwrap()),
        &ConnectScopes::default(),
    );
    let want = argv.join(" ");
    wait_until(cx, "the command", |cx| {
        label_of(cx, window, "cli-command").as_deref() == Some(want.as_str())
    });
    assert!(shows(
        cx,
        window,
        "Crew adds its MCP server to Grok's own config with this command. Disconnect removes it."
    ));
    assert!(shows(
        cx,
        window,
        "Merges, approvals and anything posted to GitHub still need you in Crew."
    ));
    click(cx, window, "connect-scope-window");
    let with_window = format!("{want},window");
    wait_until(cx, "the window scope", |cx| {
        label_of(cx, window, "cli-command").as_deref() == Some(with_window.as_str())
    });
    click(cx, window, "dialog-confirm");
    let calls = s.tmp.path().join("grok/state/calls");
    wait_until(cx, "mcp add", |_| {
        std::fs::read_to_string(&calls).is_ok_and(|c| {
            c.lines()
                .any(|l| l.starts_with("mcp add ") && l.ends_with("--tools read,work,window"))
        })
    });
}

fn driven<R>(f: impl FnOnce() -> R) -> R {
    super::review_drafts::DRIVEN.with(|d| d.set(true));
    let r = f();
    super::review_drafts::DRIVEN.with(|d| d.set(false));
    r
}

#[gpui_kit::test]
fn ai_control_cant_connect_or_upgrade(cx: &mut TestAppContext) {
    let s = start("exit 0");
    let (window, _ws) = open_page(cx, &s, 1440.);
    let grok = |file: &str| std::fs::read_to_string(s.tmp.path().join("grok/state").join(file));
    wait_to_show(cx, window, "Grok Crew MCP: Not connected");
    driven(|| click(cx, window, "runtime-grok-connect"));
    wait_until(cx, "the dialog", |cx| has(cx, window, "cli-command"));
    driven(|| click(cx, window, "dialog-confirm"));
    driven(|| press(cx, window, "enter"));
    for _ in 0..20 {
        cx.run_until_parked();
    }
    assert_eq!(
        label_of(cx, window, "dialog-error").as_deref(),
        Some("Only you can change a CLI, in Crew.")
    );
    let added = |c: std::io::Result<String>| c.unwrap_or_default().contains("mcp add");
    assert!(!added(grok("calls")), "AI control connected Grok");
    click(cx, window, "dialog-cancel");
    click(cx, window, "runtimes-refresh");
    wait_until(cx, "the check", |cx| {
        has(cx, window, "runtime-grok-upgrade")
    });
    driven(|| click(cx, window, "runtime-grok-upgrade"));
    wait_until(cx, "the dialog", |cx| has(cx, window, "cli-command"));
    driven(|| click(cx, window, "dialog-confirm"));
    driven(|| press(cx, window, "enter"));
    for _ in 0..20 {
        cx.run_until_parked();
    }
    assert_eq!(
        label_of(cx, window, "dialog-error").as_deref(),
        Some("Only you can change a CLI, in Crew.")
    );
    let updated = grok("calls").unwrap_or_default();
    assert!(
        !updated.lines().any(|l| l == "update"),
        "AI control upgraded Grok"
    );
    click(cx, window, "dialog-confirm");
    wait_until(cx, "a person's click upgrades", |_| {
        grok("calls").is_ok_and(|c| c.lines().any(|l| l == "update"))
    });
}

#[gpui_kit::test]
fn waiting_banner_names_the_agent(cx: &mut TestAppContext) {
    let s = start("exec sleep 60");
    let w = world(s._home.path(), &s.tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_page(cx, &s, 1440.);
    w.post("@Forge look");
    live_run(cx, &ws, w.thread);
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_cli_upgrade(Runtime::ClaudeCode, window, cx)
        });
    })
    .unwrap();
    click(cx, window, "dialog-confirm");
    wait_to_show(
        cx,
        window,
        "Waiting: Forge is working with Claude Code. The upgrade starts when its run ends.",
    );
}

#[gpui_kit::test]
fn nothing_overflows_at_960_and_1440(cx: &mut TestAppContext) {
    let s = start("exit 0");
    for width in [960., 1440.] {
        let (window, _ws) = open_page(cx, &s, width);
        wait_to_show(cx, window, "Grok Signed in");
        let list = bounds_of(cx, window, "runtimes-list").unwrap();
        let claude = bounds_of(cx, window, "runtime-card-claude").unwrap();
        let codex = bounds_of(cx, window, "runtime-card-codex").unwrap();
        assert_eq!(claude.origin.y, codex.origin.y, "two columns at {width}");
        for key in KEYS {
            let card = bounds_of(cx, window, format!("runtime-card-{key}")).unwrap();
            assert!(
                card.right() <= list.right() + gpui_kit::px(0.5),
                "{key} at {width}"
            );
            for part in ["pill", "models", "mcp", "signin"] {
                let Some(b) = bounds_of(cx, window, format!("runtime-{key}-{part}")) else {
                    continue;
                };
                assert!(
                    b.right() <= card.right() + gpui_kit::px(0.5),
                    "{key}-{part} at {width}: {b:?} in {card:?}"
                );
            }
        }
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
    let (window, _ws) = open_page(cx, &s, 900.);
    let claude = bounds_of(cx, window, "runtime-card-claude").unwrap();
    let codex = bounds_of(cx, window, "runtime-card-codex").unwrap();
    assert!(codex.origin.y > claude.origin.y, "one column below 960");
}
