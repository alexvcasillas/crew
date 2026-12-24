//! What a crewd that was killed left running. Each run and check notes its process group, when its
//! leader started and the folder of the note. The next crewd ends a group, and what its leader
//! started in other groups, only while all of that still matches.

use std::collections::{BTreeSet, HashMap};
use std::fs::ReadDir;
use std::path::{Path, PathBuf};

use nix::sys::signal::Signal;
use nix::unistd::{Pid, getpgid, getpgrp};

use crate::peer::{ProcInfo, proc_info};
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
    if let Some((start, folder)) = start_time(pgid).zip(folder(record)) {
        let _ = std::fs::write(record, format!("{pgid} {start} {folder}"));
    }
}

/// A copy of a Crew home is another folder, and its runs belong to the first one's crewd.
fn folder(record: &Path) -> Option<String> {
    let real = record.parent()?.canonicalize().ok()?;
    Some(real.to_string_lossy().into_owned())
}

pub(crate) fn end(records: ReadDir) {
    for file in records.flatten() {
        let path = file.path();
        if path.extension().is_none_or(|e| e != RECORD) {
            continue;
        }
        if let Some(leader) = same(&path) {
            let commands = commands_of(leader.as_raw(), getpgrp().as_raw(), &processes());
            signal_group(Some(leader), Signal::SIGKILL);
            for group in commands {
                signal_group(Some(Pid::from_raw(group)), Signal::SIGKILL);
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// The noted group, if its leader is still the process that was noted.
fn same(record: &Path) -> Option<Pid> {
    let text = std::fs::read_to_string(record).ok()?;
    let mut parts = text.splitn(3, ' ');
    let pgid = parts.next()?.parse::<i32>().ok()?;
    let start = parts.next()?.parse::<u64>().ok()?;
    let here = parts.next()? == folder(record)?;
    let group = Pid::from_raw(pgid);
    let leads = pgid > 1 && getpgid(Some(group)) == Ok(group);
    (here && leads && start_time(pgid) == Some(start)).then_some(group)
}

/// The other process groups that `leader`'s descendants are in. A group led by a process that
/// doesn't descend from it is someone else's, as is `own`.
fn commands_of(leader: i32, own: i32, all: &HashMap<i32, ProcInfo>) -> BTreeSet<i32> {
    let mut family = BTreeSet::from([leader]);
    loop {
        let before = family.len();
        for (pid, p) in all {
            if family.contains(&p.ppid) {
                family.insert(*pid);
            }
        }
        if family.len() == before {
            break;
        }
    }
    family
        .iter()
        .filter_map(|pid| all.get(pid).map(|p| p.pgid))
        .filter(|g| *g > 1 && *g != leader && *g != own)
        .filter(|g| family.contains(g) || !all.contains_key(g))
        .collect()
}

#[cfg(target_os = "macos")]
fn processes() -> HashMap<i32, ProcInfo> {
    // SAFETY: without a buffer it only returns how many processes there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // Room for those that start in between.
    let mut pids = vec![0i32; count.max(0) as usize + 256];
    let size = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
    // SAFETY: the buffer holds `size` bytes.
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(got.max(0) as usize);
    pids.into_iter()
        .filter_map(|pid| Some((pid, proc_info(pid).ok()?)))
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn processes() -> HashMap<i32, ProcInfo> {
    HashMap::new()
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
    use super::*;
    use crate::runner::PidSlot;

    #[test]
    fn only_groups_of_the_leaders_own_descendants_are_ended() {
        let all: HashMap<i32, ProcInfo> = [
            (200, 1, 200),
            // In the leader's own group.
            (210, 200, 200),
            // A command, and one it started.
            (300, 210, 300),
            (310, 300, 310),
            // What is left of a pipeline whose first process ended.
            (321, 210, 320),
            // In a group a stranger leads.
            (330, 210, 500),
            (500, 1, 500),
            // The new crewd, started from inside the run.
            (400, 210, 400),
            // Strangers.
            (600, 1, 600),
            (610, 600, 610),
        ]
        .into_iter()
        .map(|(pid, ppid, pgid)| (pid, ProcInfo { ppid, pgid }))
        .collect();
        assert_eq!(commands_of(200, 400, &all), BTreeSet::from([300, 310, 320]));
    }

    #[test]
    fn the_running_processes_are_listed() {
        let me = std::process::id() as i32;
        assert_eq!(processes().get(&me).copied(), proc_info(me).ok());
    }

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
