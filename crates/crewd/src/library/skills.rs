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
pub const SKILLS_ON_ANOTHER_DISK: &str =
    "The skills folder is on another disk, so Crew can't install there.";

/// Skills install into `<root>/skills/<name>` for each CLI. Grok reads Claude's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRoots {
    pub claude: PathBuf,
    pub codex: PathBuf,
    pub gemini: PathBuf,
}

impl SkillRoots {
    fn of(&self, runtime: &Runtime) -> &Path {
        match runtime {
            Runtime::ClaudeCode | Runtime::Grok => &self.claude,
            Runtime::Codex => &self.codex,
            Runtime::Gemini => &self.gemini,
        }
    }

    pub(crate) fn folders(&self) -> Vec<crew_proto::SkillFolder> {
        [Runtime::ClaudeCode, Runtime::Codex, Runtime::Gemini]
            .into_iter()
            .map(|runtime| crew_proto::SkillFolder {
                path: self
                    .of(&runtime)
                    .join("skills")
                    .to_string_lossy()
                    .into_owned(),
                runtime,
            })
            .collect()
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

/// Where an install is written before it moves into `skills`: Crew's own folder when it is on
/// the same volume, so the move stays atomic, else the CLI's home, which neither CLI reads skills
/// from. Neither on the volume: refused.
fn staging_for(skills: &Path, crew: &Path, root: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    mkdirs(crew)?;
    staging_among(skills, crew, root, &|p| {
        fs::metadata(p).ok().map(|m| m.dev())
    })
}

fn staging_among(
    skills: &Path,
    crew: &Path,
    root: &Path,
    dev: &dyn Fn(&Path) -> Option<u64>,
) -> std::io::Result<PathBuf> {
    let wanted = dev(skills).ok_or_else(|| std::io::Error::other("the skills folder is gone"))?;
    [crew, root]
        .into_iter()
        .find(|c| dev(c) == Some(wanted))
        .map(Path::to_path_buf)
        .ok_or_else(|| std::io::Error::other(SKILLS_ON_ANOTHER_DISK))
}

/// Swaps the new install in only if the folder is still Crew's, checked just before and, against
/// a change in between, again just after; swapped back otherwise.
fn swap_ours(
    tmp: &Path,
    dir: &Path,
    slug: &str,
    runtime: &Runtime,
    manifest_path: &Path,
) -> std::io::Result<()> {
    let taken = || std::io::Error::from(std::io::ErrorKind::AlreadyExists);
    let rows = read_manifest(manifest_path).map_err(std::io::Error::other)?;
    if !ours(dir, slug, runtime, &rows) {
        return Err(taken());
    }
    rename_with(tmp, dir, libc::RENAME_SWAP)?;
    let marker_ok = fs::read(tmp.join(MARKER))
        .ok()
        .and_then(|b| serde_json::from_slice::<Marker>(&b).ok())
        .is_some_and(|m| {
            m.slug == slug
                && rows
                    .iter()
                    .any(|r| Path::new(&r.path) == dir && r.hash == m.hash)
        });
    if !marker_ok {
        rename_with(tmp, dir, libc::RENAME_SWAP)?;
        return Err(taken());
    }
    Ok(())
}

/// Removes temp folders an install left when crewd stopped part way. Only ones with Crew's
/// marker: a `.crew-tmp-*` folder someone else made stays.
fn sweep(skills: &Path) {
    for entry in fs::read_dir(skills).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = entry
            .file_name()
            .to_string_lossy()
            .starts_with(".crew-tmp-")
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && fs::symlink_metadata(path.join(MARKER)).is_ok_and(|m| m.is_file());
        if ours && let Err(e) = fs::remove_dir_all(&path) {
            crate::service::log(format!("couldn't remove {}: {e}", path.display()));
        }
    }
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
    staging: &Path,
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
        let r = match r {
            Runtime::Grok => Runtime::ClaudeCode,
            r => r.clone(),
        };
        if !unique.contains(&r) {
            unique.push(r);
        }
    }
    let runtimes = unique;
    if runtimes.is_empty() {
        return Err("Pick a CLI to install it for.".into());
    }
    sweep(staging);
    for runtime in &runtimes {
        let root = roots.of(runtime);
        sweep(root);
        sweep(&root.join("skills"));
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
    let marker = serde_json::to_vec(&Marker {
        slug: skill.slug.into(),
        hash: skill.hash.into(),
    })
    .map_err(|e| e.to_string())?;
    for t in &mut targets {
        let skills = t.dir.parent().expect("a folder in skills/");
        mkdirs(skills).map_err(io)?;
        let tmp = tempfile::Builder::new()
            .prefix(".crew-tmp-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir_in(staging_for(skills, staging, t._root).map_err(|e| {
                if e.to_string() == SKILLS_ON_ANOTHER_DISK {
                    SKILLS_ON_ANOTHER_DISK.to_string()
                } else {
                    io(e)
                }
            })?)
            .map_err(io)?;
        // First, so whatever a crash leaves is known as Crew's.
        write_file(&tmp.path().join(MARKER), &marker).map_err(io)?;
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

    let new_rows: Vec<ManifestRow> = targets
        .iter()
        .map(|t| ManifestRow {
            path: t.dir.to_string_lossy().into_owned(),
            slug: skill.slug.into(),
            hash: skill.hash.into(),
            runtime: t.runtime.clone(),
        })
        .collect();
    // The old rows stay until the move is done, so a crash in between leaves Crew in charge of
    // both the old folder and the new one. A row without a matching marker gives no say.
    let before = read_manifest(manifest_path)?;
    let mut rows = before.clone();
    rows.extend(new_rows.iter().filter(|r| !before.contains(r)).cloned());
    write_manifest(manifest_path, &rows)?;

    let mut placed: Vec<usize> = Vec::new();
    let mut failed = None;
    for (i, t) in targets.iter().enumerate() {
        let tmp = t.tmp.as_ref().expect("made above").path();
        let moved = if t.replace {
            swap_ours(tmp, &t.dir, skill.slug, &t.runtime, manifest_path)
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
        let undo = read_manifest(manifest_path).and_then(|now| {
            let kept: Vec<ManifestRow> = now
                .into_iter()
                .filter(|r| !new_rows.contains(r) || before.contains(r))
                .collect();
            write_manifest(manifest_path, &kept)
        });
        if let Err(e) = undo {
            crate::service::log(e);
        }
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(LIBRARY_SKILL_EXISTS.into());
        }
        return Err(io(e));
    }
    let done = read_manifest(manifest_path).and_then(|now| {
        let kept: Vec<ManifestRow> = now
            .into_iter()
            .filter(|r| new_rows.contains(r) || !new_rows.iter().any(|n| n.path == r.path))
            .collect();
        write_manifest(manifest_path, &kept)
    });
    if let Err(e) = done {
        crate::service::log(e);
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
            gemini: tmp.path().join("gemini"),
        };
        let manifest = tmp.path().join("crew/library/installed.json");
        (tmp, roots, manifest)
    }

    fn staging(manifest: &Path) -> PathBuf {
        manifest.parent().unwrap().join("tmp")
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
            &staging(&manifest),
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
            &staging(&manifest),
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
            &staging(&manifest),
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

    fn row(path: &Path, hash: &str) -> ManifestRow {
        ManifestRow {
            path: path.to_string_lossy().into_owned(),
            slug: "probe".into(),
            hash: hash.into(),
            runtime: Runtime::ClaudeCode,
        }
    }

    #[test]
    fn a_failed_install_keeps_rows_another_install_wrote_meanwhile() {
        let (_tmp, roots, manifest) = setup();
        let files = files();
        let skills = roots.claude.join("skills");
        let other = roots.claude.join("skills/other");
        let mut made = false;
        let got = install(
            &roots,
            &manifest,
            &staging(&manifest),
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {
                if !made {
                    fs::create_dir_all(skills.join("probe")).unwrap();
                    let mut rows = read_manifest(&manifest).unwrap();
                    rows.push(row(&other, "h9"));
                    write_manifest(&manifest, &rows).unwrap();
                    made = true;
                }
            },
        );
        assert_eq!(got.unwrap_err(), LIBRARY_SKILL_EXISTS);
        assert_eq!(read_manifest(&manifest).unwrap(), [row(&other, "h9")]);
    }

    #[test]
    fn leftovers_of_an_interrupted_install_are_swept_and_others_kept() {
        let (_tmp, roots, manifest) = setup();
        let skills = roots.claude.join("skills");
        let ours = skills.join(".crew-tmp-abc");
        fs::create_dir_all(ours.join("scripts")).unwrap();
        fs::write(ours.join(MARKER), r#"{"slug":"probe","hash":"h0"}"#).unwrap();
        let theirs = skills.join(".crew-tmp-mine");
        fs::create_dir_all(&theirs).unwrap();
        let files = files();
        install(
            &roots,
            &manifest,
            &staging(&manifest),
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {},
        )
        .unwrap();
        assert!(!ours.exists());
        assert!(theirs.exists());
    }

    #[test]
    fn a_manifest_left_mid_replace_keeps_crew_in_charge() {
        let (_tmp, roots, manifest) = setup();
        let files = files();
        install(
            &roots,
            &manifest,
            &staging(&manifest),
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {},
        )
        .unwrap();
        let dir = roots.claude.join("skills/probe");
        // As a replace to h2 that stopped after writing its row and before the swap leaves it.
        let mut rows = read_manifest(&manifest).unwrap();
        rows.push(row(&dir, "h2"));
        write_manifest(&manifest, &rows).unwrap();
        let next = SkillToInstall {
            hash: "h3",
            ..skill("probe", &files)
        };
        install(
            &roots,
            &manifest,
            &staging(&manifest),
            &[Runtime::ClaudeCode],
            true,
            &next,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(read_manifest(&manifest).unwrap(), [row(&dir, "h3")]);
    }

    #[test]
    fn the_temp_folder_is_outside_the_skills_folder_and_marked_from_the_start() {
        let (_tmp, roots, manifest) = setup();
        let files = files();
        let skills = roots.claude.join("skills");
        let mut seen = false;
        install(
            &roots,
            &manifest,
            &staging(&manifest),
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, index, _| {
                if index == 1 {
                    assert_eq!(fs::read_dir(&skills).unwrap().count(), 0);
                    let temps: Vec<PathBuf> = fs::read_dir(staging(&manifest))
                        .unwrap()
                        .flatten()
                        .map(|e| e.path())
                        .collect();
                    assert_eq!(temps.len(), 1);
                    assert!(temps[0].join(MARKER).is_file());
                    seen = true;
                }
            },
        )
        .unwrap();
        assert!(seen);
        assert_eq!(fs::read_dir(staging(&manifest)).unwrap().count(), 0);
    }

    #[test]
    fn leftovers_in_crews_own_temp_folder_are_swept() {
        let (_tmp, roots, manifest) = setup();
        let left = staging(&manifest).join(".crew-tmp-old");
        fs::create_dir_all(left.join("scripts")).unwrap();
        fs::write(left.join(MARKER), r#"{"slug":"probe","hash":"h0"}"#).unwrap();
        let files = files();
        install(
            &roots,
            &manifest,
            &staging(&manifest),
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {},
        )
        .unwrap();
        assert!(!left.exists());
    }

    #[test]
    fn a_users_folder_put_in_place_during_a_replace_is_never_swapped_out() {
        let (_tmp, roots, manifest) = setup();
        let files = files();
        let st = staging(&manifest);
        install(
            &roots,
            &manifest,
            &st,
            &[Runtime::ClaudeCode],
            false,
            &skill("probe", &files),
            &mut |_, _, _| {},
        )
        .unwrap();
        let dir = roots.claude.join("skills/probe");
        let next = SkillToInstall {
            hash: "h2",
            ..skill("probe", &files)
        };
        let got = install(
            &roots,
            &manifest,
            &st,
            &[Runtime::ClaudeCode],
            true,
            &next,
            &mut |_, index, _| {
                if index == 1 {
                    fs::remove_dir_all(&dir).unwrap();
                    fs::create_dir_all(&dir).unwrap();
                    fs::write(dir.join("SKILL.md"), "mine").unwrap();
                }
            },
        );
        assert_eq!(got.unwrap_err(), LIBRARY_SKILL_EXISTS);
        assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), "mine");
        assert!(!dir.join(MARKER).exists());
    }

    #[test]
    fn a_skills_folder_on_another_disk_is_refused_with_a_plain_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let (crew, root) = (tmp.path().join("crew"), tmp.path().join("claude"));
        let elsewhere = tmp.path().join("other-disk/skills");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("skills")).unwrap();
        let other = fs::canonicalize(tmp.path().join("other-disk")).unwrap();
        let dev = |p: &Path| {
            let p = fs::canonicalize(p).ok()?;
            Some(if p.starts_with(&other) { 2 } else { 1 })
        };
        let got = staging_among(&root.join("skills"), &crew, &root, &dev);
        assert_eq!(got.unwrap_err().to_string(), SKILLS_ON_ANOTHER_DISK);
        fs::create_dir_all(&crew).unwrap();
        assert_eq!(staging_among(&root, &crew, &root, &dev).unwrap(), crew);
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
