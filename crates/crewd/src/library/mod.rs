mod cache;
mod fetch;
mod skills;
mod teams;
mod updates;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crew_library::{
    Index, IndexEntry, Kind, MAX_FILE_BYTES, SkillFile, SkillPart, safe_relative_path, sha256_hex,
    skill_hash, version_at_least,
};
use crew_proto::{
    LIBRARY_UNREACHABLE, LibraryContents, LibraryFileText, LibraryIndexInfo,
    library_download_failed,
};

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
    skill_roots: SkillRoots,
    cache: Cache,
    now_ms: NowMs,
    /// One fetch of the index at a time.
    fetching: Mutex<()>,
    /// One skill install at a time, so two never write `installed.json` at once.
    installing: Mutex<()>,
}

fn system_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn default_roots(claude_home: Option<&Path>, codex_home: Option<&Path>) -> SkillRoots {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_default();
    roots_in(&home, codex_home, claude_home)
}

/// agy reads `~/.gemini/config/skills`, not Claude's folder.
fn roots_in(home: &Path, codex_home: Option<&Path>, claude_home: Option<&Path>) -> SkillRoots {
    SkillRoots {
        claude: claude_home.map_or_else(|| home.join(".claude"), Path::to_path_buf),
        codex: codex_home.map_or_else(|| home.join(".codex"), Path::to_path_buf),
        gemini: home.join(".gemini/config"),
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
        .map(|mut e| {
            // The index may only add the mark: any file but Markdown runs code.
            if e.kind == Kind::Skill && e.files.iter().any(|f| !f.path.ends_with(".md")) {
                e.runs_code = true;
            }
            e
        })
        .collect()
}

impl Library {
    /// Where agy reads your skills from, under `skills/`.
    pub(crate) fn gemini_root(&self) -> &Path {
        &self.skill_roots.gemini
    }

    pub(crate) fn new(
        opts: LibraryOptions,
        crew_home: &Path,
        claude_home: Option<&Path>,
        codex_home: Option<&Path>,
    ) -> Library {
        Library {
            fetcher: opts.fetcher.unwrap_or_else(|| Arc::new(CurlFetcher)),
            source: opts.source.unwrap_or_default(),
            skill_roots: opts
                .skill_roots
                .unwrap_or_else(|| default_roots(claude_home, codex_home)),
            cache: Cache::new(crew_home.join("library")),
            now_ms: opts.now_ms.unwrap_or_else(|| Arc::new(system_now_ms)),
            fetching: Mutex::new(()),
            installing: Mutex::new(()),
        }
    }

    pub(crate) fn now(&self) -> i64 {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LibraryError {
    Unreachable,
    NotFound,
    /// The item's display name.
    Download(String),
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LibraryError::Unreachable => f.write_str(LIBRARY_UNREACHABLE),
            LibraryError::NotFound => f.write_str("That isn't in the library any more."),
            LibraryError::Download(name) => f.write_str(&library_download_failed(name)),
        }
    }
}

impl From<LibraryError> for String {
    fn from(e: LibraryError) -> String {
        e.to_string()
    }
}

pub(crate) fn plain_slug(slug: &str) -> bool {
    !slug.is_empty()
        && !slug.starts_with('-')
        && slug
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// Every rule an entry's file list must pass before anything is fetched.
fn entry_is_safe(e: &IndexEntry) -> bool {
    if !plain_slug(&e.slug)
        || e.files.is_empty()
        || !cache::is_sha256(&e.hash)
        || !e.files.iter().all(|f| cache::is_sha256(&f.sha256))
    {
        return false;
    }
    let paths_ok = e.files.iter().all(|f| {
        safe_relative_path(&f.path)
            && f.bytes <= MAX_FILE_BYTES as u64
            && match e.kind {
                Kind::Agent => f.path == format!("agents/{}.md", e.slug),
                Kind::Team => f.path == format!("teams/{}.json", e.slug),
                Kind::Skill => f
                    .path
                    .strip_prefix(&format!("skills/{}/", e.slug))
                    .is_some_and(|rest| !rest.is_empty()),
            }
    });
    let mut paths: Vec<&str> = e.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable();
    paths.dedup();
    let unique = paths.len() == e.files.len();
    let hash_ok = match e.kind {
        Kind::Skill => {
            e.hash == skill_hash(&e.files)
                && e.files
                    .iter()
                    .any(|f| f.path == format!("skills/{}/SKILL.md", e.slug))
        }
        _ => e.files.len() == 1 && e.hash == e.files[0].sha256,
    };
    paths_ok && unique && hash_ok
}

/// Whether one file of a skill runs code, by the same rule as `library-check`.
pub(crate) fn file_runs_code(kind: Kind, path: &str, bytes: &[u8]) -> bool {
    kind == Kind::Skill
        && crew_library::runs_code(&SkillFile {
            slug: String::new(),
            name: String::new(),
            description: String::new(),
            category: None,
            min_crew: None,
            based_on: None,
            files: vec![SkillPart {
                path: path.to_string(),
                bytes: bytes.to_vec(),
            }],
        })
}

impl Library {
    /// The entry in the saved index, fetching the index first when there is none.
    pub(crate) fn entry(
        &self,
        kind: Kind,
        slug: &str,
    ) -> Result<(String, IndexEntry), LibraryError> {
        let cached = match self.cache.load() {
            Some(c) => c,
            None => {
                self.index(false).map_err(|_| LibraryError::Unreachable)?;
                self.cache.load().ok_or(LibraryError::Unreachable)?
            }
        };
        let entry = shown(cached.index.items)
            .into_iter()
            .find(|e| e.kind == kind && e.slug == slug)
            .ok_or(LibraryError::NotFound)?;
        Ok((cached.commit, entry))
    }

    /// Every file of the entry at `commit`, each checked against the index. Nothing is kept
    /// unless it matched.
    pub(crate) fn fetch_verified(
        &self,
        commit: &str,
        entry: &IndexEntry,
    ) -> Result<Vec<(String, Vec<u8>)>, LibraryError> {
        let failed = || LibraryError::Download(entry.name.clone());
        if !entry_is_safe(entry) || !is_sha(commit) {
            return Err(failed());
        }
        let mut out = Vec::with_capacity(entry.files.len());
        for f in &entry.files {
            let bytes = match self.cache.file(&f.sha256, f.bytes) {
                Some(bytes) => bytes,
                None => {
                    let bytes = self
                        .fetcher
                        .get(&self.raw_url(commit, &f.path), None)
                        .map_err(|e| {
                            log(format!("couldn't download {}: {e}", f.path));
                            failed()
                        })?;
                    if bytes.len() as u64 != f.bytes || sha256_hex(&bytes) != f.sha256 {
                        log(format!("{} doesn't match the library index", f.path));
                        return Err(failed());
                    }
                    if let Err(e) = self.cache.keep_file(&f.sha256, &bytes) {
                        log(format!("couldn't keep {}: {e}", f.path));
                    }
                    bytes
                }
            };
            if bytes.len() as u64 != f.bytes {
                return Err(failed());
            }
            out.push((f.path.clone(), bytes));
        }
        Ok(out)
    }

    pub(crate) fn contents(&self, kind: Kind, slug: &str) -> Result<LibraryContents, LibraryError> {
        let (commit, mut entry) = self.entry(kind, slug)?;
        let files = self.fetch_verified(&commit, &entry)?;
        let mut texts = Vec::with_capacity(files.len());
        for (path, bytes) in files {
            let runs_code = file_runs_code(kind, &path, &bytes);
            let text =
                String::from_utf8(bytes).map_err(|_| LibraryError::Download(entry.name.clone()))?;
            texts.push(LibraryFileText {
                path,
                text,
                runs_code,
            });
        }
        if kind == Kind::Skill {
            entry.runs_code = texts.iter().any(|f| f.runs_code);
        }
        Ok(LibraryContents {
            entry,
            files: texts,
        })
    }
}

impl Library {
    pub(crate) fn install_skill(
        &self,
        slug: &str,
        runtimes: &[crew_core::agent::Runtime],
        name: Option<&str>,
        replace: bool,
        seen_hash: &str,
        progress: &mut dyn FnMut(&str, u32, u32),
    ) -> Result<Vec<crew_proto::InstalledSkill>, String> {
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(slug);
        if !skills::valid_name(name) {
            return Err("A skill name uses lowercase letters, digits and dashes.".into());
        }
        if runtimes.is_empty() {
            return Err("Pick a CLI to install it for.".into());
        }
        let (commit, entry) = self.entry(Kind::Skill, slug)?;
        if seen_hash != entry.hash {
            return Err(crew_proto::LIBRARY_CHANGED.into());
        }
        let prefix = format!("skills/{slug}/");
        let files: Vec<(String, Vec<u8>)> = self
            .fetch_verified(&commit, &entry)?
            .into_iter()
            .map(|(path, bytes)| {
                (
                    path.strip_prefix(&prefix).unwrap_or(&path).to_string(),
                    bytes,
                )
            })
            .collect();
        let _one = self
            .installing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        skills::install(
            &self.skill_roots,
            &self.cache.manifest_path(),
            &self.cache.staging(),
            runtimes,
            replace,
            &skills::SkillToInstall {
                slug,
                hash: &entry.hash,
                name,
                files: &files,
            },
            progress,
        )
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
    /// Each file written is told to `progress` as a [`crew_proto::ServerMsg::LibrarySkillFile`].
    pub(crate) async fn install_library_skill(
        &self,
        slug: String,
        runtimes: Vec<crew_core::agent::Runtime>,
        name: Option<String>,
        replace: bool,
        hash: String,
        progress: tokio::sync::mpsc::Sender<crew_proto::ServerMsg>,
    ) -> crate::service::Reply {
        let svc = self.clone();
        let out = tokio::task::spawn_blocking(move || {
            let lib = svc.library().ok_or(LIBRARY_UNREACHABLE)?;
            let installed = lib.install_skill(
                &slug,
                &runtimes,
                name.as_deref(),
                replace,
                &hash,
                &mut |path, index, total| {
                    let _ = progress.blocking_send(crew_proto::ServerMsg::LibrarySkillFile {
                        slug: slug.clone(),
                        path: path.to_string(),
                        index,
                        total,
                    });
                },
            )?;
            crate::service::json(installed)
        })
        .await;
        out.unwrap_or_else(|e| Err(format!("The task ended: {e}")))
    }

    pub(crate) async fn library_request(&self, req: crew_proto::Request) -> crate::service::Reply {
        use crate::service::json;
        use crew_proto::Request;
        let svc = self.clone();
        let out = tokio::task::spawn_blocking(move || {
            let Some(lib) = svc.library() else {
                return Err(LIBRARY_UNREACHABLE.to_string());
            };
            match req {
                Request::LibraryIndex { refresh } => {
                    let info = lib.index(refresh)?;
                    let later = svc.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Some(lib) = later.library() {
                            later.prefetch_updates(lib);
                        }
                    });
                    json(info)
                }
                Request::LibraryItem { kind, slug } => json(lib.contents(kind, &slug)?),
                Request::AddLibraryAgent {
                    slug,
                    name,
                    runtime,
                    model,
                    permission_mode,
                    bundled,
                    hash,
                } => json(svc.add_library_agent(
                    lib,
                    updates::NewAgent {
                        slug,
                        name,
                        runtime,
                        model,
                        permission_mode,
                        bundled,
                        hash,
                    },
                )?),
                Request::LibraryUpdates => json(svc.library_updates(lib)?),
                Request::ApplyLibraryUpdate {
                    agent,
                    replace_edits,
                    hash,
                } => json(svc.apply_library_update(lib, agent, replace_edits, &hash)?),
                Request::KeepLibraryVersion { agent, hash } => {
                    json(svc.keep_library_version(lib, agent, &hash)?)
                }
                Request::LibrarySkillFolders => json(lib.skill_roots.folders()),
                Request::TeamTemplates => json(svc.team_templates()?),
                Request::AddLibraryTeam { slug, members } => {
                    json(svc.add_library_team(lib, &slug, members)?)
                }
                Request::ResolveTeam { agents } => json(svc.resolve_team(lib, &agents)?),
                _ => unreachable!("not a library request"),
            }
        })
        .await;
        out.unwrap_or_else(|e| Err(format!("The task ended: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::roots_in;

    #[test]
    fn skill_folders_follow_each_clis_home() {
        let home = Path::new("/h");
        let plain = roots_in(home, None, None);
        assert_eq!(plain.claude, Path::new("/h/.claude"));
        assert_eq!(plain.codex, Path::new("/h/.codex"));
        assert_eq!(plain.gemini, Path::new("/h/.gemini/config"));
        let moved = roots_in(home, Some(Path::new("/c")), Some(Path::new("/k")));
        assert_eq!(moved.codex, Path::new("/c"));
        assert_eq!(moved.claude, Path::new("/k"));
    }
}
