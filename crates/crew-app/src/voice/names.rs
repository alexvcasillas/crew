//! Names in what was said. Plain code: the agent spoken to becomes the @mention, and a word that
//! was likely a name misheard gets a mark. Nothing is replaced without you.

use std::ops::Range;

/// The names Crew knows, as you'd write them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Known {
    pub agents: Vec<String>,
    /// Projects and channels.
    pub others: Vec<String>,
}

/// A word that was likely `name`.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub range: Range<usize>,
    pub name: String,
    /// What to put there: `name`, or `@name` for the agent spoken to.
    pub with: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Draft {
    pub text: String,
    pub marks: Vec<Mark>,
}

struct Word {
    range: Range<usize>,
    lower: String,
}

fn words(text: &str) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    for (i, c) in text.char_indices().filter(|(_, c)| c.is_alphanumeric()) {
        match words.last_mut() {
            Some(w) if w.range.end == i => {
                w.range.end = i + c.len_utf8();
                w.lower.extend(c.to_lowercase());
            }
            _ => words.push(Word {
                range: i..i + c.len_utf8(),
                lower: c.to_lowercase().collect(),
            }),
        }
    }
    words
}

struct Name<'a> {
    name: &'a str,
    agent: bool,
    words: Vec<String>,
    /// Its words as one.
    joined: String,
}

fn names(known: &Known) -> Vec<Name<'_>> {
    let agents = known.agents.iter().map(|n| (n, true));
    agents
        .chain(known.others.iter().map(|n| (n, false)))
        .map(|(name, agent)| {
            let words: Vec<String> = words(name).into_iter().map(|w| w.lower).collect();
            Name {
                name,
                agent,
                joined: words.concat(),
                words,
            }
        })
        .filter(|n| !n.words.is_empty())
        .collect()
}

/// Whether the words from `at` on are `name`, however it's spaced.
fn is_name(text: &str, said: &[Word], at: usize, name: &Name) -> bool {
    said.len() >= at + name.words.len()
        && name
            .words
            .iter()
            .zip(&said[at..])
            .all(|(n, w)| *n == w.lower)
        && said[at..at + name.words.len()].windows(2).all(|pair| {
            text[pair[0].range.end..pair[1].range.start]
                .chars()
                .all(|c| matches!(c, ' ' | '-' | '_' | '.' | '/'))
        })
}

const GREETINGS: [&str; 5] = ["hey", "hi", "hello", "ok", "okay"];
/// After a name, these say something about it: "Forge is done".
const ABOUT: &[&str] = &[
    "is", "isn", "was", "wasn", "has", "hasn", "had", "does", "doesn", "didn", "and", "or", "said",
    "says", "wrote", "made", "makes", "finished", "told", "tells", "thinks", "thought", "needs",
    "needed", "wants", "wanted", "got", "gets", "went", "goes", "added", "changed", "fixed",
    "found", "broke", "just", "already", "also", "may", "might", "must", "won", "couldn", "asked",
    "replied", "seems", "looks", "works", "worked", "knows", "keeps",
];
/// These too, unless "you" follows: "Forge, can you…".
const ASKING: [&str; 7] = ["can", "could", "would", "will", "should", "did", "are"];

/// What comes after the name of the agent spoken to, or `None` when `after` shows it's only
/// talked about.
fn spoken_to(after: &str) -> Option<&str> {
    let rest = after.trim_start();
    if let Some(rest) = rest.strip_prefix([',', ':', ';', '.', '!', '?']) {
        return Some(rest.trim_start());
    }
    if rest.is_empty() {
        return Some(rest);
    }
    // "Forge's", "Forge-like".
    if !after.starts_with(char::is_whitespace) {
        return None;
    }
    let next = words(rest);
    let word = |i: usize| next.get(i).map(|w: &Word| w.lower.as_str());
    let first = word(0)?;
    let about = ABOUT.contains(&first) || (ASKING.contains(&first) && word(1) != Some("you"));
    (!about).then_some(rest)
}

fn without_at_signs(heard: &str) -> String {
    let mut out = String::with_capacity(heard.len());
    let mut chars = heard.chars().peekable();
    while let Some(c) = chars.next() {
        let starts = out
            .chars()
            .next_back()
            .is_none_or(|p| p.is_whitespace() || p == '(');
        if c == '@' && starts && chars.peek().is_some_and(|n| n.is_alphanumeric()) {
            continue;
        }
        out.push(c);
    }
    out
}

/// What was heard, as a draft. `addressed` is false when the message mentions someone already.
pub fn draft(heard: &str, known: &Known, addressed: bool) -> Draft {
    let mut text = without_at_signs(heard.trim());
    let names = names(known);
    let said = words(&text);
    let first = usize::from(said.first().is_some_and(|w| GREETINGS.contains(&&*w.lower)));
    let starts = |w: &Word| match first {
        0 => w.range.start == 0,
        _ => text[said[0].range.end..w.range.start]
            .chars()
            .all(|c| matches!(c, ' ' | ',')),
    };
    let start = said.get(first).filter(|w| addressed && starts(w));
    let mut to_misheard = false;
    if let Some(word) = start {
        let to = names
            .iter()
            .filter(|n| n.agent && is_name(&text, &said, first, n))
            .max_by_key(|n| n.words.len());
        match to {
            Some(to) => {
                let end = said[first + to.words.len() - 1].range.end;
                if let Some(rest) = spoken_to(&text[end..]) {
                    text = format!("@{} {rest}", to.name).trim_end().to_string();
                }
            }
            None => to_misheard = spoken_to(&text[word.range.end..]).is_some(),
        }
    }
    let marks = marks(&text, &names, to_misheard.then_some(first));
    Draft { text, marks }
}

/// `to` is the word where the agent spoken to would be.
fn marks(text: &str, names: &[Name], to: Option<usize>) -> Vec<Mark> {
    let said = words(text);
    let mut marks = Vec::new();
    let mut at = 0;
    while at < said.len() {
        if let Some(known) = names
            .iter()
            .filter(|n| is_name(text, &said, at, n))
            .map(|n| n.words.len())
            .max()
        {
            at += known;
            continue;
        }
        let word = &said[at];
        let one = (!COMMON.contains(&&*word.lower))
            .then(|| closest(&word.lower, names, 1))
            .flatten();
        let two = || {
            let next = said.get(at + 1)?;
            let apart = &text[word.range.end..next.range.start];
            let both = format!("{}{}", word.lower, next.lower);
            (apart == " ").then(|| closest(&both, names, 2)).flatten()
        };
        let (name, end, taken) = match one {
            Some(name) => (name, word.range.end, 1),
            None => match two() {
                Some(name) => (name, said[at + 1].range.end, 2),
                None => {
                    at += 1;
                    continue;
                }
            },
        };
        let to_agent = name.agent && to == Some(at);
        marks.push(Mark {
            range: word.range.start..end,
            name: name.name.to_string(),
            with: format!("{}{}", if to_agent { "@" } else { "" }, name.name),
        });
        at += taken;
    }
    marks
}

/// The name `heard`, of `n` words, was likely meant to be.
fn closest<'a>(heard: &str, names: &'a [Name<'a>], n: usize) -> Option<&'a Name<'a>> {
    let sound = Sound::of(heard)?;
    names
        .iter()
        .filter(|name| {
            let Some(named) = Sound::of(&name.joined) else {
                return false;
            };
            if sound != named || heard == name.joined {
                return false;
            }
            match sound.consonants.len() {
                0 | 1 => false,
                2 => n == 1 && heard.len() >= 4 && edits(heard, &name.joined) <= 1,
                3 => n == 1 && heard.len() >= 4,
                _ => true,
            }
        })
        .min_by_key(|name| edits(heard, &name.joined))
}

/// How a word sounds, roughly: enough to tell that `Supercut` was `supakit`.
#[derive(Debug, PartialEq)]
struct Sound {
    first: char,
    consonants: String,
    syllables: usize,
    /// The first vowel, for a word too short to know by its consonants.
    vowel: Option<char>,
}

impl Sound {
    /// `None` for what isn't written in plain letters and digits.
    fn of(word: &str) -> Option<Self> {
        if word.is_empty() || !word.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let w: Vec<char> = word.to_ascii_lowercase().chars().collect();
        let vowel = |i: usize| match w.get(i) {
            Some('a' | 'e' | 'i' | 'o' | 'u') => true,
            Some('y') => i > 0,
            _ => false,
        };
        let soft = |i: usize| matches!(w.get(i), Some('e' | 'i' | 'y'));
        let mut consonants = String::new();
        let mut vowels: Vec<String> = Vec::new();
        let mut i = 0;
        while i < w.len() {
            if vowel(i) {
                let from = i;
                while vowel(i) || (w.get(i) == Some(&'w') && !vowel(i + 1)) {
                    i += 1;
                }
                let silent = i == w.len() && w[from..] == ['e'] && !vowels.is_empty();
                if !silent {
                    vowels.push(w[from..i].iter().collect());
                }
                continue;
            }
            let next = w.get(i + 1).copied();
            let after_vowel = i > 0 && vowel(i - 1);
            let (sound, taken) = match (w[i], next) {
                ('p', Some('h')) => ("f", 2),
                ('c', Some('h')) => ("C", 2),
                ('s', Some('h')) => ("S", 2),
                ('t', Some('h')) => ("T", 2),
                ('c', Some('k')) => ("k", 2),
                ('d', Some('g')) if soft(i + 2) => ("j", 2),
                ('g', Some('h')) if after_vowel => ("", 2),
                ('k', Some('n')) | ('w', Some('r')) if i == 0 => ("", 1),
                ('c', _) if soft(i + 1) => ("s", 1),
                ('c' | 'q', _) => ("k", 1),
                ('g', _) if soft(i + 1) => ("j", 1),
                ('x', _) => ("ks", 1),
                ('z', _) => ("s", 1),
                ('r', _) if after_vowel && !vowel(i + 1) => ("", 1),
                ('w' | 'h' | 'y', _) => ("", 1),
                _ => ("=", 1),
            };
            // A doubled letter sounds once.
            let doubled = i > 0 && w[i - 1] == w[i] && !w[i].is_ascii_digit();
            match sound {
                _ if doubled => {}
                "=" => consonants.push(w[i]),
                sound => consonants.push_str(sound),
            }
            i += taken;
        }
        let first = match w[0] {
            'a' | 'e' | 'i' | 'o' | 'u' => 'A',
            c @ ('h' | 'w' | 'y') => c,
            _ => consonants.chars().next()?,
        };
        let vowel = (consonants.len() <= 3)
            .then(|| vowels.first())
            .flatten()
            .map(|v| match v.as_str() {
                "u" | "oo" | "ew" | "ue" | "ui" | "eu" => 'U',
                "ou" | "ow" | "au" | "aw" => 'W',
                v => match v.as_bytes()[0] {
                    b'a' => 'A',
                    b'o' => 'O',
                    b'u' => 'U',
                    _ => 'E',
                },
            });
        Some(Self {
            first,
            consonants,
            syllables: vowels.len(),
            vowel,
        })
    }
}

fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let swap = corner + usize::from(x != *y);
            corner = row[j + 1];
            row[j + 1] = swap.min(corner + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// `marks` after `old` was edited into `new`: moved along, less those the edit touched.
pub fn follow(marks: Vec<Mark>, old: &str, new: &str) -> Vec<Mark> {
    let same = |a: &mut dyn Iterator<Item = (char, char)>| -> usize {
        a.take_while(|(x, y)| x == y)
            .map(|(x, _)| x.len_utf8())
            .sum()
    };
    let before = same(&mut old.chars().zip(new.chars()));
    let after = same(&mut old[before..].chars().rev().zip(new[before..].chars().rev()));
    let touched = before..old.len() - after;
    let in_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    marks
        .into_iter()
        .filter_map(|mut mark| {
            if mark.range.start >= touched.end {
                mark.range.start = mark.range.start + new.len() - old.len();
                mark.range.end = mark.range.end + new.len() - old.len();
            } else if mark.range.end > touched.start {
                return None;
            }
            let grown = in_word(new[..mark.range.start].chars().next_back())
                || in_word(new[mark.range.end..].chars().next());
            (!grown).then_some(mark)
        })
        .collect()
}

/// Words said often enough that they are more likely meant than a name that sounds the same.
const COMMON: &[&str] = &[
    "able",
    "about",
    "above",
    "across",
    "actually",
    "after",
    "again",
    "against",
    "alone",
    "along",
    "already",
    "also",
    "always",
    "another",
    "answer",
    "anyone",
    "anything",
    "around",
    "back",
    "because",
    "been",
    "before",
    "begin",
    "behind",
    "being",
    "below",
    "best",
    "better",
    "between",
    "bigger",
    "blue",
    "board",
    "both",
    "bottom",
    "branch",
    "bring",
    "browser",
    "build",
    "button",
    "call",
    "came",
    "cannot",
    "card",
    "care",
    "case",
    "cause",
    "center",
    "certain",
    "change",
    "channel",
    "check",
    "class",
    "clean",
    "clear",
    "click",
    "close",
    "code",
    "color",
    "column",
    "come",
    "command",
    "commit",
    "common",
    "complete",
    "copy",
    "corner",
    "correct",
    "could",
    "count",
    "course",
    "create",
    "created",
    "credit",
    "cross",
    "crowd",
    "crow",
    "current",
    "cursor",
    "data",
    "date",
    "days",
    "deal",
    "default",
    "delete",
    "deploy",
    "design",
    "detail",
    "different",
    "does",
    "doing",
    "done",
    "door",
    "down",
    "draft",
    "during",
    "each",
    "early",
    "easy",
    "edge",
    "edit",
    "either",
    "else",
    "empty",
    "enough",
    "enter",
    "error",
    "even",
    "ever",
    "every",
    "everything",
    "example",
    "expect",
    "extra",
    "fact",
    "fail",
    "failed",
    "fall",
    "false",
    "family",
    "fast",
    "feature",
    "feel",
    "field",
    "file",
    "files",
    "fill",
    "final",
    "find",
    "fine",
    "finish",
    "first",
    "five",
    "fixed",
    "flat",
    "float",
    "folder",
    "follow",
    "font",
    "food",
    "force",
    "forget",
    "form",
    "found",
    "four",
    "free",
    "friend",
    "from",
    "front",
    "full",
    "function",
    "general",
    "getting",
    "give",
    "going",
    "gone",
    "good",
    "great",
    "green",
    "group",
    "grow",
    "half",
    "hand",
    "happen",
    "hard",
    "have",
    "having",
    "head",
    "hear",
    "heard",
    "height",
    "hello",
    "help",
    "here",
    "high",
    "hold",
    "home",
    "hour",
    "house",
    "however",
    "idea",
    "image",
    "import",
    "inside",
    "instead",
    "into",
    "issue",
    "item",
    "itself",
    "just",
    "keep",
    "kind",
    "know",
    "large",
    "last",
    "late",
    "later",
    "lawn",
    "layer",
    "lead",
    "learn",
    "least",
    "leave",
    "left",
    "less",
    "level",
    "life",
    "light",
    "like",
    "line",
    "lines",
    "link",
    "list",
    "little",
    "live",
    "load",
    "local",
    "long",
    "look",
    "loose",
    "lose",
    "loud",
    "love",
    "lunar",
    "made",
    "main",
    "make",
    "many",
    "maybe",
    "mean",
    "menu",
    "merge",
    "message",
    "middle",
    "might",
    "mind",
    "minute",
    "miss",
    "model",
    "month",
    "more",
    "morning",
    "most",
    "move",
    "much",
    "must",
    "name",
    "near",
    "need",
    "never",
    "next",
    "nice",
    "night",
    "none",
    "note",
    "nothing",
    "number",
    "often",
    "once",
    "only",
    "open",
    "order",
    "other",
    "over",
    "page",
    "paper",
    "part",
    "past",
    "path",
    "people",
    "place",
    "plan",
    "play",
    "please",
    "point",
    "press",
    "price",
    "problem",
    "project",
    "pull",
    "push",
    "question",
    "quick",
    "quiet",
    "quite",
    "read",
    "ready",
    "real",
    "really",
    "reason",
    "release",
    "remove",
    "rename",
    "reply",
    "request",
    "rest",
    "result",
    "return",
    "review",
    "right",
    "room",
    "round",
    "same",
    "save",
    "scale",
    "school",
    "score",
    "screen",
    "script",
    "scroll",
    "search",
    "second",
    "section",
    "seem",
    "send",
    "sent",
    "server",
    "service",
    "setting",
    "settings",
    "seven",
    "several",
    "shape",
    "short",
    "should",
    "show",
    "side",
    "simple",
    "since",
    "single",
    "size",
    "skip",
    "sleep",
    "slow",
    "small",
    "some",
    "someone",
    "something",
    "soon",
    "sort",
    "sound",
    "source",
    "space",
    "speak",
    "speed",
    "spend",
    "spoke",
    "stand",
    "start",
    "state",
    "stay",
    "still",
    "stop",
    "store",
    "story",
    "string",
    "style",
    "such",
    "support",
    "sure",
    "switch",
    "system",
    "table",
    "take",
    "talk",
    "task",
    "team",
    "tell",
    "test",
    "tests",
    "text",
    "than",
    "thank",
    "thanks",
    "that",
    "them",
    "then",
    "there",
    "these",
    "they",
    "thing",
    "think",
    "this",
    "those",
    "though",
    "thread",
    "three",
    "through",
    "time",
    "today",
    "together",
    "tomorrow",
    "took",
    "tool",
    "toward",
    "tree",
    "true",
    "turn",
    "type",
    "under",
    "until",
    "update",
    "upon",
    "user",
    "value",
    "very",
    "view",
    "voice",
    "wait",
    "walk",
    "want",
    "warn",
    "watch",
    "week",
    "well",
    "went",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "white",
    "whole",
    "will",
    "window",
    "with",
    "without",
    "word",
    "words",
    "work",
    "world",
    "worse",
    "would",
    "write",
    "wrong",
    "year",
    "yellow",
    "yesterday",
    "your",
];

/// What Talk sends of `heard`: as [`draft`], but never a command, also not after a mention.
pub fn to_send(heard: &str, known: &Known) -> String {
    not_a_command(&draft(&not_a_command(heard), known, true).text)
}

fn not_a_command(text: &str) -> String {
    let bare = |t: &str| {
        t.trim_start_matches(|c: char| c == '/' || c.is_whitespace())
            .to_string()
    };
    let (mut mentions, mut rest) = (String::new(), bare(text));
    while rest.starts_with('@')
        && let Some(end) = rest.find(char::is_whitespace)
    {
        mentions.push_str(&rest[..end]);
        mentions.push(' ');
        rest = bare(&rest[end..]);
    }
    mentions + &rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> Known {
        let s = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
        Known {
            agents: s(&[
                "Forge",
                "Sentinel",
                "Scout",
                "Luna",
                "Sun",
                "Security-Engineer",
            ]),
            others: s(&["supakit", "crewd", "general", "crew", "ragnaonline-v2"]),
        }
    }

    fn text(heard: &str) -> String {
        draft(heard, &known(), true).text
    }

    fn marked(heard: &str) -> Vec<(String, String)> {
        let d = draft(heard, &known(), true);
        d.marks
            .into_iter()
            .map(|m| (d.text[m.range].to_string(), m.with))
            .collect()
    }

    fn pair(word: &str, with: &str) -> (String, String) {
        (word.into(), with.into())
    }

    #[test]
    fn the_agent_spoken_to_is_mentioned() {
        assert_eq!(
            text("Forge, do that, then Sentinel reviews it."),
            "@Forge do that, then Sentinel reviews it."
        );
        assert_eq!(text("forge do that"), "@Forge do that");
        assert_eq!(text("FORGE. Do that."), "@Forge Do that.");
        assert_eq!(text("Hey Forge, do that."), "@Forge do that.");
        assert_eq!(text("OK, Scout: look at it"), "@Scout look at it");
        assert_eq!(text("Forge, is it done?"), "@Forge is it done?");
        assert_eq!(text("Forge can you do that?"), "@Forge can you do that?");
        assert_eq!(text("Forge"), "@Forge");
    }

    #[test]
    fn a_name_of_more_words() {
        assert_eq!(
            text("Security engineer, check it"),
            "@Security-Engineer check it"
        );
    }

    #[test]
    fn an_agent_only_talked_about_is_not_mentioned() {
        for said in [
            "Forge is done.",
            "Forge can do that later.",
            "Forge and Sentinel are done.",
            "Forge said it works.",
            "Forge's branch is fine.",
            "Then Sentinel reviews it.",
            "Do it like Forge, Sentinel.",
            "Hey there, ask Forge.",
            "Forgery is bad.",
        ] {
            assert_eq!(text(said), said);
        }
    }

    #[test]
    fn a_heard_at_sign_starts_nobody() {
        assert_eq!(text("Tell @Sentinel about it"), "Tell Sentinel about it");
        assert_eq!(
            text("@Forge ask @Sentinel, mail a@b.com"),
            "@Forge ask Sentinel, mail a@b.com"
        );
    }

    #[test]
    fn a_message_that_mentions_someone_gets_no_second_mention() {
        let d = draft("Forge, do that.", &known(), false);
        assert_eq!(d.text, "Forge, do that.");
    }

    #[test]
    fn a_likely_mishearing_is_marked_and_left_alone() {
        let said = "Do it like Supercut does.";
        assert_eq!(text(said), said);
        assert_eq!(marked(said), [pair("Supercut", "supakit")]);
        assert_eq!(marked("Restart crude."), [pair("crude", "crewd")]);
        assert_eq!(marked("SUPERCUT"), [pair("SUPERCUT", "supakit")]);
        assert_eq!(marked("Open super cut now"), [pair("super cut", "supakit")]);
        assert_eq!(marked("Supercut's tests"), [pair("Supercut", "supakit")]);
    }

    #[test]
    fn a_misheard_agent_spoken_to_would_be_mentioned() {
        assert_eq!(
            marked("Centinel, look at it."),
            [pair("Centinel", "@Sentinel")]
        );
        assert_eq!(
            marked("Then Centinel looks."),
            [pair("Centinel", "Sentinel")]
        );
    }

    #[test]
    fn a_name_heard_right_is_not_marked() {
        assert_eq!(marked("Look at supakit and Crewd in general."), []);
        assert_eq!(marked("Ragnaonline v2 is up"), []);
    }

    #[test]
    fn ordinary_words_are_not_marked() {
        let prose = "The crowd was crude oil free and the crew created a cruel credit card. \
            Forget the force, the fridge and the forged forage. Could you check the general \
            idea, then run some tests and send the result to me? A skate park, a scoot, the \
            sect and the socket. My son came soon and saw the sun. The sentence was sent in \
            a sentimental tone. I suspect the spigot, the sprocket and the spaghetti. \
            Several support tickets supported a separate super kit of circuits. \
            Screw the screwed crate, the carrot and the cured career, and learn the lines \
            on the lawn alone. Please make sure that every button works with the keyboard, \
            because people who cannot use a mouse need that more than anything else.";
        let found = marked(prose);
        // "super kit" is as close to supakit as speech gets.
        assert_eq!(
            found,
            [pair("crude", "crewd"), pair("super kit", "supakit")]
        );
    }

    #[test]
    fn marks_follow_an_edit() {
        let d = draft("Do it like Supercut does.", &known(), true);
        let before = "Please do it like Supercut does.";
        let moved = follow(d.marks.clone(), &d.text, before);
        assert_eq!(&before[moved[0].range.clone()], "Supercut");
        let after = "Do it like Supercut would.";
        assert_eq!(follow(d.marks.clone(), &d.text, after), d.marks);
        assert_eq!(
            follow(d.marks.clone(), &d.text, "Do it like Supercat does."),
            []
        );
        assert_eq!(
            follow(d.marks.clone(), &d.text, "Do it like Supercuts does."),
            []
        );
        assert_eq!(follow(d.marks, &d.text, ""), []);
    }

    #[test]
    fn other_scripts_and_odd_text_are_fine() {
        for said in [
            "",
            "   ",
            "¡Hola! ¿Qué tal?",
            "日本語 テスト",
            "🙂 🙂",
            "@",
            "@@ @",
        ] {
            let d = draft(said, &known(), true);
            assert_eq!(d.marks, []);
        }
    }

    #[test]
    fn what_is_said_is_never_a_command() {
        let sent = |heard: &str| to_send(heard, &known());
        for (heard, says) in [
            ("/compact", "compact"),
            (" / /compact now", "compact now"),
            ("Forge, /compact", "@Forge compact"),
            ("/Forge, /compact", "@Forge compact"),
            ("Security Engineer: //clear", "@Security-Engineer clear"),
            ("Look in src/ui, and/or ask.", "Look in src/ui, and/or ask."),
            ("Forge, use src/ui.", "@Forge use src/ui."),
            ("/", ""),
        ] {
            assert_eq!(sent(heard), says, "{heard}");
        }
    }
}
