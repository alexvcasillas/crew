pub mod derive;
pub mod model;
pub mod scale;
pub mod store;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::{App, Global, Hsla, Rgba, Task, WindowAppearance};

use crate::prefs::ThemeChoice;

use derive::{Palette, derive};
use model::{Kind, Theme, built_ins};

struct Current {
    id: String,
    kind: Kind,
    palette: Palette,
}

impl Current {
    fn of(theme: &Theme) -> Self {
        Self {
            id: theme.id.clone(),
            kind: theme.kind(),
            palette: derive(theme),
        }
    }
}

// Per thread like the scale: GPUI draws on one thread, and each test gets its own.
thread_local! {
    static CURRENT: RefCell<Current> = RefCell::new(Current::of(&built_ins()[0]));
}

/// Panics if `name` isn't a color token.
pub fn color(name: &str) -> Hsla {
    rgba(name).into()
}

fn rgba(name: &str) -> Rgba {
    CURRENT.with(|c| match c.borrow().palette.get(name) {
        Some(&c) => c,
        None => panic!("unknown color token `{name}`"),
    })
}

/// Swaps the palette `color()` reads, without touching the windows.
pub fn use_theme(theme: &Theme) {
    CURRENT.with(|c| *c.borrow_mut() = Current::of(theme));
}

pub fn apply_theme(theme: &Theme, cx: &mut App) {
    use_theme(theme);
    scale::apply_kit_theme(cx);
    let follow_system = cx
        .try_global::<Themes>()
        .is_some_and(|t| t.choice.match_system);
    // Forcing an appearance stops macOS telling the windows when it switches.
    cx.set_window_appearance(if follow_system {
        None
    } else {
        Some(match theme.kind() {
            Kind::Dark => WindowAppearance::Dark,
            Kind::Light => WindowAppearance::Light,
        })
    });
    cx.refresh_windows();
}

pub fn current_theme_id() -> String {
    CURRENT.with(|c| c.borrow().id.clone())
}

pub fn current_kind() -> Kind {
    CURRENT.with(|c| c.borrow().kind)
}

struct Themes {
    home: PathBuf,
    /// Numbers the saves, so an older one never lands over a newer.
    seq: Arc<AtomicU64>,
    /// The last theme file write; each one waits for the one before.
    writing: Option<Task<()>>,
    choice: ThemeChoice,
    mine: Vec<Theme>,
    system_dark: bool,
}

impl Global for Themes {}

pub fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Call after `scale::load`.
pub fn init(crew_home: &Path, cx: &mut App) {
    cx.set_global(Themes {
        home: crew_home.to_path_buf(),
        seq: Arc::default(),
        writing: None,
        choice: ThemeChoice::load(crew_home),
        mine: store::load_mine(crew_home),
        system_dark: is_dark(cx.window_appearance()),
    });
    choose_theme(cx);
}

/// Built-ins first, then yours.
pub fn all_themes(cx: &App) -> Vec<Theme> {
    let mut all = built_ins();
    if let Some(t) = cx.try_global::<Themes>() {
        all.extend(t.mine.iter().cloned());
    }
    all
}

/// Applies the theme the saved choice and macOS's mode ask for.
pub fn choose_theme(cx: &mut App) {
    let Some(t) = cx.try_global::<Themes>() else {
        return;
    };
    let theme = store::active(&t.choice, t.system_dark, &all_themes(cx));
    apply_theme(&theme, cx);
}

pub fn find_theme(id: &str, cx: &App) -> Option<Theme> {
    all_themes(cx).into_iter().find(|t| t.id == id)
}

pub fn choice(cx: &App) -> ThemeChoice {
    cx.try_global::<Themes>()
        .map(|t| t.choice.clone())
        .unwrap_or_default()
}

/// Saves `choice` and applies what it asks for.
pub fn set_choice(choice: ThemeChoice, cx: &mut App) {
    if cx.try_global::<Themes>().is_none() {
        return;
    }
    if choice.match_system {
        cx.set_window_appearance(None);
    }
    let system_dark = is_dark(cx.window_appearance());
    let t = cx.global_mut::<Themes>();
    t.choice = choice.clone();
    t.system_dark = system_dark;
    let (home, seq) = (t.home.clone(), t.seq.clone());
    let mine = seq.fetch_add(1, Ordering::SeqCst) + 1;
    cx.background_executor()
        .spawn(async move {
            if seq.load(Ordering::SeqCst) == mine
                && let Err(e) = choice.save(&home)
            {
                eprintln!("crew: theme choice not saved: {e}");
            }
        })
        .detach();
    choose_theme(cx);
}

/// With Match the system on, the theme becomes the pick for its kind.
pub fn click_theme(id: &str, cx: &mut App) {
    let Some(theme) = find_theme(id, cx) else {
        return;
    };
    let mut c = choice(cx);
    if c.match_system {
        match theme.kind() {
            Kind::Dark => c.dark = theme.id,
            Kind::Light => c.light = theme.id,
        }
    } else {
        c.theme = theme.id;
    }
    set_choice(c, cx);
}

/// Turning it off keeps whichever theme is showing.
pub fn set_match_system(on: bool, cx: &mut App) {
    let mut c = choice(cx);
    if !on {
        c.theme = current_theme_id();
    }
    c.match_system = on;
    set_choice(c, cx);
}

/// Keeps it in My themes and writes its file; applies it if it's in use.
pub fn save_theme(theme: Theme, cx: &mut App) {
    let Some(t) = cx.try_global::<Themes>() else {
        return;
    };
    let home = t.home.clone();
    let mut mine = t.mine.clone();
    match mine.iter_mut().find(|m| m.id == theme.id) {
        Some(slot) => *slot = theme.clone(),
        None => mine.push(theme.clone()),
    }
    mine.sort_by_key(|m| m.name.to_lowercase());
    cx.global_mut::<Themes>().mine = mine;
    let in_use = current_theme_id() == theme.id;
    write_in_order(cx, move || {
        if let Err(e) = store::save_mine(&home, &theme) {
            eprintln!("crew: theme not saved: {e}");
        }
    });
    if in_use {
        choose_theme(cx);
    }
}

fn write_in_order(cx: &mut App, write: impl FnOnce() + Send + 'static) {
    let before = cx.global_mut::<Themes>().writing.take();
    let task = cx.background_executor().spawn(async move {
        if let Some(before) = before {
            before.await;
        }
        write();
    });
    cx.global_mut::<Themes>().writing = Some(task);
}

/// A choice that named it falls back to Dark, or Light for the light pick.
pub fn delete_theme(id: &str, cx: &mut App) {
    if cx.try_global::<Themes>().is_none() {
        return;
    }
    let t = cx.global_mut::<Themes>();
    t.mine.retain(|m| m.id != id);
    let home = t.home.clone();
    let gone = id.to_string();
    write_in_order(cx, move || {
        if let Err(e) = store::delete_mine(&home, &gone) {
            eprintln!("crew: theme not deleted: {e}");
        }
    });
    let mut c = choice(cx);
    let before = c.clone();
    for (slot, fallback) in [
        (&mut c.theme, "dark"),
        (&mut c.light, "light"),
        (&mut c.dark, "dark"),
    ] {
        if slot == id {
            *slot = fallback.into();
        }
    }
    if c != before {
        set_choice(c, cx);
    } else {
        choose_theme(cx);
    }
}

/// Runs `f` with `color()` reading `theme`, for drawing a preview.
pub fn with_theme<R>(theme: &Theme, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Current>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                CURRENT.with(|c| *c.borrow_mut() = previous);
            }
        }
    }
    let previous = CURRENT.with(|c| c.replace(Current::of(theme)));
    let _restore = Restore(Some(previous));
    f()
}

pub fn system_appearance_changed(dark: bool, cx: &mut App) {
    if cx
        .try_global::<Themes>()
        .is_none_or(|t| t.system_dark == dark)
    {
        return;
    }
    let t = cx.global_mut::<Themes>();
    t.system_dark = dark;
    if t.choice.match_system {
        choose_theme(cx);
    }
}

fn hex(name: &str) -> String {
    let c = rgba(name);
    let byte = |v: f32| (v * 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        byte(c.r),
        byte(c.g),
        byte(c.b),
        byte(c.a)
    )
}

pub const KIT_COLORS: &[(&str, &str)] = &[
    ("background", "bg-100"),
    ("foreground", "text-primary"),
    ("border", "border-200"),
    ("input.border", "border-200"),
    ("ring", "accent-blue"),
    ("caret", "text-primary"),
    ("selection.background", "selection"),
    ("muted.background", "surface-300"),
    ("muted.foreground", "text-secondary"),
    ("accent.background", "surface-300"),
    ("accent.foreground", "text-primary"),
    ("popover.background", "surface-raised"),
    ("popover.foreground", "text-primary"),
    ("primary.background", "primary"),
    ("primary.hover.background", "primary-hover"),
    ("primary.active.background", "primary-hover"),
    ("primary.foreground", "on-primary"),
    ("secondary.background", "bg-100"),
    ("secondary.hover.background", "surface-100"),
    ("secondary.active.background", "surface-200"),
    ("secondary.foreground", "text-primary"),
    ("link.foreground", "accent-blue"),
    ("link.hover.foreground", "accent-blue"),
    ("link.active.foreground", "accent-blue"),
    ("list.background", "bg-100"),
    ("list.hover.background", "surface-100"),
    ("list.active.background", "surface-200"),
    ("list.active.border", "surface-200"),
    ("danger.background", "danger"),
    ("danger.foreground", "danger"),
    ("warning.background", "warning"),
    ("warning.foreground", "warning"),
    ("success.background", "success"),
    ("success.foreground", "success"),
    ("info.background", "accent-blue"),
    ("info.foreground", "accent-blue"),
    ("title_bar.background", "bg-100"),
    ("title_bar.border", "border-100"),
    ("status_bar.background", "bg-100"),
    ("status_bar.border", "border-100"),
    ("sidebar.background", "bg-100"),
    ("sidebar.border", "border-100"),
    ("tab_bar.background", "bg-100"),
    ("tab.background", "bg-100"),
    ("tab.active.background", "bg-100"),
    ("tab.active.foreground", "text-primary"),
    ("tab.foreground", "text-secondary"),
    ("overlay", "overlay"),
    ("window.border", "border-100"),
    ("scrollbar.thumb.background", "border-200"),
    ("scrollbar.thumb.hover.background", "text-disabled"),
];

pub fn theme_config(
    ui_font: &str,
    mono_font: &str,
    font_size: f32,
    mono_font_size: f32,
) -> serde_json::Value {
    let colors: serde_json::Map<String, serde_json::Value> = KIT_COLORS
        .iter()
        .map(|&(key, token)| (key.to_string(), hex(token).into()))
        .collect();
    serde_json::json!({
        "name": "Crew",
        "mode": match current_kind() {
            Kind::Dark => "dark",
            Kind::Light => "light",
        },
        "font.family": ui_font,
        "font.size": font_size,
        "mono_font.family": mono_font,
        "mono_font.size": mono_font_size,
        "radius": 6,
        "radius.lg": 8,
        "shadow": false,
        "colors": colors,
    })
}

#[cfg(test)]
mod tests {
    use super::{KIT_COLORS, color, hex, rgba, theme_config};
    use gpui_kit::component::ThemeConfig;

    #[test]
    fn theme_every_token_resolves() {
        let names = super::derive::token_names();
        assert!(!names.is_empty());
        for name in names {
            color(name);
        }
        for (_, token) in KIT_COLORS {
            rgba(token);
        }
    }

    #[test]
    fn hex_keeps_alpha() {
        assert_eq!(hex("bg-100"), "#0a0a0aff");
        assert_eq!(hex("overlay"), "#000000b3");
    }

    #[test]
    fn kit_mode_follows_the_kind() {
        let parsed = || -> ThemeConfig {
            serde_json::from_value(theme_config("Geist", "Geist Mono", 13., 13.)).unwrap()
        };
        let themes = crate::theme::model::built_ins();
        super::use_theme(&themes[3]);
        assert!(!parsed().mode.is_dark());
        super::use_theme(&themes[0]);
        assert!(parsed().mode.is_dark());
    }

    #[test]
    fn no_colour_is_hard_coded() {
        let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
        let mut found = Vec::new();
        let mut dirs = vec![ui];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if !name.ends_with(".rs") || name.ends_with("_tests.rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                for (n, line) in source.lines().enumerate() {
                    for call in ["rgb(", "rgba(", "hsla("] {
                        let hit = line.match_indices(call).any(|(i, _)| {
                            !line[..i]
                                .chars()
                                .last()
                                .is_some_and(|c| c.is_alphanumeric() || c == '_')
                        });
                        if hit {
                            found.push(format!("{}:{}", path.display(), n + 1));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "hard-coded colours: {found:#?}");
    }

    #[test]
    fn theme_config_parses_as_dark() {
        let config: ThemeConfig =
            serde_json::from_value(theme_config("Geist", "Geist Mono", 13., 13.)).unwrap();
        assert!(config.mode.is_dark());
    }
}
