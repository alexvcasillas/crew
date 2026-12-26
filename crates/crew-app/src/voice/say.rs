//! What of a reply is read aloud: its first sentences, without code, paths, links or tables.

use std::ops::Range;

use crate::markdown::{Block, Doc, bare_urls};

#[derive(Debug, Clone, PartialEq)]
pub struct Sentence {
    pub spoken: String,
    /// The text it is from and where in it, to show it while it's read.
    pub text: String,
    pub range: Range<usize>,
}

impl Sentence {
    /// A sentence that isn't in a message.
    pub fn plain(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            spoken: text.clone(),
            range: 0..text.len(),
            text,
        }
    }
}

const SENTENCES: usize = 4;
/// Half a minute at the normal speed.
const LETTERS: usize = 400;

pub fn first_sentences(doc: &Doc) -> Vec<Sentence> {
    let mut said = Vec::new();
    collect(&doc.blocks, &mut said);
    let mut letters = 0;
    let mut first = Vec::new();
    for mut sentence in said {
        letters += sentence.spoken.len();
        if first.is_empty() {
            sentence.spoken = cut(&sentence.spoken);
        } else if letters > LETTERS {
            break;
        }
        first.push(sentence);
        if first.len() == SENTENCES {
            break;
        }
    }
    first
}

/// `text` for the voice, cut to a length one listens to: a question an agent asks.
pub fn question(text: &str) -> String {
    cut(&spoken(text, 0..text.len(), &paths_and_links(text)))
}

fn cut(text: &str) -> String {
    if text.len() <= LETTERS {
        return text.to_string();
    }
    let end = text.floor_char_boundary(LETTERS);
    let end = text[..end].rfind(' ').unwrap_or(end);
    text[..end].to_string()
}

/// Stops once there is more than enough.
fn collect(blocks: &[Block], said: &mut Vec<Sentence>) {
    for block in blocks {
        if said.len() >= SENTENCES {
            return;
        }
        match block {
            Block::Paragraph(text) => {
                let mut out = paths_and_links(&text.text);
                out.extend(
                    text.spans
                        .iter()
                        .filter(|s| s.style.code)
                        .map(|s| s.range.clone()),
                );
                said.extend(sentences(&text.text, &out).into_iter().filter_map(|range| {
                    let spoken = spoken(&text.text, range.clone(), &out);
                    spoken.contains(char::is_alphanumeric).then(|| Sentence {
                        spoken,
                        text: text.text.clone(),
                        range,
                    })
                }));
            }
            Block::List { items, .. } => {
                for item in items {
                    collect(item, said);
                }
            }
            Block::Heading(_) | Block::Code(_) | Block::Table { .. } => {}
        }
    }
}

/// A sentence ends at a `.`, `!` or `?` before a space, and none of these is in `skip`.
fn sentences(text: &str, skip: &[Range<usize>]) -> Vec<Range<usize>> {
    const GO_ON: [&str; 6] = ["e.g", "i.e", "etc", "vs", "approx", "cf"];
    let mut found = Vec::new();
    let mut from = 0;
    for (i, c) in text.char_indices() {
        if !matches!(c, '.' | '!' | '?' | '…') || skip.iter().any(|s| s.contains(&i)) {
            continue;
        }
        let end = i + c.len_utf8();
        let end =
            end + text[end..].len() - text[end..].trim_start_matches([')', '"', '”', '’']).len();
        let rest = &text[end..];
        let next = rest.trim_start().chars().next();
        let word = text[from.min(i)..i].rsplit([' ', '(']).next().unwrap_or("");
        let goes_on = c == '.'
            && (GO_ON.contains(&word.to_lowercase().as_str())
                || next.is_some_and(char::is_lowercase));
        if end > from && !goes_on && (rest.is_empty() || rest.starts_with(char::is_whitespace)) {
            found.push(from..end);
            from = text.len() - rest.trim_start().len();
        }
    }
    if from < text.len() {
        found.push(from..text.len());
    }
    found
}

fn paths_and_links(text: &str) -> Vec<Range<usize>> {
    let mut out = bare_urls(text);
    let mut at = 0;
    for token in text.split_inclusive(char::is_whitespace) {
        let start = at;
        at += token.len();
        let word = token.trim_start_matches(['(', '[', '"', '\'', '“']);
        let start = start + token.len() - word.len();
        let word = word
            .trim_end()
            .trim_end_matches([')', ']', '"', '\'', '”', '.', ',', ';', ':', '!', '?']);
        let named = ["/", "~/", "./", "../"].iter().any(|p| word.starts_with(p));
        let slashes = word.matches('/').count();
        let file = word
            .rsplit('/')
            .next()
            .is_some_and(|f| f.contains('.') && !f.ends_with('.'));
        if word.len() > 1 && (named || slashes > 1 || (slashes == 1 && file)) {
            out.push(start..start + word.len());
        }
    }
    out
}

/// `range` of `text` without what is in `out`, nor pictures and arrows the voice would spell out.
fn spoken(text: &str, range: Range<usize>, out: &[Range<usize>]) -> String {
    let kept: String = text[range.clone()]
        .char_indices()
        .filter(|(i, _)| !out.iter().any(|o| o.contains(&(range.start + i))))
        .map(|(_, c)| c)
        .filter(|c| (*c as u32) < 0x2190 || c.is_alphanumeric())
        .collect();
    let words: Vec<&str> = kept
        .split_whitespace()
        .filter(|w| !matches!(*w, "()" | "[]"))
        .collect();
    let mut said = words.join(" ");
    for mark in [".", ",", ";", ":", "!", "?", ")"] {
        said = said.replace(&format!(" {mark}"), mark);
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse;

    fn read(source: &str) -> Vec<String> {
        first_sentences(&parse(source))
            .into_iter()
            .map(|s| s.spoken)
            .collect()
    }

    #[test]
    fn the_first_sentences_are_read() {
        let all = read("One is done. Two is next! Is three? Four too. Five not. Six neither.");
        assert_eq!(
            all,
            ["One is done.", "Two is next!", "Is three?", "Four too."]
        );
    }

    #[test]
    fn a_long_reply_is_cut_between_sentences() {
        let long = format!("{}. Short one.", "word ".repeat(79).trim());
        assert_eq!(read(&long).len(), 1);
        let endless = "word ".repeat(400);
        let read = read(&endless);
        assert_eq!(read.len(), 1);
        assert!(read[0].len() <= 420, "{}", read[0].len());
        assert!(read[0].ends_with("word"));
    }

    #[test]
    fn code_paths_links_and_tables_are_left_out() {
        assert_eq!(
            read(
                "It works.\n\n```sh\ncargo test\n```\n\n| a | b |\n|---|---|\n| c | d |\n\nAll pass."
            ),
            ["It works.", "All pass."]
        );
        assert_eq!(
            read("I changed `src/main.rs` and crates/crew-app/src/app.rs today."),
            ["I changed and today."]
        );
        assert_eq!(
            read("See https://example.com/a?b=c for more. Or [the docs](https://example.com)."),
            ["See for more.", "Or the docs."]
        );
        assert_eq!(
            read("`cargo test`\n\n~/Library/Logs/x.log"),
            Vec::<String>::new()
        );
        assert_eq!(read("It's in /Users/me/notes.txt now."), ["It's in now."]);
    }

    #[test]
    fn versions_and_short_forms_do_not_end_a_sentence() {
        assert_eq!(
            read("Version 3.9.1 works, e.g. on this Mac. Good."),
            ["Version 3.9.1 works, e.g. on this Mac.", "Good."]
        );
        assert_eq!(
            read("Read/write and yes/no stay."),
            ["Read/write and yes/no stay."]
        );
    }

    #[test]
    fn headings_and_markup_are_left_out_and_lists_are_read() {
        assert_eq!(
            read("## Result\n\n**Done.** It is ✅ fast.\n\n- First thing\n- Second thing"),
            ["Done.", "It is fast.", "First thing", "Second thing"]
        );
    }

    #[test]
    fn a_sentence_knows_where_it_is() {
        let doc = parse("**One** is done. Two is `x` next.");
        let said = first_sentences(&doc);
        assert_eq!(&said[0].text[said[0].range.clone()], "One is done.");
        assert_eq!(&said[1].text[said[1].range.clone()], "Two is x next.");
    }

    #[test]
    fn a_question_is_read_short_and_without_paths() {
        assert_eq!(
            question("Wants to bring in Sentinel: Review /a/b/c.rs please"),
            "Wants to bring in Sentinel: Review please"
        );
        assert!(question(&"long ".repeat(500)).len() <= 420);
    }
}
