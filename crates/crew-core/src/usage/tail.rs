use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileCursor {
    pub inode: u64,
    pub offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tail {
    pub lines: Vec<Vec<u8>>,
    pub cursor: FileCursor,
    /// The file was replaced or shrank, so this read started over at 0.
    pub reset: bool,
    pub at_eof: bool,
    /// The file's size when it was read.
    pub size: u64,
}

/// Reads complete lines from `from` on, at most `max_bytes` of them unless a
/// single line is longer. A trailing half-written line is left for later.
pub fn read_tail(path: &Path, from: Option<FileCursor>, max_bytes: usize) -> std::io::Result<Tail> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    let (inode, size) = (meta.ino(), meta.len());
    let (start, reset) = match from {
        Some(c) if c.inode == inode && c.offset <= size => (c.offset, false),
        Some(_) => (0, true),
        None => (0, false),
    };
    let mut limit = max_bytes.max(1);
    loop {
        file.seek(SeekFrom::Start(start))?;
        let mut chunk = Vec::with_capacity(limit.min((size - start) as usize));
        (&mut file).take(limit as u64).read_to_end(&mut chunk)?;
        let at_eof = chunk.len() < limit || start + chunk.len() as u64 >= size;
        let Some(last_nl) = chunk.iter().rposition(|&b| b == b'\n') else {
            if at_eof {
                return Ok(Tail {
                    lines: Vec::new(),
                    cursor: FileCursor {
                        inode,
                        offset: start,
                    },
                    reset,
                    at_eof: true,
                    size,
                });
            }
            limit = limit.saturating_mul(2);
            continue;
        };
        let lines = chunk[..last_nl]
            .split(|&b| b == b'\n')
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
            .filter(|l| !l.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        let offset = start + last_nl as u64 + 1;
        return Ok(Tail {
            lines,
            cursor: FileCursor { inode, offset },
            reset,
            at_eof,
            size,
        });
    }
}
