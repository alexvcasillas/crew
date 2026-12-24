//! What a crewd that was killed left running. Each run and check notes its process group and when
//! its leader started; the next crewd ends a group only while that is still the same process.

use std::fs::ReadDir;
use std::path::{Path, PathBuf};

use nix::sys::signal::Signal;
use nix::unistd::{Pid, getpgid};

use crate::runner::signal_group;
use crate::service::Service;

const RECORD: &str = "pgid";

impl Service {
    /// Outside the scratch folders, which the agents can write in.
    pub(crate) fn run_records(&self) -> PathBuf {
        let worktrees = self.worktrees();
        worktrees.parent().unwrap_or(worktrees).join("runs")
    }

    pub(crate) fn run_record(&self, run: crew_core::ids::RunId) -> Option<PathBuf> {
        let dir = self.run_records();
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir.join(format!("{run}.{RECORD}")))
    }
}

pub(crate) fn note(record: &Path, pgid: i32) {
    if let Some(start) = start_time(pgid) {
        let _ = std::fs::write(record, format!("{pgid} {start}"));
    }
}

pub(crate) fn end(records: ReadDir) {
    for file in records.flatten() {
        let path = file.path();
        if path.extension().is_none_or(|e| e != RECORD) {
            continue;
        }
        if let Some(group) = std::fs::read_to_string(&path).ok().and_then(|t| same(&t)) {
            signal_group(Some(group), Signal::SIGKILL);
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// The noted group, if its leader is still the process that was noted.
fn same(record: &str) -> Option<Pid> {
    let (pgid, start) = record.trim().split_once(' ')?;
    let (pgid, start) = (pgid.parse::<i32>().ok()?, start.parse::<u64>().ok()?);
    let group = Pid::from_raw(pgid);
    let leads = pgid > 1 && getpgid(Some(group)) == Ok(group);
    (leads && start_time(pgid) == Some(start)).then_some(group)
}

/// In microseconds.
#[cfg(target_os = "macos")]
fn start_time(pid: i32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is a `proc_bsdinfo` of `size` bytes, which PROC_PIDTBSDINFO fills.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    // SAFETY: filled in full, checked above.
    let info = unsafe { info.assume_init() };
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

#[cfg(not(target_os = "macos"))]
fn start_time(_pid: i32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use crate::runner::PidSlot;

    /// Codex's process starts a while after its run does.
    #[test]
    fn a_process_is_noted_whether_it_starts_before_or_after_its_record_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let record = |name: &str| dir.path().join(name);
        let early = PidSlot::default();
        early.set(me);
        early.record_in(record("early"));
        let late = PidSlot::default();
        late.record_in(record("late"));
        assert!(!record("late").exists());
        late.set(me);
        let noted = std::fs::read_to_string(record("late")).unwrap();
        assert!(noted.starts_with(&format!("{me} ")), "{noted}");
        assert_eq!(std::fs::read_to_string(record("early")).unwrap(), noted);
    }
}
