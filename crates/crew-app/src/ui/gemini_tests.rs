//! A Gemini agent in the agent editor, with a real crewd and the fake `agy`.

use std::path::{Path, PathBuf};

use crew_core::agent::Runtime;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::settings::agents::GEMINI_MID_RUN;
use super::test_ui::{
    bounds_of, click, has, open_tall, press, shows, type_text, wait_saved, wait_to_show, wait_until,
};
use super::thread_tests::{World, world};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, short_home};

fn fake_agy(dir: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crewd/tests/fake/agy.sh");
    let folder = dir.join("agy");
    std::fs::create_dir_all(folder.join("state")).unwrap();
    let bin = folder.join("agy");
    std::fs::copy(src, &bin).unwrap();
    bin
}

/// The agent editor with Gemini picked.
fn editor(
    cx: &mut TestAppContext,
    tmp: &Path,
) -> (
    Daemon,
    tempfile::TempDir,
    World,
    AnyWindowHandle,
    Entity<Workspace>,
) {
    let root = tmp.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let home = short_home();
    let opts = crewd::ServeOptions {
        no_title_runs: true,
        claude_bin: Some(fake_claude(tmp, "exit 0")),
        agy_bin: Some(fake_agy(tmp)),
        ..Default::default()
    };
    let daemon = Daemon::start_with_options(home.path().to_path_buf(), opts);
    let world = world(home.path(), &root, &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the Gemini models", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.runtimes
                .iter()
                .any(|r| r.runtime == Runtime::Gemini && !r.models.is_empty())
        })
    });
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    wait_to_show(cx, window, "Gemini Signed in");
    assert!(
        !shows(cx, window, GEMINI_MID_RUN),
        "only once Gemini is picked"
    );
    click(cx, window, "runtime-agy");
    assert!(shows(cx, window, "Gemini Signed in (selected)"));
    (daemon, home, world, window, ws)
}

#[gpui_kit::test]
fn gemini_is_pickable_with_its_models(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let (_daemon, _home, _world, window, ws) = editor(cx, tmp.path());
    assert!(shows(cx, window, GEMINI_MID_RUN));
    assert!(shows(cx, window, super::settings::agents::GEMINI_EFFORT));
    assert!(!has(cx, window, "agent-effort-default"));
    assert!(!has(cx, window, "field-agent-compact"));
    assert!(has(cx, window, "agent-starting-context"));
    assert!(!has(cx, window, "agent-tools"));
    assert!(
        has(cx, window, "agent-model-menu"),
        "agy's names don't fit as segments"
    );
    click(cx, window, "agent-model-menu");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within("popup-menu").click(3usize, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(shows(cx, window, "Gemini 4 Hydrogen (Low)"));
    click(cx, window, "agent-name");
    type_text(cx, window, "Nova");
    click(cx, window, "agent-save");
    wait_saved(cx, &ws);
    ws.read_with(cx, |ws, _| {
        let agents = ws.state().agents();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].spec.runtime, Runtime::Gemini);
        assert_eq!(agents[0].spec.model, "gemini-4-hydrogen-low");
    });
    let id = ws.read_with(cx, |ws, _| ws.state().agents()[0].id);
    let row = bounds_of(cx, window, format!("settings-agent-{id}")).unwrap();
    let chip = bounds_of(cx, window, format!("settings-agent-chip-{id}")).unwrap();
    assert!(
        chip.size.width <= row.size.width / 2.,
        "the long model id leaves room for the name: {chip:?} in {row:?}"
    );
}

/// Each agy model is one effort level, so the effort shows in its name, and medium is the default.
#[gpui_kit::test]
fn gemini_effort_shows(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let (_daemon, _home, _world, window, _ws) = editor(cx, tmp.path());
    assert!(
        shows(cx, window, "Gemini 4 Hydrogen (Medium)"),
        "the default, on the button"
    );
    click(cx, window, "agent-model-menu");
    for effort in ["High", "XHigh", "Low"] {
        assert!(
            shows(cx, window, &format!("Gemini 4 Hydrogen ({effort})")),
            "{effort}"
        );
    }
}
