use crew_core::event::RunStatus;
use crew_core::store::Author;
use crew_proto::Request;
use gpui_kit::TestAppContext;

use super::test_ui::{click, has, label_of, press, wait_until};
use super::thread_tests::{open_thread, world};
use crate::test_support::{Daemon, fake_claude, fixture, short_home};

/// A real 1×1 PNG, so the window can draw it.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[gpui_kit::test]
fn pictures_an_agent_attaches_show_under_its_reply(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let home = short_home();
    let claude = fake_claude(
        tmp.path(),
        &format!("cat '{}'", fixture("usage.jsonl").display()),
    );
    let _daemon = Daemon::start_with(home.path().to_path_buf(), claude);
    let w = world(home.path(), &tmp.path().join("repo"), &["Forge"]);
    let (window, ws) = open_thread(cx, home.path(), &w);
    w.post("@Forge build it");
    let mut run = None;
    wait_until(cx, "a finished run", |cx| {
        run = ws.read_with(cx, |ws, _| {
            ws.state()
                .thread_runs(w.thread)
                .into_iter()
                .find(|r| r.status == RunStatus::Done)
                .map(|r| r.id)
        });
        run.is_some()
    });
    let run = run.unwrap();
    for (name, caption) in [("a.png", "Running now"), ("b.png", "The Usage tab")] {
        let path = tmp.path().join(name);
        std::fs::write(&path, PNG).unwrap();
        let _: String = w.ask(Request::AttachImage {
            run,
            path: path.to_string_lossy().into_owned(),
            caption: caption.into(),
        });
    }

    let strip = format!("run-images-{run}");
    wait_until(cx, "the pictures", |cx| has(cx, window, strip.clone()));
    assert_eq!(
        label_of(cx, window, strip.clone()).as_deref(),
        Some("Checked by eye · 2 screenshots")
    );
    assert_eq!(
        label_of(cx, window, format!("run-image-{run}-1")).as_deref(),
        Some("The Usage tab")
    );
    // Under Forge's reply, not somewhere else in the thread.
    let reply_has_strip = ws.read_with(cx, |ws, _| {
        ws.state()
            .messages(w.thread)
            .iter()
            .any(|m| m.run == Some(run) && matches!(m.author, Author::Agent(_)))
    });
    assert!(reply_has_strip);

    click(cx, window, format!("run-image-{run}-1"));
    wait_until(cx, "the viewer", |cx| has(cx, window, "image-viewer"));
    assert_eq!(
        label_of(cx, window, "image-viewer-caption").as_deref(),
        Some("The Usage tab · 2 of 2")
    );
    click(cx, window, "image-viewer-prev");
    wait_until(cx, "the first picture", |cx| {
        label_of(cx, window, "image-viewer-caption").as_deref() == Some("Running now · 1 of 2")
    });
    press(cx, window, "escape");
    wait_until(cx, "the viewer to close", |cx| {
        !has(cx, window, "image-viewer")
    });
}
