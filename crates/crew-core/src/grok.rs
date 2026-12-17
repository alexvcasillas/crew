//! Grok's permission rules for "Allow and retry".
//!
//! Grok matches a `Bash(...)` allow rule against each segment of a chain, by prefix or by glob,
//! and a deny rule against each segment and the whole command. So a retry allows each segment
//! and denies anything longer, except where what follows is a chain operator.

use crate::agent::Runtime;

pub const CANT_APPROVE: &str = "Grok can't approve this exact command. Ask the agent to write it without variables, or switch it to Auto.";

/// Why a stopped call can't be retried on `runtime`, or `None`.
pub fn cant_retry(
    runtime: &Runtime,
    tool: &str,
    input: &serde_json::Value,
) -> Option<&'static str> {
    if *runtime == Runtime::Grok && tool == "Bash" {
        let command = input.get("command").and_then(serde_json::Value::as_str);
        if command.and_then(bash_segments).is_none() {
            return Some(CANT_APPROVE);
        }
    }
    crate::claude::cant_retry(tool)
}

/// The `--allow` and `--deny` flags that let exactly `command` run, or `None` when Grok
/// can't match it exactly.
pub fn exact_bash_flags(command: &str) -> Option<Vec<(&'static str, String)>> {
    let segments = bash_segments(command)?;
    Some(
        segments
            .iter()
            .flat_map(|s| {
                [
                    ("--allow", format!("Bash({s})")),
                    ("--deny", format!("Bash({s}[! ;|&]*)")),
                    ("--deny", format!("Bash({s} [! ;|&]*)")),
                ]
            })
            .collect(),
    )
}

/// The segments of `command` as Grok matches them: split on `&&`, `||`, `;` and `|`, unquoted,
/// with leading assignments and wrappers peeled. `None` when Grok can't match it exactly:
/// variables, substitutions, subshells, redirects, background jobs, globs, control flow.
pub fn bash_segments(command: &str) -> Option<Vec<String>> {
    if command.contains(['\n', '\r', '\t']) {
        return None;
    }
    let mut segments: Vec<String> = Vec::new();
    for words in split(command)? {
        let words = peel(words)?;
        let segment = words.join(" ");
        if segment.contains(['*', '?', '[', '(', ')']) {
            return None;
        }
        if !segments.contains(&segment) {
            segments.push(segment);
        }
    }
    if segments.is_empty() {
        return None;
    }
    // A deny for one would refuse the other.
    for a in &segments {
        if segments.iter().any(|b| b != a && b.starts_with(a.as_str())) {
            return None;
        }
    }
    Some(segments)
}

/// Words of each segment, quotes removed.
fn split(command: &str) -> Option<Vec<Vec<String>>> {
    let mut segments = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    let end_word = |words: &mut Vec<String>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            words.push(std::mem::take(word));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\') => word.push(c),
                            '$' | '`' => return None,
                            c => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.push(chars.next()?);
            }
            ' ' => end_word(&mut words, &mut word, &mut in_word),
            '&' | '|' | ';' => {
                if c == '&' && chars.next_if_eq(&'&').is_none() {
                    return None;
                }
                if c == '|' {
                    chars.next_if_eq(&'|');
                }
                end_word(&mut words, &mut word, &mut in_word);
                if words.is_empty() {
                    return None;
                }
                segments.push(std::mem::take(&mut words));
            }
            '$' | '`' | '(' | ')' | '{' | '}' | '<' | '>' => return None,
            '#' if !in_word => return None,
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    end_word(&mut words, &mut word, &mut in_word);
    if words.is_empty() {
        return None;
    }
    segments.push(words);
    Some(segments)
}

const KEYWORDS: [&str; 18] = [
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "function", "select", "time", "!", "[[", "coproc",
];

/// Strips leading `NAME=value` words and the wrappers Grok peels: `timeout`, `nice`, `ionice`,
/// `chrt`, `stdbuf`, `env`. `None` for a form it can't peel or a control-flow keyword.
fn peel(mut words: Vec<String>) -> Option<Vec<String>> {
    loop {
        let skip = match words.first()?.as_str() {
            w if is_assignment(w) => 1,
            "env" => env_args(&words[1..])? + 1,
            "nice" => {
                opts(&words[1..], &["-n", "--adjustment"], |o| {
                    o.strip_prefix('-')
                        .is_some_and(|n| n.parse::<i32>().is_ok())
                        || o.starts_with("-n")
                        || o.starts_with("--adjustment=")
                })? + 1
            }
            "timeout" => {
                let n = opts(
                    &words[1..],
                    &["-s", "--signal", "-k", "--kill-after"],
                    |o| {
                        matches!(o, "--preserve-status" | "--foreground" | "-v" | "--verbose")
                            || o.starts_with("--signal=")
                            || o.starts_with("--kill-after=")
                            || (o.len() > 2 && (o.starts_with("-s") || o.starts_with("-k")))
                    },
                )?;
                words.get(1 + n)?;
                n + 2
            }
            "ionice" => {
                opts(&words[1..], &["-c", "-n", "--class", "--classdata"], |o| {
                    o == "-t" || o.len() > 2 && (o.starts_with("-c") || o.starts_with("-n"))
                })? + 1
            }
            "stdbuf" => {
                opts(&words[1..], &["-i", "-o", "-e"], |o| {
                    ["-i", "-o", "-e", "--input=", "--output=", "--error="]
                        .iter()
                        .any(|p| o.len() > p.len() && o.starts_with(p))
                })? + 1
            }
            "chrt" => {
                let n = opts(&words[1..], &[], |o| {
                    matches!(
                        o,
                        "-b" | "-d" | "-f" | "-i" | "-o" | "-r" | "-R" | "-a" | "-v"
                    )
                })?;
                words.get(1 + n)?.parse::<u32>().ok()?;
                n + 2
            }
            w if KEYWORDS.contains(&w) => return None,
            _ => return Some(words),
        };
        if skip >= words.len() {
            return None;
        }
        words.drain(..skip);
    }
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// How many words of options come first. `with_value` options take the next word; `flag`
/// accepts one that stands alone. Any other option is a form Crew can't peel.
fn opts(words: &[String], with_value: &[&str], flag: impl Fn(&str) -> bool) -> Option<usize> {
    let mut n = 0;
    while let Some(w) = words.get(n) {
        if w == "--" {
            return Some(n + 1);
        }
        if !w.starts_with('-') {
            break;
        }
        if with_value.contains(&w.as_str()) {
            n += 2;
        } else if flag(w) {
            n += 1;
        } else {
            return None;
        }
    }
    Some(n)
}

fn env_args(words: &[String]) -> Option<usize> {
    let mut n = opts(words, &["-u", "--unset"], |o| {
        matches!(o, "-i" | "--ignore-environment" | "-") || o.starts_with("--unset=")
    })?;
    while words.get(n).is_some_and(|w| is_assignment(w)) {
        n += 1;
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn segs(command: &str) -> Option<Vec<&str>> {
        let got = bash_segments(command)?;
        Some(got.leak().iter().map(String::as_str).collect())
    }

    #[test]
    fn chains_split_into_segments() {
        assert_eq!(segs("cp a.txt b.txt"), Some(vec!["cp a.txt b.txt"]));
        assert_eq!(
            segs("cp a.txt b.txt && ls -la a.txt b.txt"),
            Some(vec!["cp a.txt b.txt", "ls -la a.txt b.txt"])
        );
        assert_eq!(
            segs("make;cargo test || echo no | wc -l"),
            Some(vec!["make", "cargo test", "echo no", "wc -l"])
        );
    }

    #[test]
    fn quotes_go_and_spaces_collapse() {
        assert_eq!(
            segs(r#"cp  "a.txt" 'b c.txt'"#),
            Some(vec!["cp a.txt b c.txt"])
        );
        assert_eq!(
            segs(r#"echo "a \"b\"" c\ d"#),
            Some(vec![r#"echo a "b" c d"#])
        );
        assert_eq!(segs("echo 'a && b'"), Some(vec!["echo a && b"]));
    }

    #[test]
    fn assignments_and_wrappers_are_peeled() {
        assert_eq!(
            segs("RUST_LOG=debug timeout 30 nice -n 10 cargo test"),
            Some(vec!["cargo test"])
        );
        assert_eq!(segs("env -u HOME A=1 npm test"), Some(vec!["npm test"]));
        assert_eq!(segs("stdbuf -oL ionice -c 3 make"), Some(vec!["make"]));
        assert_eq!(segs("timeout -s KILL 5s ls"), Some(vec!["ls"]));
        assert_eq!(segs("chrt -f 10 make"), Some(vec!["make"]));
        assert_eq!(segs("nice -5 make"), Some(vec!["make"]));
    }

    #[test]
    fn what_grok_cant_match_gets_none() {
        for c in [
            "cp $SRC b.txt",
            "echo \"$HOME\"",
            "cp $(ls) b",
            "cp `ls` b",
            "(cd a && make)",
            "{ make; }",
            "sleep 9 &",
            "make 2>&1",
            "make > out.txt",
            "cat < in.txt",
            "rm *.txt",
            "ls a?",
            "ls [ab]",
            "make # build",
            "if true; then ls; fi",
            "env -S 'a b' ls",
            "timeout 5",
            "ls\nrm x",
            "ls && ",
            "",
            "ls && ls -la",
        ] {
            assert_eq!(bash_segments(c), None, "{c:?}");
        }
    }

    #[test]
    fn a_heredoc_in_a_substitution_is_not_offered() {
        let commit = "git commit -m \"$(cat <<'EOF'\nfix\nEOF\n)\"";
        assert_eq!(bash_segments(commit), None);
    }

    #[test]
    fn each_segment_is_allowed_and_anything_longer_denied() {
        assert_eq!(
            exact_bash_flags("cp a b && ls").unwrap(),
            [
                ("--allow", "Bash(cp a b)".to_string()),
                ("--deny", "Bash(cp a b[! ;|&]*)".to_string()),
                ("--deny", "Bash(cp a b [! ;|&]*)".to_string()),
                ("--allow", "Bash(ls)".to_string()),
                ("--deny", "Bash(ls[! ;|&]*)".to_string()),
                ("--deny", "Bash(ls [! ;|&]*)".to_string()),
            ]
        );
    }

    #[test]
    fn grok_cant_retry_what_it_cant_match() {
        let bash = |c: &str| json!({ "command": c });
        assert_eq!(
            cant_retry(&Runtime::Grok, "Bash", &bash("cp $A b")),
            Some(CANT_APPROVE)
        );
        assert_eq!(cant_retry(&Runtime::Grok, "Bash", &bash("cp a b")), None);
        assert_eq!(
            cant_retry(&Runtime::ClaudeCode, "Bash", &bash("cp $A b")),
            None
        );
        assert_eq!(
            cant_retry(&Runtime::Grok, "Edit", &json!({"file_path": "a"})),
            None
        );
        assert!(cant_retry(&Runtime::Grok, "WebFetch", &json!({})).is_some());
    }
}
