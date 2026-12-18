use std::collections::HashSet;
use std::fmt::Debug;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crew_core::usage::{
    LimitProblem, LimitSource, ProviderLimits, Tool, jwt_expiry_ms, parse_claude_credentials,
    parse_claude_usage, parse_codex_auth, parse_codex_usage,
};

pub const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const CLAUDE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialError {
    NotFound,
    Denied,
    Malformed,
}

pub trait Credentials: Send + Sync + Debug {
    fn keychain(&self, service: &str) -> Result<String, CredentialError>;
    fn file(&self, path: &Path) -> Result<Vec<u8>, CredentialError>;
    /// Ends any read still waiting, as on a Keychain prompt, and refuses new ones.
    fn stop(&self) {}
}

#[derive(Clone, Debug)]
pub struct HttpReply {
    pub status: u16,
    pub retry_after_secs: Option<u64>,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct HttpError(pub String);

pub trait HttpGet: Send + Sync + Debug {
    fn get(&self, url: &str, headers: &[(String, String)]) -> Result<HttpReply, HttpError>;
}

#[derive(Debug)]
pub struct SecurityCli {
    binary: PathBuf,
    timeout: Duration,
    running: Mutex<HashSet<u32>>,
    stopped: AtomicBool,
}

impl Default for SecurityCli {
    fn default() -> Self {
        Self::with_binary("/usr/bin/security".into(), Duration::from_secs(30))
    }
}

impl SecurityCli {
    pub fn with_binary(binary: PathBuf, timeout: Duration) -> Self {
        SecurityCli {
            binary,
            timeout,
            running: Mutex::default(),
            stopped: AtomicBool::new(false),
        }
    }
}

impl Credentials for SecurityCli {
    fn keychain(&self, service: &str) -> Result<String, CredentialError> {
        let mut running = self.running.lock().unwrap();
        if self.stopped.load(Ordering::SeqCst) {
            return Err(CredentialError::Denied);
        }
        let mut child = Command::new(&self.binary)
            .args(["find-generic-password", "-s", service, "-w"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| CredentialError::NotFound)?;
        let pid = child.id();
        running.insert(pid);
        drop(running);
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    self.running.lock().unwrap().remove(&pid);
                    return Err(CredentialError::Denied);
                }
            }
        };
        self.running.lock().unwrap().remove(&pid);
        match status.code() {
            Some(0) => {}
            Some(44) => return Err(CredentialError::NotFound),
            _ => return Err(CredentialError::Denied),
        }
        let mut out = String::new();
        child
            .stdout
            .take()
            .ok_or(CredentialError::Malformed)?
            .read_to_string(&mut out)
            .map_err(|_| CredentialError::Malformed)?;
        Ok(out.trim_end_matches(['\r', '\n']).to_string())
    }

    fn file(&self, path: &Path) -> Result<Vec<u8>, CredentialError> {
        std::fs::read(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => CredentialError::NotFound,
            _ => CredentialError::Denied,
        })
    }

    fn stop(&self) {
        let running = self.running.lock().unwrap();
        self.stopped.store(true, Ordering::SeqCst);
        for &pid in running.iter() {
            // SAFETY: a plain syscall; the child isn't reaped yet, so the pid is still its.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
    }
}

#[derive(Debug)]
pub struct Curl {
    binary: PathBuf,
    /// Past this curl is stopped, even if its own `--max-time` didn't.
    deadline: Duration,
}

impl Default for Curl {
    fn default() -> Self {
        Self::with_binary("/usr/bin/curl".into())
    }
}

impl Curl {
    pub fn with_binary(binary: PathBuf) -> Self {
        Curl {
            binary,
            deadline: Duration::from_secs(20),
        }
    }

    pub fn deadline(self, deadline: Duration) -> Self {
        Curl { deadline, ..self }
    }
}

fn config_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' => {}
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn retry_after(headers: &str) -> Option<u64> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("retry-after")
            .then(|| value.trim().parse().ok())?
    })
}

impl HttpGet for Curl {
    fn get(&self, url: &str, headers: &[(String, String)]) -> Result<HttpReply, HttpError> {
        // A fresh folder only this user can open, removed when dropped.
        let dir = tempfile::Builder::new()
            .prefix("crew-limits-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .map_err(|e| HttpError(e.to_string()))?;
        let body_path = dir.path().join("body");
        let head_path = dir.path().join("head");
        let out_path = dir.path().join("out");
        let err_path = dir.path().join("err");
        let file = |p: &Path| std::fs::File::create(p).map_err(|e| HttpError(e.to_string()));
        let mut child = Command::new(&self.binary)
            .args([
                "-q",
                "--silent",
                "--show-error",
                "--max-time",
                "15",
                "--config",
                "-",
            ])
            .arg("--output")
            .arg(&body_path)
            .arg("--dump-header")
            .arg(&head_path)
            .args(["--write-out", "%{http_code}"])
            .stdin(Stdio::piped())
            .stdout(file(&out_path)?)
            .stderr(file(&err_path)?)
            .spawn()
            .map_err(|e| HttpError(e.to_string()))?;
        let mut config = format!("url = {}\n", config_quote(url));
        for (name, value) in headers {
            config.push_str(&format!(
                "header = {}\n",
                config_quote(&format!("{name}: {value}"))
            ));
        }
        if let Some(mut stdin) = child.stdin.take()
            && let Err(e) = stdin.write_all(config.as_bytes())
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(HttpError(e.to_string()));
        }
        let until = Instant::now() + self.deadline;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(HttpError("curl took too long".into()));
                }
            }
        }
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        let status: u16 = read(&out_path).trim().parse().unwrap_or(0);
        if status == 0 {
            return Err(HttpError(read(&err_path).trim().to_string()));
        }
        let head = std::fs::read_to_string(&head_path).unwrap_or_default();
        Ok(HttpReply {
            status,
            retry_after_secs: retry_after(&head),
            body: std::fs::read(&body_path).unwrap_or_default(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Fetched {
    pub limits: ProviderLimits,
    pub retry_after_secs: Option<u64>,
    /// Whether the provider was asked.
    pub called: bool,
    /// A good sign-in was read, but the provider may not be asked yet.
    pub waited: bool,
}

#[derive(Debug)]
pub struct LimitsPoller {
    credentials: Arc<dyn Credentials>,
    http: Arc<dyn HttpGet>,
    codex_home: PathBuf,
    rejected: Mutex<HashSet<u64>>,
    /// Tools whose sign-in macOS refused to give; not asked again until
    /// [`LimitsPoller::retry_denied`].
    denied: Mutex<HashSet<Tool>>,
}

struct Login {
    token: String,
    expires_at_ms: Option<i64>,
    plan: Option<String>,
    headers: Vec<(String, String)>,
}

fn token_hash(token: &str) -> u64 {
    let mut h = DefaultHasher::new();
    token.hash(&mut h);
    h.finish()
}

impl LimitsPoller {
    pub fn new(
        credentials: Arc<dyn Credentials>,
        http: Arc<dyn HttpGet>,
        codex_home: PathBuf,
    ) -> Self {
        LimitsPoller {
            credentials,
            http,
            codex_home,
            rejected: Mutex::default(),
            denied: Mutex::default(),
        }
    }

    fn note_denied<T>(&self, tool: Tool, r: Result<T, CredentialError>) -> Option<T> {
        if matches!(r, Err(CredentialError::Denied)) {
            self.denied.lock().unwrap().insert(tool);
        }
        r.ok()
    }

    pub fn retry_denied(&self) {
        self.denied.lock().unwrap().clear();
    }

    fn login(&self, tool: Tool) -> Option<Login> {
        if self.denied.lock().unwrap().contains(&tool) {
            return None;
        }
        match tool {
            // agy's limits come from `agy usage`, and Grok doesn't report any.
            Tool::Grok | Tool::Gemini => None,
            Tool::Claude => {
                let secret =
                    self.note_denied(tool, self.credentials.keychain(CLAUDE_KEYCHAIN_SERVICE))?;
                let l = parse_claude_credentials(&secret)?;
                Some(Login {
                    headers: vec![
                        ("Authorization".into(), format!("Bearer {}", l.access_token)),
                        ("anthropic-beta".into(), "oauth-2025-04-20".into()),
                    ],
                    token: l.access_token,
                    expires_at_ms: l.expires_at_ms,
                    plan: l.plan,
                })
            }
            Tool::Codex => {
                let json = self.note_denied(
                    tool,
                    self.credentials.file(&self.codex_home.join("auth.json")),
                )?;
                let l = parse_codex_auth(&json)?;
                let mut headers =
                    vec![("Authorization".into(), format!("Bearer {}", l.access_token))];
                if let Some(account) = l.account_id {
                    headers.push(("ChatGPT-Account-Id".into(), account));
                }
                Some(Login {
                    expires_at_ms: jwt_expiry_ms(&l.access_token),
                    token: l.access_token,
                    plan: None,
                    headers,
                })
            }
        }
    }

    pub fn fetch(&self, tool: Tool, now_ms: i64) -> Fetched {
        self.fetch_within(tool, now_ms, true)
    }

    /// Like [`LimitsPoller::fetch`]; without `may_call` the sign-in is read but nothing is sent.
    pub fn fetch_within(&self, tool: Tool, now_ms: i64, may_call: bool) -> Fetched {
        let local = |problem: Option<LimitProblem>| Fetched {
            limits: ProviderLimits {
                problem,
                ..ProviderLimits::none(tool)
            },
            retry_after_secs: None,
            called: false,
            waited: false,
        };
        let problem = |problem| Fetched {
            called: true,
            ..local(problem)
        };
        let Some(login) = self.login(tool) else {
            return local(None);
        };
        let hash = token_hash(&login.token);
        if login.expires_at_ms.is_some_and(|at| at <= now_ms)
            || self.rejected.lock().unwrap().contains(&hash)
        {
            return local(Some(LimitProblem::SignInNeeded));
        }
        if !may_call {
            return Fetched {
                waited: true,
                ..local(None)
            };
        }
        let url = match tool {
            Tool::Claude => CLAUDE_URL,
            Tool::Codex => CODEX_URL,
            Tool::Grok | Tool::Gemini => return local(None),
        };
        let mut headers = login.headers;
        headers.push(("User-Agent".into(), "Crew".into()));
        let reply = match self.http.get(url, &headers) {
            Ok(reply) => reply,
            Err(_) => return problem(Some(LimitProblem::Unreachable)),
        };
        match reply.status {
            200 => {
                let parsed = match tool {
                    Tool::Claude => parse_claude_usage(&reply.body).map(|w| (login.plan, w)),
                    Tool::Codex => parse_codex_usage(&reply.body),
                    Tool::Grok | Tool::Gemini => None,
                };
                match parsed {
                    Some((plan, windows)) => Fetched {
                        limits: ProviderLimits {
                            tool,
                            plan,
                            windows,
                            source: LimitSource::Live,
                            at_ms: Some(now_ms),
                            problem: None,
                        },
                        retry_after_secs: None,
                        called: true,
                        waited: false,
                    },
                    None => problem(Some(LimitProblem::Unreachable)),
                }
            }
            401 | 403 => {
                self.rejected.lock().unwrap().insert(hash);
                problem(Some(LimitProblem::SignInNeeded))
            }
            429 => Fetched {
                retry_after_secs: reply.retry_after_secs,
                ..problem(Some(LimitProblem::RateLimited))
            },
            _ => problem(Some(LimitProblem::Unreachable)),
        }
    }
}
