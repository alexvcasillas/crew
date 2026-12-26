//! Reads sentences aloud with a macOS voice, in Crew's own process.

use futures::channel::mpsc::UnboundedReceiver;

use crate::prefs::Speed;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spoken {
    /// This one began.
    Sentence(usize),
    Done,
}

pub trait Speaker {
    /// Stops what it was reading. `voice` is a [`MacVoice::id`], `None` for the usual one.
    fn speak(
        &self,
        sentences: Vec<String>,
        voice: Option<&str>,
        speed: Speed,
    ) -> UnboundedReceiver<Spoken>;
    /// Finds `voice`, off the UI thread and before `speak`: macOS can take 0.1 s. `None` when it
    /// is known already.
    fn look_up(&self, voice: Option<&str>) -> Option<Box<dyn FnOnce() + Send>>;
    /// At once. Also lets go of what macOS holds for speaking.
    fn stop(&self);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacVoice {
    pub id: String,
    pub name: String,
    /// Such as `en-US`.
    pub language: String,
}

fn base(language: &str) -> String {
    let base = language.split(['-', '_']).next();
    base.unwrap_or("").to_lowercase()
}

/// The Mac's own language if it is English, as Crew and most replies are.
fn usual_language(own: &str) -> &str {
    if base(own) == "en" { own } else { "en-US" }
}

/// The ones to choose from: in the user's languages and English, by name.
fn offered(mut all: Vec<MacVoice>, languages: &[String]) -> Vec<MacVoice> {
    let mut speaks: Vec<String> = languages.iter().map(|l| base(l)).collect();
    speaks.push("en".into());
    all.retain(|v| speaks.contains(&base(&v.language)));
    all.sort_by(|a, b| (&a.name, &a.language).cmp(&(&b.name, &b.language)));
    all
}

/// With the language where two share a name.
pub fn label(voice: &MacVoice, all: &[MacVoice]) -> String {
    if all.iter().filter(|v| v.name == voice.name).count() > 1 {
        format!("{} ({})", voice.name, voice.language)
    } else {
        voice.name.clone()
    }
}

#[cfg(target_os = "macos")]
pub use mac::{MacSpeaker, voices};

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::ffi::CString;
    use std::sync::{Arc, Mutex, PoisonError};

    use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
    use objc2::{AnyThread, DefinedClass, class, define_class, msg_send};

    use super::{MacVoice, Speaker, Spoken, offered, usual_language};
    use crate::mac::{ns_string, rust_string};
    use crate::prefs::Speed;

    struct Reading {
        /// Addresses, only to tell which one a call is about.
        utterances: Vec<usize>,
        tells: UnboundedSender<Spoken>,
    }

    define_class!(
        // SAFETY: NSObject has no requirements on its subclasses, and this has no Drop.
        #[unsafe(super(NSObject))]
        #[name = "CrewSpeechDelegate"]
        #[ivars = Mutex<Reading>]
        struct Delegate;

        impl Delegate {
            #[unsafe(method(speechSynthesizer:didStartSpeechUtterance:))]
            fn started(&self, _: *mut AnyObject, utterance: *mut AnyObject) {
                self.tell(utterance, |ix, _| Some(Spoken::Sentence(ix)));
            }

            #[unsafe(method(speechSynthesizer:didFinishSpeechUtterance:))]
            fn finished(&self, _: *mut AnyObject, utterance: *mut AnyObject) {
                self.tell(utterance, |ix, all| (ix + 1 == all).then_some(Spoken::Done));
            }
        }
    );

    impl Delegate {
        fn new(reading: Reading) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Mutex::new(reading));
            // SAFETY: NSObject's init.
            unsafe { msg_send![super(this), init] }
        }

        fn tell(&self, utterance: *mut AnyObject, what: impl Fn(usize, usize) -> Option<Spoken>) {
            let Ok(reading) = self.ivars().lock() else {
                return;
            };
            let at = utterance as usize;
            let ix = reading.utterances.iter().position(|u| *u == at);
            if let Some(spoken) = ix.and_then(|ix| what(ix, reading.utterances.len())) {
                reading.tells.unbounded_send(spoken).ok();
            }
        }
    }

    /// Loaded only when something is read, or a voice is chosen.
    fn speech_class(name: &str) -> Option<&'static AnyClass> {
        let name = CString::new(name).ok()?;
        AnyClass::get(&name).or_else(|| {
            let path = ns_string("/System/Library/Frameworks/AVFAudio.framework");
            // SAFETY: the types these methods take.
            let loaded: Bool = unsafe {
                let bundle: Option<Retained<AnyObject>> =
                    msg_send![class!(NSBundle), bundleWithPath: &*path];
                msg_send![&*bundle?, load]
            };
            loaded.as_bool().then(|| AnyClass::get(&name)).flatten()
        })
    }

    /// The voice while none is chosen.
    fn usual(voices: &AnyClass) -> Option<Retained<AnyObject>> {
        // SAFETY: the types these methods take.
        unsafe {
            let own: Option<Retained<AnyObject>> = msg_send![voices, currentLanguageCode];
            let own = rust_string(own);
            let language = ns_string(usual_language(&own));
            msg_send![voices, voiceWithLanguage: &*language]
        }
    }

    /// A voice, by the id that was asked for.
    struct Found {
        id: Option<String>,
        voice: Option<Retained<AnyObject>>,
    }

    // SAFETY: an AVSpeechSynthesisVoice never changes.
    unsafe impl Send for Found {}

    fn find(id: Option<String>) -> Found {
        let voice = speech_class("AVSpeechSynthesisVoice").and_then(|voices| {
            let chosen: Option<Retained<AnyObject>> = id.as_deref().and_then(|id| {
                // SAFETY: the types this method takes.
                unsafe { msg_send![voices, voiceWithIdentifier: &*ns_string(id)] }
            });
            chosen.or_else(|| usual(voices))
        });
        Found { id, voice }
    }

    #[derive(Default)]
    pub struct MacSpeaker {
        found: Arc<Mutex<Option<Found>>>,
        now: RefCell<Option<(Retained<AnyObject>, Retained<Delegate>)>>,
    }

    impl MacSpeaker {
        fn start(
            &self,
            sentences: &[String],
            voice: Option<&str>,
            speed: Speed,
            tells: UnboundedSender<Spoken>,
        ) -> Option<()> {
            let synthesizer = speech_class("AVSpeechSynthesizer")?;
            let utterance = speech_class("AVSpeechUtterance")?;
            let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
            let voice = found
                .as_ref()
                .filter(|f| f.id.as_deref() == voice)
                .and_then(|f| f.voice.as_ref());
            // Of 0 to 1, where 0.5 is macOS's own.
            let rate: f32 = match speed {
                Speed::Slower => 0.42,
                Speed::Normal => 0.5,
                Speed::Faster => 0.56,
            };
            // SAFETY: the types these methods take, on the main thread, where `Speaker` is used.
            unsafe {
                let utterances: Vec<Retained<AnyObject>> = sentences
                    .iter()
                    .map(|text| {
                        let one: Retained<AnyObject> =
                            msg_send![utterance, speechUtteranceWithString: &*ns_string(text)];
                        let () = msg_send![&*one, setRate: rate];
                        if let Some(voice) = voice {
                            let () = msg_send![&*one, setVoice: &**voice];
                        }
                        #[cfg(debug_assertions)]
                        if std::env::var_os("CREW_VOICE_SILENT").is_some() {
                            let () = msg_send![&*one, setVolume: 0f32];
                        }
                        one
                    })
                    .collect();
                let delegate = Delegate::new(Reading {
                    utterances: utterances
                        .iter()
                        .map(|u| Retained::as_ptr(u) as usize)
                        .collect(),
                    tells,
                });
                let synthesizer: Retained<AnyObject> = msg_send![synthesizer, new];
                let () = msg_send![&*synthesizer, setDelegate: &*delegate];
                for one in &utterances {
                    let () = msg_send![&*synthesizer, speakUtterance: &**one];
                }
                *self.now.borrow_mut() = Some((synthesizer, delegate));
            }
            Some(())
        }
    }

    impl Speaker for MacSpeaker {
        fn speak(
            &self,
            sentences: Vec<String>,
            voice: Option<&str>,
            speed: Speed,
        ) -> UnboundedReceiver<Spoken> {
            self.stop();
            let (tells, told) = unbounded();
            let started = !sentences.is_empty()
                && self
                    .start(&sentences, voice, speed, tells.clone())
                    .is_some();
            if !started {
                tells.unbounded_send(Spoken::Done).ok();
            }
            told
        }

        fn look_up(&self, voice: Option<&str>) -> Option<Box<dyn FnOnce() + Send>> {
            let known = self.found.lock().unwrap_or_else(PoisonError::into_inner);
            if known.as_ref().is_some_and(|f| f.id.as_deref() == voice) {
                return None;
            }
            let (found, id) = (self.found.clone(), voice.map(str::to_string));
            Some(Box::new(move || {
                let voice = find(id);
                *found.lock().unwrap_or_else(PoisonError::into_inner) = Some(voice);
            }))
        }

        fn stop(&self) {
            const AT_ONCE: isize = 0;
            if let Some((synthesizer, _delegate)) = self.now.borrow_mut().take() {
                // SAFETY: the types these methods take.
                unsafe {
                    let none = std::ptr::null::<AnyObject>();
                    let () = msg_send![&*synthesizer, setDelegate: none];
                    let _: Bool = msg_send![&*synthesizer, stopSpeakingAtBoundary: AT_ONCE];
                }
            }
        }
    }

    /// The usual voice, and those to choose from. Slow the first time, so call it off the UI
    /// thread.
    pub fn voices() -> (Option<MacVoice>, Vec<MacVoice>) {
        const NOVELTY: usize = 1;
        let Some(class) = speech_class("AVSpeechSynthesisVoice") else {
            return (None, Vec::new());
        };
        // SAFETY: the types these methods take; `list` holds what `at` gives while it is read.
        unsafe {
            let read = |voice: &AnyObject| MacVoice {
                id: rust_string(msg_send![voice, identifier]),
                name: rust_string(msg_send![voice, name]),
                language: rust_string(msg_send![voice, language]),
            };
            let list: Retained<AnyObject> = msg_send![class, speechVoices];
            let count: usize = msg_send![&*list, count];
            let mut all = Vec::new();
            for ix in 0..count {
                let voice: Retained<AnyObject> = msg_send![&*list, objectAtIndex: ix];
                let has_traits: Bool =
                    msg_send![&*voice, respondsToSelector: objc2::sel!(voiceTraits)];
                let traits: usize = if has_traits.as_bool() {
                    msg_send![&*voice, voiceTraits]
                } else {
                    0
                };
                if traits & NOVELTY == 0 {
                    all.push(read(&voice));
                }
            }
            let languages: Retained<AnyObject> = msg_send![class!(NSLocale), preferredLanguages];
            let count: usize = msg_send![&*languages, count];
            let languages: Vec<String> = (0..count)
                .map(|ix| rust_string(msg_send![&*languages, objectAtIndex: ix]))
                .collect();
            (usual(class).map(|v| read(&v)), offered(all, &languages))
        }
    }
}

#[cfg(test)]
pub mod fake {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

    use super::{Speaker, Spoken};
    use crate::prefs::Speed;

    /// Reads nothing aloud: the test says how far it is.
    #[derive(Clone, Default)]
    pub struct FakeSpeaker(Rc<RefCell<Said>>, Arc<AtomicBool>);

    #[derive(Default)]
    struct Said {
        all: Vec<Vec<String>>,
        now: Option<UnboundedSender<Spoken>>,
        stops: usize,
        /// Whether the voice was looked up when it last spoke.
        knew: bool,
    }

    impl Speaker for FakeSpeaker {
        fn speak(
            &self,
            sentences: Vec<String>,
            _: Option<&str>,
            _: Speed,
        ) -> UnboundedReceiver<Spoken> {
            let (tells, told) = unbounded();
            let mut said = self.0.borrow_mut();
            said.all.push(sentences);
            said.knew = !self.1.load(Relaxed);
            said.now = Some(tells);
            told
        }

        fn look_up(&self, _: Option<&str>) -> Option<Box<dyn FnOnce() + Send>> {
            let unknown = self.1.clone();
            unknown
                .load(Relaxed)
                .then(|| Box::new(move || unknown.store(false, Relaxed)) as _)
        }

        fn stop(&self) {
            let mut said = self.0.borrow_mut();
            said.now = None;
            said.stops += 1;
        }
    }

    impl FakeSpeaker {
        pub fn all(&self) -> Vec<Vec<String>> {
            self.0.borrow().all.clone()
        }

        pub fn forget_voice(&self) {
            self.1.store(true, Relaxed);
        }

        pub fn knew_its_voice(&self) -> bool {
            self.0.borrow().knew
        }

        pub fn speaking(&self) -> bool {
            self.0.borrow().now.is_some()
        }

        pub fn tell(&self, spoken: Spoken) {
            let said = self.0.borrow();
            let now = said.now.as_ref().expect("nothing is read");
            now.unbounded_send(spoken).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MacVoice, label, offered, usual_language};

    fn voice(name: &str, language: &str) -> MacVoice {
        MacVoice {
            id: format!("{name}-{language}"),
            name: name.into(),
            language: language.into(),
        }
    }

    #[test]
    fn offers_the_users_languages_and_english() {
        let all = vec![
            voice("Mónica", "es-ES"),
            voice("Samantha", "en-US"),
            voice("Anna", "de-DE"),
            voice("Daniel", "en-GB"),
        ];
        let names: Vec<String> = offered(all, &["es-ES".into()])
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(names, ["Daniel", "Mónica", "Samantha"]);
    }

    #[test]
    fn reads_english_unless_told_otherwise() {
        assert_eq!(usual_language("es-ES"), "en-US");
        assert_eq!(usual_language("en-GB"), "en-GB");
    }

    #[test]
    fn a_shared_name_says_its_language() {
        let all = [
            voice("Eddy", "en-GB"),
            voice("Eddy", "en-US"),
            voice("Samantha", "en-US"),
        ];
        assert_eq!(label(&all[1], &all), "Eddy (en-US)");
        assert_eq!(label(&all[2], &all), "Samantha");
    }
}
