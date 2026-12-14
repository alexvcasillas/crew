// Until the Themes page uses every part of them.
#[allow(dead_code)]
pub mod derive;
#[allow(dead_code)]
pub mod model;
pub mod scale;
#[allow(dead_code)]
pub mod store;

use std::cell::RefCell;
use std::path::Path;

use gpui_kit::{App, Global, Hsla, Rgba, WindowAppearance};

use crate::prefs::ThemeChoice;

use derive::{Palette, derive};
use model::{Kind, Theme, built_ins};

struct Current {
    #[allow(dead_code)] // Read by the Themes page.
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

#[allow(dead_code)] // Read by the Themes page.
pub fn current_theme_id() -> String {
    CURRENT.with(|c| c.borrow().id.clone())
}

pub fn current_kind() -> Kind {
    CURRENT.with(|c| c.borrow().kind)
}

struct Themes {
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
