use std::path::Path;
use std::sync::Mutex;

use serde_json::Value;

pub const PREFS_FILE: &str = "app-prefs.json";

/// One write at a time, so two keys saved at once both stay.
static WRITING: Mutex<()> = Mutex::new(());

pub fn read(crew_home: &Path, key: &str) -> Option<Value> {
    let text = std::fs::read_to_string(crew_home.join(PREFS_FILE)).ok()?;
    let mut value: Value = serde_json::from_str(&text).ok()?;
    value.get_mut(key).map(Value::take)
}

pub fn write(crew_home: &Path, key: &str, value: Value) -> std::io::Result<()> {
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let path = crew_home.join(PREFS_FILE);
    let mut all = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    all[key] = value;
    std::fs::create_dir_all(crew_home)?;
    let temp = crew_home.join(format!("{PREFS_FILE}.tmp"));
    std::fs::write(&temp, all.to_string())?;
    std::fs::rename(&temp, path)
}

pub const APPEARANCE_KEY: &str = "appearance";

/// In px.
pub const UI_SIZES: [u8; 6] = [12, 13, 14, 15, 16, 18];
/// In px.
pub const CODE_SIZES: [u8; 6] = [11, 12, 13, 14, 15, 16];
pub const ZOOM_MIN: u16 = 50;
pub const ZOOM_MAX: u16 = 200;
pub const ZOOM_STEP: u16 = 10;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LineHeight {
    Compact,
    #[default]
    Comfortable,
    Roomy,
}

impl LineHeight {
    pub fn multiplier(self) -> f32 {
        match self {
            Self::Compact => 1.35,
            Self::Comfortable => 1.5,
            Self::Roomy => 1.7,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Comfortable => "comfortable",
            Self::Roomy => "roomy",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Self::Compact, Self::Comfortable, Self::Roomy]
            .into_iter()
            .find(|l| l.name() == name)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
}

impl Density {
    pub fn factor(self) -> f32 {
        match self {
            Self::Compact => 0.85,
            Self::Comfortable => 1.0,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Comfortable => "comfortable",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Self::Compact, Self::Comfortable]
            .into_iter()
            .find(|d| d.name() == name)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SidebarMode {
    #[default]
    Projects,
    Threads,
}

impl SidebarMode {
    fn name(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Threads => "threads",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Self::Projects, Self::Threads]
            .into_iter()
            .find(|m| m.name() == name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Appearance {
    pub ui_size: u8,
    pub code_size: u8,
    pub ui_font: String,
    pub code_font: String,
    pub line_height: LineHeight,
    pub bolder: bool,
    pub density: Density,
    /// In percent.
    pub zoom: u16,
    pub sidebar_mode: SidebarMode,
    /// Keys a newer version wrote, kept as they are on save.
    pub extra: serde_json::Map<String, Value>,
}

pub const DEFAULT_UI_FONT: &str = "Geist";
pub const DEFAULT_CODE_FONT: &str = "Geist Mono";

impl Default for Appearance {
    fn default() -> Self {
        Self {
            ui_size: 13,
            code_size: 12,
            ui_font: DEFAULT_UI_FONT.into(),
            code_font: DEFAULT_CODE_FONT.into(),
            line_height: LineHeight::default(),
            bolder: false,
            density: Density::default(),
            zoom: 100,
            sidebar_mode: SidebarMode::default(),
            extra: serde_json::Map::new(),
        }
    }
}

const KNOWN_KEYS: [&str; 9] = [
    "ui_size",
    "code_size",
    "ui_font",
    "code_font",
    "line_height",
    "bolder",
    "density",
    "zoom",
    "sidebar_mode",
];

impl Appearance {
    /// Anything missing or unreadable takes its default.
    pub fn load(crew_home: &Path) -> Self {
        read(crew_home, APPEARANCE_KEY)
            .map(|v| Self::from_value(&v))
            .unwrap_or_default()
    }

    /// Writes it to the prefs file. Blocks, so call it off the UI thread.
    pub fn save(&self, crew_home: &Path) -> std::io::Result<()> {
        write(crew_home, APPEARANCE_KEY, self.to_value())
    }

    /// Reads each field on its own, so one bad field keeps the others.
    pub fn from_value(value: &Value) -> Self {
        let mut a = Self::default();
        let Some(map) = value.as_object() else {
            return a;
        };
        let int = |key: &str| map.get(key).and_then(Value::as_u64);
        let text = |key: &str| {
            map.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        };
        if let Some(n) = int("ui_size") {
            a.ui_size = nearest(n, &UI_SIZES);
        }
        if let Some(n) = int("code_size") {
            a.code_size = nearest(n, &CODE_SIZES);
        }
        if let Some(f) = text("ui_font") {
            a.ui_font = f.to_string();
        }
        if let Some(f) = text("code_font") {
            a.code_font = f.to_string();
        }
        if let Some(l) = text("line_height").and_then(LineHeight::parse) {
            a.line_height = l;
        }
        if let Some(b) = map.get("bolder").and_then(Value::as_bool) {
            a.bolder = b;
        }
        if let Some(d) = text("density").and_then(Density::parse) {
            a.density = d;
        }
        if let Some(z) = int("zoom") {
            let step = u64::from(ZOOM_STEP);
            let on_grid = (z + step / 2) / step * step;
            a.zoom = on_grid.clamp(u64::from(ZOOM_MIN), u64::from(ZOOM_MAX)) as u16;
        }
        if let Some(m) = text("sidebar_mode").and_then(SidebarMode::parse) {
            a.sidebar_mode = m;
        }
        a.extra = map
            .iter()
            .filter(|(k, _)| !KNOWN_KEYS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        a
    }

    pub fn to_value(&self) -> Value {
        let mut map = self.extra.clone();
        map.insert("ui_size".into(), self.ui_size.into());
        map.insert("code_size".into(), self.code_size.into());
        map.insert("ui_font".into(), self.ui_font.clone().into());
        map.insert("code_font".into(), self.code_font.clone().into());
        map.insert("line_height".into(), self.line_height.name().into());
        map.insert("bolder".into(), self.bolder.into());
        map.insert("density".into(), self.density.name().into());
        map.insert("zoom".into(), self.zoom.into());
        map.insert("sidebar_mode".into(), self.sidebar_mode.name().into());
        Value::Object(map)
    }
}

pub const THEME_KEY: &str = "theme";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeChoice {
    pub theme: String,
    pub match_system: bool,
    pub light: String,
    pub dark: String,
}

impl Default for ThemeChoice {
    fn default() -> Self {
        Self {
            theme: "dark".into(),
            match_system: false,
            light: "light".into(),
            dark: "dark".into(),
        }
    }
}

impl ThemeChoice {
    /// Anything missing or unreadable takes its default.
    pub fn load(crew_home: &Path) -> Self {
        let mut c = Self::default();
        let Some(Value::Object(map)) = read(crew_home, THEME_KEY) else {
            return c;
        };
        let text = |key: &str| {
            map.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        if let Some(t) = text("theme") {
            c.theme = t;
        }
        if let Some(t) = text("light") {
            c.light = t;
        }
        if let Some(t) = text("dark") {
            c.dark = t;
        }
        if let Some(m) = map.get("match_system").and_then(Value::as_bool) {
            c.match_system = m;
        }
        c
    }

    /// Blocks, so call it off the UI thread.
    pub fn save(&self, crew_home: &Path) -> std::io::Result<()> {
        let value = serde_json::json!({
            "theme": self.theme,
            "match_system": self.match_system,
            "light": self.light,
            "dark": self.dark,
        });
        write(crew_home, THEME_KEY, value)
    }
}

pub const SIDEBAR_KEY: &str = "sidebar";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShowProjects {
    #[default]
    All,
    Active,
    Pinned,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortProjects {
    #[default]
    Recent,
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SidebarPrefs {
    pub show: ShowProjects,
    pub sort: SortProjects,
}

impl Default for SidebarPrefs {
    fn default() -> Self {
        Self {
            show: ShowProjects::All,
            sort: SortProjects::Recent,
        }
    }
}

impl SidebarPrefs {
    pub fn load(crew_home: &Path) -> Self {
        read(crew_home, SIDEBAR_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, crew_home: &Path) -> std::io::Result<()> {
        let value = serde_json::to_value(self).map_err(std::io::Error::other)?;
        write(crew_home, SIDEBAR_KEY, value)
    }
}

pub const USAGE_KEY: &str = "usage";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageRange {
    Today,
    #[default]
    Week,
    Month,
    All,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageUnit {
    #[default]
    Cost,
    Tokens,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Breakdown {
    #[default]
    Models,
    Agents,
    Projects,
    Threads,
    Jobs,
}

/// The Usage tab's range, unit and open breakdown. A value this build
/// doesn't know falls back to its default, field by field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct UsagePrefs {
    pub range: UsageRange,
    pub unit: UsageUnit,
    pub breakdown: Breakdown,
}

impl UsagePrefs {
    pub fn from_value(value: &Value) -> Self {
        fn field<T: serde::de::DeserializeOwned + Default>(value: &Value, key: &str) -> T {
            value
                .get(key)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default()
        }
        Self {
            range: field(value, "range"),
            unit: field(value, "unit"),
            breakdown: field(value, "breakdown"),
        }
    }

    pub fn load(crew_home: &Path) -> Self {
        read(crew_home, USAGE_KEY)
            .map(|v| Self::from_value(&v))
            .unwrap_or_default()
    }

    pub fn save(&self, crew_home: &Path) -> std::io::Result<()> {
        let value = serde_json::to_value(self).map_err(std::io::Error::other)?;
        write(crew_home, USAGE_KEY, value)
    }
}

/// The smaller on a tie.
fn nearest(n: u64, sizes: &[u8]) -> u8 {
    sizes
        .iter()
        .copied()
        .min_by_key(|&s| n.abs_diff(u64::from(s)))
        .unwrap_or(sizes[0])
}

/// On the 10% grid, within bounds.
pub fn step_zoom(zoom: u16, direction: i8) -> u16 {
    let grid = zoom / ZOOM_STEP * ZOOM_STEP;
    let next = if direction > 0 {
        grid + ZOOM_STEP
    } else if grid == zoom {
        grid.saturating_sub(ZOOM_STEP)
    } else {
        grid
    };
    next.clamp(ZOOM_MIN, ZOOM_MAX)
}

pub const NOTIFY_KEY: &str = "notifications";

/// Which macOS notifications Crew sends while it isn't in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NotifyPrefs {
    /// An agent asks for something.
    pub asks: bool,
    /// A run finishes or fails.
    pub runs: bool,
}

impl Default for NotifyPrefs {
    fn default() -> Self {
        Self {
            asks: true,
            runs: true,
        }
    }
}

impl NotifyPrefs {
    /// Anything missing or unreadable takes its default.
    pub fn load(crew_home: &Path) -> Self {
        read(crew_home, NOTIFY_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    /// Blocks, so call it off the UI thread.
    pub fn save(&self, crew_home: &Path) -> std::io::Result<()> {
        write(crew_home, NOTIFY_KEY, serde_json::json!(self))
    }
}

const VOICE_KEY: &str = "voice";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadAloud {
    Off,
    #[default]
    InTalk,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speed {
    Slower,
    #[default]
    Normal,
    Faster,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct VoicePrefs {
    /// Dictating with Hex.
    pub speak: bool,
    pub read: ReadAloud,
    /// macOS's id of it, `None` for the usual one.
    pub voice: Option<String>,
    pub speed: Speed,
    /// Talk sends after a few seconds, not only on a click.
    pub sends_by_itself: bool,
}

impl Default for VoicePrefs {
    fn default() -> Self {
        Self {
            speak: true,
            read: ReadAloud::default(),
            voice: None,
            speed: Speed::default(),
            sends_by_itself: true,
        }
    }
}

impl VoicePrefs {
    /// Anything missing or unreadable takes its default.
    pub fn load(crew_home: &Path) -> Self {
        read(crew_home, VOICE_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    /// Blocks, so call it off the UI thread.
    pub fn save(&self, crew_home: &Path) -> std::io::Result<()> {
        write(crew_home, VOICE_KEY, serde_json::json!(self))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        APPEARANCE_KEY, Appearance, CODE_SIZES, Density, LineHeight, PREFS_FILE, ShowProjects,
        SidebarMode, SidebarPrefs, SortProjects, ZOOM_MIN, read, step_zoom, write,
    };
    use super::{ReadAloud, Speed, VoicePrefs};

    #[test]
    fn voice_prefs_are_kept_and_fill_in_what_is_missing() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(VoicePrefs::load(home.path()), VoicePrefs::default());
        write(home.path(), "voice", serde_json::json!({"read": "always"})).unwrap();
        let prefs = VoicePrefs::load(home.path());
        assert_eq!((prefs.read, prefs.speak), (ReadAloud::Always, true));
        let prefs = VoicePrefs {
            speed: Speed::Faster,
            sends_by_itself: false,
            ..prefs
        };
        prefs.save(home.path()).unwrap();
        assert_eq!(VoicePrefs::load(home.path()), prefs);
    }

    #[test]
    fn old_prefs_with_agents_still_load() {
        let home = tempfile::tempdir().unwrap();
        let old = serde_json::json!({"show": "pinned", "sort": "name", "agents": false});
        write(home.path(), "sidebar", old).unwrap();
        assert_eq!(
            SidebarPrefs::load(home.path()),
            SidebarPrefs {
                show: ShowProjects::Pinned,
                sort: SortProjects::Name,
            }
        );
    }

    #[test]
    fn sidebar_prefs_round_trip_and_default_on_bad_values() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(SidebarPrefs::load(home.path()), SidebarPrefs::default());
        let prefs = SidebarPrefs {
            show: ShowProjects::Pinned,
            sort: SortProjects::Name,
        };
        prefs.save(home.path()).unwrap();
        assert_eq!(SidebarPrefs::load(home.path()), prefs);
        assert_eq!(
            read(home.path(), "sidebar").unwrap(),
            serde_json::json!({"show": "pinned", "sort": "name"})
        );
        write(home.path(), "sidebar", serde_json::json!({"sort": "name"})).unwrap();
        let partial = SidebarPrefs::load(home.path());
        assert_eq!(partial.sort, SortProjects::Name);
        assert_eq!(partial.show, ShowProjects::All);
        write(home.path(), "sidebar", serde_json::json!({"show": 3})).unwrap();
        assert_eq!(SidebarPrefs::load(home.path()), SidebarPrefs::default());
    }

    #[test]
    fn keys_are_saved_side_by_side() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(read(home.path(), "editor"), None);
        write(home.path(), "editor", "Zed".into()).unwrap();
        write(home.path(), "recent", serde_json::json!({"threads": []})).unwrap();
        assert_eq!(read(home.path(), "editor"), Some("Zed".into()));
        assert_eq!(
            read(home.path(), "recent"),
            Some(serde_json::json!({"threads": []}))
        );
        std::fs::write(home.path().join(PREFS_FILE), "not json").unwrap();
        assert_eq!(read(home.path(), "editor"), None);
        write(home.path(), "editor", "Cursor".into()).unwrap();
        assert_eq!(read(home.path(), "editor"), Some("Cursor".into()));
    }

    #[test]
    fn appearance_defaults_to_todays_look() {
        let a = Appearance::default();
        assert_eq!((a.ui_size, a.code_size), (13, 12));
        assert_eq!(
            (a.ui_font.as_str(), a.code_font.as_str()),
            ("Geist", "Geist Mono")
        );
        assert_eq!(a.line_height, LineHeight::Comfortable);
        assert!(!a.bolder);
        assert_eq!(a.density, Density::Comfortable);
        assert_eq!(a.zoom, 100);
        assert_eq!(a.sidebar_mode, SidebarMode::Projects);
    }

    #[test]
    fn appearance_round_trips_and_keeps_unknown_fields() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(Appearance::load(home.path()), Appearance::default());
        write(
            home.path(),
            APPEARANCE_KEY,
            serde_json::json!({"ui_size": 16, "glow": true}),
        )
        .unwrap();
        let mut a = Appearance::load(home.path());
        assert_eq!(a.ui_size, 16);
        a.code_size = 15;
        a.bolder = true;
        a.line_height = LineHeight::Roomy;
        a.density = Density::Compact;
        a.sidebar_mode = SidebarMode::Threads;
        a.zoom = 130;
        a.save(home.path()).unwrap();
        let saved = read(home.path(), APPEARANCE_KEY).unwrap();
        assert_eq!(saved["glow"], serde_json::json!(true));
        assert_eq!(saved["line_height"], serde_json::json!("roomy"));
        assert_eq!(Appearance::load(home.path()), a);
    }

    #[test]
    fn appearance_tolerates_garbage() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(PREFS_FILE), "{{ not json").unwrap();
        assert_eq!(Appearance::load(home.path()), Appearance::default());
        write(home.path(), APPEARANCE_KEY, "big".into()).unwrap();
        assert_eq!(Appearance::load(home.path()), Appearance::default());
        write(
            home.path(),
            APPEARANCE_KEY,
            serde_json::json!({
                "ui_size": "huge",
                "code_size": 99,
                "ui_font": "",
                "line_height": "airy",
                "bolder": 1,
                "zoom": 7,
                "density": "compact",
            }),
        )
        .unwrap();
        let a = Appearance::load(home.path());
        assert_eq!(a.ui_size, 13);
        assert_eq!(a.code_size, CODE_SIZES[CODE_SIZES.len() - 1]);
        assert_eq!(a.ui_font, "Geist");
        assert_eq!(a.line_height, LineHeight::Comfortable);
        assert!(!a.bolder);
        assert_eq!(a.zoom, ZOOM_MIN);
        assert_eq!(a.density, Density::Compact);

        // Only the offered sizes, and zoom on its 10% grid.
        write(
            home.path(),
            APPEARANCE_KEY,
            serde_json::json!({"ui_size": 17, "code_size": 3, "zoom": 105}),
        )
        .unwrap();
        let a = Appearance::load(home.path());
        assert_eq!((a.ui_size, a.code_size, a.zoom), (16, 11, 110));
    }

    #[test]
    fn zoom_steps_by_ten_within_bounds() {
        assert_eq!(step_zoom(100, 1), 110);
        assert_eq!(step_zoom(100, -1), 90);
        assert_eq!(step_zoom(200, 1), 200);
        assert_eq!(step_zoom(50, -1), 50);
        assert_eq!(step_zoom(105, 1), 110);
    }

    #[test]
    fn the_theme_choice_round_trips_and_defaults() {
        use super::{THEME_KEY, ThemeChoice};
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            ThemeChoice::load(home.path()),
            ThemeChoice {
                theme: "dark".into(),
                match_system: false,
                light: "light".into(),
                dark: "dark".into(),
            }
        );
        let choice = ThemeChoice {
            theme: "paper".into(),
            match_system: true,
            light: "paper".into(),
            dark: "dusk".into(),
        };
        choice.save(home.path()).unwrap();
        assert_eq!(ThemeChoice::load(home.path()), choice);
        write(
            home.path(),
            THEME_KEY,
            serde_json::json!({"theme": 3, "match_system": true}),
        )
        .unwrap();
        let partial = ThemeChoice::load(home.path());
        assert_eq!(partial.theme, "dark");
        assert!(partial.match_system);
    }
}
