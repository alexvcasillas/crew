//! Finding files in a review: what you type in "Filter files" and the
//! chips under it.
//!
//! The field takes words, each of which a file must match:
//!
//! - `sidebar` — anywhere in the path, whatever the case. `*` stands for
//!   anything: `ui/*tests`.
//! - `.rs`, `*.rs`, `ext:rs`, `type:rs` — the file's type.
//! - `is:added`, `is:modified`, `is:deleted`, `is:renamed`, `is:viewed`,
//!   `is:unviewed` (or just the first letter: `is:a`).
//! - `-` before any of these leaves those files out: `-.md`, `-tests`.

use std::ops::Range;

use crate::diff_parse::FileKind;

/// One word of the field.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    /// Parts of the path, in order, lowercase. One part without `*`.
    Text(Vec<String>),
    /// The type, lowercase, without its dot.
    Ext(String),
    /// A status letter: `A`, `M`, `D` or `R`.
    Kind(char),
    Viewed(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    want: Want,
    /// Leaves out what it matches.
    not: bool,
}

/// What narrows a review's files down.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileFilter {
    terms: Vec<Term>,
    /// The status chips that are on, by letter; none means any.
    pub kinds: Vec<char>,
    /// The type chips that are on; none means any.
    pub exts: Vec<String>,
    pub hide_viewed: bool,
}

/// The type of the file at `path`: what follows the last dot of its
/// name, lowercase. Empty for a name without one, like `Makefile`, and
/// for a dotfile like `.gitignore`.
pub fn ext_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 => name[dot + 1..].to_lowercase(),
        _ => String::new(),
    }
}

fn kind_letter(word: &str) -> Option<char> {
    match word {
        "a" | "added" | "new" => Some('A'),
        "m" | "modified" | "changed" => Some('M'),
        "d" | "deleted" | "removed" => Some('D'),
        "r" | "renamed" | "moved" => Some('R'),
        _ => None,
    }
}

fn parse_term(word: &str) -> Option<Term> {
    let (not, word) = match word.strip_prefix('-') {
        Some(rest) if !rest.is_empty() => (true, rest),
        _ => (false, word),
    };
    let lower = word.to_lowercase();
    let ext = |e: &str| (!e.is_empty() && !e.contains(['/', '*'])).then(|| Want::Ext(e.into()));
    let want = if let Some(e) = lower
        .strip_prefix("ext:")
        .or_else(|| lower.strip_prefix("type:"))
    {
        ext(e.trim_start_matches('.'))?
    } else if let Some(state) = lower.strip_prefix("is:") {
        match state {
            "viewed" | "seen" => Want::Viewed(true),
            "unviewed" | "unseen" => Want::Viewed(false),
            other => Want::Kind(kind_letter(other)?),
        }
    } else if let Some(want) = lower
        .strip_prefix("*.")
        .or_else(|| lower.strip_prefix('.'))
        .and_then(ext)
    {
        want
    } else {
        let parts: Vec<String> = lower
            .split('*')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if parts.is_empty() {
            return None;
        }
        Want::Text(parts)
    };
    Some(Term { want, not })
}

/// Where `parts` are found in `path` (lowercase), one after the other.
fn find_parts(path: &str, parts: &[String]) -> Option<Range<usize>> {
    let mut from = 0;
    let mut first = None;
    for part in parts {
        let at = from + path[from..].find(part.as_str())?;
        first.get_or_insert(at);
        from = at + part.len();
    }
    Some(first?..from)
}

impl FileFilter {
    /// The filter for what the field holds. A word it can't read, like
    /// `is:` alone, is left out.
    pub fn parse(query: &str) -> FileFilter {
        FileFilter {
            terms: query.split_whitespace().filter_map(parse_term).collect(),
            ..FileFilter::default()
        }
    }

    /// The same chips for another text in the field.
    pub fn with_query(&self, query: &str) -> FileFilter {
        FileFilter {
            terms: FileFilter::parse(query).terms,
            ..self.clone()
        }
    }

    /// Whether it leaves any file out.
    pub fn is_on(&self) -> bool {
        !self.terms.is_empty()
            || !self.kinds.is_empty()
            || !self.exts.is_empty()
            || self.hide_viewed
    }

    /// Whether the viewed marks change what it shows.
    pub fn reads_viewed(&self) -> bool {
        self.hide_viewed || self.terms.iter().any(|t| matches!(t.want, Want::Viewed(_)))
    }

    pub fn matches(&self, path: &str, kind: &FileKind, viewed: bool) -> bool {
        let lower = path.to_lowercase();
        let ext = ext_of(path);
        let letter = kind.letter();
        if self.hide_viewed && viewed {
            return false;
        }
        if !self.kinds.is_empty() && !self.kinds.contains(&letter) {
            return false;
        }
        if !self.exts.is_empty() && !self.exts.contains(&ext) {
            return false;
        }
        self.terms.iter().all(|term| {
            let hit = match &term.want {
                Want::Text(parts) => find_parts(&lower, parts).is_some(),
                Want::Ext(e) => *e == ext,
                Want::Kind(k) => *k == letter,
                Want::Viewed(v) => *v == viewed,
            };
            hit != term.not
        })
    }

    /// The part of `path` to mark: where the first word you typed for
    /// the path is found.
    pub fn mark(&self, path: &str) -> Option<Range<usize>> {
        let lower = path.to_lowercase();
        // Lowercasing may change a character's length; then nothing is
        // marked rather than the wrong letters.
        if lower.len() != path.len() {
            return None;
        }
        self.terms
            .iter()
            .filter(|t| !t.not)
            .find_map(|t| match &t.want {
                Want::Text(parts) => find_parts(&lower, parts),
                _ => None,
            })
            .filter(|r| path.is_char_boundary(r.start) && path.is_char_boundary(r.end))
    }
}

/// The types among `paths` with how many files each has, the most
/// common first, at most `limit`. Files without a type aren't counted.
pub fn common_exts<'a>(paths: impl Iterator<Item = &'a str>, limit: usize) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for path in paths {
        let ext = ext_of(path);
        if ext.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(e, _)| *e == ext) {
            Some((_, n)) => *n += 1,
            None => counts.push((ext, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts.truncate(limit);
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: FileKind = FileKind::Modified;
    const A: FileKind = FileKind::Added;
    const D: FileKind = FileKind::Deleted;

    fn hit(query: &str, path: &str, kind: &FileKind, viewed: bool) -> bool {
        FileFilter::parse(query).matches(path, kind, viewed)
    }

    #[test]
    fn words_match_anywhere_in_the_path_and_all_must() {
        assert!(hit("sidebar", "src/ui/sidebar/threads.rs", &M, false));
        assert!(hit("SIDEBAR", "src/ui/sidebar/threads.rs", &M, false));
        assert!(hit("ui threads", "src/ui/sidebar/threads.rs", &M, false));
        assert!(!hit("ui palette", "src/ui/sidebar/threads.rs", &M, false));
        assert!(hit("", "anything", &M, false), "an empty field shows all");
        assert!(!FileFilter::parse("  ").is_on());
        assert!(FileFilter::parse("x").is_on());
    }

    #[test]
    fn a_star_stands_for_anything() {
        assert!(hit("ui/*tests", "src/ui/diff_tests.rs", &M, false));
        assert!(
            !hit("tests*ui", "src/ui/diff_tests.rs", &M, false),
            "in order"
        );
        assert!(hit("*", "a", &M, false), "alone it asks for nothing");
    }

    #[test]
    fn a_type_is_asked_for_in_four_ways() {
        for query in [".rs", "*.rs", "ext:rs", "type:rs", "EXT:.RS"] {
            assert!(hit(query, "src/main.rs", &M, false), "{query}");
            assert!(!hit(query, "docs/rs/notes.md", &M, false), "{query}");
        }
        assert_eq!(ext_of("a/b/Cargo.TOML"), "toml");
        assert_eq!(ext_of("Makefile"), "");
        assert_eq!(ext_of(".gitignore"), "");
        assert_eq!(ext_of("a.b/c"), "");
        // A dot inside a longer word is text, as is a path.
        assert!(hit("main.rs", "src/main.rs", &M, false));
        assert!(hit(".github/", ".github/ci.yml", &M, false));
    }

    #[test]
    fn is_asks_for_a_status_or_for_viewed() {
        assert!(hit("is:added", "a", &A, false));
        assert!(hit("is:a", "a", &A, false));
        assert!(!hit("is:added", "a", &M, false));
        assert!(hit("is:deleted", "a", &D, false));
        assert!(hit("is:modified", "a", &M, false));
        assert!(hit(
            "is:renamed",
            "a",
            &FileKind::Renamed("b".into()),
            false
        ));
        assert!(hit("is:viewed", "a", &M, true));
        assert!(!hit("is:viewed", "a", &M, false));
        assert!(hit("is:unviewed", "a", &M, false));
        // What it can't read asks for nothing.
        assert!(hit("is:sideways", "a", &M, false));
        assert!(hit("is:", "a", &M, false));
        assert!(FileFilter::parse("is:viewed").reads_viewed());
        assert!(!FileFilter::parse("viewed").reads_viewed());
    }

    #[test]
    fn a_minus_leaves_out() {
        assert!(!hit("-.md", "README.md", &M, false));
        assert!(hit("-.md", "src/main.rs", &M, false));
        assert!(!hit("ui -tests", "src/ui/diff_tests.rs", &M, false));
        assert!(hit("ui -tests", "src/ui/diff_view.rs", &M, false));
        assert!(!hit("-is:added", "a", &A, false));
        assert!(hit("-", "a-b", &M, false), "a lone minus is text");
    }

    #[test]
    fn the_chips_narrow_it_further() {
        let mut f = FileFilter::parse("src");
        f.kinds = vec!['A', 'D'];
        assert!(f.matches("src/a.rs", &A, false));
        assert!(!f.matches("src/a.rs", &M, false));
        f.exts = vec!["rs".into(), "toml".into()];
        assert!(f.matches("src/Cargo.toml", &D, false));
        assert!(!f.matches("src/a.md", &A, false));
        f.hide_viewed = true;
        assert!(!f.matches("src/a.rs", &A, true));
        assert!(f.reads_viewed());
        // Typing keeps the chips.
        let typed = f.with_query("cargo");
        assert_eq!(typed.kinds, ['A', 'D']);
        assert!(typed.matches("src/Cargo.toml", &D, false));
        assert!(!typed.matches("src/a.rs", &A, false));
        let chips = FileFilter {
            kinds: vec!['M'],
            ..FileFilter::default()
        };
        assert!(chips.is_on());
    }

    #[test]
    fn the_first_word_for_the_path_is_marked() {
        let f = FileFilter::parse(".rs -x Side");
        assert_eq!(f.mark("src/ui/sidebar/threads.rs"), Some(7..11));
        assert_eq!(
            FileFilter::parse("ui/*thr").mark("src/ui/sidebar/threads.rs"),
            Some(4..18)
        );
        assert_eq!(FileFilter::parse(".rs").mark("src/a.rs"), None);
        assert_eq!(FileFilter::parse("-src").mark("src/a.rs"), None);
    }

    #[test]
    fn the_common_types_come_first() {
        let paths = [
            "a.rs", "b.rs", "c.md", "Makefile", "d.toml", "e.RS", "f.md", "g.lock",
        ];
        assert_eq!(
            common_exts(paths.iter().copied(), 3),
            [
                ("rs".to_string(), 3),
                ("md".to_string(), 2),
                ("lock".to_string(), 1)
            ]
        );
    }
}
