//! Talk: a reply is read, you answer, what you said is sent. What happened goes in, what to do
//! comes out. It never listens while something is read or while an ask is open, and it can only
//! send a message: there is nothing here that answers an ask.

use std::collections::VecDeque;

use crew_core::ids::{ApprovalId, MessageId};

use super::say::Sentence;

/// Why it isn't listening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// Hex isn't on this Mac.
    NoHex,
    NotRunning,
    /// Hex is recording for something else.
    Busy,
    Failed,
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Say {
    pub who: String,
    pub question: bool,
    /// The reply it is from, to show what is read.
    pub message: Option<MessageId>,
    pub sentences: Vec<Sentence>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// An agent's final reply.
    Reply(Say),
    /// Every open ask of the thread, with what to read of it.
    Asks(Vec<(ApprovalId, Say)>),
    /// All of it was read.
    ReadDone,
    Skip,
    SpeechStarted,
    SpeechEnded,
    NothingHeard,
    /// What Hex heard, after `Finish`.
    Text(String),
    Failed(Trouble),
    CountdownDone,
    SendNow,
    Edit,
    Again,
    /// You dictate into the composer: nothing is read and Talk doesn't listen meanwhile.
    Hold(bool),
    /// Whether replies and asks are read aloud from now on.
    Reads(bool),
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Do {
    Read(Say),
    StopReading,
    Listen,
    /// Stop recording and get the text.
    Finish,
    CancelListening,
    StartCountdown,
    StopCountdown,
    Send(String),
    ToComposer(String),
    /// Talk is over, but the text that is still on its way goes to the thread's message box.
    Leave,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// For an agent, or for you to answer an ask or type.
    Waiting,
    Reading,
    Listening,
    Transcribing,
    /// About to send what was heard.
    Ready,
    Stuck(Trouble),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mic {
    Off,
    On,
    /// No longer recording, the text is on its way.
    Finishing,
}

#[derive(Debug)]
pub struct Talk {
    phase: Phase,
    reads: bool,
    pub sends_by_itself: bool,
    /// Off, it only reads.
    pub listens: bool,
    mic: Mic,
    /// You spoke since the microphone was turned on.
    spoke: bool,
    heard: String,
    counting: bool,
    /// What Hex still hears goes to the composer.
    park: bool,
    reading: Option<(Option<ApprovalId>, Say)>,
    replies: VecDeque<Say>,
    open_asks: Vec<ApprovalId>,
    unread_asks: VecDeque<(ApprovalId, Say)>,
    /// It's your turn, as soon as nothing is in the way.
    your_turn: bool,
    held: bool,
    ended: bool,
}

impl Talk {
    pub fn new(reads: bool, sends_by_itself: bool) -> Self {
        Self {
            phase: Phase::Waiting,
            reads,
            sends_by_itself,
            listens: true,
            mic: Mic::Off,
            spoke: false,
            heard: String::new(),
            counting: false,
            park: false,
            reading: None,
            replies: VecDeque::new(),
            open_asks: Vec::new(),
            unread_asks: VecDeque::new(),
            your_turn: false,
            held: false,
            ended: false,
        }
    }

    /// Only reads what comes, not the asks that were open already.
    pub fn reader(open_asks: Vec<ApprovalId>) -> Self {
        Self {
            listens: false,
            open_asks,
            ..Self::new(true, false)
        }
    }

    /// Turned on. `working` while an agent has yet to reply.
    pub fn start(&mut self, working: bool, asks: Vec<(ApprovalId, Say)>) -> Vec<Do> {
        self.your_turn = !working;
        self.step(Input::Asks(asks))
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn open_asks(&self) -> &[ApprovalId] {
        &self.open_asks
    }

    pub fn heard(&self) -> &str {
        &self.heard
    }

    pub fn reading(&self) -> Option<&Say> {
        self.reading.as_ref().map(|(_, say)| say)
    }

    pub fn step(&mut self, input: Input) -> Vec<Do> {
        let mut out = Vec::new();
        if self.ended {
            return out;
        }
        match input {
            Input::Reply(say) => {
                if self.reads && !say.sentences.is_empty() {
                    self.replies.push_back(say);
                    if self.phase == Phase::Listening && !self.spoke {
                        self.let_go(&mut out);
                    }
                } else if self.idle() {
                    self.your_turn = true;
                }
            }
            Input::Asks(asks) => self.asks(asks, &mut out),
            Input::ReadDone => self.read_done(),
            Input::Skip => self.stop_reading(&mut out),
            Input::Reads(reads) => {
                self.reads = reads;
                if !reads {
                    self.your_turn |= !self.replies.is_empty();
                    self.replies.clear();
                    self.unread_asks.clear();
                    self.stop_reading(&mut out);
                }
            }
            Input::SpeechStarted if self.mic == Mic::On => {
                self.spoke = true;
                self.stop_countdown(&mut out);
                self.phase = Phase::Listening;
            }
            Input::SpeechEnded if self.mic == Mic::On && self.spoke => self.finish(&mut out),
            Input::NothingHeard if self.mic == Mic::On && !self.spoke => {
                self.cancel(&mut out);
                if self.phase == Phase::Listening {
                    self.phase = Phase::Stuck(Trouble::Nothing);
                }
            }
            Input::Text(text) if self.mic == Mic::Finishing => {
                self.mic = Mic::Off;
                self.add(&text);
                if self.park {
                    self.hand_over(&mut out);
                } else if self.heard.is_empty() {
                    self.phase = Phase::Stuck(Trouble::Nothing);
                } else {
                    self.phase = Phase::Ready;
                    self.listen(&mut out);
                    if self.sends_by_itself {
                        self.counting = true;
                        out.push(Do::StartCountdown);
                    }
                }
            }
            Input::Failed(why) if self.mic != Mic::Off => {
                self.mic = Mic::Off;
                if self.phase != Phase::Ready {
                    let parked = self.park;
                    self.hand_over(&mut out);
                    if !parked {
                        self.phase = Phase::Stuck(why);
                    }
                }
            }
            Input::CountdownDone if self.counting => {
                self.counting = false;
                self.send(&mut out);
            }
            Input::SendNow if self.phase == Phase::Ready => {
                self.stop_countdown(&mut out);
                self.send(&mut out);
            }
            Input::Edit => match self.phase {
                Phase::Ready | Phase::Listening => {
                    self.stop_countdown(&mut out);
                    self.cancel(&mut out);
                    self.hand_over(&mut out);
                }
                Phase::Transcribing => self.park = true,
                Phase::Stuck(_) => self.phase = Phase::Waiting,
                Phase::Waiting | Phase::Reading => {}
            },
            Input::Again => {
                if matches!(self.phase, Phase::Stuck(_)) {
                    self.phase = Phase::Waiting;
                    self.your_turn = true;
                }
            }
            Input::Hold(held) => {
                self.held = held;
                if held {
                    self.stop_reading(&mut out);
                    self.let_go(&mut out);
                }
            }
            Input::End => {
                if self.reading.take().is_some() {
                    out.push(Do::StopReading);
                }
                self.stop_countdown(&mut out);
                if self.mic == Mic::On && self.spoke {
                    self.finish(&mut out);
                }
                let writes_down = self.mic == Mic::Finishing;
                self.cancel(&mut out);
                self.hand_over(&mut out);
                if writes_down {
                    out.push(Do::Leave);
                }
                self.ended = true;
                return out;
            }
            _ => {}
        }
        self.go_on(&mut out);
        out
    }

    fn asks(&mut self, asks: Vec<(ApprovalId, Say)>, out: &mut Vec<Do>) {
        let known = std::mem::take(&mut self.open_asks);
        self.open_asks = asks.iter().map(|(id, _)| *id).collect();
        self.unread_asks
            .retain(|(id, _)| self.open_asks.contains(id));
        if self.reads {
            let new = asks.into_iter().filter(|(id, _)| !known.contains(id));
            self.unread_asks.extend(new);
        }
        // Answered while it was read.
        if let Some((Some(id), _)) = &self.reading
            && !self.open_asks.contains(id)
        {
            out.push(Do::StopReading);
            self.read_done();
        }
        if !self.open_asks.is_empty() {
            self.let_go(out);
        }
    }

    /// Stops listening and sending. What you said goes to the composer.
    fn let_go(&mut self, out: &mut Vec<Do>) {
        match self.phase {
            Phase::Ready => {
                self.stop_countdown(out);
                self.cancel(out);
                self.hand_over(out);
            }
            Phase::Listening if self.spoke => {
                self.park = true;
                self.finish(out);
            }
            Phase::Listening => {
                self.cancel(out);
                self.your_turn = true;
                self.phase = Phase::Waiting;
            }
            Phase::Transcribing => self.park = true,
            Phase::Stuck(_) => self.phase = Phase::Waiting,
            Phase::Waiting | Phase::Reading => {}
        }
    }

    /// Nothing you said is on its way.
    fn idle(&self) -> bool {
        matches!(
            self.phase,
            Phase::Waiting | Phase::Reading | Phase::Stuck(_)
        )
    }

    /// What comes next, once nothing is going on.
    fn go_on(&mut self, out: &mut Vec<Do>) {
        if !self.idle() || self.held || self.reading.is_some() || self.mic != Mic::Off {
            return;
        }
        let next = match self.unread_asks.pop_front() {
            Some((id, say)) => Some((Some(id), say)),
            None => self.replies.pop_front().map(|say| (None, say)),
        };
        if let Some((id, say)) = next {
            out.push(Do::Read(say.clone()));
            self.reading = Some((id, say));
            self.phase = Phase::Reading;
        } else if self.open_asks.is_empty() && self.your_turn && self.listens {
            self.your_turn = false;
            self.phase = Phase::Listening;
            self.listen(out);
        }
    }

    fn stop_reading(&mut self, out: &mut Vec<Do>) {
        if self.reading.is_some() {
            out.push(Do::StopReading);
        }
        self.read_done();
    }

    fn read_done(&mut self) {
        if let Some((ask, _)) = self.reading.take() {
            self.your_turn |= ask.is_none();
            self.phase = Phase::Waiting;
        }
    }

    fn listen(&mut self, out: &mut Vec<Do>) {
        self.mic = Mic::On;
        self.spoke = false;
        out.push(Do::Listen);
    }

    fn finish(&mut self, out: &mut Vec<Do>) {
        self.mic = Mic::Finishing;
        self.phase = Phase::Transcribing;
        out.push(Do::Finish);
    }

    fn cancel(&mut self, out: &mut Vec<Do>) {
        if self.mic == Mic::On {
            out.push(Do::CancelListening);
        }
        self.mic = Mic::Off;
    }

    fn stop_countdown(&mut self, out: &mut Vec<Do>) {
        if std::mem::take(&mut self.counting) {
            out.push(Do::StopCountdown);
        }
    }

    fn add(&mut self, text: &str) {
        let text = text.trim();
        if !self.heard.is_empty() && !text.is_empty() {
            self.heard.push(' ');
        }
        self.heard.push_str(text);
    }

    fn send(&mut self, out: &mut Vec<Do>) {
        self.cancel(out);
        self.phase = Phase::Waiting;
        out.push(Do::Send(std::mem::take(&mut self.heard)));
    }

    fn hand_over(&mut self, out: &mut Vec<Do>) {
        self.park = false;
        self.phase = Phase::Waiting;
        if !self.heard.is_empty() {
            out.push(Do::ToComposer(std::mem::take(&mut self.heard)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(who: &str) -> Say {
        Say {
            who: who.into(),
            question: false,
            message: None,
            sentences: vec![Sentence::plain("Done.")],
        }
    }

    fn ask(who: &str) -> (ApprovalId, Say) {
        let question = Say {
            question: true,
            ..say(who)
        };
        (ApprovalId::new(), question)
    }

    fn text(t: &str) -> Input {
        Input::Text(t.into())
    }

    /// On, and listening after a reply was read.
    fn listening(sends: bool) -> Talk {
        let mut talk = Talk::new(true, sends);
        assert_eq!(talk.start(true, vec![]), []);
        assert_eq!(
            talk.step(Input::Reply(say("Forge"))),
            [Do::Read(say("Forge"))]
        );
        assert_eq!(talk.phase(), Phase::Reading);
        assert_eq!(talk.step(Input::ReadDone), [Do::Listen]);
        assert_eq!(talk.phase(), Phase::Listening);
        talk
    }

    /// With "Do it." heard and about to be sent.
    fn ready(sends: bool) -> Talk {
        let mut talk = listening(sends);
        assert_eq!(talk.step(Input::SpeechStarted), []);
        assert_eq!(talk.step(Input::SpeechEnded), [Do::Finish]);
        assert_eq!(talk.phase(), Phase::Transcribing);
        let next = talk.step(text("Do it."));
        match sends {
            true => assert_eq!(next, [Do::Listen, Do::StartCountdown]),
            false => assert_eq!(next, [Do::Listen]),
        }
        assert_eq!(talk.phase(), Phase::Ready);
        talk
    }

    #[test]
    fn a_reply_is_read_then_answered_then_sent() {
        let mut talk = ready(true);
        assert_eq!(talk.heard(), "Do it.");
        assert_eq!(
            talk.step(Input::CountdownDone),
            [Do::CancelListening, Do::Send("Do it.".into())]
        );
        assert_eq!(talk.phase(), Phase::Waiting);
        assert_eq!(talk.heard(), "");
    }

    #[test]
    fn with_nobody_working_it_listens_at_once() {
        let mut talk = Talk::new(true, true);
        assert_eq!(talk.start(false, vec![]), [Do::Listen]);
        let mut talk = Talk::new(true, true);
        let (id, question) = ask("Forge");
        assert_eq!(
            talk.start(false, vec![(id, question.clone())]),
            [Do::Read(question)]
        );
        assert_eq!(talk.step(Input::ReadDone), []);
    }

    #[test]
    fn going_on_talking_adds_to_the_message() {
        let mut talk = ready(true);
        assert_eq!(talk.step(Input::SpeechStarted), [Do::StopCountdown]);
        assert_eq!(talk.phase(), Phase::Listening);
        assert_eq!(talk.step(Input::CountdownDone), []);
        assert_eq!(talk.step(Input::SpeechEnded), [Do::Finish]);
        assert_eq!(
            talk.step(text("And test it.")),
            [Do::Listen, Do::StartCountdown]
        );
        assert_eq!(talk.heard(), "Do it. And test it.");
    }

    #[test]
    fn a_noise_while_it_counts_down_changes_nothing() {
        let mut talk = ready(true);
        talk.step(Input::SpeechStarted);
        talk.step(Input::SpeechEnded);
        assert_eq!(talk.step(text("  ")), [Do::Listen, Do::StartCountdown]);
        assert_eq!(talk.heard(), "Do it.");
    }

    #[test]
    fn by_click_it_waits_for_send_now() {
        let mut talk = ready(false);
        assert_eq!(talk.step(Input::CountdownDone), []);
        assert_eq!(talk.step(Input::NothingHeard), [Do::CancelListening]);
        assert_eq!(talk.phase(), Phase::Ready);
        assert_eq!(talk.step(Input::SendNow), [Do::Send("Do it.".into())]);
    }

    #[test]
    fn edit_puts_it_in_the_composer_and_sends_nothing() {
        let mut talk = ready(true);
        assert_eq!(
            talk.step(Input::Edit),
            [
                Do::StopCountdown,
                Do::CancelListening,
                Do::ToComposer("Do it.".into())
            ]
        );
        assert_eq!(talk.phase(), Phase::Waiting);
        assert_eq!(talk.step(Input::CountdownDone), []);
        assert_eq!(talk.step(Input::SendNow), []);
    }

    #[test]
    fn nothing_said_is_told_and_can_be_tried_again() {
        let mut talk = listening(true);
        assert_eq!(talk.step(Input::NothingHeard), [Do::CancelListening]);
        assert_eq!(talk.phase(), Phase::Stuck(Trouble::Nothing));
        assert_eq!(talk.step(Input::Again), [Do::Listen]);
        talk.step(Input::SpeechStarted);
        talk.step(Input::SpeechEnded);
        assert_eq!(talk.step(text("")), []);
        assert_eq!(talk.phase(), Phase::Stuck(Trouble::Nothing));
    }

    #[test]
    fn what_was_heard_is_kept_when_hex_fails() {
        let mut talk = ready(true);
        talk.step(Input::SpeechStarted);
        assert_eq!(
            talk.step(Input::Failed(Trouble::NotRunning)),
            [Do::ToComposer("Do it.".into())]
        );
        assert_eq!(talk.phase(), Phase::Stuck(Trouble::NotRunning));
        // Only what listens for more failed: the message still goes.
        let mut talk = ready(true);
        assert_eq!(talk.step(Input::Failed(Trouble::Busy)), []);
        assert_eq!(talk.phase(), Phase::Ready);
        assert_eq!(talk.step(Input::CountdownDone), [Do::Send("Do it.".into())]);
    }

    #[test]
    fn skip_stops_reading_and_goes_on() {
        let mut talk = Talk::new(true, true);
        talk.start(true, vec![]);
        talk.step(Input::Reply(say("Forge")));
        talk.step(Input::Reply(say("Scout")));
        assert_eq!(
            talk.step(Input::Skip),
            [Do::StopReading, Do::Read(say("Scout"))]
        );
        assert_eq!(talk.step(Input::Skip), [Do::StopReading, Do::Listen]);
    }

    #[test]
    fn an_ask_is_read_and_nothing_is_listened_to_until_it_is_answered() {
        let mut talk = Talk::new(true, true);
        talk.start(true, vec![]);
        let (id, question) = ask("Forge");
        let asks = Input::Asks(vec![(id, question.clone())]);
        assert_eq!(talk.step(asks.clone()), [Do::Read(question)]);
        assert_eq!(talk.step(asks), []);
        assert_eq!(talk.step(Input::ReadDone), []);
        assert_eq!(talk.phase(), Phase::Waiting);
        assert_eq!(talk.step(Input::Again), []);
        assert_eq!(
            talk.step(Input::Reply(say("Scout"))),
            [Do::Read(say("Scout"))]
        );
        assert_eq!(talk.step(Input::ReadDone), []);
        assert_eq!(talk.step(Input::Asks(vec![])), [Do::Listen]);
    }

    #[test]
    fn an_ask_that_opens_while_you_speak_ends_the_recording_and_keeps_the_words() {
        let mut talk = listening(true);
        talk.step(Input::SpeechStarted);
        let (id, question) = ask("Forge");
        assert_eq!(
            talk.step(Input::Asks(vec![(id, question.clone())])),
            [Do::Finish]
        );
        assert_eq!(
            talk.step(text("Yes, allow it.")),
            [Do::ToComposer("Yes, allow it.".into()), Do::Read(question)]
        );
    }

    #[test]
    fn an_ask_that_opens_before_sending_stops_the_send() {
        let mut talk = ready(true);
        let (id, question) = ask("Forge");
        assert_eq!(
            talk.step(Input::Asks(vec![(id, question.clone())])),
            [
                Do::StopCountdown,
                Do::CancelListening,
                Do::ToComposer("Do it.".into()),
                Do::Read(question)
            ]
        );
        assert_eq!(talk.step(Input::CountdownDone), []);
        assert_eq!(talk.step(Input::SendNow), []);
    }

    #[test]
    fn a_reply_while_you_are_silent_is_read_and_while_you_speak_it_waits() {
        let mut talk = listening(true);
        assert_eq!(
            talk.step(Input::Reply(say("Scout"))),
            [Do::CancelListening, Do::Read(say("Scout"))]
        );
        let mut talk = listening(true);
        talk.step(Input::SpeechStarted);
        assert_eq!(talk.step(Input::Reply(say("Scout"))), []);
        talk.step(Input::SpeechEnded);
        talk.step(text("Do it."));
        assert_eq!(
            talk.step(Input::CountdownDone),
            [
                Do::CancelListening,
                Do::Send("Do it.".into()),
                Do::Read(say("Scout"))
            ]
        );
    }

    #[test]
    fn with_reading_off_it_goes_straight_to_listening() {
        let mut talk = Talk::new(false, true);
        talk.start(true, vec![]);
        assert_eq!(talk.step(Input::Reply(say("Forge"))), [Do::Listen]);
        let (id, question) = ask("Forge");
        assert_eq!(
            talk.step(Input::Asks(vec![(id, question)])),
            [Do::CancelListening]
        );
        assert_eq!(talk.step(Input::Asks(vec![])), [Do::Listen]);
    }

    #[test]
    fn a_reader_reads_what_is_new_and_never_listens() {
        let (old, new) = (ask("Forge"), ask("Sentinel"));
        let mut talk = Talk::reader(vec![old.0]);
        let out = talk.step(Input::Asks(vec![old, new.clone()]));
        assert_eq!(out, vec![Do::Read(new.1)]);
        assert_eq!(talk.step(Input::Asks(vec![])), vec![Do::StopReading]);
        assert_eq!(
            talk.step(Input::Reply(say("Forge"))),
            vec![Do::Read(say("Forge"))]
        );
        assert_eq!(talk.step(Input::ReadDone), vec![]);
        assert_eq!(talk.phase(), Phase::Waiting);
    }

    #[test]
    fn dictating_into_the_composer_holds_it() {
        let mut talk = Talk::new(true, true);
        talk.start(true, vec![]);
        assert_eq!(talk.step(Input::Hold(true)), []);
        assert_eq!(talk.step(Input::Reply(say("Forge"))), []);
        assert_eq!(talk.step(Input::Hold(false)), [Do::Read(say("Forge"))]);
        assert_eq!(talk.step(Input::Hold(true)), [Do::StopReading]);
        assert_eq!(talk.step(Input::Hold(false)), [Do::Listen]);
    }

    #[test]
    fn end_stops_everything() {
        let mut talk = Talk::new(true, true);
        talk.start(true, vec![]);
        talk.step(Input::Reply(say("Forge")));
        assert_eq!(talk.step(Input::End), [Do::StopReading]);
        assert_eq!(listening(true).step(Input::End), [Do::CancelListening]);
        assert_eq!(
            ready(true).step(Input::End),
            [
                Do::StopCountdown,
                Do::CancelListening,
                Do::ToComposer("Do it.".into())
            ]
        );
    }

    #[test]
    fn ending_it_keeps_what_is_still_being_written_down() {
        let mut talk = ready(true);
        talk.step(Input::SpeechStarted);
        talk.step(Input::SpeechEnded);
        assert_eq!(
            talk.step(Input::End),
            [Do::ToComposer("Do it.".into()), Do::Leave]
        );
        let mut talk = listening(true);
        talk.step(Input::SpeechStarted);
        assert_eq!(talk.step(Input::End), [Do::Finish, Do::Leave]);
    }

    #[test]
    fn turned_off_nothing_more_is_read() {
        let mut talk = Talk::new(true, true);
        talk.start(true, vec![]);
        talk.step(Input::Reply(say("Forge")));
        talk.step(Input::Reply(say("Scout")));
        assert_eq!(
            talk.step(Input::Reads(false)),
            [Do::StopReading, Do::Listen]
        );
        assert_eq!(talk.step(Input::Reply(say("Scout"))), []);

        let mut reader = Talk::reader(vec![]);
        reader.step(Input::Reply(say("Forge")));
        reader.step(Input::Reply(say("Scout")));
        let (id, question) = ask("Forge");
        reader.step(Input::Asks(vec![(id, question)]));
        assert_eq!(reader.step(Input::Reads(false)), [Do::StopReading]);
        assert_eq!(reader.phase(), Phase::Waiting);
    }

    #[test]
    fn a_reply_with_nothing_to_read_before_sending_changes_nothing() {
        let code = Say {
            sentences: vec![],
            ..say("Scout")
        };
        let mut talk = ready(true);
        assert_eq!(talk.step(Input::Reply(code.clone())), []);
        assert_eq!(
            talk.step(Input::CountdownDone),
            [Do::CancelListening, Do::Send("Do it.".into())]
        );
        assert_eq!(talk.phase(), Phase::Waiting, "the agent works now");
        assert_eq!(talk.step(Input::Reply(code)), [Do::Listen]);
    }

    /// Any order of events, sensible or not.
    #[test]
    fn it_never_listens_while_reading_or_while_an_ask_is_open() {
        for seed in 0..3_000u64 {
            let mut seed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut next = |n: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % n
            };
            let mut talk = Talk::new(next(4) > 0, next(4) > 0);
            let (mut mic, mut voice, mut held) = (false, false, false);
            let mut asks: Vec<(ApprovalId, Say)> = Vec::new();
            let mut said: Vec<String> = Vec::new();
            let mut todo = talk.start(next(2) == 0, vec![]);
            let mut log: Vec<String> = Vec::new();
            for n in 0..60 {
                for d in todo.drain(..) {
                    log.push(format!("  {d:?}"));
                    match d {
                        Do::Read(_) => {
                            assert!(!mic && !voice && !held, "{log:#?}");
                            voice = true;
                        }
                        Do::StopReading => voice = false,
                        Do::Listen => {
                            assert!(!mic && !voice && !held && asks.is_empty(), "{log:#?}");
                            mic = true;
                        }
                        Do::Finish | Do::CancelListening => {
                            assert!(mic, "{log:#?}");
                            mic = false;
                        }
                        Do::Send(text) => {
                            assert!(asks.is_empty(), "{log:#?}");
                            assert!(
                                text.split(' ').all(|w| said.iter().any(|s| s == w)),
                                "{log:#?}"
                            );
                        }
                        Do::StartCountdown | Do::StopCountdown | Do::ToComposer(_) | Do::Leave => {}
                    }
                }
                assert!(!(mic && (voice || held || !asks.is_empty())), "{log:#?}");
                let input = match next(16) {
                    0 | 1 => Input::Reply(say("Forge")),
                    2 => {
                        asks.push(ask("Forge"));
                        Input::Asks(asks.clone())
                    }
                    3 => {
                        asks.pop();
                        Input::Asks(asks.clone())
                    }
                    4 | 5 => {
                        voice = false;
                        Input::ReadDone
                    }
                    6 => Input::Skip,
                    7 => Input::SpeechStarted,
                    8 => Input::SpeechEnded,
                    9 => Input::NothingHeard,
                    10 => {
                        said.push(format!("w{n}"));
                        Input::Text(format!("w{n}"))
                    }
                    11 => {
                        mic = false;
                        Input::Failed(Trouble::Busy)
                    }
                    12 => Input::CountdownDone,
                    13 => [Input::SendNow, Input::Edit][next(2) as usize].clone(),
                    14 => [Input::Again, Input::Reads(false), Input::Reads(true)][next(3) as usize]
                        .clone(),
                    _ => {
                        held = !held;
                        // The recording for the composer only starts once Talk let go.
                        Input::Hold(held)
                    }
                };
                log.push(format!("{input:?}"));
                todo = talk.step(input);
            }
            for d in todo.into_iter().chain(talk.step(Input::End)) {
                match d {
                    Do::Finish | Do::CancelListening => mic = false,
                    Do::Listen => mic = true,
                    Do::StopReading => voice = false,
                    Do::Read(_) => voice = true,
                    _ => {}
                }
            }
            assert!(!mic && !voice, "{log:#?}");
            assert_eq!(talk.step(Input::Reply(say("Forge"))), []);
        }
    }
}
