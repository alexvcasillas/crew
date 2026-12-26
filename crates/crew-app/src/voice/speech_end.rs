//! When someone stops speaking, from the microphone's level alone.

use std::collections::VecDeque;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    Started,
    Ended,
    /// Nobody spoke.
    Nothing,
}

/// Speech has to go on for this long to count, so a click or a door doesn't.
const STARTS_AFTER: Duration = Duration::from_millis(120);
const GOES_ON_AFTER: Duration = Duration::from_millis(60);
pub const ENDS_AFTER: Duration = Duration::from_millis(1_500);
pub const GIVES_UP_AFTER: Duration = Duration::from_secs(20);
/// How far back the quietest level counts as the room's noise. Longer while someone speaks, who
/// may not pause for a while.
const ROOM: Duration = Duration::from_secs(3);
const ROOM_SPEAKING: Duration = Duration::from_secs(10);
/// Speech is this much louder than the room, in dB.
const OVER_ROOM: f32 = 12.;
const OVER_ROOM_SPEAKING: f32 = 9.;
const QUIETEST_SPEECH: f32 = -55.;
/// Below this the microphone isn't running yet, which says nothing about the room.
const NO_SIGNAL: f32 = -100.;

/// Give it every level of one recording.
#[derive(Debug, Default)]
pub struct EndOfSpeech {
    since: Option<Duration>,
    last: VecDeque<f32>,
    room: VecDeque<(Duration, f32)>,
    loud_since: Option<Duration>,
    /// When speech was last heard, once it started.
    spoke: Option<Duration>,
    over: bool,
}

impl EndOfSpeech {
    /// `at` is since the recording started.
    pub fn level(&mut self, at: Duration, rms_db: f32) -> Option<Heard> {
        if self.over {
            return None;
        }
        let db = if rms_db.is_finite() { rms_db } else { -120. };
        let since = *self.since.get_or_insert(at);
        self.last.push_back(db);
        if self.last.len() > 3 {
            self.last.pop_front();
        }
        let level = self.last.iter().sum::<f32>() / self.last.len() as f32;
        if db > NO_SIGNAL {
            self.room.push_back((at, db));
        }
        while self.room.front().is_some_and(|r| r.0 + ROOM_SPEAKING < at) {
            self.room.pop_front();
        }
        let (back, over_room, takes) = match self.spoke {
            Some(_) => (ROOM_SPEAKING, OVER_ROOM_SPEAKING, GOES_ON_AFTER),
            None => (ROOM, OVER_ROOM, STARTS_AFTER),
        };
        let room = self
            .room
            .iter()
            .filter(|r| r.0 + back >= at)
            .map(|r| r.1)
            .fold(f32::INFINITY, f32::min);
        if level > (room + over_room).max(QUIETEST_SPEECH) {
            let loud_since = *self.loud_since.get_or_insert(at);
            if at - loud_since >= takes {
                return self.spoke.replace(at).is_none().then_some(Heard::Started);
            }
        } else {
            self.loud_since = None;
        }
        let (quiet_since, patience, heard) = match self.spoke {
            Some(spoke) => (spoke, ENDS_AFTER, Heard::Ended),
            None => (since, GIVES_UP_AFTER, Heard::Nothing),
        };
        self.over = at - quiet_since >= patience;
        self.over.then_some(heard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u64 = 30;

    /// A room and someone in it, a level every 30 ms. The same numbers every time.
    struct Room {
        rule: EndOfSpeech,
        at: u64,
        noise: f32,
        /// How far the noise jumps around, in dB.
        swing: f32,
        seed: u32,
        heard: Vec<(Heard, u64)>,
    }

    impl Room {
        fn new(noise: f32, swing: f32) -> Self {
            Self {
                rule: EndOfSpeech::default(),
                at: 0,
                noise,
                swing,
                seed: 7,
                heard: Vec::new(),
            }
        }

        fn random(&mut self) -> f32 {
            self.seed = self.seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            ((self.seed >> 16) & 0x7fff) as f32 / 16_384. - 1.
        }

        fn frame(&mut self, db: f32) {
            let at = Duration::from_millis(self.at);
            if let Some(heard) = self.rule.level(at, db) {
                self.heard.push((heard, self.at));
            }
            self.at += FRAME;
        }

        fn quiet(mut self, ms: u64) -> Self {
            for _ in 0..ms / FRAME {
                let db = self.noise + self.random() * self.swing;
                self.frame(db);
            }
            self
        }

        /// Syllables of 180 ms with a dip of 60 ms between them, as loud as `db`.
        fn speaks(mut self, ms: u64, db: f32) -> Self {
            for i in 0..ms / FRAME {
                let voice = if i % 8 < 6 { db } else { db - 18. };
                let voice = voice + self.random() * 4.;
                let noise = self.noise + self.random() * self.swing;
                self.frame(voice.max(noise));
            }
            self
        }

        fn events(&self) -> Vec<Heard> {
            self.heard.iter().map(|(h, _)| *h).collect()
        }

        fn when(&self, heard: Heard) -> u64 {
            self.heard.iter().find(|(h, _)| *h == heard).unwrap().1
        }
    }

    #[test]
    fn a_quiet_room() {
        let room = Room::new(-65., 2.)
            .quiet(1_000)
            .speaks(2_000, -30.)
            .quiet(3_000);
        assert_eq!(room.events(), [Heard::Started, Heard::Ended]);
        assert!(room.when(Heard::Started) < 1_300);
        let ended = room.when(Heard::Ended);
        assert!((4_350..4_800).contains(&ended), "{ended}");
    }

    #[test]
    fn a_noisy_room() {
        let room = Room::new(-42., 4.)
            .quiet(1_000)
            .speaks(2_000, -22.)
            .quiet(3_000);
        assert_eq!(room.events(), [Heard::Started, Heard::Ended]);
        let ended = room.when(Heard::Ended);
        assert!((4_350..5_100).contains(&ended), "{ended}");
    }

    #[test]
    fn a_soft_voice() {
        let room = Room::new(-68., 2.)
            .quiet(600)
            .speaks(2_000, -46.)
            .quiet(2_500);
        assert_eq!(room.events(), [Heard::Started, Heard::Ended]);
    }

    #[test]
    fn a_short_pause_is_not_the_end() {
        for pause in [400, 800, 1_200] {
            let room = Room::new(-60., 3.)
                .quiet(600)
                .speaks(1_500, -30.)
                .quiet(pause)
                .speaks(1_500, -30.)
                .quiet(2_500);
            assert_eq!(room.events(), [Heard::Started, Heard::Ended], "{pause}");
            assert!(room.when(Heard::Ended) > 3_600 + pause + 1_300, "{pause}");
        }
    }

    #[test]
    fn a_long_silence_is_nothing_heard() {
        for (noise, swing) in [(-70., 1.), (-60., 3.), (-42., 4.)] {
            let room = Room::new(noise, swing).quiet(25_000);
            assert_eq!(room.events(), [Heard::Nothing], "{noise}");
            assert_eq!(room.when(Heard::Nothing) / 100, 200, "{noise}");
        }
    }

    #[test]
    fn a_microphone_that_starts_silent_sets_no_floor() {
        let mut room = Room::new(-120., 0.).quiet(300);
        room.noise = -45.;
        room.swing = 3.;
        let room = room.quiet(10_000);
        assert_eq!(room.events(), []);
    }

    #[test]
    fn a_click_or_a_door_is_not_speech() {
        let mut room = Room::new(-60., 2.).quiet(1_000);
        room.frame(-15.);
        room.frame(-25.);
        assert_eq!(room.quiet(3_000).events(), []);
    }

    #[test]
    fn someone_already_speaking_is_heard() {
        let room = Room::new(-60., 2.).speaks(2_500, -28.).quiet(2_500);
        assert_eq!(room.events(), [Heard::Started, Heard::Ended]);
        assert!(room.when(Heard::Started) < 600);
    }

    #[test]
    fn a_long_answer_is_one_answer() {
        let room = Room::new(-55., 3.)
            .quiet(500)
            .speaks(60_000, -30.)
            .quiet(2_500);
        assert_eq!(room.events(), [Heard::Started, Heard::Ended]);
        assert!(room.when(Heard::Ended) > 61_000);
    }

    #[test]
    fn a_fan_that_starts_meanwhile_does_not_keep_it_open_for_ever() {
        let mut room = Room::new(-62., 2.).quiet(500).speaks(2_000, -28.);
        room.noise = -45.;
        let room = room.quiet(15_000);
        assert_eq!(room.events(), [Heard::Started, Heard::Ended]);
    }

    #[test]
    fn bad_numbers_are_silence() {
        let mut rule = EndOfSpeech::default();
        for i in 0..100 {
            let at = Duration::from_millis(i * FRAME);
            assert_eq!(rule.level(at, f32::NAN), None);
        }
    }
}
