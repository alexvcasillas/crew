use crew_core::ids::{MessageId, ThreadId};
use crew_proto::Request;
use gpui_kit::{AnyWindowHandle, Bounds, Entity, Pixels, TestAppContext, px};

use super::pr_tests::{Setup, setup};
use super::review_tests::{nick_pr, start_review};
use super::test_ui::{bounds_of, has, label_of, open_sized, wait_until};
use super::thread_tests::go_to;
use super::workspace::Workspace;

const BRANCH: &str = "crew/usage-easier-to-reach-no-overflowing-text-provider-cards";
const TITLE: &str = "Settings: the usage page is easier to reach and never overflows";
const TITLE_MIN: f32 = 160.;

fn hold_a_run(s: &Setup, cx: &mut TestAppContext, window: AnyWindowHandle, thread: ThreadId) {
    std::fs::write(s.tmp.path().join("run-hold"), "").unwrap();
    let _: MessageId = s.w.ask(Request::PostMessage {
        thread,
        body: "@Forge take a look".into(),
        skill: None,
        model_override: None,
        attachments: vec![],
    });
    wait_until(cx, "1 working", |cx| {
        label_of(cx, window, "thread-live-count").is_some_and(|l| l.starts_with("1 working"))
    });
}

fn rename(s: &Setup, thread: ThreadId, title: &str) {
    let () = s.w.ask(Request::RenameThread {
        thread,
        title: title.into(),
    });
}

fn apart(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    a.right() <= b.left() || b.right() <= a.left()
}

/// The chip sits clear of the title, the channel label and the status, and
/// inside the header; the title keeps a readable width; `#57` stays whole.
/// Returns whether any of the branch shows.
fn fits(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    chip: &'static str,
    title_min: f32,
) -> bool {
    let chip_box = bounds_of(cx, window, chip).expect("the chip");
    for other in ["thread-title", "thread-channel", "thread-live-count"] {
        let b = bounds_of(cx, window, other).unwrap();
        assert!(
            apart(chip_box, b),
            "{chip} {chip_box:?} overlaps {other} {b:?}"
        );
    }
    let title = bounds_of(cx, window, "thread-title").unwrap();
    assert!(
        title.size.width >= px(title_min),
        "the title is squeezed to {:?}",
        title.size.width
    );
    let channel = bounds_of(cx, window, "thread-channel").unwrap();
    let text = bounds_of(cx, window, "thread-channel-text").unwrap();
    if text.top() < channel.bottom() - px(1.) {
        assert!(
            text.size.width >= px(30.),
            "a sliver of the channel label: {text:?}"
        );
    }
    let number = bounds_of(cx, window, format!("{chip}-number")).unwrap();
    assert_eq!(
        label_of(cx, window, format!("{chip}-number")).as_deref(),
        Some("#57")
    );
    assert!(
        number.left() >= chip_box.left() && number.right() <= chip_box.right(),
        "#57 {number:?} is cut by the chip {chip_box:?}"
    );
    let header = bounds_of(cx, window, "thread-view").unwrap();
    assert!(
        chip_box.right() <= header.right(),
        "the chip runs off the header"
    );
    let branch = bounds_of(cx, window, format!("{chip}-branch")).unwrap();
    let shown = branch.top() < number.bottom();
    if shown {
        assert!(branch.right() <= chip_box.right(), "the branch spills out");
        assert!(branch.size.width >= px(30.), "a sliver of branch");
    }
    shown
}

/// Long title: the chip gives way, to `#57` alone at worst. Short title:
/// the branch shows, cut short.
fn check(
    s: &Setup,
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    thread: ThreadId,
    chip: &'static str,
) {
    hold_a_run(s, cx, window, thread);
    rename(s, thread, TITLE);
    wait_until(cx, "the long title", |cx| {
        label_of(cx, window, "thread-title").as_deref() == Some(TITLE)
    });
    fits(cx, window, chip, TITLE_MIN);
    rename(s, thread, "Fix sync");
    wait_until(cx, "the short title", |cx| {
        label_of(cx, window, "thread-title").as_deref() == Some("Fix sync")
    });
    assert!(fits(cx, window, chip, 60.), "room for some of the branch");
    let chip_box = bounds_of(cx, window, chip).unwrap();
    assert!(chip_box.size.width <= px(280.), "the chip's capped");
    std::fs::remove_file(s.tmp.path().join("run-hold")).unwrap();
}

fn open_at(cx: &mut TestAppContext, s: &Setup, width: f32) -> (AnyWindowHandle, Entity<Workspace>) {
    let (window, ws) = open_sized(cx, s.home.path(), width);
    go_to(cx, window, &ws, s.w.channel, s.w.thread);
    (window, ws)
}

fn review_thread_fits(cx: &mut TestAppContext, width: f32) {
    let s = setup();
    let (window, ws) = open_at(cx, &s, width);
    nick_pr(&s, 57, "sync.txt");
    let view = s.tmp.path().join("state/demo__view_57.json");
    let json = std::fs::read_to_string(&view).unwrap();
    std::fs::write(&view, json.replace("nick/fix-sync", BRANCH)).unwrap();
    let thread = start_review(cx, window, &ws, &s, 57);
    wait_until(cx, "the chip", |cx| has(cx, window, "thread-header-review"));
    assert_eq!(
        label_of(cx, window, "thread-header-review").as_deref(),
        Some(format!("#57 ← {BRANCH}").as_str())
    );
    check(&s, cx, window, thread, "thread-header-review");
}

fn pr_thread_fits(cx: &mut TestAppContext, width: f32, base: &str) {
    let s = setup();
    let (window, ws) = open_at(cx, &s, width);
    let branch = s.work(cx, &ws);
    let head = s.push(cx, &ws);
    s.set_pr(&branch, 57, "OPEN", base, &head);
    s.check();
    wait_until(cx, "the chip", |cx| has(cx, window, "thread-header-pr"));
    assert_eq!(
        label_of(cx, window, "thread-header-pr").as_deref(),
        Some(format!("#57 → {base}").as_str())
    );
    check(&s, cx, window, s.w.thread, "thread-header-pr");
}

#[gpui_kit::test]
fn a_review_chip_fits_the_narrowest_window(cx: &mut TestAppContext) {
    review_thread_fits(cx, crate::app::WINDOW_MIN_WIDTH);
}

#[gpui_kit::test]
fn a_review_chip_fits_a_normal_window(cx: &mut TestAppContext) {
    review_thread_fits(cx, 1440.);
}

#[gpui_kit::test]
fn a_pr_chip_fits_the_narrowest_window(cx: &mut TestAppContext) {
    pr_thread_fits(cx, crate::app::WINDOW_MIN_WIDTH, BRANCH);
}

#[gpui_kit::test]
fn a_pr_chip_fits_a_normal_window(cx: &mut TestAppContext) {
    pr_thread_fits(cx, 1440., BRANCH);
}

#[gpui_kit::test]
fn a_pr_into_main_shows_its_base_in_the_narrowest_window(cx: &mut TestAppContext) {
    pr_thread_fits(cx, crate::app::WINDOW_MIN_WIDTH, "main");
}

#[gpui_kit::test]
fn a_pr_into_main_shows_its_base_in_a_normal_window(cx: &mut TestAppContext) {
    pr_thread_fits(cx, 1440., "main");
}

#[gpui_kit::test]
fn handoffs_outlasts_the_channel_label(cx: &mut TestAppContext) {
    let s = setup();
    let (window, _ws) = open_at(cx, &s, 1440.);
    hold_a_run(&s, cx, window, s.w.thread);
    let full = bounds_of(cx, window, "thread-handoffs").unwrap().size.width;
    rename(&s, s.w.thread, TITLE);
    wait_until(cx, "the long title", |cx| {
        label_of(cx, window, "thread-title").as_deref() == Some(TITLE)
    });
    let handoffs = bounds_of(cx, window, "thread-handoffs").unwrap();
    assert!(
        handoffs.size.width >= px(30.),
        "Handoffs keeps a few letters: {handoffs:?}"
    );
    let channel = bounds_of(cx, window, "thread-channel").unwrap();
    let text = bounds_of(cx, window, "thread-channel-text").unwrap();
    if text.top() < channel.bottom() - px(1.) {
        assert!(
            handoffs.size.width >= full,
            "Handoffs {handoffs:?} is cut while the channel label shows {text:?}"
        );
    }
    std::fs::remove_file(s.tmp.path().join("run-hold")).unwrap();
}

/// Each part of the breadcrumb shows whole, or not at all.
#[gpui_kit::test]
fn the_breadcrumb_shows_whole_parts_beside_a_compact_pill(cx: &mut TestAppContext) {
    let s = setup();
    let (wide, _) = open_at(cx, &s, 1440.);
    hold_a_run(&s, cx, wide, s.w.thread);
    let parts = ["title-project", "title-channel", "title-path"];
    let whole: Vec<Pixels> = parts
        .iter()
        .map(|id| bounds_of(cx, wide, *id).unwrap().size.width)
        .collect();
    let (window, ws) = open_sized(cx, s.home.path(), crate::app::WINDOW_MIN_WIDTH);
    go_to(cx, window, &ws, s.w.channel, s.w.thread);
    wait_until(cx, "1 working", |cx| {
        label_of(cx, window, "thread-live-count").is_some_and(|l| l.starts_with("1 working"))
    });
    whole_parts(cx, window, &parts, &whole);
    // Bigger text crowds the title bar: the pill goes compact.
    cx.update(|cx| {
        crate::theme::scale::set_appearance(
            crate::prefs::Appearance {
                ui_size: 16,
                ..Default::default()
            },
            cx,
        )
    });
    cx.run_until_parked();
    let pill = bounds_of(cx, window, "title-running").unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_move(pill.center(), None, Default::default());
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    visual.run_until_parked();
    assert_eq!(
        label_of(cx, window, "title-running-tip").as_deref(),
        Some("Blue: 1 running. Amber: 0 need you."),
        "the compact pill says which is which"
    );
    let bigger: Vec<Pixels> = whole.iter().map(|w| *w * (16. / 13.) * 0.95).collect();
    whole_parts(cx, window, &parts, &bigger);
    std::fs::remove_file(s.tmp.path().join("run-hold")).unwrap();
}

fn whole_parts(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    parts: &[&'static str],
    whole: &[Pixels],
) {
    let crumbs = bounds_of(cx, window, "title-breadcrumb").unwrap();
    for (id, whole) in parts.iter().zip(whole) {
        let part = bounds_of(cx, window, *id).unwrap();
        let shown = part.top() < crumbs.bottom() && part.left() < crumbs.right();
        if shown {
            assert!(
                part.size.width >= *whole && part.right() <= crumbs.right(),
                "{id} shows a fragment: {part:?} of {whole:?} in {crumbs:?}"
            );
        }
    }
}
