//! The Themes page, end to end on a temp home.

use std::path::Path;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use super::settings::themes::FileAsk;
use super::test_ui::{bounds_of, click, has, label_of, open_tall, press, type_text, wait_until};
use super::workspace::Workspace;
use crate::prefs::ThemeChoice;
use crate::test_support::{Daemon, short_home};
use crate::theme::model::{Theme, built_ins, parse_hex, to_hex};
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
        "dark", "light", "graphite", "paper", "dusk", "forest", "midnight", "ember", "ocean",
        "mono", "ink", "mist", "rose", "sage", "chalk", &mine.id,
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
    for id in ["light", "paper", "mist", "chalk"] {
        assert!(has(cx, window, format!("themes-pick-light-{id}")), "{id}");
        assert!(!has(cx, window, format!("themes-pick-dark-{id}")), "{id}");
    }
    for id in ["dark", "graphite", "dusk", "forest", "midnight", "ink"] {
        assert!(has(cx, window, format!("themes-pick-dark-{id}")), "{id}");
        assert!(!has(cx, window, format!("themes-pick-light-{id}")), "{id}");
    }
    click(cx, window, "themes-pick-light-paper");
    assert_eq!(theme::current_theme_id(), "paper");
    wait_choice(cx, home.path(), |c| c.light == "paper");
}

fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, field: &str, text: &str) {
    click(cx, window, field.to_string());
    press(cx, window, "cmd-a backspace");
    type_text(cx, window, text);
}

fn draft(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Option<Theme> {
    ws.read_with(cx, |ws, _| ws.theme_draft())
}

fn previewed(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Theme {
    ws.read_with(cx, |ws, cx| ws.previewed_theme(cx))
}

fn app_accent() -> String {
    to_hex(theme::color("accent-blue").to_rgb())
}

fn disabled(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .try_find(id.to_string())
            .and_then(|e| e.disabled())
            .unwrap_or(false)
    })
    .unwrap()
}

fn files(cx: &mut TestAppContext, ws: &Entity<Workspace>, open: &Path, save: &Path) {
    let (open, save) = (open.to_path_buf(), save.to_path_buf());
    ws.update(cx, |ws, _| {
        ws.set_theme_files(std::rc::Rc::new(move |ask, _| {
            gpui_kit::Task::ready(Some(match ask {
                FileAsk::Open => open.clone(),
                FileAsk::Save(_) => save.clone(),
            }))
        }));
    });
}

fn in_use(home: &Path, t: &Theme) {
    ThemeChoice {
        theme: t.id.clone(),
        ..ThemeChoice::default()
    }
    .save(home)
    .unwrap();
}

#[gpui_kit::test]
fn new_theme_copies_the_selected_one(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_themes(cx, home.path());
    click(cx, window, "themes-row-dusk");
    click(cx, window, "themes-new");
    let d = draft(cx, &ws).expect("editing");
    let dusk = built_ins().into_iter().find(|t| t.id == "dusk").unwrap();
    assert_eq!(d.name, "Dusk copy");
    assert_eq!(d.colors, dusk.colors);
    assert!(store::load_mine(home.path()).is_empty(), "not before Save");
    click(cx, window, "theme-save");
    wait_until(cx, "the copy saved", |_| {
        store::load_mine(home.path())
            .iter()
            .any(|t| t.name == "Dusk copy" && t.colors == dusk.colors)
    });
    assert!(draft(cx, &ws).is_none());
    assert!(has(cx, window, format!("themes-row-{}", d.id)));
}

#[gpui_kit::test]
fn editing_shows_in_the_preview_not_the_app(cx: &mut TestAppContext) {
    let home = short_home();
    let mine = my_theme(home.path(), "My Dusk", "dusk");
    in_use(home.path(), &mine);
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_themes(cx, home.path());
    assert_eq!(theme::current_theme_id(), mine.id);
    let before = app_accent();
    click(cx, window, format!("themes-edit-{}", mine.id));
    retype(cx, window, "theme-hex-accent", "#ff0000");
    let red = parse_hex("#ff0000").unwrap();
    wait_until(cx, "the draft", |cx| {
        draft(cx, &ws).is_some_and(|d| d.colors.accent == red)
    });
    assert_eq!(previewed(cx, &ws).colors.accent, red);
    assert_eq!(app_accent(), before, "the app waits for Save");
    click(cx, window, "theme-save");
    assert_eq!(app_accent(), "#ff0000");
    wait_until(cx, "the file", |_| {
        store::load_mine(home.path())
            .first()
            .is_some_and(|t| t.colors.accent == red)
    });
}

#[gpui_kit::test]
fn low_contrast_warns(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_themes(cx, home.path());
    click(cx, window, "themes-row-dusk");
    click(cx, window, "themes-new");
    assert!(!has(cx, window, "theme-contrast-warning"));
    retype(cx, window, "theme-hex-text", "#2a2a2a");
    wait_until(cx, "the warning", |cx| {
        has(cx, window, "theme-contrast-warning")
    });
    assert!(
        label_of(cx, window, "theme-contrast-warning")
            .unwrap()
            .contains("Text is hard to read on Background")
    );
    click(cx, window, "theme-save");
    wait_until(cx, "saved anyway", |_| {
        store::load_mine(home.path()).len() == 1
    });
}

#[gpui_kit::test]
fn cancel_keeps_the_saved_theme(cx: &mut TestAppContext) {
    let home = short_home();
    let mine = my_theme(home.path(), "My Dusk", "dusk");
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_themes(cx, home.path());
    click(cx, window, format!("themes-edit-{}", mine.id));
    retype(cx, window, "theme-hex-accent", "#ff0000");
    retype(cx, window, "theme-name", "Renamed");
    click(cx, window, "theme-cancel");
    assert!(draft(cx, &ws).is_none());
    assert_eq!(store::load_mine(home.path()), vec![mine.clone()]);
    assert_eq!(previewed(cx, &ws), mine);
    assert_eq!(
        label_of(cx, window, format!("themes-row-{}", mine.id)).as_deref(),
        Some("My Dusk")
    );
}

#[gpui_kit::test]
fn delete_falls_back_to_dark(cx: &mut TestAppContext) {
    let home = short_home();
    let mine = my_theme(home.path(), "My Dusk", "dusk");
    in_use(home.path(), &mine);
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, ws) = open_themes(cx, home.path());
    click(cx, window, format!("themes-edit-{}", mine.id));
    click(cx, window, "theme-menu");
    click(cx, window, "theme-delete");
    assert!(draft(cx, &ws).is_none());
    assert_eq!(theme::current_theme_id(), "dark");
    assert!(!has(cx, window, format!("themes-row-{}", mine.id)));
    wait_until(cx, "the file gone", |_| {
        store::load_mine(home.path()).is_empty()
    });
    wait_choice(cx, home.path(), |c| c.theme == "dark");
}

#[gpui_kit::test]
fn export_then_import_makes_a_copy(cx: &mut TestAppContext) {
    let home = short_home();
    let mine = my_theme(home.path(), "My Dusk", "dusk");
    let _daemon = Daemon::start(home.path().to_path_buf());
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("My Dusk.crewtheme");
    let (window, ws) = open_themes(cx, home.path());
    files(cx, &ws, &file, &file);
    click(cx, window, format!("themes-edit-{}", mine.id));
    click(cx, window, "theme-menu");
    click(cx, window, "theme-export");
    wait_until(cx, "the export", |_| file.exists());
    click(cx, window, "theme-cancel");
    click(cx, window, "themes-import");
    wait_until(cx, "the sheet", |cx| has(cx, window, "import-sheet"));
    assert!(
        label_of(cx, window, "import-sheet")
            .unwrap()
            .contains("My Dusk 2")
    );
    click(cx, window, "import-add");
    wait_until(cx, "the copy", |_| {
        store::load_mine(home.path())
            .iter()
            .any(|t| t.name == "My Dusk 2" && t.colors == mine.colors && t.id != mine.id)
    });
    assert!(!has(cx, window, "import-sheet"));
}

#[gpui_kit::test]
fn import_of_a_bad_file_says_why(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("odd.crewtheme");
    std::fs::write(&file, r#"{"version":9,"name":"Odd","colors":{}}"#).unwrap();
    let (window, ws) = open_themes(cx, home.path());
    files(cx, &ws, &file, &file);
    click(cx, window, "themes-import");
    wait_until(cx, "the sheet", |cx| has(cx, window, "import-error"));
    assert!(
        label_of(cx, window, "import-error")
            .unwrap()
            .contains("version 9")
    );
    assert!(!has(cx, window, "import-add"));
}

#[gpui_kit::test]
fn renaming_to_a_taken_name_is_refused(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_themes(cx, home.path());
    click(cx, window, "themes-row-dusk");
    click(cx, window, "themes-new");
    assert!(!disabled(cx, window, "theme-save"));
    retype(cx, window, "theme-name", "paper");
    wait_until(cx, "the refusal", |cx| has(cx, window, "theme-name-error"));
    assert_eq!(
        label_of(cx, window, "theme-name-error").as_deref(),
        Some("A theme is already called Paper")
    );
    assert!(disabled(cx, window, "theme-save"));
}

fn save_picks(home: &Path, light: &str, dark: &str) {
    ThemeChoice {
        match_system: true,
        light: light.into(),
        dark: dark.into(),
        ..ThemeChoice::default()
    }
    .save(home)
    .unwrap();
}

#[gpui_kit::test]
fn the_pickers_mark_what_crew_falls_back_to(cx: &mut TestAppContext) {
    let home = short_home();
    save_picks(home.path(), "paper", "deleted");
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_themes(cx, home.path());
    assert_eq!(
        label_of(cx, window, "themes-pick-dark-dark").as_deref(),
        Some("Dark (selected)")
    );
    assert_eq!(
        label_of(cx, window, "themes-pick-light-paper").as_deref(),
        Some("Paper (selected)")
    );
}

#[gpui_kit::test]
fn an_edit_that_flips_a_pick_says_so(cx: &mut TestAppContext) {
    let home = short_home();
    let mine = my_theme(home.path(), "My Dusk", "dusk");
    save_picks(home.path(), "light", &mine.id);
    let _daemon = Daemon::start(home.path().to_path_buf());
    let (window, _ws) = open_themes(cx, home.path());
    assert_eq!(
        label_of(cx, window, format!("themes-pick-dark-{}", mine.id)).as_deref(),
        Some("My Dusk (selected)")
    );
    click(cx, window, format!("themes-edit-{}", mine.id));
    assert!(!has(cx, window, "theme-kind-note"));
    retype(cx, window, "theme-hex-background", "#ffffff");
    wait_until(cx, "the note", |cx| has(cx, window, "theme-kind-note"));
    assert_eq!(
        label_of(cx, window, "theme-kind-note").as_deref(),
        Some("This theme is now light, so it can't be your dark-mode theme")
    );
    click(cx, window, "theme-save");
    assert_eq!(
        label_of(cx, window, "themes-pick-dark-dark").as_deref(),
        Some("Dark (selected)")
    );
}

#[gpui_kit::test]
fn drops_wait_while_editing(cx: &mut TestAppContext) {
    let home = short_home();
    let _daemon = Daemon::start(home.path().to_path_buf());
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("odd.crewtheme");
    std::fs::write(&file, r#"{"version":9}"#).unwrap();
    let (window, ws) = open_themes(cx, home.path());
    click(cx, window, "themes-row-dusk");
    click(cx, window, "themes-new");
    ws.update(cx, |ws, cx| ws.theme_file_dropped(&file, cx));
    assert!(draft(cx, &ws).is_some(), "the edits stay");
    assert!(!has(cx, window, "import-sheet"));
    click(cx, window, "theme-cancel");
    ws.update(cx, |ws, cx| ws.theme_file_dropped(&file, cx));
    assert!(has(cx, window, "import-error"));
}

#[gpui_kit::test]
fn writes_for_a_theme_land_in_order(cx: &mut TestAppContext) {
    let home = short_home();
    let mine = my_theme(home.path(), "My Dusk", "dusk");
    let _daemon = Daemon::start(home.path().to_path_buf());
    open_themes(cx, home.path());
    let file = home.path().join(format!("themes/{}.crewtheme", mine.id));
    for _ in 0..20 {
        cx.update(|cx| {
            theme::save_theme(mine.clone(), cx);
            theme::delete_theme(&mine.id, cx);
        });
        cx.run_until_parked();
        assert!(!file.exists(), "a save landed after its delete");
    }
}
