//! The tags under an agent's reply: one per check name, with how it ended.

use std::collections::{HashMap, HashSet};

use crew_core::checks::{CheckRun, CheckRunKind, CheckState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub text: String,
    pub token: &'static str,
    /// The check run that decided it.
    pub key: String,
}

/// A run's checks so far, taken in one at a time as they finish.
#[derive(Debug, Default)]
pub struct CheckTags(Vec<Named>);

#[derive(Debug)]
struct Named {
    name: String,
    /// The latest finished run.
    last: String,
    unsettled: Vec<Unsettled>,
}

/// A run that didn't pass, until later passes cover it.
#[derive(Debug)]
struct Unsettled {
    key: String,
    check_id: String,
    scope: Scope,
    end: End,
    total: u64,
    failures: usize,
    /// The failing tests, when the summary names every one.
    names: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    Failed,
    CantStart,
    Stopped,
}

impl CheckTags {
    pub fn add(&mut self, c: &CheckRun) {
        if c.kind != CheckRunKind::Check || c.state == CheckState::Running {
            return;
        }
        let ix = self
            .0
            .iter()
            .position(|n| n.name == c.name)
            .unwrap_or_else(|| {
                self.0.push(Named {
                    name: c.name.clone(),
                    last: String::new(),
                    unsettled: Vec::new(),
                });
                self.0.len() - 1
            });
        let named = &mut self.0[ix];
        named.last = c.key.clone();
        let scope = Scope::of(c);
        let end = match c.state {
            _ if c.cant_start.is_some() => End::CantStart,
            CheckState::Stopped => End::Stopped,
            CheckState::Failed => End::Failed,
            _ => {
                let all_ran = counted(c, "passed") > 0 && counted(c, "skipped") == 0;
                named.unsettled.retain_mut(|u| {
                    let covered = scope.covers(&u.scope, c.check_id == u.check_id);
                    !covered && !(all_ran && u.settle_named(&scope))
                });
                return;
            }
        };
        let failures = c.failures.max(counted(c, "failed"));
        // A runner that stops at a first failure may not reach the older one, so counts must match.
        named.unsettled.retain(|u| {
            !(end == End::Failed
                && u.check_id == c.check_id
                && u.scope == scope
                && c.total >= u.total)
        });
        let names: Vec<String> = c
            .summary
            .lines()
            .filter_map(|l| l.strip_prefix("FAIL "))
            .map(str::to_string)
            .collect();
        named.unsettled.push(Unsettled {
            key: c.key.clone(),
            check_id: c.check_id.clone(),
            scope,
            end,
            total: c.total,
            failures,
            names: if names.len() == failures {
                names
            } else {
                Vec::new()
            },
        });
    }

    pub fn tags(&self) -> Vec<Tag> {
        self.0.iter().map(Named::tag).collect()
    }
}

impl Named {
    fn tag(&self) -> Tag {
        let name = &self.name;
        let failed = self.unsettled.iter().rfind(|u| u.end == End::Failed);
        let Some(by) = failed.or(self.unsettled.last()) else {
            return Tag {
                text: format!("{name} passed"),
                token: "success",
                key: self.last.clone(),
            };
        };
        let (text, token) = match (by.end, self.still_failing()) {
            (End::Failed, 0) => (format!("{name} failed"), "danger"),
            (End::Failed, n) => (format!("{name}: {n} failed"), "danger"),
            (End::CantStart, _) => (format!("{name}: couldn't start"), "danger"),
            (End::Stopped, _) => (format!("{name} stopped"), "warning"),
        };
        Tag {
            text,
            token,
            key: by.key.clone(),
        }
    }

    /// A test failing in two runs of one check counts once. A nextest title holds its crate, so
    /// it also does across packages.
    fn still_failing(&self) -> usize {
        let mut checks: HashMap<&str, (HashSet<&str>, usize)> = HashMap::new();
        for u in self.unsettled.iter().filter(|u| u.end == End::Failed) {
            let unique = !u.names.is_empty() && u.names.iter().all(|n| n.contains('$'));
            let of = if unique { "" } else { &u.check_id };
            let (names, most) = checks.entry(of).or_default();
            names.extend(u.names.iter().map(String::as_str));
            *most = u.failures.max(*most);
        }
        checks.values().map(|(n, most)| n.len().max(*most)).sum()
    }
}

impl Unsettled {
    /// Drops the failing tests a pass of `scope` ran, and says if none is left.
    fn settle_named(&mut self, scope: &Scope) -> bool {
        let before = self.names.len();
        self.names.retain(|n| !scope.ran(&self.scope, n));
        self.failures -= before - self.names.len();
        before > 0 && self.names.is_empty()
    }
}

/// What a check's command covers.
#[derive(Debug, PartialEq)]
struct Scope {
    /// The command without its filter and Cargo's package choice.
    words: Vec<String>,
    package: Option<String>,
    workspace: bool,
    filter: Option<String>,
}

impl Scope {
    fn of(c: &CheckRun) -> Self {
        let mut base = c.command.as_str();
        if let Some(rest) = c.filter.as_deref().and_then(|f| base.strip_suffix(f)) {
            base = rest.trim_end();
            // What crewd puts before a filter for pytest, go and npm.
            for flag in [" -k", " -run", " --"] {
                base = base.strip_suffix(flag).unwrap_or(base);
            }
        }
        let mut scope = Scope {
            words: Vec::new(),
            package: None,
            workspace: false,
            filter: c.filter.clone(),
        };
        let cargo = base.starts_with("cargo ");
        let mut words = base.split_whitespace();
        while let Some(word) = words.next() {
            match word {
                "-p" | "--package" if cargo && scope.package.is_none() => {
                    scope.package = words.next().map(str::to_string)
                }
                "--workspace" | "--all" if cargo => scope.workspace = true,
                _ => scope.words.push(word.to_string()),
            }
        }
        scope
    }

    fn covers(&self, other: &Scope, same_check: bool) -> bool {
        self.words == other.words
            && (self.filter.is_none() || self.filter == other.filter)
            && (self.workspace && self.filter.is_none()
                || same_check && self.package == other.package && self.workspace == other.workspace)
    }

    /// Whether this ran `test`, which failed in `other`. Only Cargo's filter is known to be a
    /// plain part of the test's name.
    fn ran(&self, other: &Scope, test: &str) -> bool {
        let cargo_tests = matches!(
            self.words.iter().map(String::as_str).collect::<Vec<_>>()[..],
            ["cargo", "test" | "nextest", ..]
        );
        if !cargo_tests || self.words != other.words || self.words.iter().any(|w| w == "--") {
            return false;
        }
        // nextest's titles are `crate::binary$test`.
        let (binary, name) = test.split_once('$').unwrap_or(("", test));
        let in_scope = self.package == other.package && self.workspace == other.workspace
            || other.package.is_none()
                && self
                    .package
                    .as_deref()
                    .is_some_and(|p| binary.split("::").next() == Some(p));
        in_scope && name.contains(self.filter.as_deref().unwrap_or(""))
    }
}

/// `3` for "passed" in a summary's first line, "Tests passed in 4s: 3 passed, 1 skipped."
fn counted(c: &CheckRun, what: &str) -> usize {
    let head = c.summary.lines().next().unwrap_or("");
    let words: Vec<&str> = head.split([' ', ',', '.']).collect();
    words
        .windows(2)
        .find(|w| w[1] == what && w[0].parse::<usize>().is_ok())
        .map_or(0, |w| w[0].parse().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crew_core::checks::Reading;
    use crew_core::ids::{ProjectId, RunId, ThreadId};

    fn run(key: &str, command: &str, filter: Option<&str>, state: CheckState) -> CheckRun {
        CheckRun {
            key: key.into(),
            run: RunId::new(),
            thread: ThreadId::new(),
            project: ProjectId::new(),
            check_id: "tests".into(),
            name: "Tests".into(),
            tool: "run_tests".into(),
            kind: CheckRunKind::Check,
            started_at_ms: 0,
            secs: 1,
            state,
            cached: false,
            timed_out: false,
            reading: Reading::Text,
            tokens_full: 0,
            tokens_summary: 0,
            log: None,
            summary: String::new(),
            failures: 0,
            total: 0,
            cant_start: None,
            reminded: false,
            command: match filter {
                Some(f) => format!("{command} {f}"),
                None => command.into(),
            },
            filter: filter.map(Into::into),
            log_lines: 0,
            warnings: 0,
        }
    }

    fn pass(key: &str, command: &str, filter: Option<&str>) -> CheckRun {
        CheckRun {
            total: 3,
            summary: "Tests passed in 1s: 3 passed.".into(),
            ..run(key, command, filter, CheckState::Passed)
        }
    }

    fn fail(key: &str, command: &str, filter: Option<&str>, names: &[&str]) -> CheckRun {
        let n = names.len();
        let mut summary = format!("Tests failed in 1s: 3 passed, {n} failed.");
        for name in names {
            summary.push_str(&format!("\nFAIL {name}\nit broke\nat src/a.rs:1"));
        }
        CheckRun {
            failures: n,
            total: 3 + n as u64,
            summary,
            ..run(key, command, filter, CheckState::Failed)
        }
    }

    fn tags(runs: &[CheckRun]) -> Vec<(String, String)> {
        let mut t = CheckTags::default();
        runs.iter().for_each(|c| t.add(c));
        t.tags().into_iter().map(|t| (t.text, t.key)).collect()
    }

    fn one(runs: &[CheckRun]) -> (String, String) {
        let mut all = tags(runs);
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    }

    fn is(text: &str, key: &str) -> (String, String) {
        (text.into(), key.into())
    }

    const CARGO: &str = "cargo test";

    #[test]
    fn one_tag_per_name_in_the_order_first_run() {
        let named = |name: &str, c: CheckRun| CheckRun {
            name: name.into(),
            check_id: name.to_lowercase(),
            ..c
        };
        let runs = [
            pass("test-1", CARGO, None),
            named("Clippy", pass("lint-1", "cargo clippy", None)),
            pass("test-2", CARGO, Some("a")),
            named("Build", pass("build-1", "cargo build", None)),
            CheckRun {
                check_id: "crates-crewd.tests".into(),
                ..pass("test-3", "cargo test -p crewd", None)
            },
        ];
        assert_eq!(
            tags(&runs),
            [
                is("Tests passed", "test-3"),
                is("Clippy passed", "lint-1"),
                is("Build passed", "build-1"),
            ]
        );
    }

    #[test]
    fn the_same_command_or_the_whole_suite_settles_a_failure() {
        let failed = fail("test-1", "pnpm run test", Some("auth"), &["auth.ts > a"]);
        for filter in [Some("auth"), None] {
            assert_eq!(
                one(&[failed.clone(), pass("test-2", "pnpm run test", filter)]),
                is("Tests passed", "test-2")
            );
        }
    }

    #[test]
    fn a_pass_on_other_tests_settles_nothing() {
        let failed = fail("test-1", CARGO, None, &["auth::a", "auth::b"]);
        assert_eq!(
            one(&[failed, pass("test-2", CARGO, Some("cart"))]),
            is("Tests: 2 failed", "test-1")
        );
    }

    #[test]
    fn a_cargo_pass_settles_the_failing_tests_its_filter_ran() {
        let failed = fail("test-1", CARGO, None, &["auth::a", "cart::b"]);
        let auth = pass("test-2", CARGO, Some("auth"));
        assert_eq!(
            one(&[failed.clone(), auth.clone()]),
            is("Tests: 1 failed", "test-1")
        );
        assert_eq!(
            one(&[failed, auth, pass("test-3", CARGO, Some("cart::b"))]),
            is("Tests passed", "test-3")
        );
    }

    #[test]
    fn a_filter_that_may_not_have_run_the_test_keeps_it_red() {
        let failed = fail("test-1", CARGO, None, &["auth::a"]);
        for summary in [
            "Tests passed in 1s: 0 passed.",
            "Tests passed in 1s: 2 passed, 1 skipped.",
        ] {
            let ran = CheckRun {
                summary: summary.into(),
                ..pass("test-2", CARGO, Some("auth"))
            };
            assert_eq!(
                one(&[failed.clone(), ran]),
                is("Tests: 1 failed", "test-1"),
                "{summary}"
            );
        }
        // Jest's filter is a file, so a title that holds it proves nothing.
        assert_eq!(
            one(&[
                fail("test-1", "pnpm run test", None, &["cart.ts > auth"]),
                pass("test-2", "pnpm run test", Some("auth")),
            ]),
            is("Tests: 1 failed", "test-1")
        );
        // The binary's name is in a nextest title, but not in what it filters.
        assert_eq!(
            one(&[
                fail("test-1", "cargo nextest run", None, &["crewd::crewd$a::b"]),
                pass("test-2", "cargo nextest run", Some("crewd")),
            ]),
            is("Tests: 1 failed", "test-1")
        );
    }

    #[test]
    fn unnamed_failures_wait_for_a_covering_pass() {
        let mut failed = fail("test-1", CARGO, None, &["auth::a", "auth::b"]);
        failed.failures = 12;
        assert_eq!(
            one(&[failed.clone(), pass("test-2", CARGO, Some("auth"))]),
            is("Tests: 12 failed", "test-1")
        );
        assert_eq!(
            one(&[failed, pass("test-2", CARGO, None)]),
            is("Tests passed", "test-2")
        );
    }

    #[test]
    fn only_a_whole_workspace_pass_covers_a_package() {
        let failed = CheckRun {
            check_id: "crates-crewd.tests".into(),
            ..fail("test-1", "cargo test -p crewd", Some("a"), &["a"])
        };
        assert_eq!(
            one(&[
                failed.clone(),
                pass("test-2", "cargo test --workspace", None)
            ]),
            is("Tests passed", "test-2")
        );
        for other in [
            pass("test-2", CARGO, None),
            pass("test-2", "cargo test --workspace", Some("a")),
            CheckRun {
                check_id: "crates-crew.tests".into(),
                ..pass("test-2", "cargo test -p crew", None)
            },
        ] {
            assert_eq!(
                one(&[failed.clone(), other]),
                is("Tests: 1 failed", "test-1")
            );
        }
        let strict = CheckRun {
            command: "cargo clippy -p crewd --all-targets".into(),
            check_id: "crates-crewd.tests".into(),
            ..run("lint-1", "", None, CheckState::Failed)
        };
        assert_eq!(
            one(&[strict, pass("lint-2", "cargo clippy --workspace", None)]),
            is("Tests failed", "lint-1")
        );
    }

    #[test]
    fn a_nextest_title_names_the_package_that_must_pass() {
        let failed = fail(
            "test-1",
            "cargo nextest run",
            None,
            &["crewd::folders$a::b"],
        );
        let of = |package: &str, filter| CheckRun {
            check_id: format!("crates-{package}.tests"),
            ..pass("test-2", &format!("cargo nextest run -p {package}"), filter)
        };
        for (ran, text) in [
            (of("crewd", None), "Tests passed"),
            (of("crewd", Some("a::b")), "Tests passed"),
            (of("crewd", Some("c")), "Tests: 1 failed"),
            (of("crew", None), "Tests: 1 failed"),
        ] {
            assert_eq!(one(&[failed.clone(), ran]).0, text);
        }
        let again = CheckRun {
            check_id: "crates-crewd.tests".into(),
            ..fail(
                "test-2",
                "cargo nextest run -p crewd",
                None,
                &["crewd::folders$a::b"],
            )
        };
        assert_eq!(one(&[failed, again]).0, "Tests: 1 failed");
    }

    #[test]
    fn failing_again_counts_what_still_fails() {
        let first = fail("test-1", CARGO, None, &["a", "b"]);
        let mut again = fail("test-2", CARGO, None, &["a"]);
        again.total = first.total;
        assert_eq!(
            one(&[first.clone(), again.clone()]),
            is("Tests: 1 failed", "test-2")
        );
        // Cargo stops at the first failing binary: `b` may not have run.
        again.total = 2;
        assert_eq!(one(&[first, again]), is("Tests: 2 failed", "test-2"));
    }

    #[test]
    fn a_cached_result_reads_like_any_other() {
        let failed = fail("test-1", CARGO, None, &["a"]);
        let mut cached = pass("test-2", CARGO, None);
        cached.cached = true;
        cached.total = 0;
        assert_eq!(one(&[failed, cached]), is("Tests passed", "test-2"));

        let mut cached = fail("test-3", CARGO, None, &["a", "b"]);
        cached.cached = true;
        (cached.failures, cached.total) = (0, 0);
        cached.summary = cached.summary.replace(
            "Tests failed in 1s: 3",
            "Tests: same result as 3 min ago (nothing changed since). Failed, 3",
        );
        assert_eq!(one(&[cached]), is("Tests: 2 failed", "test-3"));
    }

    #[test]
    fn a_check_that_never_finished_says_so_until_it_passes() {
        let mut cant = run("test-1", CARGO, None, CheckState::Failed);
        cant.cant_start = Some("no cargo".into());
        let mut slow = run("test-2", CARGO, None, CheckState::Stopped);
        slow.timed_out = true;
        assert_eq!(one(&[cant.clone()]), is("Tests: couldn't start", "test-1"));
        assert_eq!(one(&[slow.clone()]), is("Tests stopped", "test-2"));
        assert_eq!(
            one(&[fail("test-0", CARGO, None, &["a"]), slow.clone()]),
            is("Tests: 1 failed", "test-0")
        );
        assert_eq!(
            one(&[cant, slow, pass("test-3", CARGO, None)]),
            is("Tests passed", "test-3")
        );
    }

    #[test]
    fn running_checks_and_shell_runs_have_no_tag() {
        let mut shell = pass("shell-1", CARGO, None);
        shell.kind = CheckRunKind::Shell;
        assert_eq!(
            tags(&[run("test-1", CARGO, None, CheckState::Running), shell]),
            []
        );
    }
}
