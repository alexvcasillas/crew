use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{AnyWindowHandle, AppContext as _, Bounds, Entity, Pixels, TestAppContext};

use super::running_view::Section;
use super::test_ui::{
    click, has, label_of, open, open_sized_tall, press, shows_within, type_text, wait_until,
};
use super::usage_tests::{
    FakeHttp, FakeLogin, Logs, claude_usage, codex_usage, run_done, terminal_logs,
};
use super::workspace::Workspace;
use crate::prefs::Appearance;
use crate::test_support::short_home;
use crate::theme::scale;

const HOUR: i64 = 3_600_000;

fn section(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<Section> {
    ws.read_with(cx, |ws, _| ws.running.as_ref().map(|v| v.section))
}

#[gpui_kit::test]
fn cmd_3_opens_usage(cx: &mut TestAppContext) {
    let home = short_home();
    let (window, ws) = open(cx, home.path());
    press(cx, window, "cmd-3");
    assert_eq!(section(cx, &ws), Some(Section::Usage));
    click(cx, window, "running-tab-all");
    press(cx, window, "cmd-3");
    assert_eq!(section(cx, &ws), Some(Section::Usage));
}

#[gpui_kit::test]
fn cmd_2_and_the_pulse_icon_reopen_the_last_tab(cx: &mut TestAppContext) {
    let home = short_home();
    let (window, ws) = open(cx, home.path());
    press(cx, window, "cmd-2");
    assert_eq!(section(cx, &ws), Some(Section::All));
    click(cx, window, "running-tab-history");
    press(cx, window, "cmd-1");
    assert_eq!(section(cx, &ws), None);
    press(cx, window, "cmd-2");
    assert_eq!(section(cx, &ws), Some(Section::History));
    click(cx, window, "running-tab-usage");
    press(cx, window, "cmd-1");
    click(cx, window, "sidebar-footer-running");
    assert_eq!(section(cx, &ws), Some(Section::Usage));
    click(cx, window, "running-tab-needs");
    press(cx, window, "escape");
    assert_eq!(section(cx, &ws), None);
    press(cx, window, "cmd-2");
    assert_eq!(section(cx, &ws), Some(Section::NeedsYou));
}

#[gpui_kit::test]
fn the_palette_opens_usage(cx: &mut TestAppContext) {
    let home = short_home();
    let (window, ws) = open(cx, home.path());
    press(cx, window, "cmd-k");
    wait_until(cx, "the palette", |cx| has(cx, window, "palette"));
    type_text(cx, window, "usage");
    cx.executor()
        .advance_clock(super::palette::DEBOUNCE + std::time::Duration::from_millis(30));
    wait_until(cx, "the Usage row", |cx| {
        shows_within(cx, window, "palette", "Usage")
    });
    let row = (0..60usize)
        .find(|i| label_of(cx, window, ("palette-row", *i)).as_deref() == Some("Usage"))
        .expect("a Usage row");
    click(cx, window, ("palette-row", row));
    assert_eq!(section(cx, &ws), Some(Section::Usage));
    assert!(!has(cx, window, "palette"));
}

/// Both providers live, one window close to its limit, and a Crew run.
fn full_tab(logs: &Logs) -> crate::test_support::Daemon {
    terminal_logs(logs);
    let now = super::common::now_ms();
    let http = FakeHttp::new(
        claude_usage((86., now + 3 * HOUR), (8., now + 3 * 24 * HOUR)),
        codex_usage((40., now + 2 * HOUR), (55., now + 4 * 24 * HOUR)),
    );
    let daemon = logs.start_live(
        Some(logs.crew_claude("claude-sonnet-5", 300_000, 30_000)),
        FakeLogin::new(Some(now + HOUR), true),
        http,
    );
    let w = super::thread_tests::world(logs.home.path(), &logs.tmp.path().join("repo"), &["Forge"]);
    w.post("@Forge go");
    run_done(&w);
    daemon
}

fn open_full(cx: &mut TestAppContext, logs: &Logs, width: f32) -> AnyWindowHandle {
    let (window, _ws) = open_sized_tall(cx, logs.home.path(), width, 2400.);
    cx.update(|cx| cx.set_reduce_motion(true));
    press(cx, window, "cmd-3");
    wait_until(cx, "the full tab", |cx| {
        label_of(cx, window, "usage-limit-source-codex")
            .is_some_and(|l| l.starts_with("Live from Codex"))
            && label_of(cx, window, "usage-limit-source-claude")
                .is_some_and(|l| l.starts_with("Live from Claude Code"))
            && super::test_ui::description_of(cx, window, "usage-card-per-run")
                .is_some_and(|d| d.ends_with("1 run"))
    });
    window
}

#[gpui_kit::test]
fn plan_limits_show_the_provider_marks(cx: &mut TestAppContext) {
    let logs = Logs::new();
    let _daemon = full_tab(&logs);
    let window = open_full(cx, &logs, 1440.);
    let marks = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let scoped = window.within("usage-limits");
            ["provider-claude", "provider-openai"].map(|id| {
                scoped
                    .try_find(id)
                    .and_then(|e| e.label().map(str::to_string))
            })
        })
        .unwrap();
    assert_eq!(
        marks,
        [Some("Claude mark".into()), Some("OpenAI mark".into())]
    );
    assert_eq!(
        label_of(cx, window, "usage-limit-plan-claude").as_deref(),
        Some("Team")
    );
}

/// Every card-like box on the tab; nothing drawn inside one may reach past it.
const BOXES: [&str; 11] = [
    "usage-card-total",
    "usage-card-crew",
    "usage-card-savings",
    "usage-card-limit",
    "usage-card-per-run",
    "usage-limits",
    "usage-chart",
    "usage-tools",
    "usage-by-type",
    "usage-totals",
    "usage-breakdown-box",
];

fn inside(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    let slack = gpui_kit::px(0.5);
    inner.left() >= outer.left() - slack
        && inner.right() <= outer.right() + slack
        && inner.top() >= outer.top() - slack
        && inner.bottom() <= outer.bottom() + slack
}

fn spills(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let all = window.elements();
        let boxes: Vec<_> = all
            .iter()
            .filter_map(|e| {
                let id = e.path().last()?.to_string();
                BOXES.contains(&id.as_str()).then(|| (id, e.bounds()))
            })
            .collect();
        assert_eq!(boxes.len(), BOXES.len(), "{boxes:?}");
        let mut out = Vec::new();
        for e in &all {
            let own = e.path().last().map(|id| id.to_string()).unwrap_or_default();
            // Text stays inside the column it sits in, not only inside its card.
            for column in &all {
                let outer = column.path();
                if outer.len() < e.path().len()
                    && e.path().starts_with(outer)
                    && outer
                        .iter()
                        .any(|id| BOXES.contains(&id.to_string().as_str()))
                    && !own.ends_with("-tick")
                {
                    let (b, inner) = (column.bounds(), e.bounds());
                    let slack = gpui_kit::px(0.5);
                    if inner.left() < b.left() - slack || inner.right() > b.right() + slack {
                        let name = outer.last().map(|id| id.to_string()).unwrap_or_default();
                        out.push(format!("{own} {inner:?} past its column {name} {b:?}"));
                    }
                }
            }
            if own.starts_with("usage-model-")
                && own.ends_with("-name")
                && e.bounds().size.width < gpui_kit::px(40.)
            {
                out.push(format!("{own} squeezed to {:?}", e.bounds().size.width));
            }
            for ancestor in &e.path()[..e.path().len().saturating_sub(1)] {
                let name = ancestor.to_string();
                if let Some((_, b)) = boxes.iter().find(|(id, _)| *id == name)
                    && !inside(*b, e.bounds())
                {
                    out.push(format!("{own} {:?} past {name} {b:?}", e.bounds()));
                }
            }
        }
        out
    })
    .unwrap()
}

const CARDS: [&str; 5] = [
    "usage-card-total",
    "usage-card-crew",
    "usage-card-savings",
    "usage-card-limit",
    "usage-card-per-run",
];

/// Five cards sit in one row or as 3 + 2, each row's cards the same width.
fn unbalanced_rows(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let mut rows: Vec<(f32, Vec<(String, f32)>)> = Vec::new();
    for id in CARDS {
        let b = super::test_ui::bounds_of(cx, window, id).expect(id);
        let top = b.top().as_f32();
        let width = b.size.width.as_f32();
        match rows.iter_mut().find(|(y, _)| (*y - top).abs() < 1.) {
            Some((_, row)) => row.push((id.to_string(), width)),
            None => rows.push((top, vec![(id.to_string(), width)])),
        }
    }
    let counts: Vec<usize> = rows.iter().map(|(_, r)| r.len()).collect();
    let mut out = Vec::new();
    if counts != [5] && counts != [3, 2] {
        out.push(format!("cards in rows of {counts:?}"));
    }
    for (_, row) in &rows {
        let (min, max) = row.iter().fold((f32::MAX, 0f32), |(lo, hi), (_, w)| {
            (lo.min(*w), hi.max(*w))
        });
        if max - min > 1. {
            out.push(format!("uneven widths in a row: {row:?}"));
        }
    }
    out
}

/// A breakdown row's second column is only cut off once its bar has no width left.
fn numbers_cut_before_bars(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let all = window.elements();
        let size = scale::text(12.);
        let mut out = Vec::new();
        for e in &all {
            let Some(id) = e.path().last().map(|id| id.to_string()) else {
                continue;
            };
            let (Some(row), Some(text)) = (id.strip_suffix("-meta"), e.label()) else {
                continue;
            };
            let Some(bar) = window.try_find(format!("{row}-bar")) else {
                continue;
            };
            let run = gpui_kit::TextRun {
                len: text.len(),
                font: window.text_style().font(),
                color: gpui_kit::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let natural = window
                .text_system()
                .layout_line(text, size, &[run], None)
                .width;
            let cut = e.bounds().size.width + gpui_kit::px(0.5) < natural;
            if cut && bar.bounds().size.width > gpui_kit::px(0.5) {
                out.push(format!(
                    "{id} cut to {:?} of {natural:?} while {row}-bar keeps {:?}",
                    e.bounds().size.width,
                    bar.bounds().size.width
                ));
            }
        }
        out
    })
    .unwrap()
}

/// A caption piece whose text is wider than its box must have wrapped.
fn unwrapped_overflow(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let size = scale::text(12.);
        let mut out = Vec::new();
        for e in window.elements() {
            let Some(id) = e.path().last().map(|id| id.to_string()) else {
                continue;
            };
            let piece = id.starts_with("usage-card-") && id.contains("-line-");
            let (true, Some(text)) = (piece, e.label()) else {
                continue;
            };
            let run = gpui_kit::TextRun {
                len: text.len(),
                font: window.text_style().font(),
                color: gpui_kit::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let natural = window
                .text_system()
                .layout_line(text, size, &[run], None)
                .width;
            let b = e.bounds();
            if natural > b.size.width + gpui_kit::px(0.5) && b.size.height < size * 1.8 {
                out.push(format!("{id} {text:?} runs past its box {b:?} on one line"));
            }
        }
        out
    })
    .unwrap()
}

/// No wrapped caption line starts with a separator.
fn lines_start_with_separators(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let mut out = Vec::new();
    for card in CARDS {
        let Some(first) = super::test_ui::bounds_of(cx, window, format!("{card}-line-0")) else {
            continue;
        };
        for i in 1.. {
            let id = format!("{card}-line-{i}");
            let Some(b) = super::test_ui::bounds_of(cx, window, id.clone()) else {
                break;
            };
            let text = label_of(cx, window, id.clone()).unwrap_or_default();
            if (b.left() - first.left()).abs() < gpui_kit::px(1.) && text.starts_with('·') {
                out.push(format!("{id} starts a line with {text:?}"));
            }
        }
    }
    out
}

fn nothing_spills_at(cx: &mut TestAppContext, width: f32) {
    let logs = Logs::new();
    let _daemon = full_tab(&logs);
    let window = open_full(cx, &logs, width);
    let mut found = Vec::new();
    for size in [13, 18] {
        cx.update(|cx| {
            scale::set_appearance(
                Appearance {
                    ui_size: size,
                    ..Appearance::default()
                },
                cx,
            )
        });
        cx.run_until_parked();
        found.extend(
            spills(cx, window)
                .into_iter()
                .chain(unbalanced_rows(cx, window))
                .chain(numbers_cut_before_bars(cx, window))
                .chain(lines_start_with_separators(cx, window))
                .chain(unwrapped_overflow(cx, window))
                .map(|s| format!("{width}px, text {size}: {s}")),
        );
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[gpui_kit::test]
fn nothing_spills_out_of_its_card_at_1440(cx: &mut TestAppContext) {
    nothing_spills_at(cx, 1440.);
}

#[gpui_kit::test]
fn nothing_spills_out_of_its_card_in_the_narrowest_window(cx: &mut TestAppContext) {
    nothing_spills_at(cx, crate::app::WINDOW_MIN_WIDTH);
}

#[gpui_kit::test]
fn nothing_spills_out_of_its_card_at_1200(cx: &mut TestAppContext) {
    nothing_spills_at(cx, 1200.);
}
