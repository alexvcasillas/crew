//! What voice does, shared by every window: one recording at a time, and Talk in one thread.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crew_core::ids::{ApprovalId, MessageId, ThreadId};
use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui_kit::*;

use super::overlay::{self, Plays};
use crate::prefs::{ReadAloud, VoicePrefs};
use crate::theme::color;
use crate::theme::scale::{self, ui_px};
use crate::voice::aloud::{Speaker, Spoken};
use crate::voice::hex::{self, Dictation, Microphone};
use crate::voice::say::Sentence;
use crate::voice::speech_end::Heard;
use crate::voice::talk::{Do, Input, Phase, Say, Talk, Trouble};

/// Seconds before Talk sends what it heard.
pub(super) const SENDS_AFTER: u8 = 3;
const SPOKEN_KEY: &str = "spoken-messages";
const SPOKEN_KEPT: usize = 500;
const BARS: usize = 9;

/// A window's composer, by its id: what voice belongs to.
pub(super) type Place = EntityId;

pub(super) enum VoiceEvent {
    /// Dictated into the composer.
    Heard { place: Place, text: String },
    /// Said in Talk, but not sent. For the thread's message box, wherever that is now.
    Kept { thread: ThreadId, text: String },
    Send {
        place: Place,
        thread: ThreadId,
        text: String,
    },
}

/// The composer's microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mic {
    Off,
    /// `held` while ⌃V is down, else until the next click.
    Listening {
        held: bool,
    },
    Finishing,
    Stuck(Trouble),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    Composer {
        place: Place,
        held: bool,
    },
    Talk,
    /// Said in Talk, which is over: only its text is still to come.
    Left(ThreadId),
}

pub(super) struct Meter {
    levels: VecDeque<f32>,
    since: Option<Instant>,
}

struct Recording {
    serial: u64,
    by: By,
    window: WindowId,
    /// `None` until the one before it is over.
    dictation: Option<Dictation>,
    finishing: bool,
}

struct Talking {
    place: Place,
    window: WindowId,
    thread: ThreadId,
    talk: Talk,
    seconds_left: u8,
    countdown: Option<Task<()>>,
    sentence: usize,
    reading: Option<Task<()>>,
}

/// What is new in a thread, for Talk or to read aloud.
pub(super) struct News {
    pub(super) place: Place,
    pub(super) window: WindowId,
    pub(super) thread: ThreadId,
    pub(super) asks: Vec<(ApprovalId, Say)>,
    /// Those of `asks` that just came in.
    pub(super) new_asks: Vec<ApprovalId>,
    pub(super) replies: Vec<Say>,
}

pub(super) struct Voice {
    prefs: VoicePrefs,
    crew_home: PathBuf,
    pub(super) discovery: PathBuf,
    pub(super) speaker: Rc<dyn Speaker>,
    pub(super) has_hex: fn() -> bool,
    pub(super) open_hex: fn(),
    /// The last one is what the microphone hears. One before it is still being written down.
    recordings: Vec<Recording>,
    serial: u64,
    /// Done once Hex has let go of the last recording.
    last_over: Option<oneshot::Receiver<()>>,
    microphone: Option<Microphone>,
    trouble: Option<(Place, Trouble)>,
    /// Asked macOS to open Hex.
    opening: bool,
    talking: Option<Talking>,
    /// To read aloud once what is read now is done.
    later: VecDeque<News>,
    /// The places whose bar is covered by a page.
    covered: HashSet<Place>,
    meter: Rc<RefCell<Meter>>,
    spoken: VecDeque<MessageId>,
}

impl EventEmitter<VoiceEvent> for Voice {}

impl Voice {
    pub(super) fn new(crew_home: PathBuf, cx: &mut Context<Self>) -> Self {
        cx.on_app_quit(|this, _| {
            this.speaker.stop();
            this.recordings.clear();
            if let Some(microphone) = this.microphone.take().filter(Microphone::is_used) {
                #[cfg(not(test))]
                crate::mac::fade_windows();
                microphone.wait();
            }
            async {}
        })
        .detach();
        #[cfg(not(test))]
        let (speaker, discovery) = (
            Rc::new(crate::voice::aloud::MacSpeaker::default()),
            hex::discovery(),
        );
        #[cfg(test)]
        let (speaker, discovery) = (
            Rc::new(crate::voice::aloud::fake::FakeSpeaker::default()),
            crew_home.join("no-hex.json"),
        );
        let spoken = crate::prefs::read(&crew_home, SPOKEN_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Self {
            prefs: VoicePrefs::load(&crew_home),
            crew_home,
            discovery,
            speaker,
            has_hex: || crate::mac::has_app(hex::BUNDLE_ID),
            open_hex: || {
                std::thread::spawn(|| {
                    std::process::Command::new("open")
                        .args(["-b", hex::BUNDLE_ID])
                        .status()
                        .ok()
                });
            },
            recordings: Vec::new(),
            serial: 0,
            last_over: None,
            microphone: None,
            trouble: None,
            opening: false,
            talking: None,
            later: VecDeque::new(),
            covered: HashSet::new(),
            meter: Rc::new(RefCell::new(Meter {
                levels: VecDeque::new(),
                since: None,
            })),
            spoken,
        }
    }

    pub(super) fn prefs(&self) -> &VoicePrefs {
        &self.prefs
    }

    pub(super) fn set_prefs(&mut self, prefs: VoicePrefs, cx: &mut Context<Self>) {
        let (saved, home) = (prefs.clone(), self.crew_home.clone());
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = saved.save(&home) {
                    eprintln!("crew: couldn't save the voice settings: {e}");
                }
            })
            .detach();
        self.prefs = prefs;
        if !self.prefs.speak {
            self.trouble = None;
            self.cancel_dictation(cx);
            self.end_talk(cx);
        }
        self.later.clear();
        if let Some(t) = &mut self.talking {
            t.talk.sends_by_itself = self.prefs.sends_by_itself;
            let reads = match self.prefs.read {
                ReadAloud::Always => true,
                ReadAloud::Off => false,
                ReadAloud::InTalk => t.talk.listens,
            };
            self.step(Input::Reads(reads), cx);
        }
        cx.notify();
    }

    // The composer's microphone.

    pub(super) fn mic(&self, place: Place) -> Mic {
        for r in &self.recordings {
            match r.by {
                By::Composer { place: p, .. } if p == place && r.finishing => {
                    return Mic::Finishing;
                }
                By::Composer { place: p, held } if p == place => return Mic::Listening { held },
                _ => {}
            }
        }
        match self.trouble {
            Some((p, why)) if p == place => Mic::Stuck(why),
            _ => Mic::Off,
        }
    }

    /// Whether it records in `place`'s message box, or writes that down.
    fn dictates(&self, place: Place) -> bool {
        matches!(self.mic(place), Mic::Listening { .. } | Mic::Finishing)
    }

    pub(super) fn opening(&self) -> bool {
        self.opening
    }

    /// Records until `held` ⌃V is let go of, or until the next click.
    pub(super) fn dictate(
        &mut self,
        place: Place,
        held: bool,
        window: WindowId,
        cx: &mut Context<Self>,
    ) {
        if !self.prefs.speak {
            return;
        }
        match self.mic(place) {
            Mic::Listening { .. } => return self.finish(in_composer(place), cx),
            Mic::Finishing => return,
            Mic::Off | Mic::Stuck(_) => {}
        }
        self.trouble = None;
        self.opening = false;
        self.record(By::Composer { place, held }, window, cx);
        self.step(Input::Hold(true), cx);
        cx.notify();
    }

    /// ⌃V came up, or its window lost the keyboard.
    pub(super) fn let_go(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.mic(place) == (Mic::Listening { held: true }) {
            self.finish(in_composer(place), cx);
        }
    }

    /// Ends `place`'s recording and forgets it.
    pub(super) fn cancel(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.mic(place) != Mic::Off {
            self.trouble = None;
            self.recordings.retain(|r| !in_composer(place)(r.by));
            self.release(cx);
        }
    }

    /// Lets one that is being written down go on.
    fn cancel_dictation(&mut self, cx: &mut Context<Self>) {
        self.recordings
            .retain(|r| r.finishing || !matches!(r.by, By::Composer { .. }));
        self.release(cx);
    }

    /// Whether nothing may be read and Talk doesn't listen: you dictate, in any window, or can't
    /// see Talk's bar.
    fn holds(&self) -> bool {
        self.recordings.iter().any(|r| r.by != By::Talk)
            || matches!(&self.talking, Some(t) if self.covered.contains(&t.place))
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        if !self.holds() {
            self.step(Input::Hold(false), cx);
        }
        cx.notify();
    }

    fn finish(&mut self, which: impl Fn(By) -> bool, cx: &mut Context<Self>) {
        let Some(recording) = self.recordings.iter_mut().find(|r| which(r.by)) else {
            return;
        };
        if let Some(dictation) = &recording.dictation {
            dictation.finish();
            recording.finishing = true;
            cx.notify();
        } else {
            let serial = recording.serial;
            self.recording_failed(serial, Trouble::Nothing, cx);
        }
    }

    fn record(&mut self, by: By, window: WindowId, cx: &mut Context<Self>) {
        self.serial += 1;
        let serial = self.serial;
        self.recordings.retain(|r| r.dictation.is_some());
        for before in &mut self.recordings {
            if let (By::Composer { .. }, Some(dictation)) = (before.by, &before.dictation) {
                dictation.finish();
                before.finishing = true;
            }
        }
        self.recordings.push(Recording {
            serial,
            by,
            window,
            dictation: None,
            finishing: false,
        });
        *self.meter.borrow_mut() = Meter {
            levels: VecDeque::new(),
            since: None,
        };
        let (over, is_over) = oneshot::channel::<()>();
        let before = self.last_over.replace(is_over);
        cx.spawn(async move |this, cx| {
            // Hex takes one recording at a time.
            if let Some(before) = before {
                before.await.ok();
            }
            let started = this.update(cx, |this, _| {
                let discovery = this.discovery.clone();
                let recording = this.recordings.iter_mut().find(|r| r.serial == serial)?;
                let (dictation, events, microphone) = Dictation::start(discovery, by == By::Talk);
                recording.dictation = Some(dictation);
                this.microphone = Some(microphone);
                Some(events)
            });
            if let Ok(Some(mut events)) = started {
                // To the end, so that Hex is free once this is over.
                while let Some(event) = events.next().await {
                    this.update(cx, |this, cx| this.recorded(serial, event, cx))
                        .ok();
                }
            }
            drop(over);
        })
        .detach();
    }

    fn recorded(&mut self, serial: u64, event: hex::Event, cx: &mut Context<Self>) {
        let Some(ix) = self.recordings.iter().position(|r| r.serial == serial) else {
            return;
        };
        let (by, finishing) = (self.recordings[ix].by, self.recordings[ix].finishing);
        let is_last = ix + 1 == self.recordings.len();
        match event {
            hex::Event::Recording | hex::Event::Level(_) if !is_last => {}
            hex::Event::Recording => {
                self.meter.borrow_mut().since = Some(Instant::now());
                cx.notify();
            }
            hex::Event::Level(db) => {
                let mut meter = self.meter.borrow_mut();
                meter.levels.push_back(db);
                if meter.levels.len() > BARS {
                    meter.levels.pop_front();
                }
                drop(meter);
                overlay::refresh(self.recordings[ix].window, cx);
            }
            hex::Event::Heard(heard) if by == By::Talk => self.step(
                match heard {
                    Heard::Started => Input::SpeechStarted,
                    Heard::Ended => Input::SpeechEnded,
                    Heard::Nothing => Input::NothingHeard,
                },
                cx,
            ),
            hex::Event::Heard(_) => {}
            hex::Event::Text(text) => match by {
                By::Talk => {
                    // Hex may end one by itself.
                    if !finishing {
                        self.step(Input::SpeechStarted, cx);
                        self.step(Input::SpeechEnded, cx);
                    }
                    self.recordings.retain(|r| r.serial != serial);
                    self.step(Input::Text(text), cx);
                }
                By::Left(thread) => {
                    self.recordings.remove(ix);
                    if !text.is_empty() {
                        cx.emit(VoiceEvent::Kept { thread, text });
                    }
                    self.release(cx);
                }
                By::Composer { .. } if text.is_empty() => {
                    self.recording_failed(serial, Trouble::Nothing, cx);
                }
                By::Composer { place, .. } => {
                    self.recordings.remove(ix);
                    cx.emit(VoiceEvent::Heard { place, text });
                    self.release(cx);
                }
            },
            hex::Event::Failed(why) => {
                let why = match why {
                    Trouble::NotRunning if !(self.has_hex)() => Trouble::NoHex,
                    why => why,
                };
                self.recording_failed(serial, why, cx);
            }
        }
    }

    fn recording_failed(&mut self, serial: u64, why: Trouble, cx: &mut Context<Self>) {
        let Some(ix) = self.recordings.iter().position(|r| r.serial == serial) else {
            return;
        };
        self.opening = false;
        match self.recordings.remove(ix).by {
            By::Talk => self.step(Input::Failed(why), cx),
            By::Composer { place, .. } => {
                self.trouble = Some((place, why));
                self.release(cx);
            }
            By::Left(_) => self.release(cx),
        }
    }

    pub(super) fn open_hex(&mut self, cx: &mut Context<Self>) {
        (self.open_hex)();
        self.opening = true;
        cx.notify();
    }

    /// The button beside a trouble. Whether to try again.
    pub(super) fn help(&mut self, why: Trouble, cx: &mut Context<Self>) -> bool {
        match why {
            Trouble::NoHex => cx.open_url(hex::HOME_PAGE),
            Trouble::NotRunning if !self.opening => self.open_hex(cx),
            _ => return true,
        }
        false
    }

    /// You type instead.
    pub(super) fn forget_trouble(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.trouble.take_if(|(p, _)| *p == place).is_some() {
            cx.notify();
        }
    }

    // Talk.

    /// Whether Talk is on in `thread`.
    pub(super) fn talks_in(&self, thread: ThreadId) -> bool {
        self.talking
            .as_ref()
            .is_some_and(|t| t.thread == thread && t.talk.listens)
    }

    /// Whether news of `thread` is worth gathering.
    pub(super) fn wants(&self, thread: ThreadId) -> bool {
        self.talks_in(thread)
            || (self.prefs.read == ReadAloud::Always
                && !self.talking.as_ref().is_some_and(|t| t.talk.listens))
    }

    /// The message that is read and which part of it.
    pub(super) fn read_now(&self, message: MessageId) -> Option<&Sentence> {
        let t = self.talking.as_ref()?;
        let say = t.talk.reading().filter(|s| s.message == Some(message))?;
        say.sentences.get(t.sentence)
    }

    pub(super) fn bar(&self, place: Place, thread: ThreadId) -> Option<Bar<'_>> {
        if self.dictates(place) {
            return None;
        }
        let t = self
            .talking
            .as_ref()
            .filter(|t| t.place == place && t.thread == thread)?;
        (t.talk.phase() != Phase::Waiting).then(|| Bar {
            phase: t.talk.phase(),
            listens: t.talk.listens,
            reading: t.talk.reading(),
            heard: t.talk.heard(),
            seconds_left: t.countdown.is_some().then_some(t.seconds_left),
        })
    }

    pub(super) fn talk(&mut self, news: News, working: bool, cx: &mut Context<Self>) {
        if !self.prefs.speak {
            return;
        }
        self.end_talk(cx);
        self.cancel_dictation(cx);
        self.trouble = None;
        let mut talk = Talk::new(
            self.prefs.read != ReadAloud::Off,
            self.prefs.sends_by_itself,
        );
        if self.holds() {
            talk.step(Input::Hold(true));
        }
        let first = talk.start(working, news.asks);
        self.start_talking(talk, news.place, news.window, news.thread);
        self.perform(first, cx);
        cx.notify();
    }

    fn start_talking(&mut self, talk: Talk, place: Place, window: WindowId, thread: ThreadId) {
        self.talking = Some(Talking {
            place,
            window,
            thread,
            talk,
            seconds_left: 0,
            countdown: None,
            sentence: 0,
            reading: None,
        });
    }

    /// What was said and not sent goes to the thread's composer.
    pub(super) fn end_talk(&mut self, cx: &mut Context<Self>) {
        self.later.clear();
        self.step(Input::End, cx);
        self.talking = None;
        cx.notify();
    }

    /// Its window is hidden.
    pub(super) fn end_talk_in(&mut self, place: Place, cx: &mut Context<Self>) {
        let thread = self.talking.as_ref().map(|t| t.thread);
        if let (Some(text), Some(thread)) = (self.leave(place, cx), thread) {
            cx.emit(VoiceEvent::Kept { thread, text });
        }
    }

    /// `place` shows something else from now on. Returns what was said in Talk and not sent.
    pub(super) fn leave(&mut self, place: Place, cx: &mut Context<Self>) -> Option<String> {
        self.cancel(place, cx);
        self.covered.remove(&place);
        self.later.retain(|n| n.place != place);
        let ended = self.talking.as_mut().filter(|t| t.place == place)?;
        let mut kept = None;
        let mut what = ended.talk.step(Input::End);
        what.retain_mut(|what| match what {
            Do::ToComposer(text) => {
                kept = Some(std::mem::take(text));
                false
            }
            _ => true,
        });
        self.perform(what, cx);
        self.talking = None;
        self.read_next(cx);
        cx.notify();
        kept
    }

    /// Talk doesn't go on where you can't see its bar.
    pub(super) fn cover(&mut self, place: Place, covered: bool, cx: &mut Context<Self>) {
        if covered {
            self.covered.insert(place);
            self.cancel(place, cx);
        } else {
            self.covered.remove(&place);
        }
        if self.talking.as_ref().is_some_and(|t| t.place == place) {
            self.step(Input::Hold(self.holds()), cx);
        }
    }

    pub(super) fn is_covered(&self, place: Place) -> bool {
        self.covered.contains(&place)
    }

    pub(super) fn tell(&mut self, news: News, cx: &mut Context<Self>) {
        if self.talks_in(news.thread) {
            let open: Vec<ApprovalId> = news.asks.iter().map(|(id, _)| *id).collect();
            if self
                .talking
                .as_ref()
                .is_some_and(|t| t.talk.open_asks() != open)
            {
                self.step(Input::Asks(news.asks), cx);
            }
            for reply in news.replies {
                self.step(Input::Reply(reply), cx);
            }
            return;
        }
        if self
            .talking
            .as_ref()
            .is_some_and(|t| t.thread == news.thread)
        {
            let replies = news.replies.into_iter().map(Input::Reply);
            self.steps(replies.chain([Input::Asks(news.asks)]), cx);
            return;
        }
        if let Some(waits) = self.later.iter_mut().find(|n| n.thread == news.thread) {
            let open = |id: &ApprovalId| news.asks.iter().any(|(open, _)| open == id);
            waits.new_asks.retain(open);
            waits.new_asks.extend(news.new_asks);
            waits.replies.extend(news.replies);
            waits.asks = news.asks;
            (waits.place, waits.window) = (news.place, news.window);
        } else if self.prefs.read == ReadAloud::Always
            && !(news.new_asks.is_empty() && news.replies.is_empty())
        {
            self.later.push_back(news);
            self.read_next(cx);
        }
    }

    /// Reads aloud without Talk.
    fn read_next(&mut self, cx: &mut Context<Self>) {
        while self.talking.is_none()
            && let Some(news) = self.later.pop_front()
        {
            let known = news.asks.iter().map(|(id, _)| *id);
            let known = known.filter(|id| !news.new_asks.contains(id)).collect();
            self.start_talking(Talk::reader(known), news.place, news.window, news.thread);
            let held = self.holds().then_some(Input::Hold(true));
            let replies = news.replies.into_iter().map(Input::Reply);
            let asks = [Input::Asks(news.asks)];
            self.steps(held.into_iter().chain(replies).chain(asks), cx);
        }
    }

    pub(super) fn step(&mut self, input: Input, cx: &mut Context<Self>) {
        self.steps([input], cx);
    }

    /// All of them for the same Talk, which may be over after the last.
    fn steps(&mut self, inputs: impl IntoIterator<Item = Input>, cx: &mut Context<Self>) {
        for input in inputs {
            let Some(t) = &mut self.talking else {
                return;
            };
            let what = t.talk.step(input);
            self.perform(what, cx);
        }
        let quiet = |t: &mut Talking| !t.talk.listens && t.talk.phase() == Phase::Waiting;
        if !self.holds() && self.talking.take_if(quiet).is_some() {
            self.read_next(cx);
        }
        cx.notify();
    }

    fn perform(&mut self, what: Vec<Do>, cx: &mut Context<Self>) {
        for what in what {
            let Some(t) = &mut self.talking else {
                return;
            };
            let (place, thread, window) = (t.place, t.thread, t.window);
            match what {
                Do::Read(say) => self.read(say, cx),
                Do::StopReading => {
                    t.reading = None;
                    self.speaker.stop();
                }
                Do::Listen => self.record(By::Talk, window, cx),
                Do::Finish => self.finish(|by| by == By::Talk, cx),
                Do::CancelListening => self.recordings.retain(|r| r.by != By::Talk),
                Do::Leave => {
                    for r in self.recordings.iter_mut().filter(|r| r.by == By::Talk) {
                        r.by = By::Left(thread);
                    }
                }
                Do::StartCountdown => {
                    t.seconds_left = SENDS_AFTER;
                    t.countdown = Some(count_down(cx));
                }
                Do::StopCountdown => t.countdown = None,
                Do::Send(text) => {
                    t.countdown = None;
                    cx.emit(VoiceEvent::Send {
                        place,
                        thread,
                        text,
                    });
                }
                Do::ToComposer(text) => cx.emit(VoiceEvent::Kept { thread, text }),
            }
        }
    }

    fn read(&mut self, say: Say, cx: &mut Context<Self>) {
        let Some(t) = &mut self.talking else {
            return;
        };
        let sentences = say.sentences.into_iter().map(|s| s.spoken).collect();
        let (voice, speed) = (self.prefs.voice.clone(), self.prefs.speed);
        let look_up = self.speaker.look_up(voice.as_deref());
        t.sentence = 0;
        t.reading = Some(cx.spawn(async move |this, cx| {
            if let Some(look_up) = look_up {
                let found = cx.background_executor().spawn(async move { look_up() });
                found.await;
            }
            let speaks = this.update(cx, |this, _| {
                this.speaker.speak(sentences, voice.as_deref(), speed)
            });
            let Ok(mut spoken) = speaks else {
                return;
            };
            while let Some(Spoken::Sentence(at)) = spoken.next().await {
                let read = this.update(cx, |this, cx| {
                    if let Some(t) = this.talking.as_mut().filter(|t| t.sentence != at) {
                        t.sentence = at;
                        cx.notify();
                    }
                });
                if read.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                // Lets macOS free what it took to speak.
                this.speaker.stop();
                this.step(Input::ReadDone, cx);
            })
            .ok();
        }));
    }

    pub(super) fn was_spoken(&self, message: MessageId) -> bool {
        self.spoken.contains(&message)
    }

    pub(super) fn mark_spoken(&mut self, message: MessageId, cx: &mut Context<Self>) {
        self.spoken.push_back(message);
        while self.spoken.len() > SPOKEN_KEPT {
            self.spoken.pop_front();
        }
        let (home, all) = (self.crew_home.clone(), serde_json::json!(self.spoken));
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = crate::prefs::write(&home, SPOKEN_KEY, all) {
                    eprintln!("crew: couldn't save which messages were spoken: {e}");
                }
            })
            .detach();
        cx.notify();
    }

    /// Whether Hex records by now. Starting can take it seconds.
    pub(super) fn hears(&self) -> bool {
        self.meter.borrow().since.is_some()
    }

    pub(super) fn meter(&self) -> Rc<RefCell<Meter>> {
        self.meter.clone()
    }

    #[cfg(test)]
    pub(super) fn levels(&self) -> usize {
        self.meter.borrow().levels.len()
    }
}

/// What the bar above or in place of the composer shows.
pub(super) struct Bar<'a> {
    pub(super) phase: Phase,
    /// Off while a reply is only read.
    pub(super) listens: bool,
    pub(super) reading: Option<&'a Say>,
    pub(super) heard: &'a str,
    pub(super) seconds_left: Option<u8>,
}

fn in_composer(place: Place) -> impl Fn(By) -> bool {
    move |by| matches!(by, By::Composer { place: p, .. } if p == place)
}

fn count_down(cx: &mut Context<Voice>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        for left in (0..SENDS_AFTER).rev() {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let counted = this.update(cx, |this, cx| {
                if let Some(t) = &mut this.talking {
                    t.seconds_left = left;
                    cx.notify();
                }
            });
            if counted.is_err() {
                return;
            }
        }
        this.update(cx, |this, cx| {
            this.step(Input::CountdownDone, cx);
        })
        .ok();
    })
}

/// How tall a level's bar is, 0 to 1.
fn share(db: f32) -> f32 {
    ((db + 60.) / 45.).clamp(0.12, 1.)
}

/// The loudness of what the microphone hears. Only this is drawn again while it listens.
pub(super) fn level_bars(meter: Rc<RefCell<Meter>>) -> impl IntoElement {
    let blue = color("accent-blue");
    div()
        .relative()
        .flex_none()
        .w(ui_px(5. * BARS as f32))
        .h(ui_px(16.))
        .child(overlay::moving(
            "level-bars",
            Plays::Asked,
            move |bounds, _, _, window, _| {
                let meter = meter.borrow();
                let step = bounds.size.width / BARS as f32;
                let quiet = BARS - meter.levels.len();
                for n in 0..BARS {
                    let db = n.checked_sub(quiet).map_or(-100., |n| meter.levels[n]);
                    let height = bounds.size.height * share(db);
                    let at = point(
                        bounds.left() + step * n as f32,
                        bounds.top() + (bounds.size.height - height) / 2.,
                    );
                    let bar = Bounds::new(at, size(step * 0.6, height));
                    window.paint_quad(fill(bar, blue).corner_radii(step * 0.3));
                }
            },
        ))
}

/// How long it has been recording: `0:04`.
pub(super) fn recorded_time(meter: Rc<RefCell<Meter>>) -> impl IntoElement {
    let faint = color("text-tertiary");
    div()
        .relative()
        .flex_none()
        .w(ui_px(40.))
        .h(scale::row(16.))
        .text_size(scale::text(12.))
        .child(overlay::moving(
            "recorded-time",
            Plays::Asked,
            move |bounds, _, text, window, cx| {
                let since = meter.borrow().since;
                let secs = since.map_or(0, |s| s.elapsed().as_secs());
                let label: SharedString = format!("{}:{:02}", secs / 60, secs % 60).into();
                let size = text.font_size.to_pixels(window.rem_size());
                let mut run = text.to_run(label.len());
                run.color = faint;
                let line = window.text_system().shape_line(label, size, &[run], None);
                line.paint(
                    bounds.origin,
                    bounds.size.height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
            },
        ))
}
