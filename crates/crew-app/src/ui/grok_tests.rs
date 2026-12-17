//! A Grok agent in the agent editor, with a real crewd and the fake `grok`.

use std::path::{Path, PathBuf};

use crew_core::agent::Runtime;
use gpui_kit::{AppContext as _, TestAppContext};

use super::settings::agents::GROK_MID_RUN;
use super::test_ui::{
    click, has, open_tall, press, shows, type_text, wait_saved, wait_to_show, wait_until,
};
use super::thread_tests::world;
use crate::test_support::{Daemon, fake_claude, short_home};

fn fake_grok(dir: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crewd/tests/fake/grok.sh");
    let folder = dir.join("grok");
    std::fs::create_dir_all(folder.join("state")).unwrap();
    let bin = folder.join("grok");
    std::fs::copy(src, &bin).unwrap();
    bin
}

#[gpui_kit::test]
fn grok_is_pickable_with_its_models(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let home = short_home();
    let opts = crewd::ServeOptions {
        no_title_runs: true,
        claude_bin: Some(fake_claude(tmp.path(), "exit 0")),
        grok_bin: Some(fake_grok(tmp.path())),
        ..Default::default()
    };
    let _daemon = Daemon::start_with_options(home.path().to_path_buf(), opts);
    let _w = world(home.path(), &root, &[]);
    let (window, ws) = open_tall(cx, home.path());
    wait_until(cx, "the Grok models", |cx| {
        ws.read_with(cx, |ws, _| {
            ws.runtimes
                .iter()
                .any(|r| r.runtime == Runtime::Grok && !r.models.is_empty())
        })
    });

    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-agents");
    wait_to_show(cx, window, "Grok Signed in");
    assert!(!shows(cx, window, GROK_MID_RUN), "only once Grok is picked");
    click(cx, window, "runtime-grok");
    assert!(shows(cx, window, "Grok Signed in (selected)"));
    assert!(shows(cx, window, GROK_MID_RUN));
    assert!(!has(cx, window, "agent-tools"));
    assert!(has(cx, window, "agent-model-grok-4.7-build-fast"));
    assert!(has(cx, window, "agent-model-grok-4.6"));
    click(cx, window, "agent-model-grok-4.7-build-fast");
    click(cx, window, "agent-name");
    type_text(cx, window, "Nova");
    click(cx, window, "agent-save");
    wait_saved(cx, &ws);
    ws.read_with(cx, |ws, _| {
        let agents = ws.state().agents();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].spec.runtime, Runtime::Grok);
        assert_eq!(agents[0].spec.model, "grok-4.7-build-fast");
    });
}
