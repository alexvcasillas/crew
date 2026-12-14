//! The Themes page, end to end on a temp home.

use std::path::Path;

use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

use super::test_ui::{bounds_of, click, has, label_of, open_tall, press, wait_until};
use super::workspace::Workspace;
use crate::prefs::ThemeChoice;
use crate::test_support::{Daemon, short_home};
use crate::theme::model::{Theme, built_ins};
use crate::theme::{self, store};

pub(super) fn my_theme(home: &Path, name: &str, like: &str) -> Theme {
    let mut t = built_ins().into_iter().find(|t| t.id == like).unwrap();
    t.id = format!("mine-{}", name.to_lowercase().replace(' ', "-"));
    t.name = name.into();
    t.built_in = false;
    store::save_mine(home, &t).unwrap();
    t
}

pub(super) fn open_themes(
    cx: &mut TestAppContext,
    home: &Path,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let (window, ws) = open_tall(cx, home);
    press(cx, window, "cmd-,");
    click(cx, window, "settings-nav-themes");
    wait_until(cx, "the themes page", |cx| {
        has(cx, window, "themes-preview")
    });
    (window, ws)
}

pub(super) fn wait_choice(
    cx: &mut TestAppContext,
    home: &Path,
    done: impl Fn(&ThemeChoice) -> bool,
) {
    wait_until(cx, "the theme choice saved", |_| {
        done(&ThemeChoice::load(home))
    });
}

#[gpui_kit::test]
fn the_page_lists_built_ins_then_mine(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let mine = my_theme(home.path(), "My Dusk", "dusk");
    let (window, _ws) = open_themes(cx, home.path());
    let ids = [
        "dark", "light", "graphite", "paper", "dusk", "forest", &mine.id,
    ];
    let tops: Vec<f32> = ids
        .iter()
        .map(|id| {
            let b = bounds_of(cx, window, format!("themes-row-{id}"))
                .unwrap_or_else(|| panic!("no row for {id}"));
            f32::from(b.origin.y)
        })
        .collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "in order: {tops:?}");
    assert_eq!(
        label_of(cx, window, format!("themes-row-{}", mine.id)).as_deref(),
        Some("My Dusk")
    );
}

#[gpui_kit::test]
fn clicking_a_theme_applies_it(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_themes(cx, home.path());
    click(cx, window, "themes-row-paper");
    assert_eq!(theme::current_theme_id(), "paper");
    wait_choice(cx, home.path(), |c| c.theme == "paper");
    assert!(
        label_of(cx, window, "themes-preview")
            .unwrap()
            .contains("Paper")
    );
}

#[gpui_kit::test]
fn with_match_on_a_click_sets_its_kind(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_themes(cx, home.path());
    click(cx, window, "themes-match-system");
    // The test platform is in light mode.
    assert_eq!(theme::current_theme_id(), "light");
    click(cx, window, "themes-row-graphite");
    wait_choice(cx, home.path(), |c| c.match_system && c.dark == "graphite");
    assert_eq!(theme::current_theme_id(), "light");
    assert!(
        label_of(cx, window, "themes-preview")
            .unwrap()
            .contains("Graphite")
    );
    click(cx, window, "themes-match-system");
    wait_choice(cx, home.path(), |c| !c.match_system && c.theme == "light");
}

#[gpui_kit::test]
fn the_pickers_list_by_kind(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_themes(cx, home.path());
    assert!(!has(cx, window, "themes-pick-light"));
    click(cx, window, "themes-match-system");
    for id in ["light", "paper"] {
        assert!(has(cx, window, format!("themes-pick-light-{id}")), "{id}");
        assert!(!has(cx, window, format!("themes-pick-dark-{id}")), "{id}");
    }
    for id in ["dark", "graphite", "dusk", "forest"] {
        assert!(has(cx, window, format!("themes-pick-dark-{id}")), "{id}");
        assert!(!has(cx, window, format!("themes-pick-light-{id}")), "{id}");
    }
    click(cx, window, "themes-pick-light-paper");
    assert_eq!(theme::current_theme_id(), "paper");
    wait_choice(cx, home.path(), |c| c.light == "paper");
}
