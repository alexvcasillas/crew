//! Grok's permission rules for "Allow and retry".
//!
//! Grok matches a `Bash(...)` allow rule by prefix or by glob against each part of a chain, with
//! quotes removed, and a deny rule against each part and the whole command. Only a command of
//! one part can be allowed exactly: allow it and deny anything longer.

use crate::agent::Runtime;

pub const CANT_APPROVE: &str = "Grok can't approve this exact command. Ask the agent to write it without variables, or switch it to Auto.";

pub const CANT_APPROVE_CHAIN: &str = "Grok can't approve this exact command. Ask the agent to run the parts one at a time, or switch it to Auto.";

pub const NEVER_RM: &str =
    "Grok won't run rm, even when it's allowed. Ask the agent for another way.";

pub const NO_SOURCE: &str =
    "Grok runs in Crew without source or `.`. Ask the agent for another way.";

/// On every Grok run: Grok runs `source` with no rule and no approval, so a run could write a
/// script and run anything through it.
pub const SOURCE_DENIES: [&str; 6] = [
    "Bash(source *)",
    "Bash(. *)",
    "Bash(builtin source *)",
    "Bash(builtin . *)",
    "Bash(command source *)",
    "Bash(command . *)",
];

/// Why a stopped call can't be retried on `runtime`, or `None`.
pub fn cant_retry(
    runtime: &Runtime,
    tool: &str,
    input: &serde_json::Value,
) -> Option<&'static str> {
    if *runtime == Runtime::Gemini {
        return crate::gemini::cant_retry(tool, input);
    }
    if *runtime == Runtime::Grok && tool == "Bash" {
        let command = input.get("command").and_then(serde_json::Value::as_str);
        return exact_command(command.unwrap_or("")).err();
    }
    crate::claude::cant_retry(tool)
}

/// The `--allow` and `--deny` flags that let exactly `command` run, or `None` when Grok
/// can't match it exactly.
pub fn exact_bash_flags(command: &str) -> Option<[(&'static str, String); 2]> {
    let command = exact_command(command).ok()?;
    Some([
        ("--allow", format!("Bash({command})")),
        ("--deny", format!("Bash({command}?*)")),
    ])
}

/// `command` as Grok matches it, with quotes removed and leading assignments and wrappers
/// peeled, or why Grok can't approve it exactly: a chain, variables, substitutions, subshells,
/// redirects, background jobs, globs, control flow, or `rm`, which Grok never runs on a rule.
pub fn exact_command(command: &str) -> Result<String, &'static str> {
    if command.contains(['\n', '\r', '\t']) {
        return Err(CANT_APPROVE);
    }
    let mut parts = split(command).ok_or(CANT_APPROVE)?;
    let words = peel(parts.remove(0)).ok_or(CANT_APPROVE)?;
    if !parts.is_empty() {
        return Err(CANT_APPROVE_CHAIN);
    }
    let sourcing = |w: &str| w == "source" || w == ".";
    if sourcing(&words[0])
        || (matches!(words[0].as_str(), "builtin" | "command")
            && words.get(1).is_some_and(|w| sourcing(w)))
    {
        return Err(NO_SOURCE);
    }
    if words[0].rsplit('/').next() == Some("rm") {
        return Err(NEVER_RM);
    }
    let command = words.join(" ");
    if command.contains(['*', '?', '[', '(', ')']) {
        return Err(CANT_APPROVE);
    }
    Ok(command)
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

/// Strips the wrappers Grok peels: `timeout`, `nice`, `ionice`,
/// `chrt`, `stdbuf`, `env`. `None` for a form it can't peel or a control-flow keyword.
fn peel(mut words: Vec<String>) -> Option<Vec<String>> {
    loop {
        let skip = match words.first()?.as_str() {
            w if is_assignment(w) => return None,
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

/// Grok sees through a bare `env`. With options it doesn't, and with an assignment it refuses
/// the command even with an exact rule.
fn env_args(words: &[String]) -> Option<usize> {
    if words.first()?.starts_with('-') {
        return None;
    }
    if words.first().is_some_and(|w| is_assignment(w)) {
        return None;
    }
    Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn exact(command: &str) -> Option<String> {
        exact_command(command).ok()
    }

    #[test]
    fn quotes_go_and_spaces_collapse() {
        assert_eq!(
            exact(r#"cp  "a.txt" 'b c.txt'"#).as_deref(),
            Some("cp a.txt b c.txt")
        );
        assert_eq!(
            exact(r#"echo "a \"b\"" c\ d"#).as_deref(),
            Some(r#"echo a "b" c d"#)
        );
        assert_eq!(exact("echo 'a && b'").as_deref(), Some("echo a && b"));
    }

    #[test]
    fn assignments_and_wrappers_are_peeled() {
        let cases = [
            ("timeout 30 nice -n 10 cargo test", "cargo test"),
            ("env npm test", "npm test"),
            ("stdbuf -oL ionice -c 3 make", "make"),
            ("timeout -s KILL 5s ls", "ls"),
            ("chrt -f 10 make", "make"),
            ("nice -5 make", "make"),
        ];
        for (command, peeled) in cases {
            assert_eq!(exact(command).as_deref(), Some(peeled), "{command:?}");
        }
    }

    #[test]
    fn a_chain_is_run_one_part_at_a_time() {
        for c in [
            "cp a b && ls",
            "make; make test",
            "ls | wc -l",
            "a || b",
            "a&&b",
        ] {
            assert_eq!(exact_command(c), Err(CANT_APPROVE_CHAIN), "{c:?}");
        }
    }

    #[test]
    fn an_assignment_in_front_is_not_offered() {
        for c in ["A=1 make", "env A=1 npm test", "nice -n 10 env A=1 make"] {
            assert_eq!(exact_command(c), Err(CANT_APPROVE), "{c:?}");
        }
        assert_eq!(exact("env make").as_deref(), Some("make"));
    }

    #[test]
    fn sourcing_is_never_offered() {
        for c in [
            "source setup.sh",
            ". setup.sh",
            "builtin source a",
            "command . a",
        ] {
            assert_eq!(exact_command(c), Err(NO_SOURCE), "{c:?}");
        }
    }

    #[test]
    fn every_run_denies_sourcing() {
        assert_eq!(
            SOURCE_DENIES,
            [
                "Bash(source *)",
                "Bash(. *)",
                "Bash(builtin source *)",
                "Bash(builtin . *)",
                "Bash(command source *)",
                "Bash(command . *)",
            ]
        );
    }

    #[test]
    fn rm_is_never_offered() {
        for c in ["rm c.txt", "nice rm -rf build", "/bin/rm x"] {
            assert_eq!(exact_command(c), Err(NEVER_RM), "{c:?}");
        }
        assert!(exact("rmdir x").is_some());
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
            "ls *.txt",
            "ls a?",
            "ls [ab]",
            "make # build",
            "if true; then ls; fi",
            "env -u FOO ls",
            "env -i ls",
            "env -S 'a b' ls",
            "timeout 5",
            "ls\nrm x",
            "ls && ",
            "",
        ] {
            assert_eq!(exact_command(c), Err(CANT_APPROVE), "{c:?}");
        }
    }

    #[test]
    fn a_heredoc_in_a_substitution_is_not_offered() {
        let commit = "git commit -m \"$(cat <<'EOF'\nfix\nEOF\n)\"";
        assert_eq!(exact(commit), None);
    }

    #[test]
    fn the_command_is_allowed_and_anything_longer_denied() {
        assert_eq!(
            exact_bash_flags("nice -n 10 chmod 600 'c.txt'").unwrap(),
            [
                ("--allow", "Bash(chmod 600 c.txt)".to_string()),
                ("--deny", "Bash(chmod 600 c.txt?*)".to_string()),
            ]
        );
        assert_eq!(exact_bash_flags("cp a b && ls"), None);
    }

    #[test]
    fn grok_cant_retry_what_it_cant_match() {
        let bash = |c: &str| json!({ "command": c });
        assert_eq!(
            cant_retry(&Runtime::Grok, "Bash", &bash("cp $A b")),
            Some(CANT_APPROVE)
        );
        assert_eq!(
            cant_retry(&Runtime::Grok, "Bash", &bash("a && b")),
            Some(CANT_APPROVE_CHAIN)
        );
        assert_eq!(
            cant_retry(&Runtime::Grok, "Bash", &bash("rm x")),
            Some(NEVER_RM)
        );
        assert_eq!(cant_retry(&Runtime::Grok, "Bash", &bash("git push")), None);
        assert_eq!(
            cant_retry(&Runtime::ClaudeCode, "Bash", &bash("cp $A b")),
            None
        );
        assert_eq!(
            cant_retry(&Runtime::Grok, "Edit", &json!({"file_path": "a"})),
            None
        );
        assert!(cant_retry(&Runtime::Grok, "WebFetch", &json!({})).is_some());
        assert_eq!(
            cant_retry(&Runtime::Gemini, "Bash", &bash("ls")),
            Some(crate::gemini::CANT_APPROVE)
        );
        assert_eq!(
            cant_retry(&Runtime::Gemini, "Edit", &json!({"file_path": "/w/a.rs"})),
            None
        );
        for path in ["../a.rs", "~/a.rs", "src/*.rs"] {
            assert_eq!(
                cant_retry(&Runtime::Gemini, "Edit", &json!({"file_path": path})),
                Some(crate::gemini::CANT_APPROVE_CALL),
                "{path}"
            );
        }
    }
}
