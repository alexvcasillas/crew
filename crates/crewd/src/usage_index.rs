use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crew_core::store::{FileStat, ScanProgress, Store, UsageChunk, UsageFile};
use crew_core::usage::{CodexParser, FileCursor, Tool, parse_claude_line, read_tail};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageRoots {
    /// Claude config homes, each holding `projects/`.
    pub claude: Vec<PathBuf>,
    pub codex_home: Option<PathBuf>,
}

pub trait StoreLock {
    fn with<R>(&self, f: impl FnOnce(&mut Store) -> R) -> R;
}

impl StoreLock for Mutex<Store> {
    fn with<R>(&self, f: impl FnOnce(&mut Store) -> R) -> R {
        f(&mut self.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexOptions {
    pub chunk_bytes: usize,
    pub pause: Duration,
    /// Progress is reported only when a pass starts with at least this much
    /// to read, so small catch-up passes stay quiet.
    pub progress_from_bytes: u64,
    /// Index in macOS's background band. Off in tests: a busy machine can starve that band.
    pub background: bool,
}

impl Default for IndexOptions {
    fn default() -> Self {
        IndexOptions {
            chunk_bytes: 4 * 1024 * 1024,
            pause: Duration::from_millis(25),
            progress_from_bytes: 32 * 1024 * 1024,
            background: true,
        }
    }
}

/// Moves the calling thread to the background band until dropped, so a first scan never
/// competes with agents for CPU or disk, and a pooled thread doesn't stay there.
#[must_use]
pub fn lower_priority() -> Background {
    // SAFETY: setpriority only changes this thread's scheduling.
    unsafe {
        libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, libc::PRIO_DARWIN_BG);
    }
    Background(())
}

pub struct Background(());

impl Drop for Background {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe {
            libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, 0);
        }
    }
}

pub fn scan_pass(
    roots: &UsageRoots,
    store: &impl StoreLock,
    opts: &IndexOptions,
    stop: &AtomicBool,
    on_progress: &mut dyn FnMut(&[ScanProgress]),
) -> anyhow::Result<u32> {
    let projects = canonical_dirs(roots.claude.iter().map(|h| h.join("projects")));
    let sessions = canonical_dirs(roots.codex_home.iter().map(|h| h.join("sessions")));
    let mut files = BTreeSet::new();
    for dir in &projects {
        walk(dir, &mut |p| is_claude_log(p), &mut files);
    }
    for dir in &sessions {
        walk(dir, &mut |p| is_codex_log(p), &mut files);
    }
    let mut present = Vec::with_capacity(files.len());
    for (path, tool) in files.iter().map(|p| (p, tool_of(p, &projects))) {
        let Some(stat) = stat_of(path, tool) else {
            continue;
        };
        present.push(store.with(|s| s.usage_sync_file(&stat))?.id);
    }
    store.with(|s| s.usage_settle_missing(&present))?;

    let pending = store.with(|s| s.usage_pending())?;
    let report = pending.iter().map(|f| f.size - f.offset).sum::<u64>() >= opts.progress_from_bytes;
    let mut counted = 0;
    for file in pending {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        counted += read_file(file, &projects, store, opts, stop, report, on_progress)?;
    }
    Ok(counted)
}

fn stat_of(path: &Path, tool: Tool) -> Option<FileStat> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStat {
        tool,
        path: path.to_string_lossy().into_owned(),
        inode: meta.ino(),
        size: meta.len(),
        mtime_ms: meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000,
    })
}

/// How many times one read may start a replaced file over before leaving
/// it for the next pass.
const MAX_RESTARTS: u32 = 3;

fn read_file(
    file: UsageFile,
    projects: &[PathBuf],
    store: &impl StoreLock,
    opts: &IndexOptions,
    stop: &AtomicBool,
    report: bool,
    on_progress: &mut dyn FnMut(&[ScanProgress]),
) -> anyhow::Result<u32> {
    let path = PathBuf::from(&file.path);
    let fallback_session = claude_session_of(&path, projects);
    let mut cursor = FileCursor {
        inode: file.inode,
        offset: file.offset,
    };
    let mut context = file.context;
    let mut counted = 0;
    let mut restarts = 0;
    loop {
        let Ok(tail) = read_tail(&path, Some(cursor), opts.chunk_bytes) else {
            return Ok(counted);
        };
        if tail.reset {
            restarts += 1;
            let Some(stat) = stat_of(&path, file.tool).filter(|_| restarts <= MAX_RESTARTS) else {
                return Ok(counted);
            };
            // Syncing the new inode drops what the old file counted.
            let fresh = store.with(|s| s.usage_sync_file(&stat))?;
            cursor = FileCursor {
                inode: fresh.inode,
                offset: fresh.offset,
            };
            context = fresh.context;
            continue;
        }
        let events = match file.tool {
            Tool::Claude => tail
                .lines
                .iter()
                .filter_map(|l| parse_claude_line(l))
                .map(|mut e| {
                    if e.session.is_empty() {
                        e.session.clone_from(&fallback_session);
                    }
                    e
                })
                .collect(),
            Tool::Codex => {
                let mut parser = CodexParser::restore(&context);
                let events = tail
                    .lines
                    .iter()
                    .filter_map(|l| parser.consume(l))
                    .collect();
                context = parser.context();
                events
            }
            // Their own logs aren't read; only Crew's runs count for them.
            Tool::Grok | Tool::Gemini => Vec::new(),
        };
        let moved = tail.cursor.offset != cursor.offset;
        cursor = tail.cursor;
        let chunk = UsageChunk {
            file_id: file.id,
            offset: cursor.offset,
            context: context.clone(),
            events,
        };
        counted += store.with(|s| s.usage_apply(&chunk))?;
        if tail.at_eof && cursor.offset < tail.size {
            store.with(|s| s.usage_set_partial(file.id, tail.size))?;
        }
        if report {
            let progress = store.with(|s| s.usage_progress())?;
            on_progress(&progress);
        }
        if tail.at_eof || !moved || stop.load(Ordering::SeqCst) {
            return Ok(counted);
        }
        std::thread::sleep(opts.pause);
    }
}

fn canonical_dirs(dirs: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let set: BTreeSet<PathBuf> = dirs.filter_map(|d| fs::canonicalize(d).ok()).collect();
    set.into_iter().collect()
}

fn walk(dir: &Path, keep: &mut dyn FnMut(&Path) -> bool, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            walk(&path, keep, out);
        } else if keep(&path) {
            out.extend(fs::canonicalize(&path).ok());
        }
    }
}

fn is_claude_log(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "jsonl")
}

fn is_codex_log(p: &Path) -> bool {
    is_claude_log(p)
        && p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-"))
}

fn tool_of(path: &Path, projects: &[PathBuf]) -> Tool {
    if projects.iter().any(|d| path.starts_with(d)) {
        Tool::Claude
    } else {
        Tool::Codex
    }
}

/// `projects/<project>/<session>.jsonl` and
/// `projects/<project>/<session>/subagents/*.jsonl` both belong to `<session>`.
fn claude_session_of(path: &Path, projects: &[PathBuf]) -> String {
    let first = projects
        .iter()
        .find_map(|d| path.strip_prefix(d).ok())
        .and_then(|rel| rel.components().nth(1))
        .map(|c| c.as_os_str().to_string_lossy().into_owned());
    let name = first.unwrap_or_else(|| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    name.strip_suffix(".jsonl")
        .map(str::to_string)
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_background_band_ends_with_its_guard() {
        let band = || unsafe { libc::getpriority(libc::PRIO_DARWIN_THREAD, 0) };
        std::thread::spawn(move || {
            let before = band();
            let guard = lower_priority();
            assert_ne!(band(), before);
            drop(guard);
            assert_eq!(band(), before);
        })
        .join()
        .unwrap();
    }
}
