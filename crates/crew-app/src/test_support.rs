use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crew_proto::{ClientMsg, PROTO_VERSION, ServerMsg, read_frame, write_frame};

/// Short path, so its socket stays under the Unix path limit: in `TMPDIR` when that is short, else `/tmp`.
pub fn short_home() -> tempfile::TempDir {
    let tmp = std::env::temp_dir();
    let tmp = if tmp.as_os_str().len() <= 32 {
        tmp
    } else {
        PathBuf::from("/tmp")
    };
    tempfile::Builder::new()
        .prefix("crew")
        .tempdir_in(tmp)
        .unwrap()
}

/// Stopped and joined on drop.
pub struct Daemon {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Daemon {
    /// Agents can't run: there is no `claude`.
    pub fn start(home: PathBuf) -> Self {
        Self::start_with(home, PathBuf::from("/nonexistent/claude"))
    }

    pub fn start_with(home: PathBuf, claude_bin: PathBuf) -> Self {
        Self::start_with_options(
            home,
            crewd::ServeOptions {
                no_title_runs: true,
                claude_bin: Some(claude_bin),
                ..Default::default()
            },
        )
    }

    pub fn start_with_gh(home: PathBuf, claude_bin: PathBuf, gh: PathBuf) -> Self {
        Self::start_with_options(
            home,
            crewd::ServeOptions {
                no_title_runs: true,
                claude_bin: Some(claude_bin),
                gh_bin: Some(gh),
                ..Default::default()
            },
        )
    }

    /// Like [`Daemon::start_with`], with more settings. crew-mcp is always
    /// off, and Codex too unless `opts` names a fake one.
    pub fn start_with_options(home: PathBuf, opts: crewd::ServeOptions) -> Self {
        Self::start_inner(home, opts, None)
    }

    /// Like [`Daemon::start_with_options`], with `crew_mcp` as Crew's MCP server.
    pub fn start_with_crew_mcp(
        home: PathBuf,
        opts: crewd::ServeOptions,
        crew_mcp: PathBuf,
    ) -> Self {
        Self::start_inner(home, opts, Some(crew_mcp))
    }

    fn start_inner(home: PathBuf, opts: crewd::ServeOptions, crew_mcp: Option<PathBuf>) -> Self {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let serve_home = home.clone();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                let opts = crewd::ServeOptions {
                    codex_bin: opts
                        .codex_bin
                        .clone()
                        .or_else(|| Some(PathBuf::from("/nonexistent/codex"))),
                    grok_bin: opts
                        .grok_bin
                        .clone()
                        .or_else(|| Some(PathBuf::from("/nonexistent/grok"))),
                    agy_bin: opts
                        .agy_bin
                        .clone()
                        .or_else(|| Some(PathBuf::from("/nonexistent/agy"))),
                    crew_mcp_bin: crew_mcp,
                    // Never the real gh.
                    gh_bin: opts
                        .gh_bin
                        .clone()
                        .or_else(|| Some(PathBuf::from("/nonexistent/gh"))),
                    // Never GitHub, and never the real skill folders.
                    library: crewd::LibraryOptions {
                        fetcher: opts
                            .library
                            .fetcher
                            .clone()
                            .or_else(|| Some(std::sync::Arc::new(Offline))),
                        skill_roots: opts.library.skill_roots.clone().or_else(|| {
                            Some(crewd::SkillRoots {
                                claude: PathBuf::from("/nonexistent/claude-home"),
                                codex: PathBuf::from("/nonexistent/codex-home"),
                                gemini: PathBuf::from("/nonexistent/gemini-home"),
                            })
                        }),
                        ..opts.library.clone()
                    },
                    ..opts
                };
                let shutdown = async move {
                    let _ = stopped.await;
                };
                crewd::serve_until(&serve_home, opts, shutdown)
                    .await
                    .unwrap();
            });
        });
        let socket = home.join("crewd.sock");
        let started = Instant::now();
        while !answers_hello(&socket) {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "crewd did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

/// crewd listens before it clears out leftover folders, and answers only after that. A test that
/// makes a folder as soon as it can connect may see it deleted.
fn answers_hello(socket: &Path) -> bool {
    let hello = async {
        let mut stream = tokio::net::UnixStream::connect(socket).await.ok()?;
        let req = crew_proto::Request::Hello {
            version: PROTO_VERSION,
        };
        write_frame(&mut stream, &ClientMsg::Request { id: 0, req })
            .await
            .ok()?;
        read_frame::<_, ServerMsg>(&mut stream).await.ok()?
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), hello).await })
        .is_ok_and(|answer| answer.is_some())
}

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Answers one client's `Hello` as a crewd speaking protocol `theirs` would. Join it after the client is done.
pub fn refuse_hello(socket: &Path, theirs: u32) -> JoinHandle<()> {
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::from_std(listener).unwrap();
            let (mut stream, _) = listener.accept().await.unwrap();
            let Some(ClientMsg::Request { id, .. }) = read_frame(&mut stream).await.unwrap() else {
                panic!("no hello");
            };
            let refused = ServerMsg::Response {
                id,
                result: Err(format!(
                    "crewd speaks protocol {theirs}, client speaks {PROTO_VERSION}. Restart crewd."
                )),
            };
            write_frame(&mut stream, &refused).await.unwrap();
        });
    })
}

#[allow(dead_code)]
pub fn always_refuse_hello(socket: &Path, theirs: u32) {
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::from_std(listener).unwrap();
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let Ok(Some(ClientMsg::Request { id, .. })) = read_frame(&mut stream).await
                    else {
                        return;
                    };
                    let refused = ServerMsg::Response {
                        id,
                        result: Err(format!(
                            "crewd speaks protocol {theirs}, client speaks {PROTO_VERSION}. Restart crewd."
                        )),
                    };
                    let _ = write_frame(&mut stream, &refused).await;
                });
            }
        });
    });
}

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crew-core/tests/fixtures/claude")
        .join(name)
}

/// Runs the shell script `run` as an agent; answers `--version` at once.
pub fn fake_claude(dir: &Path, run: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("claude.sh");
    let body = format!(
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo '9.9.9 (Claude Code)'; exit 0;;\n  auth) exit 0;;\nesac\n{run}\n"
    );
    std::fs::write(&bin, body).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// A copy in `dir` of the fake `gh` of crewd's tests. It answers from,
/// and logs to, `dir/state`.
pub fn fake_gh(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crewd/tests/fake/gh.sh");
    let bin = dir.join("gh.sh");
    std::fs::copy(from, &bin).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(dir.join("state")).unwrap();
    bin
}

/// The scripted stand-in for `codex app-server` in crew-core's tests.
pub fn fake_app_server() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../crew-core/tests/fake/codex_app_server.py")
}

/// `login status` exits with `login_exit`. An app-server started in `run_dir` plays
/// `run-<n>.json` for the n-th run; one started anywhere else plays `models.json`.
pub fn fake_codex(dir: &Path, run_dir: &Path, login_exit: i32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("codex");
    let d = dir.display();
    let run_dir = run_dir.canonicalize().unwrap();
    let body = format!(
        "#!/bin/sh
         case \"$1\" in
         --version) echo 'codex-cli 0.165.0' ;;
         login) exit {login_exit} ;;
         app-server)
           here=$(pwd -P)
           if [ \"$here\" = '{run}' ]; then
             n=$(cat '{d}/runs' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{d}/runs'
             exec python3 '{fake}' '{d}/run-'$n'.json'
           fi
           exec python3 '{fake}' '{d}/models.json' ;;
         *) exit 2 ;;
         esac
",
        run = run_dir.display(),
        fake = fake_app_server().display(),
    );
    std::fs::write(&bin, body).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

pub fn recording_proxy(
    front: &Path,
    back: PathBuf,
) -> std::sync::Arc<std::sync::Mutex<Vec<crew_proto::Request>>> {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = std::os::unix::net::UnixListener::bind(front).unwrap();
    listener.set_nonblocking(true).unwrap();
    let kept = seen.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::from_std(listener).unwrap();
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = tokio::net::UnixStream::connect(&back).await else {
                    continue;
                };
                let (mut client_rd, mut client_wr) = client.into_split();
                let (mut server_rd, mut server_wr) = server.into_split();
                let kept = kept.clone();
                tokio::spawn(async move {
                    while let Ok(Some(msg)) = read_frame::<_, ClientMsg>(&mut client_rd).await {
                        let ClientMsg::Request { req, .. } = &msg;
                        kept.lock().unwrap().push(req.clone());
                        if write_frame(&mut server_wr, &msg).await.is_err() {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut server_rd, &mut client_wr).await;
                });
            }
        });
    });
    seen
}

/// While `failing` is set, `ChannelOverview` is answered with an error here. Counts those requests.
pub fn failing_overview_proxy(
    front: &Path,
    back: PathBuf,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    failing_proxy(front, back, |req| {
        matches!(req, crew_proto::Request::ChannelOverview { .. })
    })
}

/// While `failing` is set, requests `which` picks are answered with an error here. Counts those requests.
pub fn failing_proxy(
    front: &Path,
    back: PathBuf,
    which: fn(&crew_proto::Request) -> bool,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let failing = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(AtomicUsize::new(0));
    let listener = std::os::unix::net::UnixListener::bind(front).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (fail, count) = (failing.clone(), asked.clone());
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::from_std(listener).unwrap();
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = tokio::net::UnixStream::connect(&back).await else {
                    continue;
                };
                let (mut client_rd, client_wr) = client.into_split();
                let (mut server_rd, mut server_wr) = server.into_split();
                let client_wr = Arc::new(tokio::sync::Mutex::new(client_wr));
                let (fail, count, to_client) = (fail.clone(), count.clone(), client_wr.clone());
                tokio::spawn(async move {
                    while let Ok(Some(msg)) = read_frame::<_, ClientMsg>(&mut client_rd).await {
                        let ClientMsg::Request { id, req } = &msg;
                        if which(req) {
                            count.fetch_add(1, Ordering::SeqCst);
                            if fail.load(Ordering::SeqCst) {
                                let refused = ServerMsg::Response {
                                    id: *id,
                                    result: Err("crewd is having a bad day.".into()),
                                };
                                let mut out = to_client.lock().await;
                                if write_frame(&mut *out, &refused).await.is_err() {
                                    break;
                                }
                                continue;
                            }
                        }
                        if write_frame(&mut server_wr, &msg).await.is_err() {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    while let Ok(Some(msg)) = read_frame::<_, ServerMsg>(&mut server_rd).await {
                        let mut out = client_wr.lock().await;
                        if write_frame(&mut *out, &msg).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
    });
    (failing, asked)
}

/// Holds project overview requests while `hold` is set (only full ones while `hold_full`);
/// records the `light` flag of each one asked, in order.
pub struct OverviewHold {
    pub hold: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub hold_full: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub fail_full: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub lights: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
}

pub fn holding_overview_proxy(front: &Path, back: PathBuf) -> OverviewHold {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let hold = Arc::new(AtomicBool::new(false));
    let hold_full = Arc::new(AtomicBool::new(false));
    let fail_full = Arc::new(AtomicBool::new(false));
    let lights = Arc::new(Mutex::new(Vec::new()));
    let listener = std::os::unix::net::UnixListener::bind(front).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (held, held_full, seen) = (hold.clone(), hold_full.clone(), lights.clone());
    let failing = fail_full.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::from_std(listener).unwrap();
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = tokio::net::UnixStream::connect(&back).await else {
                    continue;
                };
                let (mut client_rd, client_wr) = client.into_split();
                let client_wr = Arc::new(tokio::sync::Mutex::new(client_wr));
                let (mut server_rd, server_wr) = server.into_split();
                let server_wr = Arc::new(tokio::sync::Mutex::new(server_wr));
                let (held, held_full, seen) = (held.clone(), held_full.clone(), seen.clone());
                let (failing, to_client) = (failing.clone(), client_wr.clone());
                tokio::spawn(async move {
                    while let Ok(Some(msg)) = read_frame::<_, ClientMsg>(&mut client_rd).await {
                        let ClientMsg::Request { id, req } = &msg;
                        if let crew_proto::Request::ProjectOverview { light, .. } = req {
                            seen.lock().unwrap().push(*light);
                            if !*light && failing.load(Ordering::SeqCst) {
                                let refused = ServerMsg::Response {
                                    id: *id,
                                    result: Err("crewd is having a bad day.".into()),
                                };
                                let mut out = to_client.lock().await;
                                if write_frame(&mut *out, &refused).await.is_err() {
                                    break;
                                }
                                continue;
                            }
                            let (held, held_full) = (held.clone(), held_full.clone());
                            let (light, to_server) = (*light, server_wr.clone());
                            tokio::spawn(async move {
                                while held.load(Ordering::SeqCst)
                                    || (!light && held_full.load(Ordering::SeqCst))
                                {
                                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                                }
                                let mut out = to_server.lock().await;
                                write_frame(&mut *out, &msg).await.ok();
                            });
                            continue;
                        }
                        let mut out = server_wr.lock().await;
                        if write_frame(&mut *out, &msg).await.is_err() {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    while let Ok(Some(msg)) = read_frame::<_, ServerMsg>(&mut server_rd).await {
                        let mut out = client_wr.lock().await;
                        if write_frame(&mut *out, &msg).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
    });
    OverviewHold {
        hold,
        hold_full,
        fail_full,
        lights,
    }
}

#[derive(Debug)]
struct Offline;

impl crewd::Fetcher for Offline {
    fn get(&self, _url: &str, _accept: Option<&str>) -> Result<Vec<u8>, crewd::FetchError> {
        Err(crewd::FetchError::Offline)
    }
}

const SITE_COMMIT: &str = "http://127.0.0.1:9/commit";
const SITE_RAW: &str = "http://127.0.0.1:9/raw";
pub const SITE_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// A copy of the repo's `library/` served as GitHub would, read from disk on each request.
#[derive(Debug)]
pub struct LibrarySite {
    pub dir: tempfile::TempDir,
    offline: std::sync::atomic::AtomicBool,
    /// Paths under `library/` that answer 404.
    missing: std::sync::Mutex<std::collections::HashSet<String>>,
    requests: std::sync::atomic::AtomicUsize,
}

#[allow(dead_code)]
impl LibrarySite {
    pub fn new() -> std::sync::Arc<LibrarySite> {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        copy(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library"),
            &dir.path().join("library"),
        );
        std::sync::Arc::new(LibrarySite {
            dir,
            offline: Default::default(),
            missing: Default::default(),
            requests: Default::default(),
        })
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().join("library")
    }

    pub fn offline(&self, yes: bool) {
        self.offline.store(yes, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn missing(&self, rel: &str) {
        self.missing.lock().unwrap().insert(rel.into());
    }

    pub fn requests(&self) -> usize {
        self.requests.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Changes a file and regenerates the index.
    pub fn edit(&self, rel: &str, f: impl FnOnce(String) -> String) {
        let path = self.root().join(rel);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, f(text)).unwrap();
        crew_library::write_index(&self.root()).unwrap();
    }

    pub fn options(self: &std::sync::Arc<Self>) -> crewd::LibraryOptions {
        crewd::LibraryOptions {
            fetcher: Some(self.clone()),
            source: Some(crewd::LibrarySource {
                commit_url: SITE_COMMIT.into(),
                raw_base: SITE_RAW.into(),
            }),
            skill_roots: Some(crewd::SkillRoots {
                claude: self.dir.path().join("claude"),
                codex: self.dir.path().join("codex"),
                gemini: self.dir.path().join("gemini"),
            }),
            now_ms: None,
        }
    }
}

impl crewd::Fetcher for LibrarySite {
    fn get(&self, url: &str, _accept: Option<&str>) -> Result<Vec<u8>, crewd::FetchError> {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.offline.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(crewd::FetchError::Offline);
        }
        if url == SITE_COMMIT {
            return Ok(SITE_SHA.as_bytes().to_vec());
        }
        let prefix = format!("{SITE_RAW}/{SITE_SHA}/library/");
        let rel = url
            .strip_prefix(&prefix)
            .ok_or(crewd::FetchError::Status(404))?;
        if self.missing.lock().unwrap().contains(rel) {
            return Err(crewd::FetchError::Status(404));
        }
        std::fs::read(self.root().join(rel)).map_err(|_| crewd::FetchError::Status(404))
    }
}

impl Daemon {
    /// crewd reading the library from `site`, with skills installed under the site's temp dir.
    pub fn start_with_library(
        home: PathBuf,
        claude_bin: PathBuf,
        site: &std::sync::Arc<LibrarySite>,
    ) -> Self {
        Self::start_with_options(
            home,
            crewd::ServeOptions {
                no_title_runs: true,
                claude_bin: Some(claude_bin),
                library: site.options(),
                ..Default::default()
            },
        )
    }
}
