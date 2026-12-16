//! `<crew home>/library/`: `commit`, `index.json`, `fetched_at` and `files/<sha256>`.

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use crew_library::Index;

#[derive(Debug, Clone)]
pub(crate) struct Cache {
    dir: PathBuf,
}

pub(crate) struct Cached {
    pub commit: String,
    pub index: Index,
    pub fetched_at_ms: i64,
}

pub(crate) fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A regular file of at most `max` bytes, never a link, pipe or device.
pub(crate) fn read_bounded(path: &Path, max: u64) -> Option<Vec<u8>> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max).then_some(bytes)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().expect("a file in a folder");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".crew-tmp-")
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

impl Cache {
    pub(crate) fn new(dir: PathBuf) -> Cache {
        Cache { dir }
    }

    /// Skills are written here before they move into place.
    pub(crate) fn staging(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    pub(crate) fn manifest_path(&self) -> PathBuf {
        self.dir.join("installed.json")
    }

    /// A file checked earlier, checked again before it's used.
    pub(crate) fn file(&self, sha256: &str, bytes: u64) -> Option<Vec<u8>> {
        if !is_sha256(sha256) {
            return None;
        }
        let max = bytes.min(super::fetch::FILE_MAX_BYTES);
        let found = read_bounded(&self.dir.join("files").join(sha256), max)?;
        (crew_library::sha256_hex(&found) == sha256).then_some(found)
    }

    /// Only for bytes whose hash was just checked.
    pub(crate) fn keep_file(&self, sha256: &str, bytes: &[u8]) -> std::io::Result<()> {
        if !is_sha256(sha256) {
            return Err(std::io::Error::other("not a sha256"));
        }
        write_atomic(&self.dir.join("files").join(sha256), bytes)
    }

    pub(crate) fn load(&self) -> Option<Cached> {
        let text =
            |name: &str, max| String::from_utf8(read_bounded(&self.dir.join(name), max)?).ok();
        let commit = text("commit", 64)?;
        let index = serde_json::from_slice(&read_bounded(
            &self.dir.join("index.json"),
            super::fetch::INDEX_MAX_BYTES,
        )?)
        .ok()?;
        let fetched_at_ms = text("fetched_at", 32)?.trim().parse().ok()?;
        Some(Cached {
            commit: commit.trim().to_string(),
            index,
            fetched_at_ms,
        })
    }

    /// `fetched_at` goes last, so a cache cut short by a crash reads as missing or old.
    pub(crate) fn save(
        &self,
        commit: &str,
        index: &[u8],
        fetched_at_ms: i64,
    ) -> std::io::Result<()> {
        let _ = fs::remove_file(self.dir.join("fetched_at"));
        write_atomic(&self.dir.join("index.json"), index)?;
        write_atomic(&self.dir.join("commit"), commit.as_bytes())?;
        write_atomic(
            &self.dir.join("fetched_at"),
            fetched_at_ms.to_string().as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_regular_file_named_by_a_sha256_is_read_and_only_up_to_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::new(dir.path().to_path_buf());
        let bytes = b"hello";
        let sha = crew_library::sha256_hex(bytes);
        cache.keep_file(&sha, bytes).unwrap();
        assert_eq!(cache.file(&sha, 5).as_deref(), Some(&bytes[..]));
        assert_eq!(cache.file(&sha, 4), None, "bigger than the index says");
        assert_eq!(cache.file(&sha.to_uppercase(), 5), None);
        assert_eq!(cache.file("../files/x", 5), None);
        let fifo_sha = "a".repeat(64);
        let fifo = dir.path().join("files").join(&fifo_sha);
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(cache.file(&fifo_sha, 5)).unwrap());
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("read a pipe");
        assert_eq!(got, None);
    }
}
