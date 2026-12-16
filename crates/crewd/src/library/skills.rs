//! Installing library skills where each CLI reads global skills. Crew only replaces a folder it
//! made: one whose `.crew-library` marker and a row of `installed.json` both say so.

use std::ffi::CString;
use std::fs;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use crew_core::agent::Runtime;
use crew_proto::{InstalledSkill, LIBRARY_SKILL_EXISTS};
use serde::{Deserialize, Serialize};

use super::cache::write_atomic;

pub const MARKER: &str = ".crew-library";

/// Skills install into `<claude>/skills/<name>` and `<codex>/skills/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRoots {
    pub claude: PathBuf,
    pub codex: PathBuf,
}

impl SkillRoots {
    fn of(&self, runtime: &Runtime) -> &Path {
        match runtime {
            Runtime::ClaudeCode => &self.claude,
            Runtime::Codex => &self.codex,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Marker {
    slug: String,
    hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ManifestRow {
    pub path: String,
    pub slug: String,
    pub hash: String,
    pub runtime: Runtime,
}

pub(crate) struct SkillToInstall<'a> {
    pub slug: &'a str,
    pub hash: &'a str,
    /// The folder name, also written as the `name` in `SKILL.md`.
    pub name: &'a str,
    /// Paths relative to the skill's folder, already checked.
    pub files: &'a [(String, Vec<u8>)],
}

fn read_manifest(path: &Path) -> Result<Vec<ManifestRow>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("Couldn't read {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("Couldn't read {}: {e}", path.display())),
    }
}

fn write_manifest(path: &Path, rows: &[ManifestRow]) -> Result<(), String> {
    let mut bytes = serde_json::to_vec_pretty(rows).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    write_atomic(path, &bytes).map_err(|e| format!("Couldn't write {}: {e}", path.display()))
}

pub(crate) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// A folder Crew made for this slug: a real folder, its marker, and a manifest row that agree.
fn ours(dir: &Path, slug: &str, runtime: &Runtime, manifest: &[ManifestRow]) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    let Some(marker) = fs::read(dir.join(MARKER))
        .ok()
        .and_then(|b| serde_json::from_slice::<Marker>(&b).ok())
    else {
        return false;
    };
    marker.slug == slug
        && manifest.iter().any(|row| {
            Path::new(&row.path) == dir
                && row.slug == slug
                && row.hash == marker.hash
                && row.runtime == *runtime
        })
}

/// `SKILL.md` with the front matter's `name` set to `name`.
pub(crate) fn renamed(skill_md: &[u8], name: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(skill_md);
    let mut out = String::with_capacity(text.len());
    let mut fences = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == "---" {
            fences += 1;
        } else if fences == 1 && line.starts_with("name:") {
            let end = &line[line.trim_end().len()..];
            out.push_str(&format!("name: {name}{end}"));
            continue;
        }
        out.push_str(line);
    }
    out.into_bytes()
}

fn rename_with(from: &Path, to: &Path, flags: libc::c_uint) -> std::io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both are valid NUL-terminated paths for the length of the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn mkdirs(path: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        mkdirs(parent)?;
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

struct Target<'a> {
    runtime: Runtime,
    dir: PathBuf,
    replace: bool,
    tmp: Option<tempfile::TempDir>,
    _root: &'a Path,
}

/// Writes every file into a temp folder beside each target, then moves each into place. On any
/// failure nothing is left: no temp folder, and no install that wasn't there before.
pub(crate) fn install(
    roots: &SkillRoots,
    manifest_path: &Path,
    runtimes: &[Runtime],
    replace: bool,
    skill: &SkillToInstall,
    progress: &mut dyn FnMut(&str, u32, u32),
) -> Result<Vec<InstalledSkill>, String> {
    if !valid_name(skill.name) {
        return Err("A skill name uses lowercase letters, digits and dashes.".into());
    }
    let mut unique: Vec<Runtime> = Vec::new();
    for r in runtimes {
        if !unique.contains(r) {
            unique.push(r.clone());
        }
    }
    let runtimes = unique;
    if runtimes.is_empty() {
        return Err("Pick Claude Code, Codex or both.".into());
    }
    let manifest = read_manifest(manifest_path)?;
    let mut targets = Vec::new();
    for runtime in &runtimes {
        let root = roots.of(runtime);
        let dir = root.join("skills").join(skill.name);
        let exists = fs::symlink_metadata(&dir).is_ok();
        if exists && !(replace && ours(&dir, skill.slug, runtime, &manifest)) {
            return Err(LIBRARY_SKILL_EXISTS.into());
        }
        targets.push(Target {
            runtime: runtime.clone(),
            dir,
            replace: exists,
            tmp: None,
            _root: root,
        });
    }
    let io = |e: std::io::Error| format!("Couldn't install {}: {e}", skill.name);
    for t in &mut targets {
        let skills = t.dir.parent().expect("a folder in skills/");
        mkdirs(skills).map_err(io)?;
        let tmp = tempfile::Builder::new()
            .prefix(".crew-tmp-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir_in(skills)
            .map_err(io)?;
        t.tmp = Some(tmp);
    }
    let total = skill.files.len() as u32;
    for (i, (rel, bytes)) in skill.files.iter().enumerate() {
        let bytes = if rel == "SKILL.md" && skill.name != skill.slug {
            renamed(bytes, skill.name)
        } else {
            bytes.clone()
        };
        for t in &targets {
            let tmp = t.tmp.as_ref().expect("made above").path();
            write_file(&tmp.join(rel), &bytes).map_err(io)?;
        }
        progress(rel, i as u32 + 1, total);
    }
    let marker = serde_json::to_vec(&Marker {
        slug: skill.slug.into(),
        hash: skill.hash.into(),
    })
    .map_err(|e| e.to_string())?;
    for t in &targets {
        write_file(
            &t.tmp.as_ref().expect("made above").path().join(MARKER),
            &marker,
        )
        .map_err(io)?;
    }

    let mut rows: Vec<ManifestRow> = manifest
        .iter()
        .filter(|row| !targets.iter().any(|t| Path::new(&row.path) == t.dir))
        .cloned()
        .collect();
    for t in &targets {
        rows.push(ManifestRow {
            path: t.dir.to_string_lossy().into_owned(),
            slug: skill.slug.into(),
            hash: skill.hash.into(),
            runtime: t.runtime.clone(),
        });
    }
    // Rows first: a row without a matching marker gives Crew no say over a folder.
    write_manifest(manifest_path, &rows)?;

    let mut placed: Vec<usize> = Vec::new();
    let mut failed = None;
    for (i, t) in targets.iter().enumerate() {
        let tmp = t.tmp.as_ref().expect("made above").path();
        let moved = if t.replace {
            rename_with(tmp, &t.dir, libc::RENAME_SWAP)
        } else {
            rename_with(tmp, &t.dir, libc::RENAME_EXCL)
        };
        match moved {
            Ok(()) => placed.push(i),
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    if let Some(e) = failed {
        for i in placed {
            let t = &targets[i];
            let tmp = t.tmp.as_ref().expect("made above").path();
            let undone = if t.replace {
                rename_with(tmp, &t.dir, libc::RENAME_SWAP)
            } else {
                fs::remove_dir_all(&t.dir)
            };
            if let Err(e) = undone {
                crate::service::log(format!("couldn't undo {}: {e}", t.dir.display()));
            }
        }
        if let Err(e) = write_manifest(manifest_path, &manifest) {
            crate::service::log(e);
        }
        return Err(io(e));
    }
    // Each temp folder now holds nothing, or the replaced install; dropping removes both.
    Ok(targets
        .into_iter()
        .map(|t| InstalledSkill {
            runtime: t.runtime,
            path: t.dir.to_string_lossy().into_owned(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<(String, Vec<u8>)> {
        vec![
            (
                "SKILL.md".into(),
                b"---\nname: probe\ndescription: A probe.\n---\nBody.\n".to_vec(),
            ),
            ("scripts/run.sh".into(), b"#!/bin/sh\necho hi\n".to_vec()),
        ]
    }

    fn setup() -> (tempfile::TempDir, SkillRoots, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let roots = SkillRoots {
            claude: tmp.path().join("claude"),
            codex: tmp.path().join("codex"),
        };
        let manifest = tmp.path().join("crew/library/installed.json");
        (tmp, roots, manifest)
    }

    fn skill<'a>(name: &'a str, files: &'a [(String, Vec<u8>)]) -> SkillToInstall<'a> {
        SkillToInstall {
            slug: "probe",
            hash: "h1",
            name,
            files,
        }
    }

    #[test]
    fn the_installed_skill_is_found_by_the_existing_scan() {
        let (_tmp, roots, manifest) = setup();
        let files = files();
        install(
            &roots,
            &manifest,
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {},
        )
        .unwrap();
        let project = tempfile::tempdir().unwrap();
        let found = crate::skills::scan_claude(Some(&roots.claude), project.path());
        let probe = found.iter().find(|f| f.name == "probe").unwrap();
        assert_eq!(probe.description, "A probe.");
    }

    #[test]
    fn a_second_cli_that_fails_undoes_the_first() {
        let (_tmp, roots, manifest) = setup();
        fs::create_dir_all(&roots.codex).unwrap();
        // `skills` is a file, so nothing can go in it.
        fs::write(roots.codex.join("skills"), "").unwrap();
        let files = files();
        let got = install(
            &roots,
            &manifest,
            &[Runtime::ClaudeCode, Runtime::Codex],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {},
        );
        assert!(got.is_err());
        let left: Vec<_> = fs::read_dir(roots.claude.join("skills"))
            .map(|d| d.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
        assert!(!manifest.exists() || read_manifest(&manifest).unwrap().is_empty());
    }

    #[test]
    fn a_folder_that_appears_meanwhile_is_not_overwritten() {
        let (_tmp, roots, manifest) = setup();
        let files = files();
        let skills = roots.claude.join("skills");
        let mut made = false;
        let got = install(
            &roots,
            &manifest,
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {
                if !made {
                    fs::create_dir_all(skills.join("probe")).unwrap();
                    made = true;
                }
            },
        );
        assert!(got.is_err());
        let left: Vec<_> = fs::read_dir(&skills)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left, ["probe"]);
        assert_eq!(fs::read_dir(skills.join("probe")).unwrap().count(), 0);
        assert!(read_manifest(&manifest).unwrap().is_empty());
    }

    #[test]
    fn renaming_only_touches_the_front_matter_name() {
        let md = b"---\nname: probe\ndescription: A probe.\n---\nname: keep this\n";
        assert_eq!(
            String::from_utf8(renamed(md, "probe-2")).unwrap(),
            "---\nname: probe-2\ndescription: A probe.\n---\nname: keep this\n"
        );
    }
}
