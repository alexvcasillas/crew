use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use gpui_kit::Rgba;

use super::model::{Base, Kind, Theme, mix, parse_hex, turn, with_alpha};

pub type Palette = HashMap<String, Rgba>;

const TOKENS_JSON: &str = include_str!("../../assets/tokens.json");

struct Tokens {
    names: Vec<String>,
    dark: BTreeMap<String, Rgba>,
    light: BTreeMap<String, Rgba>,
}

fn tokens() -> &'static Tokens {
    static TOKENS: OnceLock<Tokens> = OnceLock::new();
    TOKENS.get_or_init(|| {
        let json: serde_json::Value =
            serde_json::from_str(TOKENS_JSON).expect("tokens.json is valid JSON");
        let list = json["color"]["tokens"]
            .as_array()
            .expect("color.tokens is an array");
        let names: Vec<String> = list
            .iter()
            .map(|t| t["name"].as_str().expect("token name").to_string())
            .collect();
        let mode = |mode: &str| {
            let raw: HashMap<&str, &str> = list
                .iter()
                .map(|t| {
                    let value = t["value"][mode].as_str().expect("token value");
                    (t["name"].as_str().expect("token name"), value)
                })
                .collect();
            raw.keys()
                .map(|&name| (name.to_owned(), resolve(&raw, name)))
                .collect()
        };
        Tokens {
            dark: mode("dark"),
            light: mode("light"),
            names,
        }
    })
}

fn resolve(raw: &HashMap<&str, &str>, name: &str) -> Rgba {
    let mut value = raw[name];
    // The bound guards against alias cycles.
    for _ in 0..raw.len() {
        match value.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
            Some(target) => value = raw[target],
            None => return parse_hex(value).unwrap_or_else(|| panic!("bad color `{value}`")),
        }
    }
    panic!("alias cycle at color token `{name}`")
}

pub fn token_names() -> &'static [String] {
    &tokens().names
}

pub fn is_token(name: &str) -> bool {
    tokens().names.iter().any(|n| n == name)
}

/// `tokens.json`'s values for one mode, aliases resolved.
pub(crate) fn todays(light: bool) -> &'static BTreeMap<String, Rgba> {
    if light {
        &tokens().light
    } else {
        &tokens().dark
    }
}

pub fn derive(theme: &Theme) -> Palette {
    let rules = Rules {
        theme,
        dark: theme.kind() == Kind::Dark,
    };
    token_names()
        .iter()
        .map(|name| (name.clone(), rules.get(name)))
        .collect()
}

/// The base colours a token is worked out from.
pub fn sources(token: &str) -> &'static [Base] {
    use Base::*;
    match token {
        "bg-100" | "on-primary" | "overlay" | "scrim" => &[Background],
        "surface-100" | "surface-200" | "surface-raised" | "indent-guide" => &[Background, Surface],
        "surface-300" | "border-100" => &[Surface],
        "border-200" | "text-gutter" | "indent-guide-active" | "slash" | "card-selected-border" => {
            &[Surface, Text]
        }
        "text-primary" | "primary" | "syntax-key" => &[Text],
        "primary-hover" | "text-secondary" | "text-tertiary" | "text-disabled"
        | "syntax-comment" | "syntax-punctuation" | "title-band" => &[Text, Background],
        "accent-blue"
        | "accent-purple"
        | "selection"
        | "search-match"
        | "search-match-active"
        | "syntax-number" => &[Accent],
        "info-subtle" | "info-border" => &[Accent, Background],
        "success" | "syntax-string" => &[Success],
        "success-subtle" | "success-border" => &[Success, Background],
        "warning" | "syntax-variable" | "diag-warning-line" => &[Warning],
        "warning-subtle" | "warning-border" => &[Warning, Background],
        "danger" | "diag-error-line" => &[Danger],
        "danger-subtle" | "danger-border" | "danger-card-border" => &[Danger, Background],
        _ => &[],
    }
}

struct Rules<'a> {
    theme: &'a Theme,
    dark: bool,
}

impl Rules<'_> {
    fn get(&self, name: &str) -> Rgba {
        match self.theme.pins.get(name) {
            Some(&pinned) => pinned,
            None => self.rule(name),
        }
    }

    fn rule(&self, name: &str) -> Rgba {
        let c = &self.theme.colors;
        let (bg, surface, text, accent) = (c.background, c.surface, c.text, c.accent);
        let black = Rgba {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        let by_kind = |dark: f32, light: f32| if self.dark { dark } else { light };
        let subtle = |c: Rgba| mix(bg, c, 0.12);
        let border = |c: Rgba| mix(bg, c, 0.3);
        match name {
            "bg-100" | "on-primary" => bg,
            "surface-100" => mix(bg, surface, 0.35),
            "surface-200" => mix(bg, surface, 0.5),
            "surface-300" | "border-100" => surface,
            "surface-raised" if self.dark => mix(bg, surface, 0.25),
            "surface-raised" => bg,
            "overlay" => with_alpha(mix(bg, black, 0.8), by_kind(0.7, 0.35)),
            "scrim" => with_alpha(mix(bg, black, 0.9), by_kind(0.8, 0.2)),
            "border-200" => mix(surface, text, 0.09),
            "text-primary" | "primary" => text,
            "text-secondary" => mix(text, bg, 0.3),
            "text-tertiary" => mix(text, bg, 0.38),
            "text-disabled" => mix(text, bg, 0.58),
            "text-gutter" => mix(surface, text, 0.5),
            "primary-hover" => mix(text, bg, 0.1),
            "title-band" => mix(text, bg, 0.1),
            "indent-guide" => mix(surface, bg, 0.15),
            "indent-guide-active" | "slash" | "card-selected-border" => mix(surface, text, 0.16),
            "accent-blue" => accent,
            "accent-purple" => turn(accent, 55.),
            "selection" | "search-match-active" => with_alpha(accent, 0.28),
            "search-match" => with_alpha(accent, 0.14),
            "info-subtle" => subtle(accent),
            "info-border" => border(accent),
            "success" => c.success,
            "success-subtle" => subtle(c.success),
            "success-border" => border(c.success),
            "warning" => c.warning,
            "warning-subtle" => subtle(c.warning),
            "warning-border" => border(c.warning),
            "danger" => c.danger,
            "danger-subtle" => subtle(c.danger),
            "danger-border" => border(c.danger),
            "danger-card-border" => mix(bg, c.danger, 0.2),
            "diag-error-line" => with_alpha(c.danger, 0.08),
            "diag-warning-line" => with_alpha(c.warning, 0.05),
            "syntax-key" => self.get("text-primary"),
            "syntax-string" => self.get("success"),
            "syntax-number" => self.get("accent-purple"),
            "syntax-variable" => self.get("warning"),
            "syntax-comment" => self.get("text-tertiary"),
            "syntax-punctuation" => self.get("text-secondary"),
            "brand-claude" | "brand-grok" | "brand-gemini" | "brand-cyan" => {
                todays(!self.dark)[name]
            }
            _ => panic!("no rule for color token `{name}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{derive, sources};
    use crate::theme::model::{Base, Theme, built_ins, parse_hex};

    const TOKENS_JSON: &str = include_str!("../../assets/tokens.json");

    fn todays(mode: &str) -> Vec<(String, String)> {
        let tokens: serde_json::Value = serde_json::from_str(TOKENS_JSON).unwrap();
        let raw: Vec<(String, String)> = tokens["color"]["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["name"].as_str().unwrap().to_string(),
                    t["value"][mode].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let lookup = |name: &str| raw.iter().find(|(n, _)| n == name).unwrap().1.clone();
        raw.iter()
            .map(|(n, v)| {
                let mut v = v.clone();
                while let Some(target) = v.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
                    v = lookup(target);
                }
                (n.clone(), v)
            })
            .collect()
    }

    fn theme(id: &str) -> Theme {
        built_ins().into_iter().find(|t| t.id == id).unwrap()
    }

    fn oklab_distance(a: gpui_kit::Rgba, b: gpui_kit::Rgba) -> f32 {
        let (a, b) = (crate::theme::model::oklab(a), crate::theme::model::oklab(b));
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    #[test]
    fn dark_and_light_are_todays_tokens() {
        for (id, mode) in [("dark", "dark"), ("light", "light")] {
            let palette = derive(&theme(id));
            for (name, value) in todays(mode) {
                assert_eq!(palette[&name], parse_hex(&value).unwrap(), "{id} {name}");
            }
        }
    }

    #[test]
    fn every_built_in_has_every_token() {
        let names: BTreeSet<String> = todays("dark").into_iter().map(|(n, _)| n).collect();
        for t in built_ins() {
            let got: BTreeSet<String> = derive(&t).into_keys().collect();
            assert_eq!(got, names, "{}", t.id);
        }
    }

    #[test]
    fn editing_a_base_keeps_unrelated_pins() {
        let dark = derive(&theme("dark"));
        let mut copy = theme("dark");
        copy.set_base(Base::Accent, parse_hex("#ff0000").unwrap());
        let edited = derive(&copy);
        assert_eq!(edited["bg-100"], dark["bg-100"]);
        assert_eq!(edited["text-primary"], dark["text-primary"]);
        assert_eq!(edited["accent-blue"], parse_hex("#ff0000").unwrap());
        assert_ne!(edited["selection"], dark["selection"]);
        assert!(sources("selection").contains(&Base::Accent));
    }

    #[test]
    fn alpha_tokens_keep_alpha() {
        let dusk = derive(&theme("dusk"));
        for name in [
            "overlay",
            "selection",
            "search-match",
            "diag-error-line",
            "scrim",
        ] {
            assert!(dusk[name].a < 1., "{name}");
        }
    }

    #[test]
    fn derived_dark_comes_close_to_dark() {
        let pinned = derive(&theme("dark"));
        let mut bare = theme("dark");
        bare.pins.clear();
        let derived = derive(&bare);
        for name in ["border-100", "text-secondary", "surface-100"] {
            let d = oklab_distance(pinned[name], derived[name]);
            assert!(d < 0.03, "{name}: {d}");
        }
    }
}
