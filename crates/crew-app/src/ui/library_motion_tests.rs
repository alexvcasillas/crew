use std::time::Duration;

use gpui_kit::{AnyWindowHandle, AppContext as _, TestAppContext};

use super::common::test_motion::{self, PHASES, ROLLS};
use super::library::Load;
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
    let by = Duration::from_millis(ms);
    if !test_motion::advance(by) {
        std::thread::sleep(by);
    }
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

/// Where `id` was in the last frame drawn, without drawing another.
fn drawn_top(cx: &mut TestAppContext, l: &Lib, id: &str) -> f32 {
    use gpui_kit::test::TestWindowExt as _;
    cx.update_window(l.window, |_, window, _| {
        window
            .try_find(id.to_string())
            .unwrap()
            .bounds()
            .top()
            .as_f32()
    })
    .unwrap()
}

fn reduce_motion(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| cx.set_reduce_motion(on));
}

#[gpui_kit::test]
fn selecting_an_item_cross_fades_and_slides_the_preview_about_8px(cx: &mut TestAppContext) {
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    PHASES.with(|p| p.borrow_mut().clear());
    test_motion::hold();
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
    test_motion::hold();
    tap(cx, l.window, &format!("library-row-{b}"));
    frame_after(cx, l.window, 40);
    let mid = drawn_top(cx, &l, "library-select-bar");
    let to = drawn_top(cx, &l, &format!("library-row-{b}"));
    assert!(mid < to - 1. && mid > from + 1., "{from} {mid} {to}");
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
    assert!(agent_named(cx, &l, "Security-Engineer").is_some());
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

#[gpui_kit::test]
fn first_launch_starters_appear_about_120ms_apart_and_settle(cx: &mut TestAppContext) {
    use super::test_ui::{open_tall, wait_to_show};
    use crate::test_support::{Daemon, short_home};
    use std::time::Instant;
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_tall(cx, home.path());
    wait_to_show(cx, window, "Your crew is getting ready");
    test_motion::hold();
    let slugs = ["forge", "sentinel", "scout"];
    let mut adding: [Option<Instant>; 3] = [None; 3];
    let mut added: [Option<Instant>; 3] = [None; 3];
    let started = Instant::now();
    while added.iter().any(Option::is_none) {
        assert!(started.elapsed() < Duration::from_secs(20), "the starters");
        cx.run_until_parked();
        let now = cx.executor().now();
        for (i, slug) in slugs.iter().enumerate() {
            let label =
                label_of(cx, window, format!("first-launch-card-{slug}")).unwrap_or_default();
            if adding[i].is_none() && (label.ends_with("Adding") || label.ends_with("Added")) {
                adding[i] = Some(now);
            }
            if added[i].is_none() && label.ends_with("Added") {
                added[i] = Some(now);
                let settle = phase(&format!("first-launch-card-{slug}-settle"));
                assert!(
                    settle.is_some_and(|t| t < 1.),
                    "{slug} settles in: {settle:?}"
                );
            }
        }
        std::thread::sleep(Duration::from_millis(2));
        cx.executor().advance_clock(Duration::from_millis(10));
    }
    for i in 1..3 {
        let gap = adding[i].unwrap() - added[i - 1].unwrap();
        assert!(
            (Duration::from_millis(110)..=Duration::from_millis(130)).contains(&gap),
            "{gap:?}"
        );
    }
    frame_after(cx, window, 250);
    for slug in slugs {
        assert_eq!(phase(&format!("first-launch-card-{slug}-settle")), Some(1.));
    }
}

#[gpui_kit::test]
fn a_skill_install_shows_each_file_being_written_then_a_check(cx: &mut TestAppContext) {
    use super::library::skill::InstallState;
    use super::library_tests::open_skill;
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    tap(cx, l.window, "library-skill-install");
    let files: Vec<String> = l.ws.read_with(cx, |ws, _| {
        let lib = ws.library.as_ref().unwrap();
        let Some(Load::Ready(item)) = lib
            .contents
            .get(&(crew_library::Kind::Skill, "release-notes".to_string()))
        else {
            panic!("the skill's files");
        };
        item.files
            .iter()
            .map(|f| super::library::skill::in_skill("release-notes", &f.path))
            .collect()
    });
    let mut seen = 0;
    wait_until(cx, "the install", |cx| {
        let state = l.ws.read_with(cx, |ws, _| {
            ws.library
                .as_ref()
                .unwrap()
                .skill
                .as_ref()
                .unwrap()
                .state
                .clone()
        });
        let shown: Vec<String> = files
            .iter()
            .filter(|f| has(cx, l.window, format!("library-file-{f}-written")))
            .cloned()
            .collect();
        match state {
            InstallState::Installing(written) => {
                let mut want = written.clone();
                want.sort();
                let mut got = shown.clone();
                got.sort();
                assert_eq!(got, want, "one check per file written");
                assert!(written.len() >= seen, "checks only accumulate");
                seen = written.len();
                false
            }
            InstallState::Installed(_) => {
                assert_eq!(shown.len(), files.len(), "every file has its check");
                true
            }
            other => panic!("{other:?}"),
        }
    });
    assert!(has(cx, l.window, "library-skill-installed"));
}

#[gpui_kit::test]
fn a_failed_install_shakes_the_button_once_and_shows_the_reason(cx: &mut TestAppContext) {
    use super::library_tests::open_skill;
    let l = settings_agents(cx, &["Forge"]);
    let root = l.site.dir.path();
    std::fs::create_dir_all(root.join("codex")).unwrap();
    std::fs::write(root.join("codex/skills"), "").unwrap();
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    tap(cx, l.window, "library-install-codex");
    let rest = bounds_of(cx, l.window, "library-skill-install".to_string())
        .unwrap()
        .left();
    PHASES.with(|p| p.borrow_mut().clear());
    test_motion::hold();
    tap(cx, l.window, "library-skill-install");
    wait_until(cx, "the failure", |cx| {
        has(cx, l.window, "library-skill-error")
    });
    assert!(phase("library-skill-install-shake").is_some_and(|t| t < 1.));
    frame_after(cx, l.window, 300);
    assert_eq!(phase("library-skill-install-shake"), Some(1.));
    let left = bounds_of(cx, l.window, "library-skill-install".to_string())
        .unwrap()
        .left();
    assert!((left - rest).as_f32().abs() < 0.5, "back at rest");
    frame_after(cx, l.window, 300);
    assert_eq!(phase("library-skill-install-shake"), Some(1.), "once");
    assert!(has(cx, l.window, "library-skill-error"), "the reason stays");
}

#[gpui_kit::test]
fn update_diff_lines_fade_in_in_order(cx: &mut TestAppContext) {
    use super::library_tests::updated_agent;
    let l = settings_agents(cx, &["Forge"]);
    PHASES.with(|p| p.borrow_mut().clear());
    test_motion::hold();
    updated_agent(cx, &l, false);
    frame_after(cx, l.window, 60);
    let order = |p: &std::collections::HashMap<String, f32>| {
        let mut lines: Vec<(usize, f32)> = p
            .iter()
            .filter_map(|(k, t)| Some((k.strip_prefix("update-line-")?.parse().ok()?, *t)))
            .collect();
        lines.sort_by_key(|(n, _)| *n);
        lines
    };
    let lines = PHASES.with(|p| order(&p.borrow()));
    assert!(lines.len() >= 3, "{lines:?}");
    assert!(lines.windows(2).all(|w| w[0].1 >= w[1].1), "{lines:?}");
    assert!(lines[0].1 > lines[lines.len() - 1].1, "{lines:?}");
    frame_after(cx, l.window, 600);
    let lines = PHASES.with(|p| order(&p.borrow()));
    assert!(lines.iter().all(|(_, t)| *t == 1.), "{lines:?}");
}

#[gpui_kit::test]
fn keep_mine_collapses_the_notice_smoothly(cx: &mut TestAppContext) {
    use super::library::update::COLLAPSE;
    use super::library_tests::updated_agent;
    let l = settings_agents(cx, &["Forge"]);
    let agent = updated_agent(cx, &l, false);
    let full = bounds_of(cx, l.window, "update-notice".to_string())
        .unwrap()
        .size
        .height
        .as_f32();
    test_motion::hold();
    tap(cx, l.window, "update-keep");
    let mut heights = Vec::new();
    wait_until(cx, "the collapse", |cx| {
        bounds_of(cx, l.window, "update-collapse".to_string())
            .map(|b| heights.push(b.size.height.as_f32()))
            .is_some()
    });
    for _ in 0..7 {
        frame_after(cx, l.window, 30);
        if let Some(b) = bounds_of(cx, l.window, "update-collapse".to_string()) {
            heights.push(b.size.height.as_f32());
        }
    }
    assert!(heights.windows(2).all(|w| w[0] >= w[1]), "{heights:?}");
    assert!(heights.iter().any(|h| *h > 1. && *h < full), "{heights:?}");
    assert!(heights.last().is_some_and(|h| *h < 0.5), "{heights:?}");
    cx.executor().advance_clock(COLLAPSE);
    cx.run_until_parked();
    assert!(!has(cx, l.window, "update-collapse"));
    assert!(!has(cx, l.window, "update-notice"));
    assert!(!has(cx, l.window, format!("update-dot-{agent}")));
}

#[gpui_kit::test]
fn picking_a_template_lifts_its_card_and_leaves_its_avatars_still(cx: &mut TestAppContext) {
    use super::library_tests::new_channel;
    let l = settings_agents(cx, &["Forge", "Sentinel"]);
    new_channel(cx, &l);
    let slug = l.ws.read_with(cx, |ws, _| {
        ws.team_templates
            .iter()
            .skip(1)
            .find(|t| t.agents.len() > 1)
            .unwrap()
            .slug
            .clone()
    });
    let card = &format!("template-{slug}");
    let rest = top(cx, &l, card);
    PHASES.with(|p| p.borrow_mut().clear());
    test_motion::hold();
    tap(cx, l.window, card);
    let lift = phase(&format!("{card}-lift")).unwrap();
    frame(cx, l.window);
    assert!(lift < 1., "{lift}");
    assert_eq!(phase(&format!("{card}-avatar-0")), None);
    assert_eq!(phase(&format!("{card}-avatar-1")), None);
    frame_after(cx, l.window, 400);
    assert_eq!(phase(&format!("{card}-lift")), Some(1.));
    assert!((rest - top(cx, &l, card) - 2.).abs() < 0.5, "lifted 2 px");
    let b0 = bounds_of(cx, l.window, format!("{card}-avatar-0")).unwrap();
    let b1 = bounds_of(cx, l.window, format!("{card}-avatar-1")).unwrap();
    let overlap = (b0.right() - b1.left()).as_f32();
    assert!(
        (overlap - crate::theme::scale::ui_px(8.).as_f32()).abs() < 0.5,
        "{overlap}"
    );
}

#[gpui_kit::test]
fn reduce_motion_skips_all_four(cx: &mut TestAppContext) {
    use super::library_tests::{new_channel, open_skill, updated_agent};
    let l = settings_agents(cx, &["Forge"]);
    reduce_motion(cx, true);
    PHASES.with(|p| p.borrow_mut().clear());
    updated_agent(cx, &l, false);
    let lines: Vec<f32> = PHASES.with(|p| {
        p.borrow()
            .iter()
            .filter(|(k, _)| k.starts_with("update-line-"))
            .map(|(_, t)| *t)
            .collect()
    });
    assert!(
        !lines.is_empty() && lines.iter().all(|t| *t == 1.),
        "{lines:?}"
    );
    tap(cx, l.window, "update-keep");
    wait_until(cx, "the collapse", |cx| {
        has(cx, l.window, "update-collapse")
    });
    frame(cx, l.window);
    assert_eq!(phase("update-collapse"), Some(1.));
    let root = l.site.dir.path();
    std::fs::create_dir_all(root.join("codex")).unwrap();
    std::fs::write(root.join("codex/skills"), "").unwrap();
    cx.executor()
        .advance_clock(super::library::update::COLLAPSE);
    super::test_ui::click(cx, l.window, "settings-nav-agents");
    open_library(cx, &l);
    open_skill(cx, &l, "release-notes");
    tap(cx, l.window, "library-install-codex");
    tap(cx, l.window, "library-skill-install");
    wait_until(cx, "the failure", |cx| {
        has(cx, l.window, "library-skill-error")
    });
    assert_eq!(phase("library-skill-install-shake"), Some(1.), "no shake");
    new_channel(cx, &l);
    let slug = l.ws.read_with(cx, |ws, _| {
        ws.team_templates
            .iter()
            .skip(1)
            .find(|t| t.agents.len() > 1)
            .unwrap()
            .slug
            .clone()
    });
    tap(cx, l.window, &format!("template-{slug}"));
    assert_eq!(phase(&format!("template-{slug}-lift")), Some(1.));
    assert_eq!(phase(&format!("template-{slug}-avatar-1")), None);
}

#[gpui_kit::test]
fn a_spinner_in_a_fading_preview_fades_with_it(cx: &mut TestAppContext) {
    use super::common::test_motion::LIFTED;
    let l = settings_agents(cx, &["Forge"]);
    open_library(cx, &l);
    let lifted = || LIFTED.with(|l| l.borrow().get("library-add-spinner").copied());
    test_motion::hold();
    tap(cx, l.window, "library-row-security-engineer");
    frame_after(cx, l.window, 40);
    tap(cx, l.window, "library-add");
    assert_eq!(lifted(), Some(false), "in its place while it fades");
    frame_after(cx, l.window, 250);
    assert_eq!(lifted(), Some(true), "above the window after it");
}
