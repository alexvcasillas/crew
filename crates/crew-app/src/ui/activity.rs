use std::collections::HashMap;

use crew_core::checks::{CheckRun, CheckState};
use crew_core::claude::parse::classifier_reason;
use crew_core::event::{Event, ToolKind, humanize_reason, tool_label};
use crew_core::ids::RunId;
use crew_core::store::short_input;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::approval_card::outside_sandbox;
use super::common::{clean_line, spinner};
use super::markdown_view::{DocKey, render_doc};
use super::run_card::{Answer, DecidedAsk, OUTSIDE_TAG, StepState, match_asks, relative};
use super::settings::compact_at::sizes;
use super::workspace::Workspace;
use crate::model::{LoggedEvent, PatchMark, patch_marks};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px};

pub const OUTPUT_LINES: usize = 12;
pub const DIFF_LINES: usize = 12;
pub const PATCH_LINES: usize = 20;
const COMPACTED: &str = "Compacted the conversation";
const PATCH_MAX_HEIGHT: f32 = 480.;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub added: bool,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchLine {
    pub text: String,
    pub tint: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolRow {
    pub id: String,
    pub name: String,
    pub kind: ToolKind,
    pub verb: String,
    pub target: String,
    pub state: StepState,
    /// Lines added and removed by an edit or a new file.
    pub lines: Option<(u32, u32)>,
    pub detail: Option<String>,
    pub diff: Vec<DiffLine>,
    /// A unified diff: Codex gives an edit as this instead of old and new text.
    pub patch: Option<Vec<PatchLine>>,
    pub output: Option<String>,
    pub reason: Option<String>,
    pub answer: Option<Answer>,
    /// It asked to run outside Claude Code's sandbox.
    pub outside: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActivityRow {
    Thinking(String),
    Said {
        seq: u64,
        text: String,
    },
    Tool(ToolRow),
    /// A refused call with no row of its own; `reason` is set when the safety check stopped it.
    Denied {
        tool: String,
        input: String,
        reason: Option<String>,
    },
    Error(String),
    /// Plain text the CLI printed that wasn't one of its events, such as a warning.
    Note(String),
    Finished {
        ok: bool,
        seq: u64,
        summary: String,
    },
    Skill {
        name: String,
        path: Option<String>,
        size: Option<u64>,
    },
    /// A check Crew ran, or a test run in the agent's shell. `before` is when
    /// the run a cached result repeats started.
    Check {
        check: Box<CheckRun>,
        before: Option<i64>,
    },
    /// The CLI summed up the conversation, with its sizes when it gave them.
    Compacted(Option<String>),
    /// The model the run used for its message alone, and its agent's own.
    Model {
        model: String,
        agent: String,
        default: String,
    },
}

const SLASH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><path d="M10 2.5L6 13.5"/></svg>"#;
const CLOCK: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"><circle cx="8" cy="8" r="6"/><path d="M8 5v3l2 1.5"/></svg>"#;

/// `2.1 KB`, or `512 B` under a kilobyte.
pub fn file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KB", bytes as f64 / 1024.)
    }
}

pub fn tilde(path: &str, home: Option<&str>) -> String {
    match home
        .filter(|h| !h.is_empty())
        .and_then(|h| path.strip_prefix(h))
    {
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// A tool's result fills in the row of its call.
#[cfg(test)]
pub fn activity_rows(events: &[LoggedEvent], run: RunId) -> Vec<ActivityRow> {
    activity_rows_asked(events, run, &[])
}

pub fn activity_rows_asked(
    events: &[LoggedEvent],
    run: RunId,
    asks: &[DecidedAsk],
) -> Vec<ActivityRow> {
    let mut rows = rows_of(events, run);
    if asks.is_empty() {
        return rows;
    }
    let calls: Vec<(&str, &str, &serde_json::Value)> = events
        .iter()
        .filter(|e| e.run == run)
        .filter_map(|e| match &e.event {
            Event::ToolCall {
                id, name, input, ..
            } => Some((id.as_str(), name.as_str(), input)),
            _ => None,
        })
        .collect();
    let answers = match_asks(&calls, asks);
    for row in &mut rows {
        if let ActivityRow::Tool(tool) = row
            && let Some(ix) = calls.iter().position(|c| c.0 == tool.id)
        {
            tool.answer = answers[ix];
        }
    }
    rows
}

fn rows_of(events: &[LoggedEvent], run: RunId) -> Vec<ActivityRow> {
    let mut cwd = String::new();
    let mut rows: Vec<ActivityRow> = Vec::new();
    let mut calls: HashMap<String, usize> = HashMap::new();
    let mut checks: HashMap<String, usize> = HashMap::new();
    let mut finished: HashMap<String, i64> = HashMap::new();
    for logged in events.iter().filter(|e| e.run == run) {
        match &logged.event {
            Event::SessionStarted { cwd: dir, .. } => cwd = dir.clone(),
            Event::SkillsListed { .. } => {}
            Event::Thinking { text } if text.trim().is_empty() => {}
            Event::Thinking { text } => rows.push(ActivityRow::Thinking(text.clone())),
            Event::Message { text } => rows.push(ActivityRow::Said {
                seq: logged.seq,
                text: text.clone(),
            }),
            Event::ToolCall {
                id,
                name,
                kind,
                target,
                input,
            } => {
                calls.insert(id.clone(), rows.len());
                let target = target.as_deref().map(|t| relative(t, &cwd));
                rows.push(ActivityRow::Tool(ToolRow {
                    id: id.clone(),
                    name: name.clone(),
                    kind: kind.clone(),
                    verb: verb(kind, name),
                    target: target.unwrap_or_else(|| short_input(input)),
                    state: StepState::Running,
                    lines: logged.lines,
                    detail: None,
                    diff: mini_diff(kind, input),
                    patch: patch(kind, input),
                    output: None,
                    reason: None,
                    answer: None,
                    outside: outside_sandbox(input),
                }));
            }
            Event::ToolResult {
                id,
                is_error,
                output,
            } => {
                if let Some(ActivityRow::Tool(row)) = calls.get(id).and_then(|ix| rows.get_mut(*ix))
                {
                    if row.state == StepState::Blocked {
                        continue;
                    }
                    if let Some(reason) = is_error.then(|| classifier_reason(output)).flatten() {
                        block(row, &reason);
                        continue;
                    }
                    row.state = if *is_error {
                        StepState::Failed
                    } else {
                        StepState::Done
                    };
                    row.detail = detail(&row.kind, output, *is_error);
                    if row.kind == ToolKind::Run || *is_error {
                        row.output = Some(output.clone());
                    }
                }
            }
            Event::PermissionDenied {
                tool,
                input,
                reason,
            } => {
                let call = reason.as_ref().and_then(|_| {
                    rows.iter_mut().rev().find_map(|row| match row {
                        ActivityRow::Tool(t)
                            if t.name == *tool && t.state == StepState::Running =>
                        {
                            Some(t)
                        }
                        _ => None,
                    })
                });
                match (call, reason) {
                    (Some(row), Some(reason)) => block(row, reason),
                    _ => rows.push(ActivityRow::Denied {
                        tool: tool_label(tool),
                        input: short_input(input),
                        reason: reason.as_deref().map(humanize_reason),
                    }),
                }
            }
            Event::Error { message } => rows.push(ActivityRow::Error(message.clone())),
            // Context size shows in the inspector footer, not in the list.
            Event::Usage { .. } => {}
            // What a run spent shows in today's runs.
            Event::Spend { .. } | Event::PlanLimits { .. } => {}
            Event::Compacted { before, after } => {
                rows.push(ActivityRow::Compacted(sizes(*before, *after)))
            }
            Event::Image { caption, .. } => {
                rows.push(ActivityRow::Note(format!("Attached a picture: {caption}")))
            }
            Event::Check { check } => {
                let before = check
                    .cached
                    .then(|| finished.get(&check.check_id).copied())
                    .flatten();
                if !check.cached && check.state != CheckState::Running {
                    finished.insert(check.check_id.clone(), check.started_at_ms);
                }
                let row = ActivityRow::Check {
                    check: check.clone(),
                    before,
                };
                match checks.get(&check.key) {
                    Some(&ix) => rows[ix] = row,
                    None => {
                        checks.insert(check.key.clone(), rows.len());
                        rows.push(row);
                    }
                }
            }
            // Lines the parser didn't know stay in the store but aren't shown. Plain text is.
            Event::Raw { line } => {
                if let Some(note) = raw_note(line) {
                    rows.push(ActivityRow::Note(note));
                }
            }
            Event::TurnEnd { ok, summary, .. } => rows.push(ActivityRow::Finished {
                ok: *ok,
                seq: logged.seq,
                summary: summary.clone(),
            }),
        }
    }
    rows
}

/// A JSON object is a CLI note and stays hidden unless it is a warning with a message.
pub fn raw_note(line: &str) -> Option<String> {
    let text = line.trim();
    if text.is_empty() {
        return None;
    }
    let Ok(serde_json::Value::Object(v)) = serde_json::from_str::<serde_json::Value>(text) else {
        return Some(text.to_string());
    };
    let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let lower = method.to_ascii_lowercase();
    if !["warning", "deprecation", "error"]
        .iter()
        .any(|w| lower.contains(w))
    {
        return None;
    }
    let params = v.get("params")?;
    ["message", "summary"]
        .iter()
        .find_map(|k| params.get(*k).and_then(|m| m.as_str()))
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

fn block(row: &mut ToolRow, reason: &str) {
    row.state = StepState::Blocked;
    row.detail = Some("Blocked".into());
    row.reason = Some(humanize_reason(reason));
    row.output = None;
}

pub(super) fn verb(kind: &ToolKind, name: &str) -> String {
    match kind {
        ToolKind::Read => "Read",
        ToolKind::Search => "Search",
        ToolKind::Edit => "Edit",
        ToolKind::Create => "Create",
        ToolKind::Run => "Run",
        ToolKind::Other => return tool_label(name),
    }
    .to_string()
}

fn detail(kind: &ToolKind, output: &str, is_error: bool) -> Option<String> {
    if is_error {
        return Some("failed".into());
    }
    let n = output.lines().filter(|l| !l.trim().is_empty()).count();
    match kind {
        ToolKind::Read => Some(plural(n, "line", "lines")),
        ToolKind::Search => Some(plural(n, "match", "matches")),
        _ => None,
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn mini_diff(kind: &ToolKind, input: &serde_json::Value) -> Vec<DiffLine> {
    if *kind != ToolKind::Edit {
        return Vec::new();
    }
    let edits: Vec<&serde_json::Value> = match input.get("edits").and_then(|e| e.as_array()) {
        Some(edits) => edits.iter().collect(),
        None => vec![input],
    };
    let mut lines = Vec::new();
    for edit in edits {
        for (key, added) in [("old_string", false), ("new_string", true)] {
            let text = edit.get(key).and_then(|v| v.as_str()).unwrap_or_default();
            lines.extend(text.lines().map(|l| DiffLine {
                added,
                text: l.to_string(),
            }));
        }
    }
    lines
}

/// Cleaned and tinted once here rather than on every redraw.
fn patch(kind: &ToolKind, input: &serde_json::Value) -> Option<Vec<PatchLine>> {
    if *kind != ToolKind::Edit {
        return None;
    }
    let diff = input
        .get("diff")
        .and_then(|d| d.as_str())
        .filter(|d| !d.trim().is_empty())?;
    Some(
        patch_marks(diff)
            .map(|(line, mark)| PatchLine {
                text: clean_line(line),
                tint: match mark {
                    PatchMark::Added => Some("success-subtle"),
                    PatchMark::Removed => Some("danger-subtle"),
                    PatchMark::Plain => None,
                },
            })
            .collect(),
    )
}

pub fn first_lines(text: &str, n: usize) -> (String, usize) {
    let lines: Vec<&str> = text.lines().collect();
    let shown = lines.iter().take(n).copied().collect::<Vec<_>>().join("\n");
    (shown, lines.len().saturating_sub(n))
}

impl Workspace {
    pub(super) fn render_activity_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.inspector.rows.get(ix) else {
            return div().into_any_element();
        };
        if matches!(row, ActivityRow::Skill { .. } | ActivityRow::Model { .. }) {
            return render_request_row(ix, row);
        }
        let mut spins = matches!(row, ActivityRow::Tool(t) if t.state == StepState::Running);
        let (icon, token, content): (IconName, &str, AnyElement) = match row {
            ActivityRow::Check { check, before } => {
                let (icon, token, content, running) =
                    self.render_activity_check(ix, check, *before, cx);
                spins = running;
                (icon, token, content)
            }
            ActivityRow::Thinking(text) => (
                IconName::Bot,
                "text-tertiary",
                div()
                    .flex()
                    .flex_col()
                    .child(div().text_color(color("text-secondary")).child("Thinking"))
                    .child(
                        div()
                            .italic()
                            .text_color(color("text-tertiary"))
                            .child(text.clone()),
                    )
                    .into_any_element(),
            ),
            ActivityRow::Said { seq, text } => (
                IconName::Bot,
                "text-secondary",
                self.render_said(ix, *seq, text),
            ),
            ActivityRow::Tool(tool) => {
                let (icon, token) = tool_icon(tool);
                (
                    icon,
                    token,
                    self.render_tool(ix, tool, cx).into_any_element(),
                )
            }
            ActivityRow::Denied {
                tool,
                input,
                reason,
            } => (
                IconName::Ban,
                "danger",
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(ui_px(6.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(color("text-secondary"))
                                    .child(if reason.is_some() {
                                        tool.clone()
                                    } else {
                                        format!("Not allowed: {tool}")
                                    }),
                            )
                            .when(!input.trim().is_empty(), |row| {
                                row.child(code(input.clone()))
                            })
                            .when(reason.is_some(), |row| {
                                row.child(div().text_color(color("danger")).child("Blocked"))
                            }),
                    )
                    .when_some(reason.clone().filter(|r| !r.is_empty()), |col, reason| {
                        col.child(reason_line(reason))
                    })
                    .into_any_element(),
            ),
            ActivityRow::Error(message) => (
                IconName::CircleX,
                "danger",
                div()
                    .text_color(color("danger"))
                    .child(message.clone())
                    .into_any_element(),
            ),
            ActivityRow::Note(text) => (
                IconName::Info,
                "text-tertiary",
                div()
                    .text_color(color("text-secondary"))
                    .child(text.clone())
                    .into_any_element(),
            ),
            ActivityRow::Compacted(sizes) => (
                IconName::Minimize,
                "text-tertiary",
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_x(ui_px(8.))
                    .text_color(color("text-tertiary"))
                    .child(COMPACTED)
                    .children(sizes.clone())
                    .into_any_element(),
            ),
            ActivityRow::Skill { .. } | ActivityRow::Model { .. } => unreachable!(),
            ActivityRow::Finished { ok, seq, summary } => (
                if *ok {
                    IconName::CircleCheck
                } else {
                    IconName::CircleX
                },
                if *ok { "success" } else { "danger" },
                if summary.is_empty() {
                    div()
                        .text_color(color("text-secondary"))
                        .child(if *ok { "Finished" } else { "Failed" })
                        .into_any_element()
                } else {
                    self.render_said(ix, *seq, summary)
                },
            ),
        };
        div()
            .id(("activity-row", ix))
            .w_full()
            .flex()
            .gap(ui_px(8.))
            .px(ui_px(16.))
            .py(scale::row(10.))
            .border_b_1()
            .border_color(color("surface-200"))
            .text_size(scale::text(12.))
            .line_height(scale::line(18.))
            .aria_label(row_label(row))
            .when_some(
                match row {
                    ActivityRow::Tool(tool) => super::run_card::raw_name(&tool.name),
                    _ => None,
                },
                |row, raw| {
                    row.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(raw.clone()).build(window, cx)
                    })
                },
            )
            .child(
                div()
                    .flex_none()
                    .w(ui_px(16.))
                    .pt(scale::row(2.))
                    .child(if spins {
                        spinner(("activity-spinner", ix), 14., token).into_any_element()
                    } else {
                        Icon::new(icon)
                            .size(ui_px(14.))
                            .text_color(color(token))
                            .into_any_element()
                    }),
            )
            .child(div().flex_1().min_w_0().child(content))
            .test_support()
            .into_any_element()
    }

    /// Markdown parsed once per event.
    fn render_said(&self, ix: usize, seq: u64, text: &str) -> AnyElement {
        let Some((run, _)) = self.inspector.rows_from else {
            return div().child(text.to_string()).into_any_element();
        };
        let doc = self.docs.get(DocKey::Event(run, seq), text);
        let names: Vec<String> = self
            .state()
            .agents()
            .iter()
            .map(|a| a.spec.name.clone())
            .collect();
        render_doc(&doc, &names, &format!("md-activity-{ix}")).into_any_element()
    }

    fn render_tool(&self, ix: usize, tool: &ToolRow, cx: &mut Context<Self>) -> impl IntoElement {
        let mut head = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(ui_px(6.))
            .child(
                div()
                    .id(("activity-verb", ix))
                    .min_w_0()
                    .truncate()
                    .text_color(color("text-secondary"))
                    .child(tool.verb.clone())
                    .test_support(),
            )
            .when(!tool.target.trim().is_empty(), |head| {
                head.child(code(tool.target.clone()))
            });
        if let (Some((added, removed)), StepState::Done) = (tool.lines, tool.state) {
            head = head
                .child(
                    div()
                        .font_family(code_family())
                        .text_color(color("success"))
                        .child(format!("+{added}")),
                )
                .when(removed > 0, |head| {
                    head.child(
                        div()
                            .font_family(code_family())
                            .text_color(color("danger"))
                            .child(format!("−{removed}")),
                    )
                });
        }
        if let Some(answer) = tool.answer {
            head = head.child(
                div()
                    .text_size(scale::text(11.))
                    .text_color(color("text-tertiary"))
                    .child(answer.text()),
            );
        }
        if tool.outside {
            head = head.child(
                div()
                    .text_size(scale::text(11.))
                    .text_color(color("danger"))
                    .child(OUTSIDE_TAG),
            );
        }
        if tool.state == StepState::Running {
            head = head.child(div().text_color(color("accent-blue")).child("running"));
        } else if let Some(detail) = &tool.detail {
            let token = if matches!(tool.state, StepState::Failed | StepState::Blocked) {
                "danger"
            } else {
                "text-tertiary"
            };
            head = head.child(div().text_color(color(token)).child(detail.clone()));
        }
        let diff = (!tool.diff.is_empty()).then(|| {
            let more = tool.diff.len().saturating_sub(DIFF_LINES);
            div()
                .mt(ui_px(6.))
                .flex()
                .flex_col()
                .border_1()
                .border_color(color("border-100"))
                .rounded(ui_px(6.))
                .overflow_hidden()
                .font_family(code_family())
                .text_size(scale::mono(11.5))
                .children(tool.diff.iter().take(DIFF_LINES).map(|line| {
                    let (sign, bg) = if line.added {
                        ("+", "success-subtle")
                    } else {
                        ("−", "danger-subtle")
                    };
                    div()
                        .flex()
                        .gap(ui_px(8.))
                        .px(ui_px(8.))
                        .bg(color(bg))
                        .child(
                            div()
                                .flex_none()
                                .text_color(color("text-tertiary"))
                                .child(sign),
                        )
                        .child(div().min_w_0().truncate().child(line.text.clone()))
                }))
                .when(more > 0, |diff| {
                    diff.child(
                        div()
                            .px(ui_px(8.))
                            .text_color(color("text-tertiary"))
                            .child(format!("{more} more lines")),
                    )
                })
        });
        let patch = tool.patch.as_ref().map(|lines| {
            self.render_patch(ix, &tool.id, lines, cx)
                .into_any_element()
        });
        let output = tool.output.as_ref().filter(|o| !o.is_empty()).map(|text| {
            let key = self
                .inspector
                .rows_from
                .map(|(run, _)| (run, tool.id.clone()));
            let expanded = key
                .as_ref()
                .is_some_and(|k| self.inspector.expanded.contains(k));
            let (shown, more) = if expanded {
                (text.clone(), 0)
            } else {
                first_lines(text, OUTPUT_LINES)
            };
            div()
                .mt(ui_px(6.))
                .flex()
                .flex_col()
                .gap(ui_px(4.))
                .child(
                    div()
                        .id(("activity-output", ix))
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
                        .child(shown)
                        .test_support(),
                )
                .when(more > 0, |block| {
                    let key = key.clone();
                    block.child(
                        div()
                            .id(("activity-show-all", ix))
                            .text_color(color("accent-blue"))
                            .cursor_pointer()
                            .aria_label(format!("Show all ({more} more lines)"))
                            .child(format!("Show all ({more} more lines)"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(key) = key.clone() {
                                    this.inspector.expanded.insert(key);
                                }
                                this.inspector.list.remeasure_items(ix..ix + 1);
                                cx.notify();
                            }))
                            .test_support(),
                    )
                })
        });
        let reason = tool
            .reason
            .clone()
            .filter(|r| tool.state == StepState::Blocked && !r.is_empty())
            .map(reason_line);
        div()
            .flex()
            .flex_col()
            .child(head)
            .children(reason)
            .children(diff)
            .children(patch)
            .children(output)
    }

    fn render_patch(
        &self,
        ix: usize,
        tool_id: &str,
        lines: &[PatchLine],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let key = self
            .inspector
            .rows_from
            .map(|(run, _)| (run, format!("{tool_id}#diff")));
        let expanded = key
            .as_ref()
            .is_some_and(|k| self.inspector.expanded.contains(k));
        let shown = if expanded {
            lines
        } else {
            &lines[..lines.len().min(PATCH_LINES)]
        };
        let more = lines.len() - shown.len();
        let label = shown
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        div()
            .mt(ui_px(6.))
            .flex()
            .flex_col()
            .gap(ui_px(4.))
            .child(
                div()
                    .id(("activity-patch", ix))
                    .flex()
                    .flex_col()
                    .py(scale::row(2.))
                    .max_h(ui_px(PATCH_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(color("border-100"))
                    .rounded(ui_px(6.))
                    .font_family(code_family())
                    .text_size(scale::mono(11.5))
                    .aria_label(label)
                    .children(shown.iter().map(|line| {
                        div()
                            .flex_none()
                            .px(ui_px(8.))
                            .min_w_0()
                            .truncate()
                            .when_some(line.tint, |row, tint| row.bg(color(tint)))
                            .when(line.text.starts_with("@@"), |row| {
                                row.text_color(color("text-tertiary"))
                            })
                            .child(line.text.clone())
                    }))
                    .test_support(),
            )
            .when(more > 0, |block| {
                block.child(
                    div()
                        .id(("activity-patch-all", ix))
                        .text_color(color("accent-blue"))
                        .cursor_pointer()
                        .aria_label(format!("Show all ({more} more lines)"))
                        .child(format!("Show all ({more} more lines)"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(key) = key.clone() {
                                this.inspector.expanded.insert(key);
                            }
                            this.inspector.list.remeasure_items(ix..ix + 1);
                            cx.notify();
                        }))
                        .test_support(),
                )
            })
    }
}

/// The rows before what the run did: the skill it was asked to run, or the model it used.
fn render_request_row(ix: usize, row: &ActivityRow) -> AnyElement {
    let base = div()
        .id(("activity-row", ix))
        .w_full()
        .flex()
        .px(ui_px(16.))
        .py(scale::row(10.))
        .border_b_1()
        .border_color(color("surface-200"))
        .text_size(scale::text(12.))
        .line_height(scale::line(18.))
        .aria_label(row_label(row));
    let icon = |svg: &'static [u8]| {
        div()
            .flex()
            .flex_none()
            .justify_center()
            .w(ui_px(16.))
            .pt(scale::row(1.))
            .text_color(color("text-tertiary"))
            .child(Icon::default().data(svg).size(ui_px(13.)))
    };
    match row {
        ActivityRow::Skill { name, path, size } => {
            let loaded = match size {
                Some(size) => format!("loaded · {}", file_size(*size)),
                None => "loaded".to_string(),
            };
            let home = std::env::var("HOME").ok();
            base.flex_col()
                .gap(scale::row(6.))
                .bg(color("surface-100"))
                .child(
                    div().flex().gap(ui_px(10.)).child(icon(SLASH)).child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .gap(ui_px(8.))
                            .child(div().text_color(color("text-secondary")).child("Skill"))
                            .child(
                                div()
                                    .font_family(code_family())
                                    .text_color(color("text-primary"))
                                    .child(name.clone()),
                            )
                            .child(div().text_color(color("text-tertiary")).child(loaded)),
                    ),
                )
                .when_some(path.clone(), |col, path| {
                    col.child(
                        div()
                            .ml(ui_px(26.))
                            .truncate()
                            .font_family(code_family())
                            .text_size(scale::mono(11.))
                            .text_color(color("text-tertiary"))
                            .child(tilde(&path, home.as_deref())),
                    )
                })
                .test_support()
                .into_any_element()
        }
        ActivityRow::Model {
            model,
            agent,
            default,
        } => base
            .gap(ui_px(10.))
            .child(icon(CLOCK))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_wrap()
                    .gap(ui_px(4.))
                    .text_color(color("text-secondary"))
                    .child("Model")
                    .child(div().text_color(color("text-primary")).child(model.clone()))
                    .child(format!("for this message. {agent}'s default is {default}.")),
            )
            .test_support()
            .into_any_element(),
        _ => div().into_any_element(),
    }
}

fn reason_line(reason: String) -> impl IntoElement {
    div()
        .mt(ui_px(2.))
        .text_size(scale::text(12.))
        .text_color(color("text-secondary"))
        .child(format!("Reason: {reason}"))
}

fn tool_icon(tool: &ToolRow) -> (IconName, &'static str) {
    match tool.state {
        StepState::Failed => return (IconName::CircleX, "danger"),
        StepState::Blocked => return (IconName::Ban, "danger"),
        _ => {}
    }
    let icon = match tool.kind {
        ToolKind::Read => IconName::FileText,
        ToolKind::Search => IconName::Search,
        ToolKind::Edit => IconName::Replace,
        ToolKind::Create => IconName::Plus,
        ToolKind::Run => IconName::SquareTerminal,
        ToolKind::Other => IconName::Ellipsis,
    };
    let token = if tool.state == StepState::Running {
        "accent-blue"
    } else {
        "text-secondary"
    };
    (icon, token)
}

pub fn row_label(row: &ActivityRow) -> String {
    match row {
        ActivityRow::Skill { name, size, .. } => match size {
            Some(size) => format!("Skill {name} loaded · {}", file_size(*size)),
            None => format!("Skill {name} loaded"),
        },
        ActivityRow::Model {
            model,
            agent,
            default,
        } => format!("Model {model} for this message. {agent}'s default is {default}."),
        ActivityRow::Thinking(text) => format!("Thinking {text}"),
        ActivityRow::Said { text, .. } => format!("Said {text}"),
        ActivityRow::Tool(tool) => {
            let label = join_words(&tool.verb, &tool.target);
            let label = match &tool.reason {
                Some(reason) if tool.state == StepState::Blocked => blocked_label(&label, reason),
                _ => label,
            };
            let label = match tool.answer {
                Some(answer) => format!("{label} · {}", answer.text()),
                None => label,
            };
            if tool.outside {
                format!("{label} · {OUTSIDE_TAG}")
            } else {
                label
            }
        }
        ActivityRow::Denied {
            tool,
            input,
            reason: Some(reason),
        } => blocked_label(&join_words(tool, input), reason),
        ActivityRow::Denied { tool, input, .. } => {
            join_words(&format!("Not allowed: {tool}"), input)
        }
        ActivityRow::Error(message) => message.clone(),
        ActivityRow::Note(text) => text.clone(),
        ActivityRow::Compacted(None) => COMPACTED.to_string(),
        ActivityRow::Compacted(Some(sizes)) => format!("{COMPACTED} {sizes}"),
        ActivityRow::Check { check, before } => {
            let t = super::check_rows::check_text(check, *before, super::common::now_ms());
            format!("{} {}", t.title, t.sub)
        }
        ActivityRow::Finished {
            ok: true, summary, ..
        } => format!("Finished {summary}"),
        ActivityRow::Finished {
            ok: false, summary, ..
        } => format!("Failed {summary}"),
    }
}

fn blocked_label(head: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("{head} · Blocked")
    } else {
        format!("{head} · Blocked · Reason: {reason}")
    }
}

fn join_words(head: &str, rest: &str) -> String {
    if rest.trim().is_empty() {
        head.to_string()
    } else {
        format!("{head} {rest}")
    }
}

fn code(text: String) -> Div {
    div()
        .min_w_0()
        .truncate()
        .px(ui_px(4.))
        .rounded(ui_px(4.))
        .bg(color("surface-300"))
        .font_family(code_family())
        .text_color(color("text-primary"))
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::{ActivityRow, DiffLine, activity_rows, first_lines, row_label};
    use crate::model::LoggedEvent;
    use crate::ui::run_card::StepState;
    use crew_core::event::{Event, ToolKind};
    use crew_core::ids::RunId;

    fn at(run: RunId, seq: u64, event: Event) -> LoggedEvent {
        LoggedEvent::new(run, seq, event)
    }

    fn call(name: &str, id: &str, target: Option<&str>, input: serde_json::Value) -> Event {
        Event::ToolCall {
            id: id.into(),
            name: name.into(),
            kind: ToolKind::from_tool_name(name),
            target: target.map(String::from),
            input,
        }
    }

    fn result(id: &str, is_error: bool, output: &str) -> Event {
        Event::ToolResult {
            id: id.into(),
            is_error,
            output: output.into(),
        }
    }

    #[test]
    fn a_call_outside_the_sandbox_is_tagged() {
        let run = RunId::new();
        let flagged = serde_json::json!({"command": "curl x", "dangerouslyDisableSandbox": true});
        let events = vec![
            at(run, 1, call("Bash", "t1", Some("curl x"), flagged)),
            at(
                run,
                2,
                call(
                    "Bash",
                    "t2",
                    Some("ls"),
                    serde_json::json!({"command": "ls"}),
                ),
            ),
        ];
        let labels: Vec<String> = activity_rows(&events, run).iter().map(row_label).collect();
        assert_eq!(labels, ["Run curl x · outside sandbox", "Run ls"]);
    }

    #[test]
    fn rows_follow_the_runs_events() {
        let run = RunId::new();
        let other = RunId::new();
        let events = vec![
            at(
                run,
                0,
                Event::SessionStarted {
                    session_id: "s".into(),
                    model: "m".into(),
                    cwd: "/work/demo".into(),
                },
            ),
            at(run, 1, Event::Thinking { text: "hmm".into() }),
            at(
                run,
                2,
                call(
                    "Read",
                    "t1",
                    Some("/work/demo/a.rs"),
                    serde_json::json!({"file_path": "/work/demo/a.rs"}),
                ),
            ),
            at(run, 3, result("t1", false, "1\n2\n3")),
            at(
                run,
                4,
                call(
                    "Edit",
                    "t2",
                    Some("/work/demo/a.rs"),
                    serde_json::json!({"file_path": "/work/demo/a.rs", "old_string": "a", "new_string": "b\nc"}),
                ),
            ),
            at(run, 5, result("t2", false, "ok")),
            at(
                run,
                6,
                call(
                    "Bash",
                    "t3",
                    Some("cargo test"),
                    serde_json::json!({"command": "cargo test"}),
                ),
            ),
            at(
                other,
                1,
                Event::Raw {
                    line: "elsewhere".into(),
                },
            ),
            at(
                run,
                7,
                Event::Raw {
                    line: "not json".into(),
                },
            ),
            at(
                run,
                8,
                Event::Error {
                    message: "boom".into(),
                },
            ),
            at(
                run,
                9,
                Event::PermissionDenied {
                    tool: "Bash".into(),
                    input: serde_json::json!({"command": "rm -rf x"}),
                    reason: None,
                },
            ),
        ];
        let rows = activity_rows(&events, run);
        assert_eq!(rows.len(), 7, "{rows:?}");
        assert_eq!(rows[0], ActivityRow::Thinking("hmm".into()));
        let ActivityRow::Tool(read) = &rows[1] else {
            panic!("a read row")
        };
        assert_eq!((read.verb.as_str(), read.target.as_str()), ("Read", "a.rs"));
        assert_eq!(read.detail.as_deref(), Some("3 lines"));
        let ActivityRow::Tool(edit) = &rows[2] else {
            panic!("an edit row")
        };
        assert_eq!(edit.lines, Some((2, 1)));
        assert_eq!(
            edit.diff,
            [
                DiffLine {
                    added: false,
                    text: "a".into()
                },
                DiffLine {
                    added: true,
                    text: "b".into()
                },
                DiffLine {
                    added: true,
                    text: "c".into()
                },
            ]
        );
        let ActivityRow::Tool(bash) = &rows[3] else {
            panic!("a run row")
        };
        assert_eq!(bash.state, StepState::Running);
        assert_eq!(bash.output, None);
        assert_eq!(rows[4], ActivityRow::Note("not json".into()));
        assert_eq!(rows[5], ActivityRow::Error("boom".into()));
        assert_eq!(
            rows[6],
            ActivityRow::Denied {
                tool: "Bash".into(),
                input: "rm -rf x".into(),
                reason: None,
            }
        );

        let mut events = events;
        events.push(at(run, 10, result("t3", true, "test failed")));
        let rows = activity_rows(&events, run);
        let ActivityRow::Tool(bash) = &rows[3] else {
            panic!("a run row")
        };
        assert_eq!(bash.state, StepState::Failed);
        assert_eq!(bash.output.as_deref(), Some("test failed"));
    }

    #[test]
    fn system_lines_and_empty_thinking_are_not_shown() {
        let run = RunId::new();
        let events = vec![
            at(
                run,
                1,
                Event::Raw {
                    line: r#"{"type":"system","subtype":"task_started"}"#.into(),
                },
            ),
            at(
                run,
                2,
                Event::Thinking {
                    text: "  \n".into(),
                },
            ),
            at(
                run,
                3,
                call("ToolSearch", "t1", None, serde_json::json!({})),
            ),
        ];
        let rows = activity_rows(&events, run);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let ActivityRow::Tool(tool) = &rows[0] else {
            panic!("a tool row")
        };
        assert_eq!(tool.verb, "ToolSearch");
        assert_eq!(super::row_label(&rows[0]), "ToolSearch");
        let denied = ActivityRow::Denied {
            tool: "Bash".into(),
            input: String::new(),
            reason: None,
        };
        assert_eq!(super::row_label(&denied), "Not allowed: Bash");
    }

    #[test]
    fn a_compaction_is_one_line_with_the_sizes_it_gave() {
        let run = RunId::new();
        let compacted = |seq, before, after| at(run, seq, Event::Compacted { before, after });
        let events = [
            compacted(1, Some(168_090), Some(28_502)),
            compacted(2, None, None),
        ];
        let labels: Vec<String> = activity_rows(&events, run)
            .iter()
            .map(super::row_label)
            .collect();
        assert_eq!(
            labels,
            [
                "Compacted the conversation 168k → 29k tokens",
                "Compacted the conversation"
            ]
        );
    }

    #[test]
    fn plain_cli_text_and_warnings_are_shown() {
        let run = RunId::new();
        let raw = |seq, line: &str| at(run, seq, Event::Raw { line: line.into() });
        let events = vec![
            raw(1, "Error: not logged in"),
            raw(2, r#"{"type":"system","subtype":"hook_started"}"#),
            raw(3, r#"{"method":"thread/compacted","params":{}}"#),
            raw(
                4,
                r#"{"method":"configWarning","params":{"summary":"Unknown key in config.toml"}}"#,
            ),
            raw(5, "   "),
            raw(6, "[1, 2]"),
        ];
        let rows = activity_rows(&events, run);
        assert_eq!(
            rows,
            [
                ActivityRow::Note("Error: not logged in".into()),
                ActivityRow::Note("Unknown key in config.toml".into()),
                ActivityRow::Note("[1, 2]".into()),
            ]
        );
        assert_eq!(super::row_label(&rows[0]), "Error: not logged in");
    }

    #[test]
    fn mcp_rows_read_as_server_and_tool() {
        let run = RunId::new();
        let name = "mcp__plugin_chrome-devtools-mcp_chrome-devtools__navigate_page";
        let events = vec![
            at(run, 1, call(name, "t1", None, serde_json::json!({}))),
            at(
                run,
                2,
                Event::PermissionDenied {
                    tool: "mcp__github__create_issue".into(),
                    input: serde_json::json!({}),
                    reason: None,
                },
            ),
        ];
        let rows = activity_rows(&events, run);
        assert_eq!(
            super::row_label(&rows[0]),
            "chrome-devtools · navigate page"
        );
        assert_eq!(
            super::row_label(&rows[1]),
            "Not allowed: github · create issue"
        );
    }

    #[test]
    fn codex_edits_keep_their_unified_diff() {
        let run = RunId::new();
        // A removed `-- comment` line inside a hunk is a change, not a
        // file header.
        let diff = "--- a/a.sql\n+++ b/a.sql\n@@ -1,2 +1,2 @@\n--- old note\n-a\n+b\n++c\n same\r\tend\u{202e}x\u{7}\n";
        let events = vec![
            at(
                run,
                0,
                call(
                    "Edit",
                    "exec-1",
                    Some("/work/demo/a.sql"),
                    serde_json::json!({"path": "/work/demo/a.sql", "diff": diff}),
                ),
            ),
            at(run, 1, result("exec-1", false, "Applied")),
        ];
        let rows = activity_rows(&events, run);
        let ActivityRow::Tool(edit) = &rows[0] else {
            panic!("an edit row")
        };
        assert!(edit.diff.is_empty(), "no old and new text");
        assert_eq!(edit.lines, Some((2, 2)));
        let patch = edit.patch.as_ref().unwrap();
        let tints: Vec<(&str, Option<&str>)> =
            patch.iter().map(|l| (l.text.as_str(), l.tint)).collect();
        assert_eq!(
            tints,
            [
                ("--- a/a.sql", None),
                ("+++ b/a.sql", None),
                ("@@ -1,2 +1,2 @@", None),
                ("--- old note", Some("danger-subtle")),
                ("-a", Some("danger-subtle")),
                ("+b", Some("success-subtle")),
                ("++c", Some("success-subtle")),
                (" same  endx", None),
            ]
        );
    }

    #[test]
    fn a_call_the_safety_check_stopped_is_blocked_with_its_reason() {
        let run = RunId::new();
        let refusal = "Permission for this action has been denied by the Claude Code auto mode classifier. Reason: [Destructive or unwanted actions] Find another way.";
        let input = serde_json::json!({"command": "rm -rf build"});
        let events = vec![
            at(
                run,
                0,
                call("Bash", "t1", Some("rm -rf build"), input.clone()),
            ),
            at(
                run,
                1,
                Event::PermissionDenied {
                    tool: "Bash".into(),
                    input: input.clone(),
                    reason: Some("Destructive or unwanted actions".into()),
                },
            ),
            at(run, 2, result("t1", true, refusal)),
        ];
        let rows = activity_rows(&events, run);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let ActivityRow::Tool(bash) = &rows[0] else {
            panic!("a run row")
        };
        assert_eq!(bash.state, StepState::Blocked);
        assert_eq!(bash.detail.as_deref(), Some("Blocked"));
        assert_eq!(
            bash.reason.as_deref(),
            Some("Destructive or unwanted actions")
        );
        assert_eq!(
            super::row_label(&rows[0]),
            "Run rm -rf build · Blocked · Reason: Destructive or unwanted actions"
        );

        let rows = activity_rows(&[events[0].clone(), events[2].clone()], run);
        let ActivityRow::Tool(bash) = &rows[0] else {
            panic!("a run row")
        };
        assert_eq!(bash.state, StepState::Blocked);

        let quoted = format!("notes: {refusal}");
        let rows = activity_rows(
            &[events[0].clone(), at(run, 2, result("t1", true, &quoted))],
            run,
        );
        let ActivityRow::Tool(bash) = &rows[0] else {
            panic!("a run row")
        };
        assert_eq!(bash.state, StepState::Failed);

        let rows = activity_rows(&[events[1].clone()], run);
        assert_eq!(
            super::row_label(&rows[0]),
            "Bash rm -rf build · Blocked · Reason: Destructive or unwanted actions"
        );
    }

    #[test]
    fn long_output_shows_its_first_lines() {
        let text: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
        let (shown, more) = first_lines(&text.join("\n"), 12);
        assert_eq!(shown.lines().count(), 12);
        assert_eq!(more, 8);
        assert_eq!(first_lines("one", 12), ("one".to_string(), 0));
    }
}
