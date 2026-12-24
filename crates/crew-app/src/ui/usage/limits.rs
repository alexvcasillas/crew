use crew_core::usage::{
    LimitProblem, LimitSource, LimitWindow, Pace, PaceInfo, ProviderLimits, Tool, pace,
};
use crew_proto::UsageLimitsView;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::counting::{ages, changes_roughly_at};
use super::CLOSE_TO_LIMIT;
use super::cards::used_now;
use super::motion::Motion;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

const BAR_HEIGHT: f32 = 6.;

fn local(ms: i64) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::{Local, TimeZone as _};
    Local.timestamp_millis_opt(ms).single()
}

/// "14:02" today, else "Mon 14:02".
fn clock(ms: i64, now: i64) -> String {
    let (Some(at), Some(today)) = (local(ms), local(now)) else {
        return String::new();
    };
    if at.date_naive() == today.date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%a %H:%M").to_string()
    }
}

/// "Session 5h", "Weekly", "Weekly · Fable"; Codex "5h".
pub(super) fn window_label(tool: Tool, w: &LimitWindow) -> String {
    if w.id != "session" {
        return w.label.clone();
    }
    let hours = format!("{}h", (w.duration_secs / 3600).max(1));
    match tool {
        Tool::Codex => hours,
        _ => format!("Session {hours}"),
    }
}

pub(super) fn pace_caption(info: &PaceInfo, _now_ms: i64) -> Option<String> {
    match info.pace {
        Pace::OnPace => Some("On pace".into()),
        Pace::Under => Some("Under pace".into()),
        Pace::Over => Some(
            match info
                .runs_out_at_ms
                .and_then(local)
                .map(|t| t.format("%a %H:%M").to_string())
            {
                Some(at) => format!("Ahead of pace, may run out {at}"),
                None => "Ahead of pace".into(),
            },
        ),
        Pace::Unknown => None,
    }
}

/// "Resets in 3h 12m", "Resets in 12m", "Resets Fri 09:00", "Resets now";
/// empty when the reset isn't known.
pub(super) fn reset_pill(resets_at_ms: Option<i64>, now_ms: i64) -> String {
    let Some(at) = resets_at_ms else {
        return String::new();
    };
    let left = at - now_ms;
    if left <= 0 {
        return "Resets now".into();
    }
    let minutes = (left / 60_000).max(1);
    changes_roughly_at(match left {
        _ if left < 2 * 60_000 => at,
        _ if left < 24 * 3_600_000 => at - minutes * 60_000,
        _ => at - 24 * 3_600_000,
    });
    if minutes < 60 {
        format!("Resets in {minutes}m")
    } else if left < 24 * 3_600_000 {
        format!("Resets in {}h {}m", minutes / 60, minutes % 60)
    } else {
        local(at).map_or_else(String::new, |t| t.format("Resets %a %H:%M").to_string())
    }
}

/// "just now", "1m ago", "2h ago", "3d ago".
fn ago(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    match minutes {
        0 => "just now".into(),
        m if m < 60 => format!("{m}m ago"),
        m if m < 24 * 60 => format!("{}h ago", m / 60),
        m => format!("{}d ago", m / (24 * 60)),
    }
}

/// Where the numbers come from, or why they aren't live.
/// What a provider whose CLI said its limit is used up shows, on Usage and on Runtimes.
pub(crate) fn used_up_line(tool: Tool) -> String {
    match tool {
        Tool::Grok => "Limit used · resets when xAI says".into(),
        _ => "Limit used".into(),
    }
}

pub(super) fn source_line(p: &ProviderLimits, now_ms: i64) -> String {
    if p.problem == Some(LimitProblem::UsedUp) {
        return used_up_line(p.tool);
    }
    if p.tool == Tool::Grok && p.windows.is_empty() {
        return "Not available from Grok yet".into();
    }
    let tool = p.tool.name();
    let from = match (p.source, p.at_ms) {
        (LimitSource::Live, Some(at)) => {
            ages(at, now_ms);
            Some(format!("updated {}", ago(now_ms - at)))
        }
        (LimitSource::Runs, Some(at)) => {
            Some(format!("from the last run at {}", clock(at, now_ms)))
        }
        _ => None,
    };
    let problem = p.problem.map(|problem| match problem {
        LimitProblem::SignInNeeded => format!("Open {tool} to sign in again"),
        LimitProblem::Unreachable => format!("Couldn't reach {tool}"),
        LimitProblem::RateLimited => format!("{tool} asked Crew to wait"),
        LimitProblem::UsedUp => used_up_line(p.tool),
    });
    match (problem, from) {
        (Some(problem), Some(from)) => format!("{problem} · {from}"),
        (Some(problem), None) => problem,
        (None, Some(from)) if p.source == LimitSource::Live => format!("Live from {tool} · {from}"),
        (None, Some(from)) => {
            let mut c = from.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
        (None, None) => "No limits yet. They show after a run.".into(),
    }
}

/// What a window's row says and draws at `now`.
pub(super) struct WindowLook {
    pub used: f32,
    pub pace: PaceInfo,
    pub caption: Option<String>,
    pub pill: String,
    pub warn: bool,
}

pub(super) fn look(w: &LimitWindow, now: i64) -> WindowLook {
    let used = used_now(w, now);
    let pace = pace(f64::from(used), w.resets_at_ms, w.duration_secs, now);
    WindowLook {
        used,
        caption: pace_caption(&pace, now),
        pace,
        pill: reset_pill(w.resets_at_ms, now),
        warn: used >= f32::from(CLOSE_TO_LIMIT),
    }
}

impl WindowLook {
    pub fn description(&self) -> String {
        let mut parts = vec![format!("{}%", self.used.round() as u32)];
        parts.extend(self.caption.clone());
        if !self.pill.is_empty() {
            parts.push(self.pill.clone());
        }
        parts.join(" · ")
    }
}

fn window_row(tool: Tool, w: &LimitWindow, live: bool, now: i64, m: &mut Motion) -> AnyElement {
    let l = look(w, now);
    let key = format!("usage-limit-{}-{}", tool.as_str(), w.id);
    let label = window_label(tool, w);
    let used = l.used / 100.;
    let tick = (l.pace.pace != Pace::Unknown).then_some(l.pace.elapsed as f32);
    let hatch = match (l.pace.pace, tick) {
        (Pace::Over, Some(t)) if used > t => Some((t, used)),
        _ => None,
    };
    let tone = if l.warn { "warning" } else { "accent-blue" };
    let caption_tone = match l.pace.pace {
        Pace::Over => "warning",
        Pace::Under | Pace::OnPace => "success",
        Pace::Unknown => "text-tertiary",
    };
    div()
        .id(SharedString::from(key.clone()))
        .flex()
        .flex_col()
        .flex_1()
        .min_w(ui_px(260.))
        .gap(ui_px(6.))
        .aria_label(label.clone())
        .aria_description(l.description())
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(ui_px(8.))
                .gap_y(ui_px(4.))
                .text_size(scale::text(12.))
                .child(
                    div()
                        .id(SharedString::from(format!("{key}-label")))
                        .font_weight(weight(FontWeight::MEDIUM))
                        .child(label)
                        .test_support(),
                )
                .when(l.warn, |r| {
                    r.child(div().text_color(color("warning")).child("⚠"))
                })
                .child(
                    div()
                        .id(SharedString::from(format!("{key}-used")))
                        .flex()
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .text_color(color(if l.warn { "warning" } else { "text-primary" }))
                        .child(m.roll(
                            &format!("{key}-percent"),
                            format!("{}% used", l.used.round() as u32),
                        ))
                        .test_support(),
                )
                .child(div().flex_1())
                .when(!l.pill.is_empty(), |r| {
                    r.child(
                        div()
                            .id(SharedString::from(format!("{key}-pill")))
                            .min_w_0()
                            .max_w_full()
                            .truncate()
                            .px(ui_px(8.))
                            .py(ui_px(1.))
                            .rounded(ui_px(10.))
                            .border_1()
                            .border_color(color(if l.warn { "warning" } else { "border-200" }))
                            .text_size(scale::text(11.))
                            .text_color(color(if l.warn { "warning" } else { "text-secondary" }))
                            .child(l.pill.clone())
                            .test_support(),
                    )
                }),
        )
        .child({
            let fill = m.grow(
                &format!("{key}-fill"),
                div()
                    .id(SharedString::from(format!("{key}-fill")))
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .rounded(ui_px(3.))
                    .bg(color(tone))
                    .test_support(),
                used,
            );
            let tick = tick.map(|at| {
                m.slide_tick(
                    &format!("{key}-tick"),
                    div()
                        .id(SharedString::from(format!("{key}-tick")))
                        .absolute()
                        .top(ui_px(-3.))
                        .w(ui_px(2.))
                        .h(ui_px(BAR_HEIGHT + 6.))
                        .rounded(ui_px(1.))
                        .bg(color("text-primary"))
                        .test_support(),
                    at,
                )
            });
            let track = div()
                .id(SharedString::from(format!("{key}-track")))
                .relative()
                .w_full()
                .h(ui_px(BAR_HEIGHT))
                .rounded(ui_px(3.))
                .bg(color("surface-300"))
                .child(fill)
                .when_some(hatch, |bar, (from, to)| {
                    bar.child(
                        div()
                            .id(SharedString::from(format!("{key}-hatch")))
                            .absolute()
                            .top_0()
                            .h_full()
                            .left(relative(from))
                            .w(relative(to - from))
                            .bg(pattern_slash(color("surface-100").opacity(0.55), 2., 4.))
                            .test_support(),
                    )
                })
                .children(tick)
                .test_support();
            m.pulse_once(
                &format!("{key}-pulse"),
                track,
                format!("{}", w.used_percent),
                live,
            )
        })
        .when_some(l.caption.clone(), |row, caption| {
            row.child(
                div()
                    .id(SharedString::from(format!("{key}-caption")))
                    .text_size(scale::text(12.))
                    .text_color(color(caption_tone))
                    .child(caption)
                    .test_support(),
            )
        })
        .test_support()
        .into_any_element()
}

fn provider_block(p: &ProviderLimits, now: i64, m: &mut Motion) -> Div {
    let tool = p.tool.as_str();
    let live = p.source == LimitSource::Live && p.problem.is_none();
    let source = source_line(p, now);
    let dot = match (p.source, p.problem) {
        (_, Some(_)) => "warning",
        (LimitSource::Live, None) => "success",
        _ => "text-tertiary",
    };
    let mut windows: Vec<&LimitWindow> = p.windows.iter().collect();
    windows.sort_by_key(|w| (w.id != "session", w.id != "weekly", w.id.clone()));
    let close = windows
        .iter()
        .any(|w| used_now(w, now) >= f32::from(CLOSE_TO_LIMIT));
    let runtime = super::runtime_of(p.tool);
    div()
        .flex()
        .flex_col()
        .gap(ui_px(10.))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(ui_px(8.))
                .gap_y(ui_px(4.))
                .text_size(scale::text(13.))
                .child(super::super::common::provider_icon(&runtime, 16.))
                .child(
                    div()
                        .id(SharedString::from(format!("usage-limit-name-{tool}")))
                        .font_weight(weight(FontWeight::MEDIUM))
                        .child(p.tool.name())
                        .test_support(),
                )
                .when_some(p.plan.clone(), |r, plan| {
                    r.child(
                        div()
                            .id(SharedString::from(format!("usage-limit-plan-{tool}")))
                            .aria_label(plan.clone())
                            .px(ui_px(6.))
                            .rounded(ui_px(4.))
                            .bg(color("surface-300"))
                            .text_size(scale::text(11.))
                            .text_color(color("text-secondary"))
                            .child(plan)
                            .test_support(),
                    )
                })
                .child(div().flex_1())
                .child(
                    div()
                        .id(SharedString::from(format!("usage-limit-source-{tool}")))
                        .flex()
                        .min_w_0()
                        .max_w_full()
                        .items_center()
                        .gap(ui_px(6.))
                        .text_size(scale::text(12.))
                        .text_color(color("text-secondary"))
                        .aria_label(source.clone())
                        .child(
                            div()
                                .flex_none()
                                .size(ui_px(6.))
                                .rounded_full()
                                .bg(color(dot)),
                        )
                        .child(div().min_w_0().truncate().child(source))
                        .test_support(),
                ),
        )
        .when(!windows.is_empty(), |b| {
            b.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x(ui_px(32.))
                    .gap_y(ui_px(14.))
                    .children(
                        windows
                            .into_iter()
                            .map(|w| window_row(p.tool, w, live, now, m)),
                    ),
            )
        })
        .when(close, |b| {
            let text = "Close to the limit: new runs may wait";
            b.child(
                div()
                    .id(SharedString::from(format!("usage-limit-{tool}-warning")))
                    .text_size(scale::text(12.))
                    .text_color(color("warning"))
                    .aria_label(text)
                    .child(text)
                    .test_support(),
            )
        })
}

/// Claude Code, Codex, Gemini, then Grok, which has nothing to show yet.
pub(super) fn providers(view: Option<&UsageLimitsView>) -> Vec<ProviderLimits> {
    [Tool::Claude, Tool::Codex, Tool::Gemini, Tool::Grok]
        .into_iter()
        .map(|tool| {
            view.and_then(|v| v.providers.iter().find(|p| p.tool == tool))
                .cloned()
                .unwrap_or_else(|| ProviderLimits::none(tool))
        })
        .collect()
}

pub(super) fn render_limits(
    view: Option<&UsageLimitsView>,
    now: i64,
    m: &mut Motion,
) -> AnyElement {
    let providers = providers(view);
    div()
        .id("usage-limits")
        .flex()
        .flex_col()
        .gap(ui_px(14.))
        .mb(scale::row(16.))
        .p(ui_px(16.))
        .rounded(ui_px(8.))
        .border_1()
        .border_color(color("border-100"))
        .bg(color("surface-100"))
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(ui_px(8.))
                .child(
                    div()
                        .text_size(scale::text(13.))
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .child("Plan limits"),
                )
                .child(
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .child("Tick marks an even pace of use"),
                ),
        )
        .children(providers.iter().enumerate().map(|(i, p)| {
            div()
                .when(i > 0, |d| {
                    d.pt(ui_px(14.))
                        .border_t_1()
                        .border_color(color("border-100"))
                })
                .child(provider_block(p, now, m))
        }))
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone as _};
    use crew_core::usage::{LimitProblem, LimitSource, Pace, PaceInfo, ProviderLimits, Tool};

    use super::{pace_caption, providers, reset_pill, source_line};

    const NOW: i64 = 1_797_000_000_000;
    const MIN: i64 = 60_000;

    fn info(pace: Pace, runs_out_at_ms: Option<i64>) -> PaceInfo {
        PaceInfo {
            pace,
            elapsed: 0.4,
            runs_out_at_ms,
        }
    }

    #[test]
    fn pace_caption_texts() {
        assert_eq!(
            pace_caption(&info(Pace::OnPace, None), NOW).as_deref(),
            Some("On pace")
        );
        assert_eq!(
            pace_caption(&info(Pace::Under, None), NOW).as_deref(),
            Some("Under pace")
        );
        let at = NOW + 26 * 60 * MIN;
        let when = Local.timestamp_millis_opt(at).unwrap().format("%a %H:%M");
        assert_eq!(
            pace_caption(&info(Pace::Over, Some(at)), NOW),
            Some(format!("Ahead of pace, may run out {when}"))
        );
        assert_eq!(
            pace_caption(&info(Pace::Over, None), NOW).as_deref(),
            Some("Ahead of pace")
        );
        assert_eq!(pace_caption(&info(Pace::Unknown, None), NOW), None);
    }

    #[test]
    fn reset_pills() {
        assert_eq!(reset_pill(Some(NOW + 192 * MIN), NOW), "Resets in 3h 12m");
        assert_eq!(reset_pill(Some(NOW + 12 * MIN), NOW), "Resets in 12m");
        assert_eq!(reset_pill(Some(NOW + 20_000), NOW), "Resets in 1m");
        let later = reset_pill(Some(NOW + 30 * 60 * MIN), NOW);
        let want = Local
            .timestamp_millis_opt(NOW + 30 * 60 * MIN)
            .unwrap()
            .format("Resets %a %H:%M")
            .to_string();
        assert_eq!(later, want);
        assert_eq!(reset_pill(Some(NOW - MIN), NOW), "Resets now");
        assert_eq!(reset_pill(Some(NOW), NOW), "Resets now");
        assert_eq!(reset_pill(None, NOW), "");
    }

    #[test]
    fn source_lines() {
        let p = |source, at: Option<i64>, problem| ProviderLimits {
            tool: Tool::Claude,
            source,
            at_ms: at,
            problem,
            ..ProviderLimits::default()
        };
        let run_at = NOW - 90 * MIN;
        let hhmm = Local
            .timestamp_millis_opt(run_at)
            .unwrap()
            .format("%H:%M")
            .to_string();
        let today = Local.timestamp_millis_opt(NOW).unwrap().date_naive()
            == Local.timestamp_millis_opt(run_at).unwrap().date_naive();
        let at_text = if today {
            hhmm
        } else {
            Local
                .timestamp_millis_opt(run_at)
                .unwrap()
                .format("%a %H:%M")
                .to_string()
        };
        assert_eq!(
            source_line(&p(LimitSource::Live, Some(NOW - 10_000), None), NOW),
            "Live from Claude Code · updated just now"
        );
        assert_eq!(
            source_line(&p(LimitSource::Live, Some(NOW - 61_000), None), NOW),
            "Live from Claude Code · updated 1m ago"
        );
        assert_eq!(
            source_line(&p(LimitSource::Live, Some(NOW - 125 * MIN), None), NOW),
            "Live from Claude Code · updated 2h ago"
        );
        assert_eq!(
            source_line(
                &p(
                    LimitSource::Runs,
                    Some(run_at),
                    Some(LimitProblem::SignInNeeded)
                ),
                NOW
            ),
            format!("Open Claude Code to sign in again · from the last run at {at_text}")
        );
        assert_eq!(
            source_line(
                &p(LimitSource::None, None, Some(LimitProblem::SignInNeeded)),
                NOW
            ),
            "Open Claude Code to sign in again"
        );
        assert_eq!(
            source_line(
                &p(
                    LimitSource::Runs,
                    Some(run_at),
                    Some(LimitProblem::Unreachable)
                ),
                NOW
            ),
            format!("Couldn't reach Claude Code · from the last run at {at_text}")
        );
        assert_eq!(
            source_line(
                &p(LimitSource::None, None, Some(LimitProblem::RateLimited)),
                NOW
            ),
            "Claude Code asked Crew to wait"
        );
        assert_eq!(
            source_line(&p(LimitSource::Runs, Some(run_at), None), NOW),
            format!("From the last run at {at_text}")
        );
        assert_eq!(
            source_line(&p(LimitSource::None, None, None), NOW),
            "No limits yet. They show after a run."
        );
    }

    #[test]
    fn grok_limits_say_not_available() {
        let grok = ProviderLimits::none(Tool::Grok);
        assert_eq!(source_line(&grok, NOW), "Not available from Grok yet");
        let shown: Vec<Tool> = providers(None).iter().map(|p| p.tool).collect();
        assert_eq!(shown, [Tool::Claude, Tool::Codex, Tool::Gemini, Tool::Grok]);
        let gemini = ProviderLimits::none(Tool::Gemini);
        assert_eq!(
            source_line(&gemini, NOW),
            "No limits yet. They show after a run."
        );
        let used = ProviderLimits {
            problem: Some(LimitProblem::UsedUp),
            source: LimitSource::Runs,
            at_ms: Some(NOW),
            ..ProviderLimits::none(Tool::Grok)
        };
        assert_eq!(source_line(&used, NOW), "Limit used · resets when xAI says");
    }
}
