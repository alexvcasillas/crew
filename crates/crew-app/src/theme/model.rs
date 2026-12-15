use std::collections::BTreeMap;

use gpui_kit::Rgba;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaseColors {
    pub background: Rgba,
    pub surface: Rgba,
    pub text: Rgba,
    pub accent: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub danger: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Base {
    Background,
    Surface,
    Text,
    Accent,
    Success,
    Warning,
    Danger,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub colors: BaseColors,
    pub pins: BTreeMap<String, Rgba>,
    pub built_in: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Light,
    Dark,
}

impl Base {
    pub const ALL: [Base; 7] = [
        Base::Background,
        Base::Surface,
        Base::Text,
        Base::Accent,
        Base::Success,
        Base::Warning,
        Base::Danger,
    ];

    /// The key in a theme file.
    pub fn key(self) -> &'static str {
        match self {
            Base::Background => "background",
            Base::Surface => "surface",
            Base::Text => "text",
            Base::Accent => "accent",
            Base::Success => "success",
            Base::Warning => "warning",
            Base::Danger => "danger",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Base::Background => "Background",
            Base::Surface => "Surface",
            Base::Text => "Text",
            Base::Accent => "Accent",
            Base::Success => "Success",
            Base::Warning => "Warning",
            Base::Danger => "Danger",
        }
    }

    /// The token a built-in's base colour is read from.
    pub fn token(self) -> &'static str {
        match self {
            Base::Background => "bg-100",
            Base::Surface => "surface-300",
            Base::Text => "text-primary",
            Base::Accent => "accent-blue",
            Base::Success => "success",
            Base::Warning => "warning",
            Base::Danger => "danger",
        }
    }
}

impl BaseColors {
    pub fn get(&self, base: Base) -> Rgba {
        match base {
            Base::Background => self.background,
            Base::Surface => self.surface,
            Base::Text => self.text,
            Base::Accent => self.accent,
            Base::Success => self.success,
            Base::Warning => self.warning,
            Base::Danger => self.danger,
        }
    }

    pub fn set(&mut self, base: Base, value: Rgba) {
        let slot = match base {
            Base::Background => &mut self.background,
            Base::Surface => &mut self.surface,
            Base::Text => &mut self.text,
            Base::Accent => &mut self.accent,
            Base::Success => &mut self.success,
            Base::Warning => &mut self.warning,
            Base::Danger => &mut self.danger,
        };
        *slot = value;
    }

    fn from_fn(f: impl Fn(Base) -> Rgba) -> Self {
        Self {
            background: f(Base::Background),
            surface: f(Base::Surface),
            text: f(Base::Text),
            accent: f(Base::Accent),
            success: f(Base::Success),
            warning: f(Base::Warning),
            danger: f(Base::Danger),
        }
    }
}

impl Theme {
    pub fn kind(&self) -> Kind {
        if oklab(self.colors.background)[0] < 0.5 {
            Kind::Dark
        } else {
            Kind::Light
        }
    }

    /// Drops the pins of the tokens that come from `base`, so they follow the new colour.
    pub fn set_base(&mut self, base: Base, value: Rgba) {
        self.colors.set(base, value);
        self.pins
            .retain(|token, _| !super::derive::sources(token).contains(&base));
    }
}

pub fn parse_hex(value: &str) -> Option<Rgba> {
    let hex = value
        .strip_prefix('#')
        .filter(|h| matches!(h.len(), 6 | 8) && h.is_ascii())?;
    let channel = |i: usize| {
        u8::from_str_radix(&hex[i..i + 2], 16)
            .ok()
            .map(|b| f32::from(b) / 255.0)
    };
    Some(Rgba {
        r: channel(0)?,
        g: channel(2)?,
        b: channel(4)?,
        a: if hex.len() == 8 { channel(6)? } else { 1.0 },
    })
}

/// Six digits when opaque, eight otherwise.
pub fn to_hex(c: Rgba) -> String {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    let rgb = format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b));
    if byte(c.a) == 255 {
        rgb
    } else {
        format!("{rgb}{:02x}", byte(c.a))
    }
}

/// The WCAG contrast ratio, 1 to 21.
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let luminance = |c: Rgba| 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b);
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

const DERIVED: [(&str, &str, [&str; 7]); 13] = [
    (
        "graphite",
        "Graphite",
        [
            "#1b1d21", "#2a2e35", "#e4e7ec", "#6cb6c4", "#7bc47f", "#e6b450", "#ef7676",
        ],
    ),
    (
        "paper",
        "Paper",
        [
            "#faf6ee", "#ece5d6", "#2b2823", "#2f5d9a", "#4a7c3a", "#a8741a", "#b23a3a",
        ],
    ),
    (
        "dusk",
        "Dusk",
        [
            "#1e1a2e", "#2d2744", "#e8e3f5", "#e58fb0", "#8ed1a0", "#f2c26b", "#f27a8c",
        ],
    ),
    (
        "forest",
        "Forest",
        [
            "#12201a", "#1d3228", "#dfe9e1", "#5fb7a6", "#8bc34a", "#e3b341", "#e8685a",
        ],
    ),
    (
        "midnight",
        "Midnight",
        [
            "#0f1626", "#1a2438", "#dce4f2", "#6f9cf0", "#79c99a", "#e8b85c", "#f07a7a",
        ],
    ),
    (
        "ember",
        "Ember",
        [
            "#1c1714", "#2b231e", "#efe4da", "#f08a4b", "#9cc27a", "#e9b949", "#e8645a",
        ],
    ),
    (
        "ocean",
        "Ocean",
        [
            "#0e1d24", "#172d36", "#d9ebef", "#4fc1d9", "#6fcf97", "#f2c94c", "#ef6f6c",
        ],
    ),
    (
        "mono",
        "Mono",
        [
            "#111111", "#1e1e1e", "#ececec", "#c8c8c8", "#9fd39f", "#e0c070", "#ec8080",
        ],
    ),
    (
        "ink",
        "Ink",
        [
            "#000000", "#141414", "#ffffff", "#5aa9ff", "#5fd38d", "#ffd166", "#ff6b6b",
        ],
    ),
    (
        "mist",
        "Mist",
        [
            "#f3f6fa", "#e2e8f0", "#1e2633", "#2f62c8", "#26773f", "#a86a12", "#c0392b",
        ],
    ),
    (
        "rose",
        "Rose",
        [
            "#fbf4f5", "#f1e2e5", "#2d2226", "#a83a60", "#3f7d4f", "#9a5f14", "#b83232",
        ],
    ),
    (
        "sage",
        "Sage",
        [
            "#f3f6f1", "#e1e8dc", "#1f2a22", "#2e6f8e", "#2f7a3a", "#966a12", "#b53b3b",
        ],
    ),
    (
        "chalk",
        "Chalk",
        [
            "#ffffff", "#ececec", "#000000", "#0050c8", "#1a7f37", "#8a5a00", "#c11f1f",
        ],
    ),
];

pub fn built_ins() -> Vec<Theme> {
    let pinned = |id: &str, name: &str, light: bool| {
        let pins = super::derive::todays(light).clone();
        Theme {
            id: id.into(),
            name: name.into(),
            colors: BaseColors::from_fn(|b| pins[b.token()]),
            pins,
            built_in: true,
        }
    };
    let mut themes = vec![
        pinned("dark", "Dark", false),
        pinned("light", "Light", true),
    ];
    themes.extend(DERIVED.iter().map(|(id, name, hexes)| Theme {
        id: (*id).into(),
        name: (*name).into(),
        colors: BaseColors::from_fn(|b| {
            let i = Base::ALL.iter().position(|&x| x == b).unwrap();
            parse_hex(hexes[i]).unwrap()
        }),
        pins: BTreeMap::new(),
        built_in: true,
    }));
    themes
}

fn linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn gamma(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1. / 2.4) - 0.055
    }
}

pub(crate) fn oklab(c: Rgba) -> [f32; 3] {
    let (r, g, b) = (linear(c.r), linear(c.g), linear(c.b));
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

pub(crate) fn from_oklab([ll, aa, bb]: [f32; 3], alpha: f32) -> Rgba {
    let l = (ll + 0.396_337_78 * aa + 0.215_803_76 * bb).powi(3);
    let m = (ll - 0.105_561_346 * aa - 0.063_854_17 * bb).powi(3);
    let s = (ll - 0.089_484_18 * aa - 1.291_485_5 * bb).powi(3);
    let channel = |v: f32| gamma(v.clamp(0., 1.)).clamp(0., 1.);
    Rgba {
        r: channel(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s),
        g: channel(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s),
        b: channel(-0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s),
        a: alpha.clamp(0., 1.),
    }
}

/// `t` of the way from `a` to `b`, in Oklab.
pub(crate) fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let (x, y) = (oklab(a), oklab(b));
    let lerp = |i: usize| x[i] + (y[i] - x[i]) * t;
    from_oklab([lerp(0), lerp(1), lerp(2)], a.a + (b.a - a.a) * t)
}

/// Turns the hue by `degrees`, keeping lightness and chroma.
pub(crate) fn turn(c: Rgba, degrees: f32) -> Rgba {
    let [l, a, b] = oklab(c);
    let (sin, cos) = degrees.to_radians().sin_cos();
    from_oklab([l, a * cos - b * sin, a * sin + b * cos], c.a)
}

pub(crate) fn with_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..c }
}

#[cfg(test)]
mod tests {
    use super::{Base, Kind, built_ins, contrast, parse_hex, to_hex};

    fn theme(id: &str) -> super::Theme {
        built_ins().into_iter().find(|t| t.id == id).unwrap()
    }

    #[test]
    fn kind_follows_the_background() {
        for id in [
            "dark", "graphite", "dusk", "forest", "midnight", "ember", "ocean", "mono", "ink",
        ] {
            assert_eq!(theme(id).kind(), Kind::Dark, "{id}");
        }
        for id in ["light", "paper", "mist", "rose", "sage", "chalk"] {
            assert_eq!(theme(id).kind(), Kind::Light, "{id}");
        }
    }

    #[test]
    fn every_built_in_has_readable_text() {
        for t in built_ins() {
            let c = &t.colors;
            assert!(contrast(c.text, c.background) >= 7., "{} text", t.id);
            assert!(contrast(c.text, c.surface) >= 4.5, "{} surface", t.id);
            for (name, colour) in [
                ("accent", c.accent),
                ("success", c.success),
                ("warning", c.warning),
                ("danger", c.danger),
            ] {
                assert!(contrast(colour, c.background) >= 3., "{} {name}", t.id);
            }
        }
    }

    #[test]
    fn contrast_of_black_on_white_is_21() {
        let black = parse_hex("#000000").unwrap();
        let white = parse_hex("#ffffff").unwrap();
        assert!((contrast(black, white) - 21.).abs() < 0.01);
        assert!((contrast(white, black) - 21.).abs() < 0.01);
    }

    #[test]
    fn hex_round_trips_with_alpha() {
        assert_eq!(to_hex(parse_hex("#52a8ff").unwrap()), "#52a8ff");
        assert_eq!(to_hex(parse_hex("#52A8FF47").unwrap()), "#52a8ff47");
        assert_eq!(parse_hex("52a8ff"), None);
        assert_eq!(parse_hex("#52a8f"), None);
        assert_eq!(parse_hex("#52a8fg"), None);
    }

    #[test]
    fn built_ins_come_in_order() {
        let ids: Vec<String> = built_ins().into_iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            [
                "dark", "light", "graphite", "paper", "dusk", "forest", "midnight", "ember",
                "ocean", "mono", "ink", "mist", "rose", "sage", "chalk"
            ]
        );
        assert_eq!(
            theme("ink").colors.background,
            parse_hex("#000000").unwrap()
        );
        assert_eq!(theme("chalk").colors.text, parse_hex("#000000").unwrap());
        assert!(built_ins().iter().all(|t| t.built_in));
        assert_eq!(theme("dusk").colors.accent, parse_hex("#e58fb0").unwrap());
        assert_eq!(
            theme("dark").colors.background,
            parse_hex("#0a0a0a").unwrap()
        );
        let _ = Base::Accent;
    }
}
