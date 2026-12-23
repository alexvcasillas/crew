//! Events of ended runs, kept as one compressed value per run instead of a row each.

use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rusqlite::params;
use rusqlite::types::ValueRef;

use super::{Result, Store, StoreError, uuid_col};
use crate::ids::{AgentId, RunId};

/// rusqlite's own default.
const BUSY: Duration = Duration::from_secs(5);

/// The rows a run has, read before packing them.
pub struct EventRows {
    run: RunId,
    rows: Vec<(u64, String)>,
}

pub struct PackedRun {
    pub run: RunId,
    last_seq: u64,
    count: usize,
    value: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub page_size: u64,
    pub pages: u64,
    pub free: u64,
    /// Whether free pages can be given back without a rebuild.
    pub gives_back: bool,
}

/// The rows `resumable_run`, `save_reported_spend` and `starting_contexts` look for by their first
/// characters. They stay rows, so those never unpack a run.
fn stays(body: &str, usage_seen: &mut bool) -> bool {
    let is = |kind: &str| {
        body.strip_prefix(r#"{"type":""#)
            .and_then(|rest| rest.strip_prefix(kind))
            .is_some_and(|rest| rest.starts_with('"'))
    };
    if is("usage") {
        return !std::mem::replace(usage_seen, true);
    }
    is("session_started") || is("spend")
}

impl EventRows {
    pub fn pack(self) -> Result<PackedRun> {
        let last_seq = self.rows.last().map_or(0, |(seq, _)| *seq);
        let mut usage_seen = false;
        let mut rows = self.rows;
        rows.retain(|(_, body)| !stays(body, &mut usage_seen));
        let value = compress(&rows).map_err(|e| unreadable(self.run, e))?;
        Ok(PackedRun {
            run: self.run,
            last_seq,
            count: rows.len(),
            value,
        })
    }
}

fn compress(rows: &[(u64, String)]) -> io::Result<Vec<u8>> {
    let mut out = ZlibEncoder::new(Vec::new(), Compression::new(6));
    out.write_all(&(rows.len() as u64).to_le_bytes())?;
    for (seq, body) in rows {
        out.write_all(&seq.to_le_bytes())?;
        out.write_all(&(body.len() as u64).to_le_bytes())?;
        out.write_all(body.as_bytes())?;
    }
    out.finish()
}

fn unreadable(run: RunId, e: io::Error) -> StoreError {
    StoreError::PackedEvents {
        run,
        reason: e.to_string(),
    }
}

/// Calls `each` with every event in `value`, in order, and returns how many there were.
fn unpack(run: RunId, value: &[u8], mut each: impl FnMut(u64, &str) -> Result<()>) -> Result<u64> {
    let bad = |e| unreadable(run, e);
    let mut from = BufReader::new(ZlibDecoder::new(value));
    let count = number(&mut from).map_err(bad)?;
    let mut body = String::new();
    for _ in 0..count {
        let seq = number(&mut from).map_err(bad)?;
        let len = number(&mut from).map_err(bad)?;
        body.clear();
        // Never trusts `len` with an allocation.
        let read = from.by_ref().take(len).read_to_string(&mut body);
        if read.map_err(bad)? as u64 != len {
            return Err(bad(io::ErrorKind::UnexpectedEof.into()));
        }
        each(seq, &body)?;
    }
    // Reading to the end is what checks the checksum.
    match from.read(&mut [0]).map_err(bad)? {
        0 => Ok(count),
        _ => Err(bad(io::Error::other("there is more than it should hold"))),
    }
}

fn blob(run: RunId, value: ValueRef<'_>) -> Result<&[u8]> {
    value
        .as_blob()
        .map_err(|e| unreadable(run, io::Error::other(e)))
}

fn number(from: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    from.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

impl StoreError {
    /// Whether packing another run would fail the same way, as on a full disk, rather than this being
    /// about the one run.
    pub fn stops_packing(&self) -> bool {
        use rusqlite::ErrorCode::*;
        let StoreError::Sqlite(e) = self else {
            return false;
        };
        matches!(
            e.sqlite_error_code(),
            Some(
                DatabaseBusy
                    | DatabaseLocked
                    | DiskFull
                    | SystemIoFailure
                    | CannotOpen
                    | ReadOnly
                    | OutOfMemory
                    | NotADatabase
            )
        )
    }
}

impl Store {
    /// Runs that ended before `ended_before` and still have all their events as rows, oldest first.
    pub fn runs_to_pack(&self, ended_before: i64) -> Result<Vec<RunId>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM runs WHERE ended_at < ?1
                 AND status NOT IN ('queued', 'working')
                 AND NOT EXISTS (SELECT 1 FROM packed_events p WHERE p.run_id = runs.id)
                 AND EXISTS (SELECT 1 FROM events e WHERE e.run_id = runs.id)
               ORDER BY ended_at, ord",
        )?;
        let rows = stmt.query_map([ended_before], |r| Ok(RunId(uuid_col(r, 0)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn event_rows(&self, run: RunId) -> Result<EventRows> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq, body FROM events WHERE run_id = ?1 ORDER BY seq")?;
        let rows = stmt.query_map([run.to_string()], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
        })?;
        Ok(EventRows {
            run,
            rows: rows.collect::<rusqlite::Result<_>>()?,
        })
    }

    /// Swaps the run's rows for the value. A row goes only if the value, read back, holds the same
    /// text; if any differs, nothing changes.
    pub fn save_packed(&self, packed: &PackedRun) -> Result<()> {
        let run = packed.run;
        self.in_transaction(|s| {
            s.conn.execute(
                "INSERT INTO packed_events (run_id, last_seq, events) VALUES (?1, ?2, ?3)",
                params![run.to_string(), packed.last_seq as i64, packed.value],
            )?;
            let value: Vec<u8> = s.conn.query_row(
                "SELECT events FROM packed_events WHERE run_id = ?1",
                [run.to_string()],
                |r| r.get(0),
            )?;
            let mut same = s
                .conn
                .prepare("DELETE FROM events WHERE run_id = ?1 AND seq = ?2 AND body = ?3")?;
            let id = run.to_string();
            let count = unpack(run, &value, |seq, body| {
                match same.execute(params![id, seq as i64, body])? {
                    1 => Ok(()),
                    _ => Err(StoreError::PackMismatch(run)),
                }
            })?;
            if count != packed.count as u64 {
                return Err(StoreError::PackMismatch(run));
            }
            Ok(())
        })
    }

    /// One statement for both places, so a reader never sees a run half moved.
    pub(super) fn each_event(
        &self,
        run: RunId,
        from: u64,
        mut each: impl FnMut(u64, &str) -> Result<()>,
    ) -> Result<()> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT NULL, events FROM packed_events WHERE run_id = ?1 AND last_seq >= ?2
             UNION ALL
             SELECT seq, body FROM events WHERE run_id = ?1 AND seq >= ?2",
        )?;
        let mut rows = stmt.query(params![run.to_string(), from as i64])?;
        while let Some(row) = rows.next()? {
            match row.get::<_, Option<i64>>(0)? {
                Some(seq) => each(
                    seq as u64,
                    row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                )?,
                None => {
                    let read = blob(run, row.get_ref(1)?).and_then(|value| {
                        unpack(run, value, |seq, body| match seq < from {
                            true => Ok(()),
                            false => each(seq, body),
                        })
                    });
                    // Damage can break an event's JSON before the checksum at the end tells.
                    read.map_err(|e| match e {
                        StoreError::Json(e) => unreadable(run, e.into()),
                        e => e,
                    })?;
                }
            }
        }
        Ok(())
    }

    /// The run's events as they were stored.
    pub fn event_bodies(&self, run: RunId, from: u64) -> Result<Vec<(u64, String)>> {
        let mut out = Vec::new();
        self.each_event(run, from, |seq, body| {
            out.push((seq, body.to_string()));
            Ok(())
        })?;
        out.sort_by_key(|(seq, _)| *seq);
        Ok(out)
    }

    /// The events of the agent's packed runs that `keep` picks. A run that can't be read is skipped.
    pub(super) fn packed_bodies(
        &self,
        agent: AgentId,
        keep: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.run_id, p.events FROM packed_events p JOIN runs r ON r.id = p.run_id
             WHERE r.agent_id = ?1",
        )?;
        let mut rows = stmt.query([agent.to_string()])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let run = RunId(uuid_col(row, 0)?);
            let whole = out.len();
            let read = blob(run, row.get_ref(1)?).and_then(|value| {
                unpack(run, value, |_, body| {
                    if keep(body) {
                        out.push(body.to_string());
                    }
                    Ok(())
                })
            });
            if let Err(e) = read {
                eprintln!("crew: {e}");
                out.truncate(whole);
            }
        }
        Ok(out)
    }

    /// `None` for an in-memory database.
    pub fn path(&self) -> Option<PathBuf> {
        let path = self.conn.path().filter(|p| !p.is_empty())?;
        Some(PathBuf::from(path))
    }

    pub fn space(&self) -> Result<Space> {
        let get = |name: &str| -> Result<u64> {
            Ok(self
                .conn
                .pragma_query_value(None, name, |r| r.get::<_, i64>(0))? as u64)
        };
        Ok(Space {
            page_size: get("page_size")?,
            pages: get("page_count")?,
            free: get("freelist_count")?,
            gives_back: get("auto_vacuum")? == 2,
        })
    }

    /// Gives up to `pages` free pages back to the disk.
    pub fn give_back(&self, pages: u64) -> Result<()> {
        // A step gives back one page, so `execute_batch` would stop after the first.
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA incremental_vacuum({pages})"))?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// Writes the whole database anew without its free pages, and so that later ones can be given back
    /// in steps. Needs up to twice the used space on disk and blocks writers. Fails at once if somebody
    /// else is writing; failing or being killed leaves the database as it was.
    pub fn rebuild(&self) -> Result<()> {
        self.conn.busy_timeout(Duration::ZERO)?;
        let done = self
            .conn
            .execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;");
        self.conn.busy_timeout(BUSY)?;
        done?;
        self.checkpoint()
    }

    /// Moves what the log holds into the database file and empties it. If somebody is reading for
    /// longer than a moment, that is left for a later one.
    pub fn checkpoint(&self) -> Result<()> {
        self.conn.busy_timeout(Duration::from_millis(100))?;
        let done = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        self.conn.busy_timeout(BUSY)?;
        Ok(done?)
    }
}
