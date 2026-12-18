//! A check Crew ran for an agent, or one it ran in its shell, as an Activity
//! row and as a chip under the agent's message.

use crew_core::checks::{CheckRun, CheckRunKind, CheckState, Reading, reminded_note};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crew_core::event::Event;
use crew_core::ids::RunId;

use super::common::elapsed;
use super::settings::checks::approx;
use super::workspace::Workspace;
use crate::model::LoggedEvent;
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px};

/// What a check row says.
#[derive(Clone)]
pub struct CheckText {
    pub title: String,
    pub sub: String,
    /// The command, while it runs or as the agent ran it in its shell.
    pub command: Option<String>,
    pub note: Option<String>,
    pub icon: IconName,
    pub token: &'static str,
}

/// `0:23`.
fn stopwatch(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn lower_first(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if !name.chars().skip(1).take(1).any(char::is_uppercase) => {
            c.to_lowercase().chain(chars).collect()
        }
        _ => name.to_string(),
    }
}

/// The detail lines the agent got for a failed check: its head line and the
/// log's path left out.
pub fn failure_lines(summary: &str) -> Vec<&str> {
    summary
        .lines()
        .skip(1)
        .filter(|l| !l.starts_with("Full log:") && !l.trim().is_empty())
        .collect()
}

/// `before` is when the run a cached result repeats started.
pub fn check_text(c: &CheckRun, before: Option<i64>, now: i64) -> CheckText {
    let took = elapsed(c.secs as i64 * 1000);
    let name = &c.name;
    if c.kind == CheckRunKind::Shell {
        return CheckText {
            title: format!("Ran {} in its shell", c.command),
            sub: format!("full output, {} tokens", approx(c.tokens_full)),
            command: None,
            note: c.reminded.then(|| reminded_note(&c.tool)),
            icon: IconName::SquareTerminal,
            token: "warning",
        };
    }
    let text = |title: String, sub: String, icon, token| CheckText {
        title,
        sub,
        command: None,
        note: None,
        icon,
        token,
    };
    if let Some(why) = &c.cant_start {
        return text(
            format!("{name} couldn't start"),
            why.clone(),
            IconName::CircleAlert,
            "danger",
        );
    }
    match c.state {
        CheckState::Running => CheckText {
            title: format!("Running {}", lower_first(name)),
            sub: match &c.filter {
                Some(f) => format!("{f} · {}", stopwatch(now - c.started_at_ms)),
                None => stopwatch(now - c.started_at_ms),
            },
            command: Some(c.command.clone()),
            note: None,
            icon: IconName::LoaderCircle,
            token: "accent-blue",
        },
        _ if c.cached => {
            let when = match before.map(|b| (c.started_at_ms - b).max(0) / 60_000) {
                Some(0) => "a moment ago".into(),
                Some(m) => format!("{m} min ago"),
                None => "last time".into(),
            };
            text(
                format!("{name}: same as {when}"),
                "nothing changed, not run again".into(),
                IconName::RefreshCw,
                "text-tertiary",
            )
        }
        CheckState::Stopped if c.timed_out => CheckText {
            note: Some(
                "Last lines and the log are kept. Change the limit in Projects › Checks.".into(),
            ),
            ..text(
                format!("{name} stopped after {}", minutes(c.secs)),
                "the agent was told".into(),
                IconName::TriangleAlert,
                "warning",
            )
        },
        CheckState::Stopped => text(
            format!("{name} stopped"),
            format!("{took} · the agent was told"),
            IconName::Square,
            "warning",
        ),
        CheckState::Passed if c.reading == Reading::Basic => CheckText {
            note: Some(
                "Crew didn't recognise the output, so the agent got error lines and the last 40 lines."
                    .into(),
            ),
            ..text(
                format!("{name} read as Basic"),
                format!("{took} · passed"),
                IconName::Info,
                "warning",
            )
        },
        CheckState::Passed => text(
            format!("{name} passed"),
            match c.warnings {
                0 => took,
                1 => format!("{took} · 1 warning"),
                n => format!("{took} · {n} warnings"),
            },
            IconName::CircleCheck,
            "success",
        ),
        CheckState::Failed => text(
            format!("{name} failed"),
            if c.total > 0 {
                format!("{took} · {} of {}", c.failures, c.total)
            } else {
                took
            },
            IconName::CircleX,
            "danger",
        ),
    }
}

fn minutes(secs: u64) -> String {
    match secs.div_ceil(60) {
        0 | 1 if secs < 60 => format!("{secs}s"),
        m => format!("{m} min"),
    }
}

/// The chip under an agent's message: "Tests: 2 failed", "Build passed",
/// "Lint · from cache".
pub fn chip_text(c: &CheckRun) -> Option<(String, &'static str)> {
    if c.kind != CheckRunKind::Check || c.state == CheckState::Running {
        return None;
    }
    let name = &c.name;
    Some(if c.cached {
        (format!("{name} · from cache"), "text-secondary")
    } else if c.cant_start.is_some() {
        (format!("{name}: couldn't start"), "danger")
    } else {
        match c.state {
            CheckState::Failed if c.failures > 0 => {
                (format!("{name}: {} failed", c.failures), "danger")
            }
            CheckState::Failed => (format!("{name} failed"), "danger"),
            CheckState::Stopped => (format!("{name} stopped"), "warning"),
            _ => (format!("{name} passed"), "success"),
        }
    })
}

/// The run's finished checks, the latest of each, in the order they ran.
pub(super) fn chips_of(events: &[LoggedEvent], run: RunId) -> Vec<(String, &'static str)> {
    let mut last: Vec<(&str, &CheckRun)> = Vec::new();
    for e in events.iter().filter(|e| e.run == run) {
        if let Event::Check { check } = &e.event {
            match last.iter_mut().find(|(k, _)| *k == check.key) {
                Some(slot) => slot.1 = check,
                None => last.push((&check.key, check)),
            }
        }
    }
    last.into_iter().filter_map(|(_, c)| chip_text(c)).collect()
}

pub(super) fn render_chips(run: RunId, chips: Vec<(String, &'static str)>) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .gap(ui_px(6.))
        .children(chips.into_iter().enumerate().map(|(i, (text, token))| {
            div()
                .id(SharedString::from(format!("check-chip-{run}-{i}")))
                .flex()
                .items_center()
                .gap(ui_px(5.))
                .px(ui_px(8.))
                .py(ui_px(2.))
                .rounded(ui_px(10.))
                .border_1()
                .border_color(color("border-100"))
                .bg(color("surface-100"))
                .text_size(scale::text(11.5))
                .text_color(color("text-secondary"))
                .child(div().size(ui_px(6.)).rounded_full().bg(color(token)))
                .aria_label(text.clone())
                .child(text)
                .test_support()
        }))
        .into_any_element()
}

impl Workspace {
    pub(super) fn render_activity_check(
        &self,
        ix: usize,
        c: &CheckRun,
        before: Option<i64>,
        cx: &mut Context<Self>,
    ) -> (IconName, &'static str, AnyElement, bool) {
        let t = check_text(c, before, super::common::now_ms());
        let running = c.state == CheckState::Running && c.kind == CheckRunKind::Check;
        let failures = (c.state == CheckState::Failed && c.cant_start.is_none())
            .then(|| failure_lines(&c.summary))
            .filter(|l| !l.is_empty());
        let key = self
            .inspector
            .rows_from
            .map(|(run, _)| (run, format!("check:{}", c.key)));
        let open = key
            .as_ref()
            .is_some_and(|k| self.inspector.expanded.contains(k));
        let head = div()
            .id(("check-head", ix))
            .flex()
            .items_center()
            .gap(ui_px(6.))
            .child(
                div()
                    .id(("check-title", ix))
                    .flex_none()
                    .text_color(color("text-primary"))
                    .aria_label(t.title.clone())
                    .child(t.title.clone())
                    .test_support(),
            )
            .child(
                div()
                    .id(("check-sub", ix))
                    .min_w_0()
                    .truncate()
                    .text_color(color("text-tertiary"))
                    .aria_label(t.sub.clone())
                    .child(t.sub.clone())
                    .test_support(),
            )
            .when(failures.is_some(), |head| {
                let key = key.clone();
                head.cursor_pointer()
                    .child(
                        Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(ui_px(12.))
                        .text_color(color("text-tertiary")),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(key) = key.clone()
                            && !this.inspector.expanded.remove(&key)
                        {
                            this.inspector.expanded.insert(key);
                        }
                        this.inspector.list.remeasure_items(ix..ix + 1);
                        cx.notify();
                    }))
            })
            .when(running, |head| {
                let (thread, check) = (c.thread, c.check_id.clone());
                head.child(div().flex_1()).child(
                    div()
                        .id(("check-stop", ix))
                        .flex_none()
                        .px(ui_px(8.))
                        .rounded(ui_px(5.))
                        .border_1()
                        .border_color(color("border-200"))
                        .text_color(color("text-secondary"))
                        .cursor_pointer()
                        .aria_label("Stop")
                        .child("Stop")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let answer = this.client.request(crew_proto::Request::StopCheck {
                                thread,
                                check: check.clone(),
                            });
                            cx.background_executor()
                                .spawn(async move {
                                    let _ = answer.await;
                                })
                                .detach();
                        }))
                        .test_support(),
                )
            });
        let head = head.test_support();
        let command = t.command.clone().filter(|c| !c.is_empty()).map(|cmd| {
            div()
                .id(("check-command", ix))
                .mt(ui_px(4.))
                .font_family(code_family())
                .text_size(scale::mono(11.5))
                .text_color(color("text-secondary"))
                .truncate()
                .aria_label(cmd.clone())
                .child(cmd)
                .test_support()
        });
        let note = t.note.clone().map(|note| {
            div()
                .id(("check-note", ix))
                .mt(ui_px(4.))
                .text_color(color("text-secondary"))
                .aria_label(note.clone())
                .child(note)
                .test_support()
        });
        let details = failures.filter(|_| open).map(|lines| {
            let shown = lines.join("\n");
            let got = c.summary.lines().count();
            let log = c.log.clone();
            div()
                .mt(ui_px(6.))
                .flex()
                .flex_col()
                .gap(ui_px(4.))
                .child(
                    div()
                        .id(("check-summary", ix))
                        .px(ui_px(8.))
                        .py(scale::row(6.))
                        .bg(color("bg-100"))
                        .border_1()
                        .border_color(color("border-100"))
                        .rounded(ui_px(6.))
                        .font_family(code_family())
                        .text_size(scale::mono(11.5))
                        .text_color(color("text-secondary"))
                        .aria_label(shown.clone())
                        .children(lines.iter().map(|l| {
                            let fail = l.starts_with("FAIL") || l.starts_with("error");
                            div()
                                .text_color(color(if fail { "danger" } else { "text-secondary" }))
                                .child(l.to_string())
                        }))
                        .test_support(),
                )
                .child(
                    div()
                        .flex()
                        .gap(ui_px(8.))
                        .when_some(log, |row, log| {
                            row.child(
                                div()
                                    .id(("check-open-log", ix))
                                    .text_color(color("accent-blue"))
                                    .cursor_pointer()
                                    .aria_label("Open full log")
                                    .child("Open full log")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.run_open(
                                            vec![log.clone().into()],
                                            "The log couldn't be opened. It may have been cleaned up."
                                                .into(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .test_support(),
                            )
                        })
                        .child({
                            let counts = format!(
                                "{} lines · agent got {got}",
                                super::dialogs::thousands(c.log_lines)
                            );
                            div()
                                .id(("check-counts", ix))
                                .text_color(color("text-tertiary"))
                                .aria_label(counts.clone())
                                .child(counts)
                                .test_support()
                        }),
                )
        });
        let content = div()
            .flex()
            .flex_col()
            .child(head)
            .children(command)
            .children(note)
            .children(details)
            .into_any_element();
        (t.icon, t.token, content, running)
    }
}

#[cfg(test)]
mod tests {
    use super::{check_text, chip_text, failure_lines};
    use crew_core::checks::{CheckRun, CheckRunKind, CheckState, Reading};
    use crew_core::ids::{ProjectId, RunId, ThreadId};

    fn run(state: CheckState) -> CheckRun {
        CheckRun {
            key: "test-1".into(),
            run: RunId::new(),
            thread: ThreadId::new(),
            project: ProjectId::new(),
            check_id: "test".into(),
            name: "Tests".into(),
            tool: "run_tests".into(),
            kind: CheckRunKind::Check,
            started_at_ms: 1_000_000,
            secs: 41,
            state,
            cached: false,
            timed_out: false,
            reading: Reading::Structured,
            tokens_full: 0,
            tokens_summary: 0,
            log: None,
            summary: String::new(),
            failures: 2,
            total: 314,
            cant_start: None,
            reminded: false,
            command: "pnpm run test auth".into(),
            filter: Some("auth".into()),
            log_lines: 4812,
            warnings: 0,
        }
    }

    #[test]
    fn words_follow_the_board() {
        let t = check_text(&run(CheckState::Running), None, 1_023_000);
        assert_eq!(
            (t.title.as_str(), t.sub.as_str()),
            ("Running tests", "auth · 0:23")
        );
        let t = check_text(&run(CheckState::Failed), None, 0);
        assert_eq!(
            (t.title.as_str(), t.sub.as_str()),
            ("Tests failed", "41s · 2 of 314")
        );
        let mut c = run(CheckState::Stopped);
        c.timed_out = true;
        c.secs = 600;
        assert_eq!(check_text(&c, None, 0).title, "Tests stopped after 10 min");
        let mut c = run(CheckState::Passed);
        c.cached = true;
        c.name = "Lint".into();
        let t = check_text(&c, Some(1_000_000 - 180_000), 0);
        assert_eq!(t.title, "Lint: same as 3 min ago");
        assert_eq!(chip_text(&c).unwrap().0, "Lint · from cache");
        assert_eq!(
            chip_text(&run(CheckState::Failed)).unwrap().0,
            "Tests: 2 failed"
        );
    }

    #[test]
    fn failure_lines_skip_the_head_and_log() {
        let s =
            "Tests failed in 41s: 2 failed.\nFAIL a > b\nExpected 200\nFull log: x.log (4 lines)";
        assert_eq!(failure_lines(s), vec!["FAIL a > b", "Expected 200"]);
    }
}
