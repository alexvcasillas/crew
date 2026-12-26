//! Hex's local API, which records and turns it into text. Crew only gets levels and the text.
//! A thread per dictation, and nothing between them.

use std::future::pending;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout};

use super::speech_end::{EndOfSpeech, Heard};
use super::talk::Trouble;

/// Hex cancels a dictation by itself 10 s after the last one.
const HEARTBEAT: Duration = Duration::from_secs(3);
const LONGEST: Duration = Duration::from_secs(5 * 60);
const NO_LEVELS: Duration = Duration::from_secs(5);
const ANSWERS_IN: Duration = Duration::from_secs(10);
/// Hex itself gives up after 120 s.
const TEXT_IN: Duration = Duration::from_secs(125);
/// A start is only answered, and so cancelled, once sound arrives: up to 2 s.
const LETS_GO_IN: Duration = Duration::from_millis(2500);
const MOST_BYTES: usize = 256 * 1024;
const MOST_TEXT: usize = 16 * 1024;

pub const BUNDLE_ID: &str = "anomaly.hex";
pub const HOME_PAGE: &str = "https://anoma.ly/hex/";

/// Where a running Hex says how to reach it.
pub fn discovery() -> PathBuf {
    let folder = std::env::var_os("HEX_APPLICATION_SUPPORT_DIR").map_or_else(
        || {
            let home = std::env::var_os("HOME").unwrap_or_default();
            PathBuf::from(home).join("Library/Application Support/hex")
        },
        PathBuf::from,
    );
    folder.join("local-api.json")
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Recording,
    /// In dB, about 16 a second.
    Level(f32),
    /// Only when asked to listen for the end.
    Heard(Heard),
    /// The last event, like `Failed`. Empty when nothing was said.
    Text(String),
    Failed(Trouble),
}

enum Command {
    Finish,
}

/// Dropping it ends the recording and forgets what was said.
pub struct Dictation {
    commands: mpsc::UnboundedSender<Command>,
}

/// Until Hex has let go of the microphone, also after its [`Dictation`] is dropped.
pub struct Microphone(std_mpsc::Receiver<()>);

impl Microphone {
    pub fn is_used(&self) -> bool {
        self.0.try_recv() == Err(std_mpsc::TryRecvError::Empty)
    }

    /// Blocks while it is used, but not for long.
    pub fn wait(&self) {
        self.0.recv_timeout(LETS_GO_IN).ok();
    }
}

impl Dictation {
    /// `listens_for_end` reports when speech starts and ends.
    pub fn start(
        discovery: PathBuf,
        listens_for_end: bool,
    ) -> (Self, UnboundedReceiver<Event>, Microphone) {
        let (events, received) = unbounded();
        let (commands, asked) = mpsc::unbounded_channel();
        let (running, over) = std_mpsc::channel();
        let failed = events.clone();
        let spawned = std::thread::Builder::new()
            .name("dictation".into())
            .spawn(move || {
                let _running = running;
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let last = match runtime {
                    Ok(runtime) => {
                        runtime.block_on(record(&discovery, listens_for_end, asked, &events))
                    }
                    Err(_) => Some(Event::Failed(Trouble::Failed)),
                };
                if let Some(last) = last {
                    events.unbounded_send(last).ok();
                }
            });
        if spawned.is_err() {
            failed.unbounded_send(Event::Failed(Trouble::Failed)).ok();
        }
        (Self { commands }, received, Microphone(over))
    }

    /// Stops recording; the text follows.
    pub fn finish(&self) {
        self.commands.send(Command::Finish).ok();
    }
}

/// `None` when it was cancelled.
async fn record(
    discovery: &Path,
    listens_for_end: bool,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: &UnboundedSender<Event>,
) -> Option<Event> {
    let started = match Recording::start(discovery).await {
        Ok(recording) => recording,
        Err(why) => return Some(Event::Failed(why)),
    };
    events.unbounded_send(Event::Recording).ok();
    let levels = watch_levels(&started, listens_for_end, events);
    let ended = tokio::select! {
        command = commands.recv() => command.is_some(),
        () = levels => {
            if listens_for_end {
                events.unbounded_send(Event::Failed(Trouble::Failed)).ok();
            }
            !listens_for_end
        }
        () = started.keep_alive() => true,
        () = sleep(LONGEST) => true,
    };
    if ended {
        tokio::select! {
            last = started.finish() => return Some(last),
            () = cancelled(&mut commands) => {}
        }
    }
    started.act("cancel", ANSWERS_IN).await.ok();
    None
}

async fn cancelled(commands: &mut mpsc::UnboundedReceiver<Command>) {
    while commands.recv().await.is_some() {}
}

/// Returns when the levels end.
async fn watch_levels(recording: &Recording, listens: bool, events: &UnboundedSender<Event>) {
    let Ok(mut levels) = recording.levels().await else {
        if listens {
            return;
        }
        // You end it yourself.
        return pending().await;
    };
    let since = Instant::now();
    let mut end = EndOfSpeech::default();
    let mut shows = true;
    while let Ok(Some(db)) = timeout(NO_LEVELS, levels.next()).await {
        if shows {
            events.unbounded_send(Event::Level(db)).ok();
        }
        shows = !shows;
        if listens && let Some(heard) = end.level(since.elapsed(), db) {
            events.unbounded_send(Event::Heard(heard)).ok();
        }
    }
}

/// What Hex writes for other apps on this Mac. No `Debug`: the token must not end up in a log.
#[derive(Deserialize)]
struct Discovery {
    port: u16,
    token: String,
}

struct Recording {
    hex: Discovery,
    id: u64,
    owner: String,
}

impl Recording {
    async fn start(discovery: &Path) -> Result<Self, Trouble> {
        let hex = read_discovery(discovery).ok_or(Trouble::NotRunning)?;
        let body = r#"{"source":"crew"}"#;
        let answer = timeout(ANSWERS_IN, hex.ask("POST", "/dictations", None, body)).await;
        let (status, body) = match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => {
                return Err(Trouble::NotRunning);
            }
            _ => return Err(Trouble::Failed),
        };
        if status != 201 {
            return Err(match code(&body).as_str() {
                "dictation-busy" | "service-capture-busy" => Trouble::Busy,
                _ => Trouble::Failed,
            });
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Created {
            id: u64,
            owner_token: String,
        }
        let created: Created = serde_json::from_slice(&body).map_err(|_| Trouble::Failed)?;
        if !is_token(&created.owner_token) {
            return Err(Trouble::Failed);
        }
        Ok(Self {
            hex,
            id: created.id,
            owner: created.owner_token,
        })
    }

    async fn act(&self, action: &str, within: Duration) -> io::Result<(u16, Vec<u8>)> {
        let path = format!("/dictations/{}/{action}", self.id);
        timeout(within, self.hex.ask("POST", &path, Some(&self.owner), "")).await?
    }

    async fn keep_alive(&self) {
        loop {
            sleep(HEARTBEAT).await;
            self.act("heartbeat", HEARTBEAT).await.ok();
        }
    }

    async fn finish(&self) -> Event {
        #[derive(Deserialize)]
        struct Finished {
            transcript: String,
        }
        let until = Instant::now() + TEXT_IN;
        loop {
            let Ok((status, body)) = self.act("finish", TEXT_IN).await else {
                return Event::Failed(Trouble::Failed);
            };
            match status {
                200 => {
                    return match serde_json::from_slice::<Finished>(&body) {
                        Ok(finished) => Event::Text(clean(&finished.transcript)),
                        Err(_) => Event::Failed(Trouble::Failed),
                    };
                }
                // Also what silence gives.
                409 if code(&body) == "capture-discarded" => return Event::Text(String::new()),
                503 | 504 if Instant::now() < until => {
                    sleep_until(until.min(Instant::now() + Duration::from_secs(1))).await;
                }
                _ => return Event::Failed(Trouble::Failed),
            }
        }
    }

    async fn levels(&self) -> io::Result<Levels> {
        let path = format!("/dictations/{}/levels", self.id);
        timeout(ANSWERS_IN, async {
            let mut stream = self.hex.send("GET", &path, Some(&self.owner), "").await?;
            let (status, rest) = read_head(&mut stream).await?;
            if status != 200 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(Levels { stream, rest })
        })
        .await?
    }
}

struct Levels {
    stream: TcpStream,
    rest: Vec<u8>,
}

impl Levels {
    /// The next loudness in dB, `None` when there are no more.
    async fn next(&mut self) -> Option<f32> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Level {
            rms_db: f32,
        }
        loop {
            while let Some(end) = self.rest.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.rest.drain(..=end).collect();
                let level = line
                    .strip_prefix(b"data:")
                    .and_then(|l| serde_json::from_slice::<Level>(l).ok());
                if let Some(level) = level {
                    return Some(level.rms_db);
                }
            }
            if self.rest.len() > 4096 || self.stream.read_buf(&mut self.rest).await.ok()? == 0 {
                return None;
            }
        }
    }
}

fn read_discovery(path: &Path) -> Option<Discovery> {
    use std::io::Read;
    let mut text = String::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(4096).read_to_string(&mut text).ok()?;
    let hex: Discovery = serde_json::from_str(&text).ok()?;
    is_token(&hex.token).then_some(hex)
}

/// Safe to put in a header.
fn is_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 512 && token.bytes().all(|b| b.is_ascii_graphic())
}

fn code(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Refused {
        code: String,
    }
    serde_json::from_slice::<Refused>(body).map_or_else(|_| String::new(), |r| r.code)
}

/// One line, without control characters, cut to a size a message can have.
fn clean(text: &str) -> String {
    let text = text.replace(char::is_control, " ");
    text[..text.floor_char_boundary(MOST_TEXT)]
        .trim()
        .to_string()
}

impl Discovery {
    async fn ask(
        &self,
        method: &str,
        path: &str,
        owner: Option<&str>,
        body: &str,
    ) -> io::Result<(u16, Vec<u8>)> {
        let mut stream = self.send(method, path, owner, body).await?;
        let (status, mut answer) = read_head(&mut stream).await?;
        while stream.read_buf(&mut answer).await? > 0 {
            if answer.len() > MOST_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok((status, answer))
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        owner: Option<&str>,
        body: &str,
    ) -> io::Result<TcpStream> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await?;
        let owner = owner.map_or_else(String::new, |o| format!("X-Hex-Dictation-Token: {o}\r\n"));
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n{owner}\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.port,
            self.token,
            body.len()
        );
        stream.write_all(request.as_bytes()).await?;
        Ok(stream)
    }
}

/// The status, and what came after the headers.
async fn read_head(stream: &mut TcpStream) -> io::Result<(u16, Vec<u8>)> {
    let mut read = Vec::new();
    loop {
        if let Some(end) = read.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&read[..end]);
            let status = head.split(' ').nth(1).and_then(|s| s.parse().ok());
            let status = status.ok_or(io::ErrorKind::InvalidData)?;
            read.drain(..end + 4);
            return Ok((status, read));
        }
        if read.len() > 16 * 1024 || stream.read_buf(&mut read).await? == 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::fake_hex::FakeHex;
    use futures::StreamExt;
    use futures::executor::block_on;

    fn last(events: UnboundedReceiver<Event>) -> Option<Event> {
        block_on(
            events
                .filter(|e| std::future::ready(!matches!(e, Event::Level(_))))
                .collect::<Vec<_>>(),
        )
        .pop()
    }

    fn recording(hex: &FakeHex) -> (Dictation, UnboundedReceiver<Event>) {
        let (dictation, mut events, _) = Dictation::start(hex.discovery(), false);
        assert_eq!(block_on(events.next()), Some(Event::Recording));
        (dictation, events)
    }

    #[test]
    fn finishing_gives_the_text() {
        let hex = FakeHex::start();
        hex.state().transcript = " Fix the\nlist. ".into();
        let (dictation, mut events) = recording(&hex);
        assert_eq!(block_on(events.next()), Some(Event::Level(-70.)));
        dictation.finish();
        assert_eq!(last(events), Some(Event::Text("Fix the list.".into())));
        let state = hex.state();
        assert_eq!((state.finished, state.cancelled), (1, 0));
        assert_eq!(state.refused, 0);
        assert!(!state.recording);
    }

    #[test]
    fn silence_gives_no_text() {
        let hex = FakeHex::start();
        let (dictation, events) = recording(&hex);
        dictation.finish();
        assert_eq!(last(events), Some(Event::Text(String::new())));
    }

    #[test]
    fn dropping_it_cancels_the_recording() {
        let hex = FakeHex::start();
        let (dictation, events) = recording(&hex);
        drop(dictation);
        hex.wait("cancel", |s| s.cancelled == 1 && !s.recording);
        assert_eq!(last(events), None);
    }

    #[test]
    fn dropping_it_before_hex_answered_cancels_too() {
        let hex = FakeHex::start();
        hex.state().slow = Duration::from_millis(200);
        drop(Dictation::start(hex.discovery(), false));
        hex.wait("cancel", |s| s.started == 1 && s.cancelled == 1);
        assert!(!hex.state().recording);
    }

    #[test]
    fn letting_go_before_hex_answered_finishes() {
        let hex = FakeHex::start();
        hex.state().slow = Duration::from_millis(200);
        let (dictation, events, _) = Dictation::start(hex.discovery(), false);
        dictation.finish();
        assert_eq!(last(events), Some(Event::Text(String::new())));
        assert!(!hex.state().recording);
    }

    #[test]
    fn the_microphone_is_used_until_hex_knows_it_is_over() {
        let hex = FakeHex::start();
        hex.state().slow = Duration::from_millis(500);
        let (dictation, _events, microphone) = Dictation::start(hex.discovery(), false);
        drop(dictation);
        assert!(microphone.is_used());
        microphone.wait();
        assert!(!microphone.is_used());
        let state = hex.state();
        assert_eq!((state.cancelled, state.recording), (1, false));
    }

    #[test]
    fn a_long_recording_is_kept_alive() {
        let hex = FakeHex::start();
        let (_dictation, _events) = recording(&hex);
        hex.wait("heartbeat", |s| s.heartbeats > 0);
    }

    #[test]
    fn it_tells_when_you_stop_speaking() {
        let hex = FakeHex::start();
        let (_dictation, events, _) = Dictation::start(hex.discovery(), true);
        let mut heard = events.filter_map(|e| {
            std::future::ready(match e {
                Event::Heard(heard) => Some(heard),
                _ => None,
            })
        });
        std::thread::sleep(Duration::from_millis(400));
        hex.state().level = -25.;
        assert_eq!(block_on(heard.next()), Some(Heard::Started));
        hex.state().level = -70.;
        assert_eq!(block_on(heard.next()), Some(Heard::Ended));
    }

    #[test]
    fn without_levels_talk_cannot_listen_but_the_message_box_can() {
        for levels in [0, 5] {
            let hex = FakeHex::start();
            hex.state().levels = levels;
            let (_kept, events, _) = Dictation::start(hex.discovery(), true);
            assert_eq!(last(events), Some(Event::Failed(Trouble::Failed)));
            let state = hex.state();
            assert_eq!((state.cancelled, state.finished), (1, 0), "{levels}");
        }
        let hex = FakeHex::start();
        hex.state().levels = 0;
        hex.state().transcript = "Go on.".into();
        let (dictation, events) = recording(&hex);
        std::thread::sleep(Duration::from_millis(200));
        assert!(hex.state().recording);
        dictation.finish();
        assert_eq!(last(events), Some(Event::Text("Go on.".into())));
    }

    #[test]
    fn it_says_why_it_cannot_listen() {
        let hex = FakeHex::start();
        let fails = |discovery| last(Dictation::start(discovery, false).1);
        let failed = |why| Some(Event::Failed(why));
        for (answer, why) in [
            ((409, r#"{"code":"dictation-busy"}"#), Trouble::Busy),
            ((503, r#"{"code":"service-capture-busy"}"#), Trouble::Busy),
            ((409, r#"{"code":"no-microphone"}"#), Trouble::Failed),
            ((201, r#"{"id":1,"ownerToken":"a\r\nb"}"#), Trouble::Failed),
            ((500, "what"), Trouble::Failed),
        ] {
            hex.state().refuses = Some(answer);
            let (_kept, events, _) = Dictation::start(hex.discovery(), false);
            assert_eq!(last(events), failed(why), "{answer:?}");
        }
        assert_eq!(
            fails(PathBuf::from("/nowhere")),
            failed(Trouble::NotRunning)
        );
    }

    #[test]
    fn a_file_hex_left_behind_means_it_is_not_running() {
        let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = gone.local_addr().unwrap().port();
        drop(gone);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("local-api.json");
        std::fs::write(&file, format!(r#"{{"port":{port},"token":"hex_x"}}"#)).unwrap();
        let (_kept, events, _) = Dictation::start(file, false);
        assert_eq!(last(events), Some(Event::Failed(Trouble::NotRunning)));
    }

    #[test]
    fn a_huge_text_is_cut() {
        let hex = FakeHex::start();
        hex.state().transcript = "é".repeat(20_000);
        let (dictation, events) = recording(&hex);
        dictation.finish();
        let Some(Event::Text(text)) = last(events) else {
            panic!("no text");
        };
        assert_eq!(text.len(), MOST_TEXT);

        hex.state().transcript = "a".repeat(MOST_BYTES);
        let (dictation, events) = recording(&hex);
        dictation.finish();
        assert_eq!(last(events), Some(Event::Failed(Trouble::Failed)));
    }
}
