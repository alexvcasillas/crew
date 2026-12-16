use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError};
use crate::usage::{Tool, UsageEvent, dedupe_hash};

/// Buckets are 15 minutes, so every time zone's midnight (India +5:30,
/// Nepal +5:45, Chatham +12:45) falls on a bucket edge.
pub(crate) const SLOT_MS: i64 = 900_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub tool: Tool,
    pub path: String,
    pub inode: u64,
    pub size: u64,
    pub mtime_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageFile {
    pub id: i64,
    pub tool: Tool,
    pub path: String,
    /// The inode saved at the last sync; reading from it notices a file
    /// replaced since.
    pub inode: u64,
    pub size: u64,
    pub offset: u64,
    pub context: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageChunk {
    pub file_id: i64,
    pub offset: u64,
    pub context: String,
    pub events: Vec<UsageEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanProgress {
    pub tool: Tool,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

fn parse_tool(s: &str) -> Result<Tool> {
    Tool::parse(s).ok_or_else(|| StoreError::Invalid(format!("unknown usage tool {s:?}")))
}

impl Store {
    /// Records a file's size and inode. A file that was replaced or shrank
    /// loses what it counted before, so it is read again from the start.
    pub fn usage_sync_file(&self, stat: &FileStat) -> Result<UsageFile> {
        let tx = self.conn.unchecked_transaction()?;
        let old: Option<(i64, i64, i64)> = tx
            .query_row(
                "SELECT id, inode, read_offset FROM usage_files WHERE path = ?1",
                [&stat.path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let id = match old {
            Some((id, inode, offset)) => {
                if inode as u64 != stat.inode || stat.size < offset as u64 {
                    tx.execute("DELETE FROM usage_buckets WHERE file_id = ?1", [id])?;
                    tx.execute("DELETE FROM usage_seen WHERE file_id = ?1", [id])?;
                    tx.execute(
                        "UPDATE usage_files SET read_offset = 0, context = '', partial_size = -1 \
                         WHERE id = ?1",
                        [id],
                    )?;
                }
                tx.execute(
                    "UPDATE usage_files SET inode = ?2, size = ?3, mtime_ms = ?4 WHERE id = ?1",
                    params![id, stat.inode as i64, stat.size as i64, stat.mtime_ms],
                )?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO usage_files (tool, path, inode, size, mtime_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        stat.tool.as_str(),
                        stat.path,
                        stat.inode as i64,
                        stat.size as i64,
                        stat.mtime_ms
                    ],
                )?;
                tx.last_insert_rowid()
            }
        };
        let file = tx.query_row(
            "SELECT id, tool, path, inode, size, read_offset, context FROM usage_files WHERE id = ?1",
            [id],
            read_file,
        )??;
        tx.commit()?;
        Ok(file)
    }

    /// Files missing from the latest walk stop counting as unread, so the
    /// scan can finish. Their buckets stay.
    pub fn usage_settle_missing(&self, present: &[i64]) -> Result<()> {
        self.conn.execute(
            "UPDATE usage_files SET size = read_offset \
             WHERE read_offset < size AND id NOT IN (SELECT value FROM json_each(?1))",
            [serde_json::to_string(present)?],
        )?;
        Ok(())
    }

    pub fn usage_pending(&self) -> Result<Vec<UsageFile>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, tool, path, inode, size, read_offset, context FROM usage_files \
             WHERE read_offset < size AND size <> partial_size ORDER BY mtime_ms DESC, id",
        )?;
        let rows = stmt.query_map([], read_file)?;
        rows.map(|r| r?).collect()
    }

    /// Notes that a read reached the end of a file of `size` bytes on a line
    /// with no newline yet. Until the file grows, it counts as read.
    pub fn usage_set_partial(&self, file_id: i64, size: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE usage_files SET partial_size = ?2 WHERE id = ?1",
            params![file_id, size as i64],
        )?;
        Ok(())
    }

    /// Counts each event once across every file, then moves the file's
    /// offset. Returns how many events were new.
    pub fn usage_apply(&mut self, chunk: &UsageChunk) -> Result<u32> {
        let tx = self.conn.transaction()?;
        let mut counted = 0;
        {
            let mut seen =
                tx.prepare("INSERT OR IGNORE INTO usage_seen (hash, file_id) VALUES (?1, ?2)")?;
            let mut add = tx.prepare(
                "INSERT INTO usage_buckets (file_id, session, model, slot, input, cache_read, \
                 cache_write_5m, cache_write_1h, output, reasoning) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                 ON CONFLICT (file_id, session, model, slot) DO UPDATE SET \
                 input = input + excluded.input, cache_read = cache_read + excluded.cache_read, \
                 cache_write_5m = cache_write_5m + excluded.cache_write_5m, \
                 cache_write_1h = cache_write_1h + excluded.cache_write_1h, \
                 output = output + excluded.output, reasoning = reasoning + excluded.reasoning",
            )?;
            for e in &chunk.events {
                if seen.execute(params![dedupe_hash(e.tool, &e.key), chunk.file_id])? == 0 {
                    continue;
                }
                let t = &e.tokens;
                add.execute(params![
                    chunk.file_id,
                    e.session,
                    e.model,
                    e.at_ms.div_euclid(SLOT_MS),
                    t.input as i64,
                    t.cache_read as i64,
                    t.cache_write_5m as i64,
                    t.cache_write_1h as i64,
                    t.output as i64,
                    t.reasoning as i64,
                ])?;
                counted += 1;
            }
        }
        tx.execute(
            "UPDATE usage_files SET read_offset = ?2, context = ?3 WHERE id = ?1",
            params![chunk.file_id, chunk.offset as i64, chunk.context],
        )?;
        tx.commit()?;
        Ok(counted)
    }

    pub fn usage_progress(&self) -> Result<Vec<ScanProgress>> {
        let mut stmt = self.conn.prepare(
            "SELECT tool, SUM(CASE WHEN size = partial_size THEN size ELSE MIN(read_offset, size) END), \
             SUM(size) FROM usage_files \
             GROUP BY tool ORDER BY tool",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        rows.map(|r| {
            let (tool, done, total) = r?;
            Ok(ScanProgress {
                tool: parse_tool(&tool)?,
                done_bytes: done as u64,
                total_bytes: total as u64,
            })
        })
        .collect()
    }

    /// The first logged usage or the first finished Crew run, whichever is
    /// older: a run whose logs are gone still counts from Crew's record.
    pub fn usage_first_ms(&self) -> Result<Option<i64>> {
        let slot: Option<i64> =
            self.conn
                .query_row("SELECT MIN(slot) FROM usage_buckets", [], |r| r.get(0))?;
        let run: Option<i64> = self.conn.query_row(
            "SELECT MIN(ended_at) FROM runs WHERE ended_at IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        Ok(match (slot.map(|s| s * SLOT_MS), run) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }
}

fn read_file(r: &rusqlite::Row) -> rusqlite::Result<Result<UsageFile>> {
    let tool: String = r.get(1)?;
    let file = UsageFile {
        id: r.get(0)?,
        tool: Tool::Claude,
        path: r.get(2)?,
        inode: r.get::<_, i64>(3)? as u64,
        size: r.get::<_, i64>(4)? as u64,
        offset: r.get::<_, i64>(5)? as u64,
        context: r.get(6)?,
    };
    Ok(parse_tool(&tool).map(|tool| UsageFile { tool, ..file }))
}
