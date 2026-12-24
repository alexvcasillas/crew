use std::collections::HashSet;
use std::time::Duration;

use crew_core::agent::Runtime;
use crew_core::event::{RunStatus, Spend, tool_label};
use crew_core::ids::{ApprovalId, ProjectId, RunId, ThreadId};
use crew_core::store::{ApprovalKind, StoredApproval, StoredRun};
use crew_proto::{Limits, Request, RuntimeUsage, TerminalSession};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::approval_card::{input_text, outside_sandbox, outside_sandbox_line};
use super::asks::asks_for;
use super::common::{
    chip, clock, cut_start, dot, elapsed, monogram, now_ms, rolling_text, runtime_badge_for,
    runtime_chip, spinner, status_word,
};
use super::counting::running;
use super::inspector::run_state;
use super::run_card::summarize;
use super::workspace::Workspace;
use crate::model::{RunningNow, ThreadStatus};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

actions!(
    running,
    [
        /// Leave Running now.
        CloseRunning,
    ]
);

const RUNNING_CONTEXT: &str = "Running";
/// Column widths of a row: agent, (task), runtime, status, actions.
const AGENT_COL: f32 = 200.;
const RUNTIME_COL: f32 = 150.;
const STATUS_COL: f32 = 110.;
const ACTIONS_COL: f32 = 190.;
const ROW_MIN_HEIGHT: f32 = 56.;
pub const HISTORY_PAGE: u32 = 50;
const USAGE_EVERY: Duration = Duration::from_secs(60);
pub const STOP_HINT: &str = "Stop ends the agent process and keeps every file change for review.";
pub const PLAN_NOTE: &str =
    "Plan limits stay with each provider. Crew only counts runs and tokens. Cost is at API prices.";
const NO_RUNS_TODAY: &str = "No runs yet today.";

pub fn bindings() -> Vec<KeyBinding> {
    vec![KeyBinding::new(
        "escape",
        CloseRunning,
        Some(RUNNING_CONTEXT),
    )]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    All,
    NeedsYou,
    History,
    Usage,
}

pub(super) struct RunningView {
    pub(super) project: Option<ProjectId>,
    pub(super) section: Section,
    pub(super) filter_open: bool,
    /// Where the press that last closed the menu went down, so the same
    /// press ending on the filter button doesn't open it again.
    filter_closed_at: Option<Point<Pixels>>,
    pub(super) focus: FocusHandle,
    /// `None` until crewd answers.
    usage: Option<Vec<RuntimeUsage>>,
    usage_task: Option<Task<()>>,
    usage_timer: Option<Task<()>>,
    /// History's ended runs, newest first, and whether older ones may
    /// exist.
    history: Vec<StoredRun>,
    history_more: bool,
    history_loaded: bool,
    history_error: Option<String>,
    history_task: Option<Task<()>>,
    pub(super) usage_tab: super::usage::UsageTab,
}

impl RunningView {
    pub(super) fn new(focus: FocusHandle, usage: crate::prefs::UsagePrefs) -> Self {
        Self {
            project: None,
            section: Section::All,
            filter_open: false,
            filter_closed_at: None,
            focus,
            usage: None,
            usage_task: None,
            usage_timer: None,
            history: Vec::new(),
            history_more: false,
            history_loaded: false,
            history_error: None,
            usage_tab: super::usage::UsageTab::new(usage),
            history_task: None,
        }
    }
}

/// "New runs are paused. 2 queued." or "... Nothing queued."
pub fn paused_line(queued: usize) -> String {
    if queued == 0 {
        "New runs are paused. Nothing queued.".into()
    } else {
        format!("New runs are paused. {queued} queued.")
    }
}

/// "Max 4 agents at once", or "Max 1 agent at once".
pub fn max_runs_line(n: u32) -> String {
    if n == 1 {
        "Max 1 agent at once".into()
    } else {
        format!("Max {n} agents at once")
    }
}

/// A total time as today's runs show it: "1h 52m", "4m" or "38s".
pub fn usage_time(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{s}s")
    }
}

/// A token count as today's runs show it: "950", "12.3k" or "1.2M".
pub fn token_count(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 999_950 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        format!("{:.1}M", n as f64 / 1e6)
    }
}

/// "1.2M in · 92% cached · 30.1k out · $0.42", or `None` if nothing was
/// spent. The cost is left out when the runtime gives none.
pub fn spend_line(spend: &Spend) -> Option<String> {
    if spend.is_empty() {
        return None;
    }
    let input = spend.input_total();
    let cached = (spend.cache_read_tokens * 100)
        .checked_div(input)
        .unwrap_or(0);
    let mut line = format!(
        "{} in · {cached}% cached · {} out",
        token_count(input),
        token_count(spend.output_tokens)
    );
    match spend.cost_micros {
        Some(cost) if cost < 10_000 => line.push_str(" · <$0.01"),
        Some(cost) => line.push_str(&format!(" · ${:.2}", cost as f64 / 1e6)),
        None => {}
    }
    Some(line)
}

/// "1 run · 38s" or "14 runs · 1h 52m".
pub fn usage_line(runs: u32, total_ms: i64) -> String {
    let word = if runs == 1 { "run" } else { "runs" };
    format!("{runs} {word} · {}", usage_time(total_ms))
}

fn runtime_name(runtime: &Runtime) -> (&'static str, &'static str) {
    match runtime {
        Runtime::ClaudeCode => ("Claude Code", "claude"),
        Runtime::Codex => ("Codex", "codex"),
        Runtime::Grok => ("Grok", "grok"),
        Runtime::Gemini => ("Gemini", "agy"),
    }
}

/// The start of the local day holding `now` (Unix ms), in the system's
/// time zone. Where midnight doesn't exist that day, the day's first
/// hour that does.
pub fn local_midnight(now: i64) -> i64 {
    use chrono::{Local, TimeZone as _};
    let Some(today) = Local
        .timestamp_millis_opt(now)
        .single()
        .map(|t| t.date_naive())
    else {
        return now - now.rem_euclid(24 * 60 * 60 * 1000);
    };
    (0..3)
        .find_map(|hour| {
            today
                .and_hms_opt(hour, 0, 0)?
                .and_local_timezone(Local)
                .earliest()
        })
        .map_or(now, |t| t.timestamp_millis())
}

/// Adds a History page to what is known, skipping runs already listed: a
/// page starts at the last one's end time, so it repeats runs that end
/// then. Returns how many were new.
pub fn merge_history(known: &mut Vec<StoredRun>, page: Vec<StoredRun>) -> usize {
    let before = known.len();
    for run in page {
        if !known.iter().any(|r| r.id == run.id) {
            known.push(run);
        }
    }
    known.len() - before
}

/// When a run ended: "Ended 10:05" today, else with its date.
fn ended_line(ended: i64, now: i64) -> String {
    use chrono::{Local, TimeZone as _};
    let today = local_midnight(now);
    if ended >= today {
        return format!("Ended {}", clock(ended));
    }
    Local
        .timestamp_millis_opt(ended)
        .single()
        .map_or_else(String::new, |t| {
            format!("Ended {}", t.format("%b %-d, %H:%M"))
        })
}

/// The summary with the live test builds after it.
pub fn with_test_builds(summary: String, builds: usize) -> String {
    let builds = match builds {
        0 => return summary,
        1 => "1 test build running.".to_string(),
        n => format!("{n} test builds running."),
    };
    if summary == "Nothing is running." {
        builds
    } else {
        format!("{summary} {builds}")
    }
}

/// "3 agents working across 2 projects. 1 is waiting on you."
pub fn summary_line(working: usize, projects: usize, waiting: usize) -> String {
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("{n} {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let waits = if waiting == 1 { "is" } else { "are" };
    match (working, waiting) {
        (0, 0) => "Nothing is running.".into(),
        (0, n) => format!("{} {waits} waiting on you.", plural(n, "agent", "agents")),
        (w, n) => {
            let line = format!(
                "{} working across {}.",
                plural(w, "agent", "agents"),
                plural(projects, "project", "projects")
            );
            if n == 0 {
                line
            } else {
                format!("{line} {n} {waits} waiting on you.")
            }
        }
    }
}

#[derive(Clone, Copy)]
enum RowKind {
    Ask {
        id: ApprovalId,
        handoff: bool,
        paused: bool,
        /// A call the safety check stopped, to retry or dismiss.
        blocked: bool,
        /// Whether a stopped call can be retried exactly. Else it can only
        /// be dismissed.
        retryable: bool,
    },
    Working(RunId),
    Queued(RunId),
    Finished(RunId),
    History(RunId),
}

/// One row, owned, so it renders without holding the state.
struct Row {
    kind: RowKind,
    thread: ThreadId,
    agent: String,
    project: String,
    channel: String,
    title: String,
    now: String,
    now_mono: bool,
    /// The ask's command would run outside Claude Code's sandbox.
    outside: bool,
    chip: String,
    /// The runtime behind `chip`, for its provider mark.
    runtime: Option<Runtime>,
    state: String,
    /// A working run's time a second ago, so the new one rolls in.
    rolling_from: Option<String>,
    state_token: &'static str,
    state_mono: bool,
    deciding: bool,
    resume: Option<String>,
}

impl Workspace {
    pub(super) fn show_running(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main(cx, move |ws, window, cx| ws.show_running(window, cx)) {
            return;
        }
        self.drop_review(cx);
        self.flush_agent_save(cx);
        self.settings = None;
        let section = self.running_section;
        let view = self.running.take().unwrap_or_else(|| {
            let mut view = RunningView::new(
                cx.focus_handle(),
                crate::prefs::UsagePrefs::load(&self.conn.crew_home),
            );
            view.section = section;
            view
        });
        view.focus.focus(window, cx);
        self.running = Some(view);
        self.refresh_usage(cx);
        if self
            .running
            .as_ref()
            .is_some_and(|v| v.section == Section::History)
        {
            self.load_history(false, cx);
        }
        self.usage_opened(cx);
        self.sync(cx);
        cx.notify();
    }

    /// Showing the Usage tab loads its numbers and lets crewd recheck a
    /// sign-in, which it does at most every few minutes.
    fn usage_opened(&mut self, cx: &mut Context<Self>) {
        if self
            .running
            .as_ref()
            .is_some_and(|v| v.section == Section::Usage)
            && self.connected()
        {
            self.load_usage_limits(cx);
        }
        self.load_usage(cx);
    }

    /// "Today" starts at local midnight. A failed ask keeps what was known.
    pub(super) fn refresh_usage(&mut self, cx: &mut Context<Self>) {
        if self.running.is_none() || !self.connected() {
            return;
        }
        self.watch_usage(cx);
        let since_ms = local_midnight(now_ms());
        let answer = self.client.request(Request::UsageSince { since_ms });
        let task = cx.spawn(async move |this, cx| {
            let usage = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<RuntimeUsage>>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                match usage {
                    Ok(usage) => {
                        if let Some(view) = this.running.as_mut() {
                            view.usage = Some(usage);
                        }
                    }
                    Err(e) => eprintln!("crew: couldn't ask for today's runs: {e}"),
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(view) = self.running.as_mut() {
            view.usage_task = Some(task);
        }
    }

    fn watch_usage(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.running.as_mut() else {
            return;
        };
        if view.usage_timer.is_some() {
            return;
        }
        view.usage_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(USAGE_EVERY).await;
                let tick = this.update(cx, |this, cx| {
                    this.refresh_usage(cx);
                    this.usage_day_check(cx);
                });
                if tick.is_err() {
                    break;
                }
            }
        }));
    }

    /// Asks crewd for History's first page, or with `older` the page
    /// after the last run listed. The rows shown stay until the answer
    /// lands; a fresh first page keeps older pages already loaded below it.
    pub(super) fn load_history(&mut self, older: bool, cx: &mut Context<Self>) {
        let Some(view) = self.running.as_ref() else {
            return;
        };
        let before = if older {
            view.history.last().and_then(|r| r.ended_at)
        } else {
            None
        };
        let answer = self.client.request(Request::RunHistory {
            before,
            limit: HISTORY_PAGE,
        });
        let task = cx.spawn(async move |this, cx| {
            let page = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<StoredRun>>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                let Some(view) = this.running.as_mut() else {
                    return;
                };
                match page {
                    Ok(page) => {
                        let full = page.len() >= HISTORY_PAGE as usize;
                        if older {
                            let added = merge_history(&mut view.history, page);
                            view.history_more = full && added > 0;
                        } else {
                            let known = std::mem::take(&mut view.history);
                            let fresh = page.len();
                            view.history = page;
                            merge_history(&mut view.history, known);
                            // Older pages were loaded already: their own
                            // Show older still holds.
                            if view.history.len() == fresh {
                                view.history_more = full;
                            }
                        }
                        view.history_loaded = true;
                        view.history_error = None;
                    }
                    Err(e) => view.history_error = Some(e),
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(view) = self.running.as_mut() {
            view.history_task = Some(task);
        }
    }

    pub(super) fn refresh_history(&mut self, cx: &mut Context<Self>) {
        if self
            .running
            .as_ref()
            .is_some_and(|v| v.section == Section::History)
            && self.connected()
        {
            self.load_history(false, cx);
        }
    }

    fn show_history(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.running.as_mut() {
            view.section = Section::History;
            self.running_section = Section::History;
            self.load_history(false, cx);
            cx.notify();
        }
    }

    pub(super) fn show_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main(cx, move |ws, window, cx| ws.show_usage(window, cx)) {
            return;
        }
        if self.running.is_none() {
            self.running_section = Section::Usage;
            self.show_running(window, cx);
        } else {
            self.show_section(Section::Usage, cx);
        }
    }

    fn toggle_pause(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let limits = *self.state().limits();
        self.set_limits(
            Limits {
                paused: !limits.paused,
                ..limits
            },
            window,
            cx,
        );
    }

    fn resume(
        &mut self,
        thread: ThreadId,
        agent: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = self.client.request(Request::PostMessage {
            thread,
            body: format!("@{agent} continue where you stopped."),
            skill: None,
            model_override: None,
            attachments: vec![],
        });
        self.spawn_request(window, cx, async move |_, _| {
            answer.await.map(drop).map_err(|e| (e, None))
        });
        self.open_from_running(thread, window, cx);
    }

    pub(super) fn close_running(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.take().is_none() {
            return;
        }
        if self.open_thread_id().is_some() {
            self.composer
                .update(cx, |composer, cx| composer.focus(window, cx));
        } else {
            self.focus_workspace(window, cx);
        }
        self.sync(cx);
        cx.notify();
    }

    fn open_from_running(&mut self, thread: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        self.running = None;
        self.open_thread(thread, window, cx);
    }

    fn filter_project(&mut self, project: Option<ProjectId>, cx: &mut Context<Self>) {
        if let Some(view) = self.running.as_mut() {
            view.project = project;
            view.filter_open = false;
            cx.notify();
        }
    }

    fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if let Some(view) = self.running.as_mut() {
            view.section = section;
            self.running_section = section;
            self.usage_opened(cx);
            cx.notify();
        }
    }

    /// Working runs, even those waiting on you, and pending asks.
    pub(super) fn run_counts(&self) -> (usize, usize) {
        let state = self.state();
        (state.working_runs().len(), state.needs_you().len())
    }

    pub(super) fn connected(&self) -> bool {
        self.state().connection() == Some(&crate::model::ConnectionState::Connected)
    }

    pub(super) fn anything_live(&self) -> bool {
        !self.state().running().is_empty()
    }

    pub(super) fn stop_all_look(&self) -> (bool, &'static str) {
        stop_all_look(self.anything_live(), self.stopping_all)
    }

    pub(super) fn render_running_title(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, AnyElement)> {
        self.running.as_ref()?;
        let left = div()
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .child(
                div()
                    .flex_none()
                    .font_weight(weight(FontWeight::SEMIBOLD))
                    .child("Crew"),
            )
            .child(div().flex_none().text_color(color("slash")).child("/"))
            .child(
                div()
                    .id("running-title")
                    .flex_none()
                    .font_weight(weight(FontWeight::MEDIUM))
                    .aria_label("Running now")
                    .child("Running now")
                    .test_support(),
            )
            .into_any_element();
        let right = div()
            .flex()
            .items_center()
            .gap(ui_px(8.))
            // Like the status bar's, only while connected.
            .children(self.connected().then(|| {
                let label = if self.state().limits().paused {
                    "Resume new runs"
                } else {
                    "Pause new runs"
                };
                Button::new("running-pause")
                    .outline()
                    .small()
                    .label(label)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_pause(window, cx)))
            }))
            .children(self.connected().then(|| {
                let (enabled, token) = self.stop_all_look();
                Button::new("running-stop-all")
                    .when(enabled, |b| b.outline())
                    .when(!enabled, |b| b.ghost())
                    .small()
                    .text_color(color(token))
                    .icon(IconName::Square)
                    .label("Stop all ⌘⇧.")
                    .disabled(!enabled)
                    .on_click(cx.listener(|this, _, window, cx| this.stop_all(window, cx)))
            }))
            .children(self.render_title_actions(cx))
            .into_any_element();
        Some((left, right))
    }

    pub(super) fn render_running(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = &self.running else {
            return div().into_any_element();
        };
        let page = div()
            .id("running")
            .key_context(RUNNING_CONTEXT)
            .track_focus(&view.focus)
            .on_action(cx.listener(
                |this, _: &CloseRunning, window, cx| match this.running.as_mut() {
                    Some(view) if view.filter_open => {
                        view.filter_open = false;
                        cx.notify();
                    }
                    _ => this.close_running(window, cx),
                },
            ))
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_running_main(view, cx))
            .test_support();
        // Beside the sidebar, as Scheduled is: any row there leads out.
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(self.render_sidebar(cx))
            .child(page)
            .into_any_element()
    }

    pub(super) fn running_project(&self, view: &RunningView) -> Option<ProjectId> {
        view.project.filter(|p| self.state().project(*p).is_some())
    }

    pub(super) fn render_running_bar(
        &self,
        view: &RunningView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = self.state();
        let all = state.running_now(None, now_ms());
        let live = all.working.len();
        let needs = all.needs_you.len();
        let project = self.running_project(view);
        let name = project
            .and_then(|p| state.project(p))
            .map_or_else(|| "All projects".to_string(), |p| p.name.clone());
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(ui_px(4.))
            .mt(scale::row(16.))
            .child(
                nav_row("running-tab-all".into(), view.section == Section::All)
                    .flex_none()
                    .aria_label(format!("Running now {live}"))
                    .child("Running now")
                    .child(count(live.to_string(), "text-secondary"))
                    .on_click(cx.listener(|this, _, _, cx| this.show_section(Section::All, cx)))
                    .test_support(),
            )
            .child(
                nav_row(
                    "running-tab-needs".into(),
                    view.section == Section::NeedsYou,
                )
                .flex_none()
                .aria_label(format!("Needs you {needs}"))
                .child("Needs you")
                .when(needs > 0, |tab| {
                    tab.child(count(needs.to_string(), "warning"))
                })
                .on_click(cx.listener(|this, _, _, cx| this.show_section(Section::NeedsYou, cx)))
                .test_support(),
            )
            .child(
                nav_row(
                    "running-tab-history".into(),
                    view.section == Section::History,
                )
                .flex_none()
                .aria_label("History")
                .child("History")
                .on_click(cx.listener(|this, _, _, cx| this.show_history(cx)))
                .test_support(),
            )
            .child(
                nav_row("running-tab-usage".into(), view.section == Section::Usage)
                    .flex_none()
                    .aria_label("Usage")
                    .child("Usage")
                    .on_click(cx.listener(|this, _, _, cx| this.show_section(Section::Usage, cx)))
                    .test_support(),
            )
            .child(div().flex_1())
            .child(render_usage(view.usage.as_deref()))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        div()
                            .id("running-filter")
                            .flex()
                            .items_center()
                            .gap(ui_px(6.))
                            .h(scale::row(24.))
                            .px(ui_px(8.))
                            .rounded(ui_px(6.))
                            .border_1()
                            .border_color(color("border-200"))
                            .cursor_pointer()
                            .text_size(scale::text(12.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .hover(|b| b.bg(color("surface-200")))
                            .aria_label(name.clone())
                            .child(name)
                            .child(Icon::new(IconName::ChevronDown).size(ui_px(12.)))
                            .on_click(cx.listener(|this, click: &ClickEvent, _, cx| {
                                let pressed_at = match click {
                                    ClickEvent::Mouse(m) => Some(m.down.position),
                                    _ => None,
                                };
                                if let Some(view) = this.running.as_mut() {
                                    // The press that closed the menu ends here:
                                    // it stays closed.
                                    if pressed_at.is_some()
                                        && view.filter_closed_at.take() == pressed_at
                                    {
                                        return;
                                    }
                                    view.filter_open = !view.filter_open;
                                }
                                cx.notify();
                            }))
                            .test_support(),
                    )
                    .when(view.filter_open, |wrap| {
                        wrap.child(deferred(self.render_project_menu(project, cx)).with_priority(1))
                    }),
            )
    }

    fn render_project_menu(
        &self,
        project: Option<ProjectId>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = self.state();
        let items: Vec<AnyElement> = state
            .projects()
            .into_iter()
            .map(|p| {
                let id = p.id;
                filter_item(
                    format!("running-project-{id}"),
                    p.name.clone().into(),
                    project == Some(id),
                )
                .when_some(status_dot(state.project_status(id)), |row, dot| {
                    row.child(dot)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter_project(Some(id), cx);
                }))
                .test_support()
                .into_any_element()
            })
            .collect();
        div()
            .id("running-filter-menu")
            .absolute()
            .top(scale::row(28.))
            .right(ui_px(0.))
            .w(ui_px(220.))
            .max_h(ui_px(360.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(ui_px(4.))
            .bg(color("surface-raised"))
            .border_1()
            .border_color(color("border-200"))
            .rounded(ui_px(8.))
            .shadow_lg()
            .occlude()
            .aria_label("Projects")
            .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                if let Some(view) = this.running.as_mut() {
                    view.filter_open = false;
                    view.filter_closed_at = Some(e.position);
                }
                cx.notify();
            }))
            .child(
                filter_item(
                    "running-all-projects".into(),
                    "All projects".into(),
                    project.is_none(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.filter_project(None, cx)))
                .test_support(),
            )
            .child(div().my(ui_px(4.)).h(ui_px(1.)).bg(color("border-100")))
            .children(items)
            .test_support()
    }

    fn render_running_main(&self, view: &RunningView, cx: &mut Context<Self>) -> AnyElement {
        if view.section == Section::History {
            return self.render_history(view, cx);
        }
        if view.section == Section::Usage {
            return self.render_usage_tab(view, cx);
        }
        let needs_only = view.section == Section::NeedsYou;
        let state = self.state();
        let now = now_ms();
        let shown_project = self.running_project(view);
        let groups = state.running_now(shown_project, now);
        let projects: HashSet<ProjectId> = groups
            .working
            .iter()
            .filter_map(|r| state.thread_project(r.thread))
            .collect();
        let builds = state
            .test_builds()
            .iter()
            .filter(|b| b.state.is_live() && shown_project.is_none_or(|p| p == b.project))
            .count();
        let summary = with_test_builds(
            summary_line(groups.working.len(), projects.len(), groups.needs_you.len()),
            builds,
        );
        let paused = state
            .limits()
            .paused
            .then(|| paused_line(groups.queued.len()));
        let rows = self.running_rows(&groups, now);
        let mut main = div()
            .id("running-main")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px(ui_px(32.))
            .py(ui_px(24.))
            .child(
                div()
                    .text_size(scale::text(20.))
                    .line_height(scale::line(28.))
                    .font_weight(weight(FontWeight::SEMIBOLD))
                    .child("Running now"),
            )
            .child(
                div()
                    .id("running-summary")
                    .mt(ui_px(4.))
                    .text_color(color("text-secondary"))
                    .aria_label(summary.clone())
                    .child(summary)
                    .test_support(),
            )
            .when_some(paused, |main, line| {
                main.child(
                    div()
                        .id("running-paused")
                        .mt(ui_px(2.))
                        .text_color(color("text-secondary"))
                        .aria_label(line.clone())
                        .child(line)
                        .test_support(),
                )
            })
            .child(self.render_running_bar(view, cx))
            .child(div().h(scale::row(16.)))
            .children(self.render_test_builds(shown_project, cx))
            .children(super::usage::render_plan_limits(self.state().plan_limits()));
        let [needs, working, queued, finished] = rows;
        let shown: [(&str, &str, &str, Vec<Row>); 4] = [
            ("needs", "NEEDS YOU", "warning", needs),
            ("working", "WORKING", "accent-blue", working),
            ("queued", "QUEUED", "text-tertiary", queued),
            ("finished", "FINISHED IN THE LAST HOUR", "success", finished),
        ];
        for (key, title, token, rows) in shown {
            // Claude Code at work in a terminal, after Crew's own runs.
            if key == "queued" && !needs_only {
                let sessions: Vec<&TerminalSession> = state
                    .live_terminal_sessions()
                    .into_iter()
                    .filter(|s| shown_project.is_none_or(|p| p == s.project))
                    .collect();
                if !sessions.is_empty() {
                    main = main.child(group_header(
                        "terminal",
                        "IN TERMINAL",
                        "accent-blue",
                        sessions.len(),
                    ));
                    for session in sessions {
                        let project = state
                            .project(session.project)
                            .map_or_else(String::new, |p| p.name.clone());
                        main = main.child(render_terminal_row(session, project, cx));
                    }
                }
            }
            if rows.is_empty() || (needs_only && key != "needs") {
                continue;
            }
            main = main.child(group_header(key, title, token, rows.len()));
            for row in rows {
                main = main.child(render_row(row, cx));
            }
        }
        main.into_any_element()
    }

    fn render_history(&self, view: &RunningView, cx: &mut Context<Self>) -> AnyElement {
        let now = now_ms();
        let shown_project = self.running_project(view);
        let rows: Vec<Row> = view
            .history
            .iter()
            .filter(|r| {
                shown_project.is_none_or(|p| self.state().thread_project(r.thread) == Some(p))
            })
            .map(|r| {
                let mut row = self.run_row(r, RowKind::History(r.id), now);
                row.now = r
                    .ended_at
                    .map_or_else(String::new, |end| ended_line(end, now));
                row.now_mono = false;
                row
            })
            .collect();
        let error = view
            .history_error
            .as_ref()
            .map(|e| format!("Couldn't load history. {e}"));
        let empty = view.history_loaded && error.is_none() && rows.is_empty();
        let rows: Vec<AnyElement> = rows
            .into_iter()
            .map(|row| render_row(row, cx).into_any_element())
            .collect();
        div()
            .id("running-main")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px(ui_px(32.))
            .py(ui_px(24.))
            .child(
                div()
                    .id("history-title")
                    .text_size(scale::text(20.))
                    .line_height(scale::line(28.))
                    .font_weight(weight(FontWeight::SEMIBOLD))
                    .child("History")
                    .test_support(),
            )
            .child(
                div()
                    .mb(ui_px(16.))
                    .child(self.render_running_bar(view, cx)),
            )
            .when_some(error, |main, error| {
                main.child(
                    div()
                        .id("history-error")
                        .mb(ui_px(12.))
                        .text_color(color("danger"))
                        .aria_label(error.clone())
                        .child(error)
                        .test_support(),
                )
            })
            .when(empty, |main| {
                main.child(
                    div()
                        .id("history-empty")
                        .text_color(color("text-tertiary"))
                        .aria_label("No ended runs yet.")
                        .child("No ended runs yet.")
                        .test_support(),
                )
            })
            .children(rows)
            .when(view.history_more, |main| {
                main.child(
                    div().pt(scale::row(12.)).child(
                        Button::new("history-older")
                            .ghost()
                            .small()
                            .label("Show older")
                            .on_click(cx.listener(|this, _, _, cx| this.load_history(true, cx))),
                    ),
                )
            })
            .into_any_element()
    }

    fn running_rows(&self, groups: &RunningNow<'_>, now: i64) -> [Vec<Row>; 4] {
        let asks = groups.needs_you.iter().map(|a| self.ask_row(a)).collect();
        let runs = |runs: &[&StoredRun], kind: fn(RunId) -> RowKind| {
            runs.iter()
                .map(|r| self.run_row(r, kind(r.id), now))
                .collect::<Vec<_>>()
        };
        [
            asks,
            runs(&groups.working, RowKind::Working),
            runs(&groups.queued, RowKind::Queued),
            runs(&groups.finished, RowKind::Finished),
        ]
    }

    /// A row's agent, place, task and runtime. Every row is drawn, so
    /// what the app doesn't know reads as a placeholder and the counts
    /// always match the rows.
    fn row_base(&self, thread: ThreadId, run: Option<&StoredRun>, kind: RowKind) -> Row {
        let state = self.state();
        let known = state.thread(thread);
        let channel = known.and_then(|t| state.channel(t.channel));
        let project = channel.and_then(|c| state.project(c.project));
        let agent = run.and_then(|r| state.agent(r.agent));
        Row {
            kind,
            thread,
            agent: agent.map_or_else(|| "An agent".into(), |a| a.spec.name.clone()),
            project: project.map_or_else(String::new, |p| p.name.clone()),
            channel: channel.map_or_else(String::new, |c| c.name.clone()),
            title: known.map_or_else(String::new, |t| t.title.clone()),
            now: String::new(),
            now_mono: false,
            outside: false,
            chip: agent.map_or_else(String::new, |a| runtime_chip(&a.spec)),
            runtime: agent.map(|a| a.spec.runtime.clone()),
            state: String::new(),
            rolling_from: None,
            state_token: "text-secondary",
            state_mono: false,
            deciding: false,
            resume: None,
        }
    }

    fn ask_row(&self, approval: &StoredApproval) -> Row {
        let run = self.state().run(approval.run);
        let blocked = matches!(approval.kind, ApprovalKind::Blocked { .. });
        let retryable = match &approval.kind {
            ApprovalKind::Blocked { tool, input, .. } => {
                let runtime = run.map_or(Runtime::ClaudeCode, |r| r.runtime.clone());
                crew_core::grok::cant_retry(&runtime, tool, input).is_none()
            }
            _ => true,
        };
        let (handoff, paused, now, mono) = match &approval.kind {
            ApprovalKind::Handoff { to, paused, .. } => {
                let to = self
                    .state()
                    .agent(*to)
                    .map_or_else(|| "an agent".to_string(), |a| a.spec.name.clone());
                (true, *paused, format!("Wants to bring in {to}"), false)
            }
            // Its exact text is on the card only.
            ApprovalKind::Ask { project, work, .. } => (
                false,
                true,
                format!("Wants to {}", asks_for(project, *work)),
                false,
            ),
            ApprovalKind::Permission { tool, input, .. }
            | ApprovalKind::Blocked { tool, input, .. } => {
                let text = input_text(input);
                let first = text.lines().next().unwrap_or_default();
                (false, false, format!("{}: {first}", tool_label(tool)), true)
            }
        };
        let mut row = self.row_base(
            approval.thread,
            run,
            RowKind::Ask {
                id: approval.id,
                handoff,
                paused,
                blocked,
                retryable,
            },
        );
        row.now = now;
        row.now_mono = mono;
        row.outside = match &approval.kind {
            ApprovalKind::Permission { input, .. } => outside_sandbox(input),
            _ => false,
        };
        row.state = if let ApprovalKind::Ask { work, .. } = approval.kind {
            if work { "Work" } else { "Question" }
        } else if handoff {
            "Handoff"
        } else if blocked {
            "Blocked"
        } else {
            "Permission"
        }
        .into();
        row.state_token = "warning";
        row.deciding = self.deciding.contains(&approval.id);
        row
    }

    fn run_row(&self, run: &StoredRun, kind: RowKind, now: i64) -> Row {
        let mut row = self.row_base(run.thread, Some(run), kind);
        let state = self.state();
        // Watched threads know their latest step; the rest only their
        // status.
        let step = state
            .is_watched(run.thread)
            .then(|| summarize(state.events(run.thread), run.id).steps.pop())
            .flatten()
            .map(|s| s.text());
        let step_shown = step.is_some() && !matches!(kind, RowKind::Queued(_));
        match kind {
            RowKind::Working(_) => {
                row.state = running(now - run.started_at);
                row.rolling_from = Some(elapsed(now - run.started_at - 1000));
                row.state_token = "accent-blue";
                row.state_mono = true;
                row.now = step.unwrap_or_else(|| "Working".into());
            }
            RowKind::Queued(_) => {
                row.state = "Queued".into();
                row.state_token = "text-tertiary";
                row.now = queued_line(
                    state
                        .live_runs(run.thread)
                        .into_iter()
                        .find(|r| r.status == RunStatus::Working)
                        .and_then(|r| state.agent(r.agent))
                        .map(|a| a.spec.name.as_str()),
                    state.limits().paused,
                    state.slots_held(),
                );
            }
            _ => {
                let (word, token) = run_state(run);
                row.now = step.unwrap_or_else(|| ended_word(&run.status).into());
                row.state = word;
                row.state_token = token;
                if matches!(run.status, RunStatus::Stopped | RunStatus::Interrupted) {
                    row.resume = state
                        .agent(run.agent)
                        .filter(|a| a.deleted_at.is_none())
                        .map(|a| a.spec.name.clone());
                }
            }
        }
        row.now_mono = step_shown;
        row
    }
}

/// Stop all is red and works only while something runs and no Stop all
/// is waiting for its answer. Otherwise it is tertiary and disabled.
pub fn stop_all_look(live: bool, stopping: bool) -> (bool, &'static str) {
    if live && !stopping {
        (true, "danger")
    } else {
        (false, "text-tertiary")
    }
}

/// Why a queued run waits: another run in its thread, a pause, or the runs holding slots, some
/// perhaps waiting on you.
pub fn queued_line(
    busy_in_thread: Option<&str>,
    paused: bool,
    (held, on_you): (usize, usize),
) -> String {
    let agents = if held == 1 {
        "1 agent is".to_string()
    } else {
        format!("{held} agents are")
    };
    match busy_in_thread {
        Some(agent) => format!("Starts after {agent} finishes in this thread"),
        None if paused => "Waiting: runs are paused".into(),
        None if on_you > 0 => format!("Waiting: {agents} working or waiting on you"),
        None => format!("Waiting: {agents} already working"),
    }
}

fn ended_word(status: &RunStatus) -> &'static str {
    match status {
        RunStatus::Done => "Done",
        RunStatus::Failed => "Failed",
        RunStatus::Stopped => "Stopped",
        RunStatus::Interrupted => "Interrupted",
        RunStatus::Queued => "Queued",
        RunStatus::Working => "Working",
    }
}

fn nav_row(id: String, selected: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .h(scale::row(28.))
        .px(ui_px(8.))
        .rounded(ui_px(6.))
        .cursor_pointer()
        .when(selected, |row| row.bg(color("surface-300")))
        .text_color(color(if selected {
            "text-primary"
        } else {
            "text-secondary"
        }))
        .hover(|row| row.bg(color("surface-200")))
}

fn count(text: String, token: &str) -> impl IntoElement {
    div()
        .flex_none()
        .text_size(scale::text(11.))
        .font_weight(weight(FontWeight::MEDIUM))
        .text_color(color(token))
        .child(text)
}

/// A dot for urgent states only: queued runs get none.
fn status_dot(status: ThreadStatus) -> Option<Div> {
    match status {
        ThreadStatus::Idle | ThreadStatus::Queued => None,
        status => Some(dot(status_word(status).1)),
    }
}

fn group_header(key: &str, title: &str, token: &str, n: usize) -> impl IntoElement {
    let text = format!("{title} · {n}");
    div()
        .id(SharedString::from(format!("running-group-{key}")))
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .h(scale::row(36.))
        .mt(ui_px(8.))
        .border_b_1()
        .border_color(color("border-100"))
        .text_size(scale::text(11.))
        .font_weight(weight(FontWeight::MEDIUM))
        .text_color(color("text-tertiary"))
        .aria_label(text.clone())
        .child(dot(token))
        .child(text)
        .test_support()
}

fn render_row(row: Row, cx: &mut Context<Workspace>) -> impl IntoElement {
    let (id, ask) = match row.kind {
        RowKind::Ask { id, .. } => (id.to_string(), true),
        RowKind::Working(run)
        | RowKind::Queued(run)
        | RowKind::Finished(run)
        | RowKind::History(run) => (run.to_string(), false),
    };
    let history = matches!(row.kind, RowKind::History(_));
    let prefix = if ask {
        "running-ask"
    } else if history {
        "history"
    } else {
        "running"
    };
    let (row_id, now_id, state_id) = if ask || history {
        (
            format!("{prefix}-{}{id}", if history { "run-" } else { "" }),
            format!("{prefix}-now-{id}"),
            format!("{prefix}-state-{id}"),
        )
    } else {
        (
            format!("running-run-{id}"),
            format!("running-now-{id}"),
            format!("running-state-{id}"),
        )
    };
    let thread = row.thread;
    let label = format!(
        "{} · {} · #{} · {}",
        row.agent, row.project, row.channel, row.title
    );
    let place = format!("{} · #{}", row.project, row.channel);
    let actions = render_actions(&row, cx);
    div()
        .id(SharedString::from(row_id))
        .flex()
        .items_center()
        .gap(ui_px(12.))
        .min_h(scale::row(ROW_MIN_HEIGHT))
        .px(ui_px(12.))
        .py(scale::row(8.))
        .border_b_1()
        .border_color(color("border-100"))
        .when(ask, |row| row.bg(color("warning-subtle")))
        .when(history, |row| {
            row.cursor_pointer()
                .hover(|row| row.bg(color("surface-100")))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_from_running(thread, window, cx);
                }))
        })
        .aria_label(label)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(ui_px(10.))
                .w(ui_px(AGENT_COL))
                .child(monogram(&row.agent, 24.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .font_weight(weight(FontWeight::MEDIUM))
                                .child(row.agent),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(scale::text(12.))
                                .text_color(color("text-tertiary"))
                                .child(place),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(row.title))
                .child(
                    div()
                        .id(SharedString::from(now_id))
                        .truncate()
                        .text_size(scale::text(12.))
                        .text_color(color("text-secondary"))
                        .when(row.now_mono, |el| {
                            el.font_family(code_family()).text_size(scale::mono(12.))
                        })
                        .aria_label(row.now.clone())
                        .child(row.now)
                        .test_support(),
                )
                .when(row.outside, |col| {
                    col.child(
                        outside_sandbox_line(SharedString::from(format!("{prefix}-sandbox-{id}")))
                            .test_support(),
                    )
                }),
        )
        .child(
            div().flex_none().w(ui_px(RUNTIME_COL)).child(
                match &row.runtime {
                    Some(runtime) => runtime_badge_for(runtime, row.chip.clone()),
                    None => chip(row.chip.clone()),
                }
                .id(SharedString::from(format!("{prefix}-chip-{id}")))
                .aria_label(row.chip)
                .test_support(),
            ),
        )
        .child(
            div()
                .id(SharedString::from(state_id))
                .flex()
                .flex_none()
                .items_center()
                .gap(ui_px(6.))
                .w(ui_px(STATUS_COL))
                .overflow_hidden()
                .text_size(scale::text(12.))
                .text_color(color(row.state_token))
                .when(row.state_mono, |el| {
                    el.font_family(code_family()).text_size(scale::mono(12.))
                })
                .aria_label(row.state.clone())
                .map(|el| match row.rolling_from {
                    Some(from) => el
                        .child(spinner(
                            SharedString::from(format!("running-spinner-{id}")),
                            12.,
                            row.state_token,
                        ))
                        .child(rolling_text(
                            SharedString::from(format!("running-elapsed-{id}")),
                            &from,
                            &row.state,
                        )),
                    None => el.child(div().min_w_0().truncate().child(row.state)),
                })
                .test_support(),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .gap(ui_px(6.))
                .w(ui_px(ACTIONS_COL))
                .children(actions),
        )
        .test_support()
}

fn render_terminal_row(
    session: &TerminalSession,
    project: String,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let id = session.id.clone();
    let title = if session.title.is_empty() {
        "Untitled session".to_string()
    } else {
        session.title.clone()
    };
    let place = format!("{project} · {}", cut_start(&session.cwd, 40));
    let open = id.clone();
    div()
        .id(SharedString::from(format!("running-terminal-{id}")))
        .flex()
        .items_center()
        .gap(ui_px(12.))
        .min_h(scale::row(ROW_MIN_HEIGHT))
        .px(ui_px(12.))
        .py(scale::row(8.))
        .border_b_1()
        .border_color(color("border-100"))
        .aria_label(format!("{project} · {title}"))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(ui_px(10.))
                .w(ui_px(AGENT_COL))
                .child(monogram("Claude", 24.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .font_weight(weight(FontWeight::MEDIUM))
                                .child(project),
                        )
                        .child(
                            div()
                                .truncate()
                                .font_family(code_family())
                                .text_size(scale::mono(12.))
                                .text_color(color("text-tertiary"))
                                .child(place),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(title))
                .child(
                    div()
                        .truncate()
                        .text_size(scale::text(12.))
                        .text_color(color("text-secondary"))
                        .child("Claude Code in your terminal"),
                ),
        )
        .child(
            div()
                .flex_none()
                .w(ui_px(RUNTIME_COL))
                .child(chip("terminal")),
        )
        .child(
            div()
                .id(SharedString::from(format!("running-terminal-state-{id}")))
                .flex_none()
                .w(ui_px(STATUS_COL))
                .text_size(scale::text(12.))
                .text_color(color("accent-blue"))
                .aria_label("live")
                .child("live")
                .test_support(),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(ui_px(ACTIONS_COL))
                .child(
                    Button::new(SharedString::from(format!("running-terminal-open-{id}")))
                        .ghost()
                        .small()
                        .label("Open")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_terminal(open.clone(), window, cx);
                        })),
                ),
        )
        .test_support()
}

fn render_actions(row: &Row, cx: &mut Context<Workspace>) -> Vec<AnyElement> {
    let thread = row.thread;
    let resume = |prefix: &str, run: RunId, cx: &mut Context<Workspace>| {
        row.resume.clone().map(|agent| {
            Button::new(SharedString::from(format!("{prefix}-resume-{run}")))
                .outline()
                .small()
                .label("Resume")
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.resume(thread, agent.clone(), window, cx);
                }))
                .into_any_element()
        })
    };
    let open = |id: String, label: &'static str, cx: &mut Context<Workspace>| {
        Button::new(SharedString::from(id))
            .ghost()
            .small()
            .label(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_from_running(thread, window, cx);
            }))
            .into_any_element()
    };
    let stop = |run: RunId, cx: &mut Context<Workspace>| {
        Button::new(SharedString::from(format!("running-stop-{run}")))
            .outline()
            .small()
            .text_color(color("danger"))
            .icon(IconName::Square)
            .label("Stop")
            .on_click(cx.listener(move |this, _, window, cx| this.stop_run(run, window, cx)))
            .into_any_element()
    };
    match row.kind {
        RowKind::Ask {
            id,
            handoff,
            paused,
            blocked,
            retryable,
        } => {
            let mut buttons = Vec::new();
            if !paused {
                let (yes, no) = if handoff {
                    ("Approve", "Decline")
                } else if blocked {
                    ("Allow and retry", "Dismiss")
                } else {
                    ("Allow once", "Deny")
                };
                if retryable {
                    buttons.push(
                        Button::new(SharedString::from(format!("running-allow-{id}")))
                            .outline()
                            .small()
                            .label(yes)
                            .disabled(row.deciding)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.decide(id, true, None, window, cx);
                            }))
                            .into_any_element(),
                    );
                }
                buttons.push(
                    Button::new(SharedString::from(format!("running-deny-{id}")))
                        .ghost()
                        .small()
                        .label(no)
                        .disabled(row.deciding)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.decide(id, false, None, window, cx);
                        }))
                        .into_any_element(),
                );
            }
            buttons.push(open(format!("running-ask-open-{id}"), "Open", cx));
            buttons
        }
        RowKind::Working(run) => vec![
            open(format!("running-watch-{run}"), "Watch", cx),
            stop(run, cx),
        ],
        RowKind::Queued(run) => vec![stop(run, cx)],
        RowKind::Finished(run) => resume("running", run, cx)
            .into_iter()
            .chain([open(format!("running-open-{run}"), "Open", cx)])
            .collect(),
        RowKind::History(run) => resume("history", run, cx).into_iter().collect(),
    }
}

fn render_usage(usage: Option<&[RuntimeUsage]>) -> impl IntoElement {
    let items: Vec<AnyElement> = usage
        .unwrap_or_default()
        .iter()
        .filter(|u| u.runs > 0)
        .map(|u| {
            let (name, key) = runtime_name(&u.runtime);
            let line = usage_line(u.runs, u.total_ms);
            div()
                .id(SharedString::from(format!("running-usage-{key}")))
                .flex()
                .flex_none()
                .items_center()
                .gap(ui_px(4.))
                .aria_label(name)
                .when_some(spend_line(&u.spend), |item, spent| {
                    item.aria_description(spent.clone())
                        .tooltip(move |window, cx| Tooltip::new(spent.clone()).build(window, cx))
                })
                .child(div().text_color(color("text-secondary")).child(name))
                .child(
                    div()
                        .id(SharedString::from(format!("running-usage-{key}-count")))
                        .font_family(code_family())
                        .text_size(scale::mono(11.))
                        .aria_label(line.clone())
                        .child(line)
                        .test_support(),
                )
                .test_support()
                .into_any_element()
        })
        .collect();
    let none = usage.is_some() && items.is_empty();
    div()
        .id("running-usage")
        .flex()
        .flex_wrap()
        .items_center()
        .gap(ui_px(8.))
        .mr(ui_px(8.))
        .text_size(scale::text(12.))
        .text_color(color("text-tertiary"))
        .aria_description(PLAN_NOTE)
        .tooltip(|window, cx| Tooltip::new(PLAN_NOTE).build(window, cx))
        .when(!items.is_empty(), |line| line.child("Today:"))
        .children(items)
        .when(none, |line| {
            line.child(
                div()
                    .id("running-usage-none")
                    .aria_label(NO_RUNS_TODAY)
                    .child(NO_RUNS_TODAY)
                    .test_support(),
            )
        })
        .test_support()
}

fn filter_item(id: String, label: SharedString, on: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .gap(ui_px(8.))
        .h(scale::row(28.))
        .px(ui_px(8.))
        .rounded(ui_px(4.))
        .cursor_pointer()
        .text_color(color("text-primary"))
        .hover(|row| row.bg(color("surface-300")))
        .aria_label(label.clone())
        .aria_selected(on)
        .child(
            div()
                .flex()
                .flex_none()
                .justify_center()
                .w(ui_px(12.))
                .when(on, |ck| {
                    ck.child(Icon::new(IconName::Check).size(ui_px(12.)))
                }),
        )
        .child(div().flex_1().min_w_0().truncate().child(label))
}

#[cfg(test)]
mod tests {
    use super::{
        local_midnight, max_runs_line, merge_history, paused_line, queued_line, spend_line,
        stop_all_look, summary_line, token_count, usage_line, usage_time, with_test_builds,
    };
    use crate::ui::common::clock;
    use crew_core::agent::Runtime;
    use crew_core::event::RunStatus;
    use crew_core::event::Spend;
    use crew_core::ids::{AgentId, RunId, ThreadId};
    use crew_core::store::StoredRun;

    #[test]
    fn the_paused_line_counts_the_queue() {
        assert_eq!(paused_line(0), "New runs are paused. Nothing queued.");
        assert_eq!(paused_line(1), "New runs are paused. 1 queued.");
        assert_eq!(paused_line(3), "New runs are paused. 3 queued.");
    }

    #[test]
    fn tokens_read_short() {
        assert_eq!(token_count(0), "0");
        assert_eq!(token_count(950), "950");
        assert_eq!(token_count(1000), "1.0k");
        assert_eq!(token_count(12_340), "12.3k");
        assert_eq!(token_count(999_949), "999.9k");
        assert_eq!(token_count(999_950), "1.0M");
        assert_eq!(token_count(1_250_000), "1.2M");
    }

    #[test]
    fn the_spend_line_shows_tokens_and_cost() {
        assert_eq!(spend_line(&Spend::default()), None);
        let spend = Spend {
            input_tokens: 20_000,
            output_tokens: 30_100,
            cache_read_tokens: 920_000,
            cache_write_tokens: 60_000,
            cost_micros: Some(420_000),
        };
        assert_eq!(
            spend_line(&spend).as_deref(),
            Some("1.0M in · 92% cached · 30.1k out · $0.42")
        );
        // Codex gives no cost; a tiny one still shows.
        let free = Spend {
            cost_micros: None,
            ..spend
        };
        assert_eq!(
            spend_line(&free).as_deref(),
            Some("1.0M in · 92% cached · 30.1k out")
        );
        let tiny = Spend {
            input_tokens: 0,
            output_tokens: 12,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_micros: Some(40),
        };
        assert_eq!(
            spend_line(&tiny).as_deref(),
            Some("0 in · 0% cached · 12 out · <$0.01")
        );
    }

    #[test]
    fn the_cap_reads_in_agents() {
        assert_eq!(max_runs_line(1), "Max 1 agent at once");
        assert_eq!(max_runs_line(4), "Max 4 agents at once");
    }

    #[test]
    fn todays_runs_read_as_count_and_time() {
        assert_eq!(usage_time(38_000), "38s");
        assert_eq!(usage_time(4 * 60_000 + 12_000), "4m");
        assert_eq!(usage_time((60 + 52) * 60_000 + 5_000), "1h 52m");
        assert_eq!(usage_line(1, 38_000), "1 run · 38s");
        assert_eq!(usage_line(14, (60 + 52) * 60_000), "14 runs · 1h 52m");
    }

    #[test]
    fn today_starts_at_local_midnight() {
        let now = super::now_ms();
        let midnight = local_midnight(now);
        assert!(midnight <= now);
        assert!(now - midnight < 25 * 60 * 60 * 1000);
        assert_eq!(clock(midnight), "00:00");
        assert_eq!(local_midnight(midnight), midnight);
    }

    #[test]
    fn a_history_page_adds_only_runs_not_listed() {
        let run = |ended_at| StoredRun {
            id: RunId::new(),
            thread: ThreadId::new(),
            agent: AgentId::new(),
            session_id: "s".into(),
            status: RunStatus::Done,
            started_at: 0,
            ended_at: Some(ended_at),
            runtime: Runtime::ClaudeCode,
            waiting_for: None,
            skill: None,
            model_override: None,
            message: None,
            job: None,
            found: None,
            summary: None,
            missed: 0,
            awake_ms: None,
            ord: 0,
            after: None,
            spend: Default::default(),
            compact: false,
            ask: None,
        };
        let (a, b, c) = (run(30), run(20), run(20));
        let mut known = vec![a.clone(), b.clone()];
        // The next page starts at 20, so it repeats b.
        assert_eq!(merge_history(&mut known, vec![b.clone(), c.clone()]), 1);
        let ids: Vec<_> = known.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![a.id, b.id, c.id]);
        assert_eq!(merge_history(&mut known, vec![c]), 0);
    }

    #[test]
    fn stop_all_is_red_only_while_it_can_stop_something() {
        assert_eq!(stop_all_look(true, false), (true, "danger"));
        assert_eq!(stop_all_look(false, false), (false, "text-tertiary"));
        assert_eq!(stop_all_look(true, true), (false, "text-tertiary"));
    }

    #[test]
    fn a_queued_run_says_what_it_waits_for() {
        assert_eq!(
            queued_line(Some("Forge"), false, (2, 0)),
            "Starts after Forge finishes in this thread"
        );
        assert_eq!(
            queued_line(None, false, (4, 0)),
            "Waiting: 4 agents are already working"
        );
        assert_eq!(
            queued_line(None, false, (1, 0)),
            "Waiting: 1 agent is already working"
        );
        assert_eq!(
            queued_line(None, false, (2, 1)),
            "Waiting: 2 agents are working or waiting on you"
        );
        assert_eq!(
            queued_line(None, false, (1, 1)),
            "Waiting: 1 agent is working or waiting on you"
        );
        assert_eq!(queued_line(None, true, (0, 0)), "Waiting: runs are paused");
    }

    #[test]
    fn the_summary_counts_agents_projects_and_asks() {
        assert_eq!(summary_line(0, 0, 0), "Nothing is running.");
        assert_eq!(
            with_test_builds(summary_line(0, 0, 0), 1),
            "1 test build running."
        );
        assert_eq!(
            with_test_builds(summary_line(1, 1, 0), 2),
            "1 agent working across 1 project. 2 test builds running."
        );
        assert_eq!(
            summary_line(3, 3, 2),
            "3 agents working across 3 projects. 2 are waiting on you."
        );
        assert_eq!(summary_line(1, 1, 0), "1 agent working across 1 project.");
        assert_eq!(
            summary_line(2, 1, 1),
            "2 agents working across 1 project. 1 is waiting on you."
        );
        assert_eq!(summary_line(0, 0, 1), "1 agent is waiting on you.");
        assert_eq!(summary_line(0, 0, 2), "2 agents are waiting on you.");
    }
}
