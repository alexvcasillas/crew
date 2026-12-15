use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::derive::is_token;
use super::model::{Base, BaseColors, Kind, Theme, parse_hex, to_hex};
use crate::prefs::ThemeChoice;

const VERSION: u64 = 1;
const EXTENSION: &str = "crewtheme";

fn dir(crew_home: &Path) -> PathBuf {
    crew_home.join("themes")
}

fn file_of(crew_home: &Path, id: &str) -> PathBuf {
    dir(crew_home).join(format!("{id}.{EXTENSION}"))
}

/// Skips files that aren't themes, or are named after a built-in, saying so on stderr.
pub fn load_mine(crew_home: &Path) -> Vec<Theme> {
    let Ok(entries) = std::fs::read_dir(dir(crew_home)) else {
        return Vec::new();
    };
    let built_in: Vec<String> = super::model::built_ins()
        .into_iter()
        .map(|t| t.id)
        .collect();
    let mut themes: Vec<Theme> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == EXTENSION))
        .filter_map(|path| {
            let id = path.file_stem()?.to_str()?.to_string();
            if built_in.contains(&id) {
                eprintln!(
                    "crew: theme {} skipped: a built-in theme has that name",
                    path.display()
                );
                return None;
            }
            match read(&path, id) {
                Ok(theme) => Some(theme),
                Err(e) => {
                    eprintln!("crew: theme {} skipped: {e}", path.display());
                    None
                }
            }
        })
        .collect();
    themes.sort_by_key(|t| t.name.to_lowercase());
    themes
}

pub fn save_mine(crew_home: &Path, theme: &Theme) -> std::io::Result<()> {
    std::fs::create_dir_all(dir(crew_home))?;
    let path = file_of(crew_home, &theme.id);
    let temp = path.with_extension(format!("{EXTENSION}.tmp"));
    std::fs::write(&temp, to_json(theme))?;
    std::fs::rename(&temp, path)
}

pub fn delete_mine(crew_home: &Path, id: &str) -> std::io::Result<()> {
    match std::fs::remove_file(file_of(crew_home, id)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

pub fn export(theme: &Theme, path: &Path) -> std::io::Result<()> {
    std::fs::write(path, to_json(theme))
}

/// A copy with a new id, renamed if its name is taken.
pub fn import(path: &Path, taken: &[String]) -> Result<Theme, String> {
    let mut theme = read(path, uuid::Uuid::new_v4().to_string())?;
    theme.name = unique_name(&theme.name, taken);
    Ok(theme)
}

/// `wanted`, or with " 2", " 3"… appended until no theme has it, ignoring case.
pub fn unique_name(wanted: &str, taken: &[String]) -> String {
    let free = |name: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(name));
    if free(wanted) {
        return wanted.to_string();
    }
    (2..)
        .map(|n| format!("{wanted} {n}"))
        .find(|name| free(name))
        .unwrap()
}

/// The pick for `kind`, or Light or Dark when it no longer exists or is now of the other kind.
pub fn pick_for(choice: &ThemeChoice, kind: Kind, all: &[Theme]) -> String {
    let (picked, fallback) = match kind {
        Kind::Light => (&choice.light, "light"),
        Kind::Dark => (&choice.dark, "dark"),
    };
    let fits = all.iter().any(|t| t.id == *picked && t.kind() == kind);
    if fits {
        picked.clone()
    } else {
        fallback.into()
    }
}

/// A theme that no longer exists falls back to Dark.
pub fn active(choice: &ThemeChoice, system_dark: bool, all: &[Theme]) -> Theme {
    let id = match (choice.match_system, system_dark) {
        (true, false) => pick_for(choice, Kind::Light, all),
        (true, true) => pick_for(choice, Kind::Dark, all),
        (false, _) => choice.theme.clone(),
    };
    let find = |id: &str| all.iter().find(|t| t.id == id).cloned();
    find(&id)
        .or_else(|| find("dark"))
        .unwrap_or_else(|| super::model::built_ins().swap_remove(0))
}

fn to_json(theme: &Theme) -> String {
    let colors: Map<String, Value> = Base::ALL
        .iter()
        .map(|&b| (b.key().to_string(), to_hex(theme.colors.get(b)).into()))
        .collect();
    let pins: Map<String, Value> = theme
        .pins
        .iter()
        .map(|(token, &c)| (token.clone(), to_hex(c).into()))
        .collect();
    let value = serde_json::json!({
        "version": VERSION,
        "name": theme.name,
        "colors": colors,
        "pins": pins,
    });
    serde_json::to_string_pretty(&value).expect("a theme serialises") + "\n"
}

fn read(path: &Path, id: String) -> Result<Theme, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("Crew couldn't read it: {e}."))?;
    parse(&text, id)
}

fn parse(text: &str, id: String) -> Result<Theme, String> {
    let not_a_theme = || "This file isn't a Crew theme.".to_string();
    let value: Value = serde_json::from_str(text).map_err(|_| not_a_theme())?;
    let map = value.as_object().ok_or_else(not_a_theme)?;
    match map.get("version").and_then(Value::as_u64) {
        Some(VERSION) => {}
        Some(v) => {
            return Err(format!(
                "This theme file is version {v}; this Crew reads version {VERSION}."
            ));
        }
        None => return Err(not_a_theme()),
    }
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or("The theme has no name.")?
        .to_string();
    let colors = map.get("colors").and_then(Value::as_object);
    let mut base = Vec::new();
    for b in Base::ALL {
        let hex = colors
            .and_then(|c| c.get(b.key()))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("The theme has no {} colour.", b.label()))?;
        base.push(parse_hex(hex).ok_or_else(|| format!("{} isn't a colour: {hex}.", b.label()))?);
    }
    let mut pins = BTreeMap::new();
    if let Some(found) = map.get("pins").and_then(Value::as_object) {
        for (token, hex) in found {
            if !is_token(token) {
                return Err(format!("Crew has no colour called “{token}”."));
            }
            let hex = hex.as_str().unwrap_or_default();
            let c = parse_hex(hex)
                .ok_or_else(|| format!("The colour for “{token}” isn't a colour: {hex}."))?;
            pins.insert(token.clone(), c);
        }
    }
    let colors = BaseColors {
        background: base[0],
        surface: base[1],
        text: base[2],
        accent: base[3],
        success: base[4],
        warning: base[5],
        danger: base[6],
    };
    Ok(Theme {
        id,
        name,
        colors,
        pins,
        built_in: false,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{active, delete_mine, export, import, load_mine, pick_for, save_mine, unique_name};
    use crate::prefs::ThemeChoice;
    use crate::theme::model::{Base, Kind, Theme, built_ins, parse_hex};

    fn built_in(id: &str) -> Theme {
        built_ins().into_iter().find(|t| t.id == id).unwrap()
    }

    fn mine(name: &str) -> Theme {
        let mut t = built_in("dusk");
        t.id = format!("id-{}", name.to_lowercase().replace(' ', "-"));
        t.name = name.into();
        t.built_in = false;
        t
    }

    fn names() -> Vec<String> {
        built_ins().into_iter().map(|t| t.name).collect()
    }

    const GOOD: &str = r##"{"version":1,"name":"Sea","colors":{"background":"#102030","surface":"#203040","text":"#e0e0e0","accent":"#40a0ff","success":"#40c040","warning":"#e0b040","danger":"#e05050"}}"##;

    fn write(dir: &Path, file: &str, text: &str) -> std::path::PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(file);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_theme_round_trips_through_its_file() {
        let home = tempfile::tempdir().unwrap();
        let mut t = mine("My Dusk");
        t.pins
            .insert("selection".into(), parse_hex("#ff000047").unwrap());
        save_mine(home.path(), &t).unwrap();
        assert!(home.path().join("themes/id-my-dusk.crewtheme").exists());
        assert_eq!(load_mine(home.path()), vec![t.clone()]);
        delete_mine(home.path(), &t.id).unwrap();
        assert_eq!(load_mine(home.path()), vec![]);
    }

    #[test]
    fn a_bad_file_is_skipped() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("themes");
        write(
            &dir,
            "new.crewtheme",
            &GOOD.replace(r#""version":1"#, r#""version":9"#),
        );
        write(
            &dir,
            "six.crewtheme",
            &GOOD.replace(r##","danger":"#e05050""##, ""),
        );
        write(&dir, "good.crewtheme", GOOD);
        write(&dir, "notes.txt", "hello");
        let loaded = load_mine(home.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "good");
        assert_eq!(loaded[0].name, "Sea");
        assert!(!loaded[0].built_in);
        assert_eq!(load_mine(&home.path().join("nowhere")), vec![]);
    }

    #[test]
    fn import_refuses_what_isnt_a_theme() {
        let tmp = tempfile::tempdir().unwrap();
        let cases = [
            (
                GOOD.replace(r#""version":1"#, r#""version":9"#),
                "version 9",
            ),
            (GOOD.replace("#40a0ff", "#40a0fz"), "Accent"),
            (
                format!(
                    r##"{},"pins":{{"glow":"#ffffff"}}}}"##,
                    &GOOD[..GOOD.len() - 1]
                ),
                "glow",
            ),
            ("not json".to_string(), "isn't a Crew theme"),
        ];
        for (i, (text, says)) in cases.iter().enumerate() {
            let path = write(tmp.path(), &format!("{i}.crewtheme"), text);
            let err = import(&path, &names()).unwrap_err();
            assert!(err.contains(says), "{i}: {err}");
        }
    }

    #[test]
    fn export_then_import_keeps_colours_and_alpha() {
        let tmp = tempfile::tempdir().unwrap();
        let mut t = mine("My Dusk");
        t.set_base(Base::Accent, parse_hex("#ff0000").unwrap());
        t.pins
            .insert("overlay".into(), parse_hex("#00000080").unwrap());
        let path = tmp.path().join("My Dusk.crewtheme");
        export(&t, &path).unwrap();
        let mut taken = names();
        taken.push("My Dusk".into());
        let back = import(&path, &taken).unwrap();
        assert_eq!(back.name, "My Dusk 2");
        assert_ne!(back.id, t.id);
        assert_eq!(back.colors, t.colors);
        assert_eq!(back.pins, t.pins);
    }

    #[test]
    fn names_stay_unique() {
        assert_eq!(unique_name("Dark", &names()), "Dark 2");
        assert_eq!(unique_name("dusk", &names()), "dusk 2");
        assert_eq!(unique_name("Sea", &names()), "Sea");
        let mut taken = names();
        taken.push("Dark 2".into());
        assert_eq!(unique_name("Dark", &taken), "Dark 3");
    }

    #[test]
    fn the_choice_falls_back() {
        let all = built_ins();
        let gone = ThemeChoice {
            theme: "deleted".into(),
            match_system: false,
            light: "deleted".into(),
            dark: "deleted".into(),
        };
        assert_eq!(active(&gone, false, &all).id, "dark");
        let on = ThemeChoice {
            match_system: true,
            ..gone
        };
        assert_eq!(active(&on, false, &all).id, "light");
        assert_eq!(active(&on, true, &all).id, "dark");
        let d = ThemeChoice::default();
        assert_eq!(
            (
                d.theme.as_str(),
                d.match_system,
                d.light.as_str(),
                d.dark.as_str()
            ),
            ("dark", false, "light", "dark")
        );
    }

    #[test]
    fn match_the_system_picks_by_mode() {
        let mut all = built_ins();
        all.push(mine("My Dusk"));
        let choice = ThemeChoice {
            theme: "forest".into(),
            match_system: true,
            light: "paper".into(),
            dark: "id-my-dusk".into(),
        };
        assert_eq!(active(&choice, false, &all).id, "paper");
        assert_eq!(active(&choice, true, &all).id, "id-my-dusk");
        let off = ThemeChoice {
            match_system: false,
            ..choice
        };
        assert_eq!(active(&off, true, &all).id, "forest");
    }

    #[test]
    fn a_file_never_takes_a_built_in_id() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("themes");
        write(&dir, "paper.crewtheme", GOOD);
        write(&dir, "good.crewtheme", GOOD);
        let ids: Vec<String> = load_mine(home.path()).into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["good"]);
    }

    #[test]
    fn a_pick_applies_only_to_its_own_kind() {
        let mut all = built_ins();
        let mut turned = mine("Turned");
        turned.set_base(Base::Background, parse_hex("#ffffff").unwrap());
        all.push(turned.clone());
        let choice = ThemeChoice {
            theme: "dark".into(),
            match_system: true,
            light: "dusk".into(),
            dark: turned.id.clone(),
        };
        assert_eq!(active(&choice, true, &all).id, "dark");
        assert_eq!(active(&choice, false, &all).id, "light");
        assert_eq!(pick_for(&choice, Kind::Dark, &all), "dark");
        assert_eq!(pick_for(&choice, Kind::Light, &all), "light");
        let gone = ThemeChoice {
            dark: "deleted".into(),
            ..choice
        };
        assert_eq!(pick_for(&gone, Kind::Dark, &all), "dark");
    }
}
