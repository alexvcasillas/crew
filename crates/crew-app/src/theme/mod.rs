// Until the Themes page uses every part of them.
#[allow(dead_code)]
pub mod derive;
#[allow(dead_code)]
pub mod model;
pub mod scale;

use std::sync::OnceLock;

use gpui_kit::Hsla;

use derive::{Palette, derive};
use model::built_ins;

/// Panics if `name` isn't a color token.
pub fn color(name: &str) -> Hsla {
    match palette().get(name) {
        Some(&c) => c.into(),
        None => panic!("unknown color token `{name}`"),
    }
}

fn palette() -> &'static Palette {
    static PALETTE: OnceLock<Palette> = OnceLock::new();
    PALETTE.get_or_init(|| derive(&built_ins()[0]))
}

fn hex(name: &str) -> String {
    let c = palette()[name];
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
        "mode": "dark",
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
    use super::{KIT_COLORS, color, hex, palette, theme_config};
    use gpui_kit::component::ThemeConfig;

    #[test]
    fn theme_every_token_resolves() {
        let names = super::derive::token_names();
        assert!(!names.is_empty());
        for name in names {
            color(name);
        }
        for (_, token) in KIT_COLORS {
            assert!(palette().contains_key(*token), "{token}");
        }
    }

    #[test]
    fn hex_keeps_alpha() {
        assert_eq!(hex("bg-100"), "#0a0a0aff");
        assert_eq!(hex("overlay"), "#000000b3");
    }

    #[test]
    fn theme_config_parses_as_dark() {
        let config: ThemeConfig =
            serde_json::from_value(theme_config("Geist", "Geist Mono", 13., 13.)).unwrap();
        assert!(config.mode.is_dark());
    }
}
