//! `<crew home>/library/`: `commit`, `index.json`, `fetched_at` and `files/<sha256>`.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::DirBuilderExt as _;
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

    pub(crate) fn manifest_path(&self) -> PathBuf {
        self.dir.join("installed.json")
    }

    /// A file checked earlier, checked again before it's used.
    pub(crate) fn file(&self, sha256: &str) -> Option<Vec<u8>> {
        let bytes = fs::read(self.dir.join("files").join(sha256)).ok()?;
        (crew_library::sha256_hex(&bytes) == sha256).then_some(bytes)
    }

    /// Only for bytes whose hash was just checked.
    pub(crate) fn keep_file(&self, sha256: &str, bytes: &[u8]) -> std::io::Result<()> {
        write_atomic(&self.dir.join("files").join(sha256), bytes)
    }

    pub(crate) fn load(&self) -> Option<Cached> {
        let commit = fs::read_to_string(self.dir.join("commit")).ok()?;
        let index = serde_json::from_slice(&fs::read(self.dir.join("index.json")).ok()?).ok()?;
        let fetched_at_ms = fs::read_to_string(self.dir.join("fetched_at"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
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
