//! A Grok agent in the agent editor, with a real crewd and the fake `grok`.

use std::path::{Path, PathBuf};

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::ids::{AgentId, ApprovalId};
use crew_core::store::ApprovalKind;
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, TestAppContext};

use super::inspector_tests::git_repo;
use super::settings::agents::GROK_MID_RUN;
use super::test_ui::{
    click, has, label_of, open_tall, press, shows, type_text, wait_saved, wait_to_show, wait_until,
};
use super::thread_tests::{agent, ask, open_thread, world};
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
    assert!(!has(cx, window, "field-agent-compact"));
    assert!(has(cx, window, "agent-model-grok-4.7-build-fast"));
    assert!(has(cx, window, "agent-model-grok-4.6"));
    click(cx, window, "agent-model-grok-4.7-build-fast");
    assert!(has(cx, window, "agent-effort-default"));
    click(cx, window, "agent-effort-high");
    click(cx, window, "agent-name");
    type_text(cx, window, "Nova");
    click(cx, window, "agent-save");
    wait_saved(cx, &ws);
    ws.read_with(cx, |ws, _| {
        let agents = ws.state().agents();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].spec.runtime, Runtime::Grok);
        assert_eq!(agents[0].spec.model, "grok-4.7-build-fast");
        assert_eq!(agents[0].spec.effort.as_deref(), Some("high"));
    });
}

/// A grok whose runs are refused on `command`. Other calls go to the fake CLI.
fn refused_grok(dir: &Path, command: &str) -> PathBuf {
    let bin = fake_grok(dir);
    let folder = bin.parent().unwrap();
    std::fs::rename(&bin, folder.join("grok-cli")).unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../crewd/tests/fixtures/grok/blocked.jsonl");
    let stream = std::fs::read_to_string(fixture)
        .unwrap()
        .replace("cp a.txt b.txt && ls -la a.txt b.txt", command);
    std::fs::write(folder.join("stream.jsonl"), stream).unwrap();
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = --prompt-file ] && exec cat '{0}/stream.jsonl'; done\nexec '{0}/grok-cli' \"$@\"\n",
        folder.display()
    );
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    bin
}

/// The temp folders and the daemon, kept until the test ends.
type Kept = (tempfile::TempDir, tempfile::TempDir, Daemon);

fn grok_card(cx: &mut TestAppContext, command: &str) -> (AnyWindowHandle, ApprovalId, Kept) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    git_repo(&root);
    let home = short_home();
    let opts = crewd::ServeOptions {
        no_title_runs: true,
        claude_bin: Some(fake_claude(tmp.path(), "exit 0")),
        grok_bin: Some(refused_grok(tmp.path(), command)),
        ..Default::default()
    };
    let daemon = Daemon::start_with_options(home.path().to_path_buf(), opts);
    let w = world(home.path(), &root, &[]);
    let _: AgentId = ask(
        &w.client,
        Request::CreateAgent {
            spec: AgentSpec {
                runtime: Runtime::Grok,
                model: "grok-4.7-build-fast".into(),
                permission_mode: PermissionMode::EditFiles,
                ..agent("Forge", "Builds")
            },
        },
    );
    let (window, ws) = open_thread(cx, home.path(), &w);
    w.post("@Forge copy it");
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
    let id = found.unwrap();
    wait_until(cx, "the card", |cx| {
        has(cx, window, format!("approval-{id}"))
    });
    (window, id, (tmp, home, daemon))
}

#[gpui_kit::test]
fn a_command_grok_cant_match_offers_no_retry(cx: &mut TestAppContext) {
    let (window, id, _kept) = grok_card(cx, "cp $SRC b.txt");
    assert!(!has(cx, window, format!("approval-retry-{id}")));
    assert_eq!(
        label_of(cx, window, format!("approval-no-retry-{id}")).as_deref(),
        Some(crew_core::grok::CANT_APPROVE)
    );
    assert!(has(cx, window, format!("approval-another-{id}")));
}

#[gpui_kit::test]
fn an_exact_grok_command_can_be_retried(cx: &mut TestAppContext) {
    let (window, id, _kept) = grok_card(cx, "cp a.txt b.txt");
    assert!(has(cx, window, format!("approval-retry-{id}")));
    assert_eq!(
        label_of(cx, window, format!("approval-retry-note-{id}")).as_deref(),
        Some("Allows only this exact command, for this one retry.")
    );
}
