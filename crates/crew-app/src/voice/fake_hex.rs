//! Hex's local API on a temporary discovery file, without a microphone.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const TOKEN: &str = "hex_test";
const OWNER: &str = "hex_owner";

pub struct State {
    pub recording: bool,
    pub started: usize,
    pub finished: usize,
    pub cancelled: usize,
    pub heartbeats: usize,
    /// The level every 30 ms, in dB.
    pub level: f32,
    /// What it hears next. Empty: only silence.
    pub transcript: String,
    /// Answers a new dictation with this instead.
    pub refuses: Option<(u16, &'static str)>,
    /// How long starting takes.
    pub slow: Duration,
    /// How long writing down takes.
    pub slow_text: Duration,
    /// How many levels it gives before it ends them. 0 refuses to give any.
    pub levels: usize,
    /// Requests without the token, or not from this Mac.
    pub refused: usize,
}

pub struct FakeHex {
    dir: tempfile::TempDir,
    state: Arc<Mutex<State>>,
}

impl FakeHex {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let document = serde_json::json!({
            "port": port, "token": TOKEN, "apiVersion": "2", "pid": std::process::id(),
        });
        std::fs::write(dir.path().join("local-api.json"), document.to_string()).unwrap();
        let state = Arc::new(Mutex::new(State {
            recording: false,
            started: 0,
            finished: 0,
            cancelled: 0,
            heartbeats: 0,
            level: -70.,
            transcript: String::new(),
            refuses: None,
            slow: Duration::ZERO,
            slow_text: Duration::ZERO,
            levels: usize::MAX,
            refused: 0,
        }));
        let shared = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                thread::spawn(move || answer(stream, &state));
            }
        });
        Self { dir, state }
    }

    pub fn discovery(&self) -> PathBuf {
        self.dir.path().join("local-api.json")
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn wait(&self, what: &str, until: impl Fn(&State) -> bool) {
        let started = Instant::now();
        while !until(&self.state()) {
            assert!(started.elapsed() < Duration::from_secs(10), "no {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn answer(mut stream: TcpStream, state: &Mutex<State>) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut head = String::new();
    loop {
        let from = head.len();
        reader.read_line(&mut head).ok()?;
        if head[from..].trim().is_empty() {
            break;
        }
    }
    let header = |name: &str| {
        head.lines()
            .filter_map(|l| l.split_once(": "))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_string())
    };
    let length = header("content-length").map_or(0, |l| l.parse().unwrap());
    reader.take(length).read_to_end(&mut Vec::new()).ok()?;
    let ours = header("authorization").as_deref() == Some(&format!("Bearer {TOKEN}"))
        && header("host").is_some_and(|h| h.starts_with("127.0.0.1"));
    let mut words = head.split_whitespace();
    let (method, path) = (words.next()?, words.next()?);
    let owner = header("x-hex-dictation-token").as_deref() == Some(OWNER);
    let action = path.strip_prefix("/dictations").unwrap_or("?");
    if !ours || (!action.is_empty() && !owner) {
        state.lock().unwrap().refused += 1;
        return reply(&mut stream, 401, r#"{"code":"unauthorized"}"#);
    }
    match (method, action.rsplit('/').next()?) {
        ("POST", "") => {
            thread::sleep(state.lock().unwrap().slow);
            let mut s = state.lock().unwrap();
            if let Some((status, body)) = s.refuses {
                return reply(&mut stream, status, body);
            }
            if s.recording {
                return reply(&mut stream, 409, r#"{"code":"dictation-busy"}"#);
            }
            s.recording = true;
            s.started += 1;
            let body = serde_json::json!({
                "id": s.started, "ownerToken": OWNER, "sampleRate": 16000, "backend": "x",
            });
            reply(&mut stream, 201, &body.to_string())
        }
        ("GET", "levels") => {
            let most = state.lock().unwrap().levels;
            if most == 0 {
                return reply(&mut stream, 503, r#"{"code":"levels-unavailable"}"#);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .ok()?;
            for _ in 0..most {
                let (on, level) = {
                    let s = state.lock().unwrap();
                    (s.recording, s.level)
                };
                if !on {
                    return Some(());
                }
                write!(stream, "data: {{\"rmsDb\":{level},\"peakDb\":{level}}}\n\n").ok()?;
                thread::sleep(Duration::from_millis(30));
            }
            Some(())
        }
        ("POST", "heartbeat") => {
            state.lock().unwrap().heartbeats += 1;
            reply(&mut stream, 204, "")
        }
        ("POST", "cancel") => {
            let mut s = state.lock().unwrap();
            s.recording = false;
            s.cancelled += 1;
            reply(&mut stream, 204, "")
        }
        ("POST", "finish") => {
            let mut s = state.lock().unwrap();
            s.recording = false;
            s.finished += 1;
            let slow = s.slow_text;
            drop(s);
            thread::sleep(slow);
            let s = state.lock().unwrap();
            if s.transcript.is_empty() {
                return reply(&mut stream, 409, r#"{"code":"capture-discarded"}"#);
            }
            let body = serde_json::json!({"transcript": s.transcript, "durationMs": 1000});
            reply(&mut stream, 200, &body.to_string())
        }
        _ => reply(&mut stream, 404, "{}"),
    }
}

fn reply(stream: &mut TcpStream, status: u16, body: &str) -> Option<()> {
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .ok()
}
