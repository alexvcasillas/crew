use std::time::Duration;

use gpui_kit::{AnyWindowHandle, AppContext as _, TestAppContext};

use super::common::test_motion::{PHASES, ROLLS};
use super::library_tests::{Lib, agent_named, open_library, rows, search, select, settings_agents};
use super::test_ui::{bounds_of, has, label_of, wait_until};

fn frame(cx: &mut TestAppContext, window: AnyWindowHandle) {
    use gpui_kit::test::TestWindowExt as _;
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// Clicks and draws one frame, without waiting for what the click started.
fn tap(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    use gpui_kit::test::TestWindowExt as _;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id.to_string(), cx);
        window.render_frame(cx);
    })
    .unwrap();
}

fn frame_after(cx: &mut TestAppContext, window: AnyWindowHandle, ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
    frame(cx, window);
}

fn phase(key: &str) -> Option<f32> {
    PHASES.with(|p| p.borrow().get(key).copied())
}

fn top(cx: &mut TestAppContext, l: &Lib, id: &str) -> f32 {
    bounds_of(cx, l.window, id.to_string())
        .unwrap_or_else(|| panic!("{id} is not shown"))
        .top()
        .as_f32()
}

fn reduce_motion(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| cx.set_reduce_motion(on));
}

#[gpui_kit::test]
fn selecting_an_item_cross_fades_and_slides_the_preview_about_8px(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    PHASES.with(|p| p.borrow_mut().clear());
    tap(cx, l.window, "library-row-security-engineer");
    let start = top(cx, &l, "library-preview-fade");
    let t = phase("library-preview-fade").unwrap();
    assert!(t < 1.);
    frame_after(cx, l.window, 250);
    assert_eq!(phase("library-preview-fade"), Some(1.));
    let end = top(cx, &l, "library-preview-fade");
    let moved = start - end;
    assert!((moved - 8. * (1. - t)).abs() < 0.5, "moved {moved} at {t}");
}

#[gpui_kit::test]
fn the_selection_highlight_slides_to_the_new_row(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    let slugs = rows(cx, &l);
    let (a, b) = (&slugs[0], &slugs[3]);
    select(cx, &l, a);
    frame_after(cx, l.window, 200);
    let from = top(cx, &l, &format!("library-row-{a}"));
    assert!((top(cx, &l, "library-select-bar") - from).abs() < 1.);
    tap(cx, l.window, &format!("library-row-{b}"));
    let to = top(cx, &l, &format!("library-row-{b}"));
    let mid = top(cx, &l, "library-select-bar");
    assert!(mid < to - 1. && mid >= from - 0.5, "{from} {mid} {to}");
    frame_after(cx, l.window, 200);
    assert!((top(cx, &l, "library-select-bar") - to).abs() < 1.);
}

#[gpui_kit::test]
fn add_to_my_crew_becomes_a_spinner_then_a_check_then_added_then_the_badge_fades_in(
    cx: &mut TestAppContext,
) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    select(cx, &l, "security-engineer");
    let width = bounds_of(cx, l.window, "library-add".to_string())
        .unwrap()
        .size
        .width;
    assert_eq!(
        label_of(cx, l.window, "library-add-state").as_deref(),
        Some("idle")
    );
    PHASES.with(|p| p.borrow_mut().clear());
    tap(cx, l.window, "library-add");
    assert_eq!(
        label_of(cx, l.window, "library-add-state").as_deref(),
        Some("adding")
    );
    assert!(phase("library-add-spinner").is_some(), "the spinner turns");
    wait_until(cx, "added", |cx| {
        label_of(cx, l.window, "library-add-state").as_deref() == Some("added")
    });
    assert!(has(cx, l.window, "library-add-check"));
    assert!(agent_named(cx, &l, "Security Engineer").is_some());
    let after = bounds_of(cx, l.window, "library-add".to_string())
        .unwrap()
        .size
        .width;
    assert_eq!(width, after, "the button keeps its width");
    wait_until(cx, "the badge", |cx| {
        has(cx, l.window, "library-row-security-engineer-added")
    });
    assert!(phase("library-badge-fade-security-engineer").is_some());
    frame_after(cx, l.window, 250);
    assert_eq!(phase("library-badge-fade-security-engineer"), Some(1.));
}

#[gpui_kit::test]
fn counts_and_sizes_roll_when_they_change(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    select(cx, &l, "forge");
    frame_after(cx, l.window, 100);
    ROLLS.with(|r| r.borrow_mut().clear());
    search(cx, &l, "security");
    frame(cx, l.window);
    select(cx, &l, "security-engineer");
    frame(cx, l.window);
    let rolls = ROLLS.with(|r| r.borrow().clone());
    assert!(
        rolls
            .iter()
            .any(|(id, from, to)| id == "library-tab-count-agents" && from != to),
        "{rolls:?}"
    );
    assert!(
        rolls
            .iter()
            .any(|(id, _, _)| id == "library-preview-tokens"),
        "{rolls:?}"
    );
}

#[gpui_kit::test]
fn reduce_motion_shows_the_end_state_at_once(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    reduce_motion(cx, true);
    open_library(cx, &l);
    select(cx, &l, "forge");
    PHASES.with(|p| p.borrow_mut().clear());
    ROLLS.with(|r| r.borrow_mut().clear());
    tap(cx, l.window, "library-row-security-engineer");
    assert_eq!(phase("library-preview-fade"), Some(1.));
    assert_eq!(phase("library-select-bar"), Some(1.));
    let to = top(cx, &l, "library-row-security-engineer");
    assert!((top(cx, &l, "library-select-bar") - to).abs() < 1.);
    search(cx, &l, "security");
    frame(cx, l.window);
    assert!(ROLLS.with(|r| r.borrow().is_empty()));
}
