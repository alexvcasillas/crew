use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crew_core::store::Store;
use crew_core::usage::{LimitProblem, LimitSource, Tool};
use crewd::{
    CredentialError, Credentials, Curl, HttpError, HttpGet, HttpReply, LimitsPoller, SecurityCli,
};

const CLAUDE_USAGE: &str = include_str!("../../crew-core/tests/fixtures/usage/claude-usage.json");
const CODEX_USAGE: &str = include_str!("../../crew-core/tests/fixtures/usage/codex-usage.json");
const NOW: i64 = 1_793_000_000_000;

fn b64url(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn jwt(exp_secs: i64) -> String {
    format!(
        "{}.{}.sig",
        b64url(br#"{"alg":"none"}"#),
        b64url(format!(r#"{{"exp":{exp_secs}}}"#).as_bytes())
    )
}

fn claude_secret(token: &str, expires_at_ms: i64) -> String {
    format!(
        r#"{{"claudeAiOauth":{{"accessToken":"{token}","refreshToken":"r","expiresAt":{expires_at_ms},"subscriptionType":"team"}}}}"#
    )
}

fn codex_auth(token: &str) -> Vec<u8> {
    format!(r#"{{"tokens":{{"access_token":"{token}","refresh_token":"r","account_id":"acct"}}}}"#)
        .into_bytes()
}

#[derive(Debug, Default)]
struct FakeCredentials {
    keychain: Mutex<Option<Result<String, CredentialError>>>,
    files: Mutex<HashMap<PathBuf, Result<Vec<u8>, CredentialError>>>,
    reads: Mutex<u32>,
}

impl Credentials for FakeCredentials {
    fn keychain(&self, service: &str) -> Result<String, CredentialError> {
        assert_eq!(service, "Claude Code-credentials");
        *self.reads.lock().unwrap() += 1;
        self.keychain
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Err(CredentialError::NotFound))
    }
    fn file(&self, path: &Path) -> Result<Vec<u8>, CredentialError> {
        *self.reads.lock().unwrap() += 1;
        self.files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or(Err(CredentialError::NotFound))
    }
}

type Call = (String, Vec<(String, String)>);

#[derive(Debug)]
struct FakeHttp {
    calls: Mutex<Vec<Call>>,
    reply: Mutex<Result<HttpReply, HttpError>>,
}

impl FakeHttp {
    fn new(status: u16, body: &str) -> Arc<Self> {
        Arc::new(FakeHttp {
            calls: Mutex::default(),
            reply: Mutex::new(Ok(HttpReply {
                status,
                retry_after_secs: None,
                body: body.as_bytes().to_vec(),
            })),
        })
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl HttpGet for FakeHttp {
    fn get(&self, url: &str, headers: &[(String, String)]) -> Result<HttpReply, HttpError> {
        self.calls
            .lock()
            .unwrap()
            .push((url.to_string(), headers.to_vec()));
        self.reply.lock().unwrap().clone()
    }
}

fn codex_home() -> PathBuf {
    PathBuf::from("/nonexistent/codex-home")
}

fn poller(creds: &Arc<FakeCredentials>, http: &Arc<FakeHttp>) -> LimitsPoller {
    LimitsPoller::new(creds.clone(), http.clone(), codex_home())
}

fn claude_creds(token: &str, expires_at_ms: i64) -> Arc<FakeCredentials> {
    let c = FakeCredentials::default();
    *c.keychain.lock().unwrap() = Some(Ok(claude_secret(token, expires_at_ms)));
    Arc::new(c)
}

fn codex_creds(token: &str) -> Arc<FakeCredentials> {
    let c = FakeCredentials::default();
    c.files
        .lock()
        .unwrap()
        .insert(codex_home().join("auth.json"), Ok(codex_auth(token)));
    Arc::new(c)
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn claude_live_limits_are_read_with_the_right_request() {
    let creds = claude_creds("tok", NOW + 3_600_000);
    let http = FakeHttp::new(200, CLAUDE_USAGE);
    let got = poller(&creds, &http).fetch(Tool::Claude, NOW);
    assert_eq!(
        http.calls(),
        vec![(
            "https://api.anthropic.com/api/oauth/usage".to_string(),
            pairs(&[
                ("Authorization", "Bearer tok"),
                ("anthropic-beta", "oauth-2025-04-20"),
                ("User-Agent", "Crew"),
            ])
        )]
    );
    let l = got.limits;
    assert_eq!(l.tool, Tool::Claude);
    assert_eq!(l.source, LimitSource::Live);
    assert_eq!(l.at_ms, Some(NOW));
    assert_eq!(l.windows.len(), 3);
    assert_eq!(l.plan.as_deref(), Some("Team"));
    assert_eq!(l.problem, None);
}

#[test]
fn codex_live_limits_send_the_account_id() {
    let token = jwt(NOW / 1000 + 3600);
    let creds = codex_creds(&token);
    let http = FakeHttp::new(200, CODEX_USAGE);
    let got = poller(&creds, &http).fetch(Tool::Codex, NOW);
    let bearer = format!("Bearer {token}");
    assert_eq!(
        http.calls(),
        vec![(
            "https://chatgpt.com/backend-api/wham/usage".to_string(),
            pairs(&[
                ("Authorization", &bearer),
                ("ChatGPT-Account-Id", "acct"),
                ("User-Agent", "Crew"),
            ])
        )]
    );
    assert_eq!(got.limits.source, LimitSource::Live);
    assert_eq!(got.limits.plan.as_deref(), Some("Team"));
    assert_eq!(got.limits.windows.len(), 2);
}

#[test]
fn an_expired_token_makes_no_request() {
    let http = FakeHttp::new(200, CLAUDE_USAGE);
    let got = poller(&claude_creds("tok", NOW - 1000), &http).fetch(Tool::Claude, NOW);
    assert_eq!(got.limits.problem, Some(LimitProblem::SignInNeeded));
    let got = poller(&codex_creds(&jwt(NOW / 1000 - 1)), &http).fetch(Tool::Codex, NOW);
    assert_eq!(got.limits.problem, Some(LimitProblem::SignInNeeded));
    assert!(http.calls().is_empty());
}

#[test]
fn a_rejected_token_is_not_sent_again() {
    let creds = claude_creds("tok", NOW + 3_600_000);
    let http = FakeHttp::new(401, "{}");
    let p = poller(&creds, &http);
    assert_eq!(
        p.fetch(Tool::Claude, NOW).limits.problem,
        Some(LimitProblem::SignInNeeded)
    );
    assert_eq!(
        p.fetch(Tool::Claude, NOW).limits.problem,
        Some(LimitProblem::SignInNeeded)
    );
    assert_eq!(http.calls().len(), 1);
    *creds.keychain.lock().unwrap() = Some(Ok(claude_secret("tok2", NOW + 3_600_000)));
    *http.reply.lock().unwrap() = Ok(HttpReply {
        status: 200,
        retry_after_secs: None,
        body: CLAUDE_USAGE.as_bytes().to_vec(),
    });
    assert_eq!(p.fetch(Tool::Claude, NOW).limits.source, LimitSource::Live);
    assert_eq!(http.calls().len(), 2);
}

#[test]
fn rate_limits_carry_retry_after() {
    let http = FakeHttp::new(429, "");
    http.reply
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .retry_after_secs = Some(900);
    let got = poller(&claude_creds("tok", NOW + 3_600_000), &http).fetch(Tool::Claude, NOW);
    assert_eq!(got.limits.problem, Some(LimitProblem::RateLimited));
    assert_eq!(got.retry_after_secs, Some(900));
}

#[test]
fn server_errors_and_junk_are_unreachable() {
    let creds = claude_creds("tok", NOW + 3_600_000);
    for reply in [
        Ok(HttpReply {
            status: 500,
            retry_after_secs: None,
            body: vec![],
        }),
        Err(HttpError("offline".into())),
        Ok(HttpReply {
            status: 200,
            retry_after_secs: None,
            body: b"<html>".to_vec(),
        }),
    ] {
        let http = FakeHttp::new(200, "");
        *http.reply.lock().unwrap() = reply;
        let got = poller(&creds, &http).fetch(Tool::Claude, NOW);
        assert_eq!(got.limits.problem, Some(LimitProblem::Unreachable));
        assert!(got.limits.windows.is_empty());
        assert_ne!(got.limits.source, LimitSource::Live);
    }
}

#[test]
fn no_credentials_means_nothing_and_no_network() {
    let http = FakeHttp::new(200, CLAUDE_USAGE);
    for err in [CredentialError::NotFound, CredentialError::Denied] {
        let creds = Arc::new(FakeCredentials::default());
        *creds.keychain.lock().unwrap() = Some(Err(err.clone()));
        creds
            .files
            .lock()
            .unwrap()
            .insert(codex_home().join("auth.json"), Err(err));
        for tool in [Tool::Claude, Tool::Codex] {
            let got = poller(&creds, &http).fetch(tool, NOW);
            assert_eq!(got.limits.source, LimitSource::None);
            assert_eq!(got.limits.problem, None);
        }
    }
    let malformed = Arc::new(FakeCredentials::default());
    *malformed.keychain.lock().unwrap() = Some(Ok("not json".into()));
    let got = poller(&malformed, &http).fetch(Tool::Claude, NOW);
    assert_eq!(got.limits.source, LimitSource::None);
    assert!(http.calls().is_empty());
}

#[test]
fn a_limit_reading_is_never_scaled_twice() {
    let body = r#"{"five_hour":{"utilization":18.0,"resets_at":"2026-10-29T16:59:59Z"}}"#;
    let http = FakeHttp::new(200, body);
    let got = poller(&claude_creds("tok", NOW + 3_600_000), &http).fetch(Tool::Claude, NOW);
    assert_eq!(got.limits.windows[0].used_percent, 18.0);
}

#[test]
fn the_setting_defaults_on_and_is_remembered() {
    let store = Store::open_in_memory().unwrap();
    assert!(store.live_limits().unwrap());
    store.set_live_limits(false).unwrap();
    assert!(!store.live_limits().unwrap());
    store.set_live_limits(true).unwrap();
    assert!(store.live_limits().unwrap());
}

fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn curl_never_puts_the_token_in_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let bin = stub(
        dir.path(),
        "curl",
        &format!("printf '%s\\n' \"$@\" > '{d}/argv'\ncat > '{d}/stdin'\nprintf 200"),
    );
    let reply = Curl::with_binary(bin)
        .get(
            "https://api.anthropic.com/api/oauth/usage",
            &pairs(&[
                ("Authorization", "Bearer secret-tok"),
                ("User-Agent", "Crew"),
            ]),
        )
        .unwrap();
    assert_eq!(reply.status, 200);
    let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
    let stdin = std::fs::read_to_string(dir.path().join("stdin")).unwrap();
    assert!(!argv.contains("secret-tok"), "{argv}");
    assert!(!argv.contains("--location") && !argv.lines().any(|a| a == "-L"));
    assert_eq!(argv.lines().next(), Some("-q"), "~/.curlrc must not apply");
    assert!(stdin.contains("secret-tok"), "{stdin}");
    assert!(stdin.contains("https://api.anthropic.com/api/oauth/usage"));
}

#[test]
fn security_cli_maps_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let read = |body: &str, timeout_ms: u64| {
        let bin = stub(dir.path(), "security", body);
        SecurityCli::with_binary(bin, Duration::from_millis(timeout_ms))
            .keychain("Claude Code-credentials")
    };
    assert_eq!(read("echo secret", 5000), Ok("secret".to_string()));
    assert_eq!(read("exit 44", 5000), Err(CredentialError::NotFound));
    assert_eq!(read("exit 51", 5000), Err(CredentialError::Denied));
    let start = Instant::now();
    assert_eq!(read("sleep 5", 100), Err(CredentialError::Denied));
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_denied_read_is_not_tried_again_until_reset() {
    let http = FakeHttp::new(200, CLAUDE_USAGE);
    let creds = Arc::new(FakeCredentials::default());
    *creds.keychain.lock().unwrap() = Some(Err(CredentialError::Denied));
    creds
        .files
        .lock()
        .unwrap()
        .insert(codex_home().join("auth.json"), Err(CredentialError::Denied));
    let p = poller(&creds, &http);
    for tool in [Tool::Claude, Tool::Codex] {
        for _ in 0..3 {
            let got = p.fetch(tool, NOW);
            assert_eq!(got.limits.source, LimitSource::None);
            assert_eq!(got.limits.problem, None);
            assert!(!got.called);
        }
    }
    assert_eq!(*creds.reads.lock().unwrap(), 2);
    p.retry_denied();
    p.fetch(Tool::Claude, NOW);
    p.fetch(Tool::Codex, NOW);
    assert_eq!(*creds.reads.lock().unwrap(), 4);
    assert!(http.calls().is_empty());
}

#[test]
fn a_missing_sign_in_is_read_again_each_time() {
    let http = FakeHttp::new(200, CLAUDE_USAGE);
    let creds = Arc::new(FakeCredentials::default());
    let p = poller(&creds, &http);
    p.fetch(Tool::Claude, NOW);
    p.fetch(Tool::Claude, NOW);
    assert_eq!(*creds.reads.lock().unwrap(), 2);
}

#[test]
fn a_fetch_says_whether_it_reached_the_network() {
    let http = FakeHttp::new(429, "");
    assert!(
        poller(&claude_creds("tok", NOW + 3_600_000), &http)
            .fetch(Tool::Claude, NOW)
            .called
    );
    assert!(
        !poller(&claude_creds("tok", NOW - 1), &http)
            .fetch(Tool::Claude, NOW)
            .called
    );
}

#[test]
fn curl_writes_into_a_private_temp_folder() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let bin = stub(
        dir.path(),
        "curl",
        &format!(
            "printf '%s\\n' \"$@\" > '{d}/argv'\nls -ld \"$(dirname \"$(sed -n '/^--output$/{{n;p;}}' '{d}/argv')\")\" > '{d}/mode'\ncat > /dev/null\nprintf 200"
        ),
    );
    let curl = Curl::with_binary(bin);
    let mut outputs = Vec::new();
    for _ in 0..2 {
        curl.get("https://example.invalid/", &[]).unwrap();
        let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
        let mut lines = argv.lines();
        lines.find(|a| *a == "--output");
        let out = PathBuf::from(lines.next().unwrap());
        assert_ne!(
            out.parent(),
            Some(std::env::temp_dir().as_path()),
            "{out:?}"
        );
        assert!(!out.parent().unwrap().exists(), "removed after the call");
        let mode = std::fs::read_to_string(dir.path().join("mode")).unwrap();
        assert!(mode.starts_with("drwx------"), "{mode}");
        outputs.push(out);
    }
    assert_ne!(outputs[0].parent(), outputs[1].parent());
}

#[test]
fn a_hanging_curl_is_stopped_at_its_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let bin = stub(dir.path(), "curl", "cat > /dev/null\nexec sleep 30");
    let start = Instant::now();
    let got = Curl::with_binary(bin)
        .deadline(Duration::from_millis(300))
        .get("https://example.invalid/", &[]);
    assert!(got.is_err());
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
}
