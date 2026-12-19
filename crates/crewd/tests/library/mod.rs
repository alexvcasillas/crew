//! A fake GitHub for the library, and a daemon to talk to.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use crew_library::{Index, render_index, write_index};
use crew_proto::{ClientMsg, PROTO_VERSION, Request, ServerMsg, read_frame, write_frame};
use crewd::{
    FetchError, Fetcher, LibraryOptions, LibrarySource, ServeOptions, SkillRoots, serve_until,
};
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

pub const WAIT: Duration = Duration::from_secs(20);
pub const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const COMMIT_URL: &str = "http://127.0.0.1:9/repos/crew/commits/main";
pub const RAW_BASE: &str = "http://127.0.0.1:9/raw";
pub const SHA_ACCEPT: &str = "application/vnd.github.sha";
/// 2026-12-16T00:00Z.
pub const NOW: i64 = 1_797_379_200_000;
pub const HOUR: i64 = 3_600_000;

/// Every test runs with `HOME` in a temp dir, so nothing reads or writes the real one.
pub fn fake_home() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let home = tempfile::tempdir().unwrap().keep();
        // SAFETY: set once, before any daemon or thread in this file reads it.
        unsafe { std::env::set_var("HOME", &home) };
    });
}

#[derive(Debug, Default)]
pub struct FixtureFetcher {
    pub files: Mutex<HashMap<String, Vec<u8>>>,
    pub requests: Mutex<Vec<(String, Option<String>)>>,
    offline: AtomicBool,
    /// URLs that take this long to answer.
    pub slow: Mutex<HashMap<String, Duration>>,
}

impl FixtureFetcher {
    pub fn offline(&self, yes: bool) {
        self.offline.store(yes, Ordering::SeqCst);
    }

    pub fn put(&self, url: &str, bytes: impl Into<Vec<u8>>) {
        self.files.lock().unwrap().insert(url.into(), bytes.into());
    }

    /// Serves `library/<rel>` at the fixture commit.
    pub fn put_file(&self, rel: &str, bytes: impl Into<Vec<u8>>) {
        self.put(&format!("{RAW_BASE}/{SHA}/library/{rel}"), bytes);
    }

    pub fn urls(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect()
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// Requests for anything but the commit and the index.
    pub fn file_requests(&self) -> usize {
        self.urls()
            .iter()
            .filter(|u| *u != COMMIT_URL && !u.ends_with("/library/index.json"))
            .count()
    }
}

impl Fetcher for FixtureFetcher {
    fn get(&self, url: &str, accept: Option<&str>) -> Result<Vec<u8>, FetchError> {
        self.requests
            .lock()
            .unwrap()
            .push((url.into(), accept.map(str::to_string)));
        if self.offline.load(Ordering::SeqCst) {
            return Err(FetchError::Offline);
        }
        let delay = self.slow.lock().unwrap().get(url).copied();
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
        self.files
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or(FetchError::Status(404))
    }
}

/// A copy of the repo's `library/` in a temp dir, served at [`SHA`].
pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub fetcher: Arc<FixtureFetcher>,
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Fixture {
    pub fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library"),
            &dir.path().join("library"),
        );
        let fixture = Fixture {
            dir,
            fetcher: Arc::new(FixtureFetcher::default()),
        };
        fixture.fetcher.put(COMMIT_URL, SHA);
        fixture.publish();
        fixture
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().join("library")
    }

    /// Regenerates the index and serves every file again.
    pub fn publish(&self) {
        write_index(&self.root()).unwrap();
        self.serve_all();
    }

    /// Serves the files as they are on disk, index included, without regenerating it.
    pub fn serve_all(&self) {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_string();
                    out.push((rel, std::fs::read(&path).unwrap()));
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.root(), &self.root(), &mut files);
        for (rel, bytes) in files {
            self.fetcher.put_file(&rel, bytes);
        }
    }

    pub fn index(&self) -> Index {
        serde_json::from_slice(&std::fs::read(self.root().join("index.json")).unwrap()).unwrap()
    }

    /// Serves `index` as the index, without touching the files.
    pub fn serve_index(&self, index: &Index) {
        self.fetcher.put_file("index.json", render_index(index));
    }

    pub fn edit(&self, rel: &str, f: impl FnOnce(String) -> String) {
        let path = self.root().join(rel);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, f(text)).unwrap();
    }
}

pub struct Setup {
    pub tmp: tempfile::TempDir,
    pub fixture: Fixture,
    pub now: Arc<AtomicI64>,
}

impl Setup {
    pub fn new() -> Setup {
        fake_home();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("claude")).unwrap();
        std::fs::create_dir_all(tmp.path().join("codex")).unwrap();
        Setup {
            tmp,
            fixture: Fixture::new(),
            now: Arc::new(AtomicI64::new(NOW)),
        }
    }

    pub fn home(&self) -> PathBuf {
        self.tmp.path().join("crew")
    }

    pub fn claude(&self) -> PathBuf {
        self.tmp.path().join("claude")
    }

    pub fn codex(&self) -> PathBuf {
        self.tmp.path().join("codex")
    }

    pub fn gemini(&self) -> PathBuf {
        self.tmp.path().join("gemini")
    }

    pub fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }

    pub fn options(&self) -> ServeOptions {
        let now = self.now.clone();
        ServeOptions {
            no_title_runs: true,
            crew_mcp_bin: None,
            library: LibraryOptions {
                fetcher: Some(self.fixture.fetcher.clone()),
                source: Some(LibrarySource {
                    commit_url: COMMIT_URL.into(),
                    raw_base: RAW_BASE.into(),
                }),
                skill_roots: Some(SkillRoots {
                    claude: self.claude(),
                    codex: self.codex(),
                    gemini: self.gemini(),
                }),
                now_ms: Some(Arc::new(move || now.load(Ordering::SeqCst))),
            },
            ..Default::default()
        }
    }

    pub async fn start(&self) -> Daemon {
        Daemon::start(&self.home(), self.options()).await
    }
}

pub struct Daemon {
    stop: Option<oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<anyhow::Result<()>>,
    home: PathBuf,
}

impl Daemon {
    pub async fn start(home: &Path, opts: ServeOptions) -> Daemon {
        let (stop, stop_rx) = oneshot::channel::<()>();
        let path = home.to_path_buf();
        let server = tokio::spawn(async move {
            serve_until(&path, opts, async {
                let _ = stop_rx.await;
            })
            .await
        });
        let sock = home.join("crewd.sock");
        timeout(WAIT, async {
            while UnixStream::connect(&sock).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("crewd did not start");
        Daemon {
            stop: Some(stop),
            server,
            home: home.to_path_buf(),
        }
    }

    pub async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        timeout(WAIT, self.server)
            .await
            .expect("crewd did not stop")
            .unwrap()
            .unwrap();
    }

    pub async fn client(&self) -> Client {
        let mut c = Client {
            stream: UnixStream::connect(self.home.join("crewd.sock"))
                .await
                .unwrap(),
            next_id: 1,
            pending: Vec::new(),
        };
        c.call(Request::Hello {
            version: PROTO_VERSION,
        })
        .await
        .unwrap();
        c
    }
}

pub struct Client {
    stream: UnixStream,
    next_id: u64,
    pub pending: Vec<ServerMsg>,
}

impl Client {
    pub async fn read(&mut self) -> ServerMsg {
        timeout(WAIT, read_frame(&mut self.stream))
            .await
            .expect("timed out waiting for crewd")
            .unwrap()
            .expect("connection closed")
    }

    pub async fn call(&mut self, req: Request) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &ClientMsg::Request { id, req })
            .await
            .unwrap();
        loop {
            match self.read().await {
                ServerMsg::Response { id: got, result } if got == id => return result,
                other => self.pending.push(other),
            }
        }
    }

    pub async fn ok<T: serde::de::DeserializeOwned>(&mut self, req: Request) -> T {
        serde_json::from_value(self.call(req).await.unwrap()).unwrap()
    }
}

/// The hash the repo's library gives `slug`, as a preview would show it.
pub fn library_hash(slug: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library/index.json");
    let index: Index = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    index
        .items
        .into_iter()
        .find(|e| e.slug == slug)
        .unwrap()
        .hash
}
