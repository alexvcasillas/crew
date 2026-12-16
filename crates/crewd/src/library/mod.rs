mod cache;
mod fetch;
mod skills;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crew_library::{Index, IndexEntry, version_at_least};
use crew_proto::{LIBRARY_UNREACHABLE, LibraryIndexInfo};

use self::cache::Cache;
pub use self::fetch::{CurlFetcher, FetchError, Fetcher, LibrarySource, local_url};
pub use self::skills::SkillRoots;
use crate::service::log;

const FRESH_MS: i64 = 3_600_000;
const SHA_ACCEPT: &str = "application/vnd.github.sha";

pub type NowMs = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What the library reads from and writes to. `None` is the real thing: curl, GitHub, the CLIs'
/// homes and the system clock.
#[derive(Clone, Default)]
pub struct LibraryOptions {
    pub fetcher: Option<Arc<dyn Fetcher>>,
    pub source: Option<LibrarySource>,
    pub skill_roots: Option<SkillRoots>,
    pub now_ms: Option<NowMs>,
}

impl std::fmt::Debug for LibraryOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryOptions")
            .field("fetcher", &self.fetcher)
            .field("source", &self.source)
            .field("skill_roots", &self.skill_roots)
            .finish_non_exhaustive()
    }
}

pub(crate) struct Library {
    fetcher: Arc<dyn Fetcher>,
    source: LibrarySource,
    #[allow(dead_code)]
    skill_roots: SkillRoots,
    cache: Cache,
    now_ms: NowMs,
    /// One fetch of the index at a time.
    fetching: Mutex<()>,
}

fn system_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn default_roots(claude_home: Option<&Path>) -> SkillRoots {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_default();
    SkillRoots {
        claude: claude_home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join(".claude")),
        codex: std::env::var_os("CODEX_HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex")),
    }
}

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn shown(items: Vec<IndexEntry>) -> Vec<IndexEntry> {
    let running = env!("CARGO_PKG_VERSION");
    items
        .into_iter()
        .filter(|e| {
            e.min_crew
                .as_deref()
                .is_none_or(|m| version_at_least(running, m))
        })
        .collect()
}

impl Library {
    pub(crate) fn new(
        opts: LibraryOptions,
        crew_home: &Path,
        claude_home: Option<&Path>,
    ) -> Library {
        Library {
            fetcher: opts.fetcher.unwrap_or_else(|| Arc::new(CurlFetcher)),
            source: opts.source.unwrap_or_default(),
            skill_roots: opts
                .skill_roots
                .unwrap_or_else(|| default_roots(claude_home)),
            cache: Cache::new(crew_home.join("library")),
            now_ms: opts.now_ms.unwrap_or_else(|| Arc::new(system_now_ms)),
            fetching: Mutex::new(()),
        }
    }

    fn now(&self) -> i64 {
        (self.now_ms)()
    }

    fn raw_url(&self, sha: &str, path: &str) -> String {
        format!("{}/{sha}/library/{path}", self.source.raw_base)
    }

    fn fetch_index(&self) -> Result<(String, Vec<u8>, Index), String> {
        let sha = self
            .fetcher
            .get(&self.source.commit_url, Some(SHA_ACCEPT))
            .map_err(|e| format!("the commit: {e}"))?;
        let sha = String::from_utf8_lossy(&sha).trim().to_string();
        if !is_sha(&sha) {
            return Err("the commit isn't a sha".into());
        }
        let bytes = self
            .fetcher
            .get(&self.raw_url(&sha, "index.json"), None)
            .map_err(|e| format!("the index: {e}"))?;
        let index: Index = serde_json::from_slice(&bytes).map_err(|e| format!("the index: {e}"))?;
        Ok((sha, bytes, index))
    }

    /// The index at one commit of `main`, from the cache when it is under an hour old or GitHub
    /// can't be reached.
    pub(crate) fn index(&self, refresh: bool) -> Result<LibraryIndexInfo, String> {
        let _one = self.fetching.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.now();
        let cached = self.cache.load();
        if !refresh
            && let Some(c) = &cached
            && (0..FRESH_MS).contains(&(now - c.fetched_at_ms))
        {
            return Ok(info(
                c.commit.clone(),
                c.fetched_at_ms,
                false,
                c.index.items.clone(),
            ));
        }
        match self.fetch_index() {
            Ok((sha, bytes, index)) => {
                if let Err(e) = self.cache.save(&sha, &bytes, now) {
                    log(format!("couldn't save the library index: {e}"));
                }
                Ok(info(sha, now, false, index.items))
            }
            Err(e) => {
                log(format!("couldn't read the library: {e}"));
                let c = cached.ok_or_else(|| LIBRARY_UNREACHABLE.to_string())?;
                Ok(info(c.commit, c.fetched_at_ms, true, c.index.items))
            }
        }
    }
}

fn info(
    commit: String,
    fetched_at_ms: i64,
    from_cache: bool,
    items: Vec<IndexEntry>,
) -> LibraryIndexInfo {
    LibraryIndexInfo {
        commit,
        fetched_at_ms,
        from_cache,
        items: shown(items),
    }
}

impl crate::service::Service {
    pub(crate) async fn library_request(&self, req: crew_proto::Request) -> crate::service::Reply {
        use crew_proto::Request;
        let svc = self.clone();
        let out = tokio::task::spawn_blocking(move || {
            let Some(lib) = svc.library() else {
                return Err(LIBRARY_UNREACHABLE.to_string());
            };
            match req {
                Request::LibraryIndex { refresh } => crate::service::json(lib.index(refresh)?),
                _ => unreachable!("not a library request"),
            }
        })
        .await;
        out.unwrap_or_else(|e| Err(format!("The task ended: {e}")))
    }
}
