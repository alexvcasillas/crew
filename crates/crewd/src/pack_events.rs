//! Packs the events of runs that ended a while ago and gives the space back to the disk, in steps
//! short enough that nobody waits for them.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use crew_core::event::RunStatus;
use crew_core::ids::RunId;
use crew_core::store::{RunFilter, StoreError};
use nix::sys::statvfs::statvfs;
use tokio::task::JoinHandle;

use crate::service::{Service, blocking, log};
use crate::usage_index::lower_priority;

/// By then nothing adds to a run any more, and the threads of the day are still plain rows.
const PACK_AFTER_HOURS: i64 = 24;
/// Leaves starting Crew alone.
const FIRST_LOOK: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(10 * 60);
const PAUSE: Duration = Duration::from_millis(50);
/// Stays free in the file for the next events, so it doesn't shrink and grow all day.
const SPARE_BYTES: u64 = 4 << 20;
const GIVE_BYTES: u64 = 1 << 20;
const KEEP_FREE_BYTES: u64 = 1 << 30;

/// A rebuild writes the used part twice: to a temporary file, then to the log.
fn has_room(used: u64, free: u64, keep_free: u64) -> bool {
    free >= 2 * used + keep_free
}

/// What the job remembers between its looks.
pub(crate) struct Packing {
    /// Runs that can't be packed, so each is tried and logged once.
    skip: HashSet<RunId>,
    told_no_room: bool,
    keep_free: u64,
    #[cfg(test)]
    told: Vec<String>,
}

impl Default for Packing {
    fn default() -> Packing {
        Packing {
            skip: HashSet::new(),
            told_no_room: false,
            keep_free: KEEP_FREE_BYTES,
            #[cfg(test)]
            told: Vec::new(),
        }
    }
}

impl Packing {
    fn tell(&mut self, line: String) {
        log(&line);
        #[cfg(test)]
        self.told.push(line);
    }
}

enum Freed {
    /// There may be more to free.
    Some,
    Done,
    NoRoom,
}

fn free_on_disk(folder: &Path) -> Result<u64, String> {
    let disk = statvfs(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    Ok(u64::from(disk.blocks_available()) * disk.fragment_size())
}

impl Service {
    pub(crate) fn pack_events(&self) -> JoinHandle<()> {
        let svc = self.clone();
        tokio::spawn(async move {
            let mut packing = Packing::default();
            tokio::time::sleep(FIRST_LOOK).await;
            loop {
                svc.pack_ended_runs(&mut packing).await;
                tokio::time::sleep(LOOK_EVERY).await;
            }
        })
    }

    pub(crate) async fn pack_ended_runs(&self, packing: &mut Packing) {
        if let Err(e) = self.try_pack(packing).await {
            packing.tell(format!("packing events stopped for now: {e}"));
        }
    }

    async fn try_pack(&self, packing: &mut Packing) -> Result<(), String> {
        let before = self.clock().now() - chrono::Duration::hours(PACK_AFTER_HOURS);
        let runs = self
            .step(move |svc| svc.with_reader(|s| s.runs_to_pack(before.timestamp_millis())))
            .await?;
        for run in runs.unwrap_or_default() {
            if packing.skip.contains(&run) {
                continue;
            }
            let packed = self.step(move |svc| match svc.pack_run(run) {
                Err(e) if !e.stops_packing() => Ok(Some(e.to_string())),
                done => done.map(|()| None),
            });
            match packed.await? {
                Some(None) => {}
                Some(Some(e)) => {
                    packing.skip.insert(run);
                    packing.tell(format!("couldn't pack the events of run {run}: {e}"));
                }
                None => return Ok(()),
            }
        }
        let keep_free = packing.keep_free;
        loop {
            match self.step(move |svc| svc.free_some_space(keep_free)).await? {
                Some(Freed::Some) => {}
                Some(Freed::NoRoom) => {
                    if !std::mem::replace(&mut packing.told_no_room, true) {
                        packing.tell("not enough free disk space to shrink the database".into());
                    }
                    break;
                }
                Some(Freed::Done) | None => break,
            }
        }
        Ok(())
    }

    /// `None` in a dark wake, where nothing is done.
    async fn step<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Service) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<Option<T>, String> {
        tokio::time::sleep(PAUSE).await;
        let svc = self.clone();
        blocking(move || match svc.clock().fully_awake() {
            true => f(&svc).map(Some),
            false => Ok(None),
        })
        .await
    }

    fn pack_run(&self, run: RunId) -> Result<(), StoreError> {
        let rows = self.with_reader(|s| s.event_rows(run))?;
        let packed = {
            let _low = lower_priority();
            rows.pack()?
        };
        self.db().store.save_packed(&packed)
    }

    fn free_some_space(&self, keep_free: u64) -> Result<Freed, StoreError> {
        let db = self.db();
        let space = db.store.space()?;
        if space.free * space.page_size <= SPARE_BYTES {
            return Ok(Freed::Done);
        }
        if space.gives_back {
            db.store.give_back(GIVE_BYTES / space.page_size)?;
            let left = db.store.space()?.free;
            let more = left < space.free && left * space.page_size > SPARE_BYTES;
            if !more {
                db.store.checkpoint()?;
            }
            return Ok(if more { Freed::Some } else { Freed::Done });
        }
        let Some(path) = db.store.path() else {
            return Ok(Freed::Done);
        };
        let working = RunFilter {
            status: Some(RunStatus::Working),
            thread: None,
        };
        if !db.store.runs(working)?.is_empty() {
            return Ok(Freed::Done);
        }
        let used = (space.pages - space.free) * space.page_size;
        let folder = path.parent().unwrap_or(&path);
        let free = free_on_disk(folder)
            .and_then(|here| Ok(here.min(free_on_disk(&std::env::temp_dir())?)))
            .map_err(StoreError::Invalid)?;
        if !has_room(used, free, keep_free) {
            return Ok(Freed::NoRoom);
        }
        let started = Instant::now();
        db.store.rebuild()?;
        log(format!(
            "shrank the database to {} MB in {} ms",
            used >> 20,
            started.elapsed().as_millis()
        ));
        Ok(Freed::Done)
    }
}

#[cfg(test)]
#[path = "pack_events_tests.rs"]
mod tests;
