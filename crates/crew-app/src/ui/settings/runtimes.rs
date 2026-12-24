use std::time::Duration;

use crew_core::agent::Runtime;
use crew_core::usage::{LimitProblem, Tool};
use crew_proto::{CrewMcp, Request, RuntimeInfo, UpdateState, UsageLimitsView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{help, page_scroll, page_title};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::common::{now_ms, provider_icon, rolling_text};
use crate::ui::runs_with::runtime_word;
use crate::ui::workspace::Workspace;
use crate::ui::workspace::merge_runtimes;

pub fn runtime_name(runtime: &Runtime) -> &'static str {
    runtime.label()
}

pub fn runtime_state(info: &RuntimeInfo) -> (&'static str, &'static str) {
    match (info.installed, info.signed_in) {
        (false, _) => ("Not installed", "text-tertiary"),
        (true, Some(true)) => ("Signed in", "success"),
        (true, Some(false)) => ("Signed out", "warning"),
        (true, None) => ("Installed", "text-secondary"),
    }
}

impl Workspace {
    pub(super) fn refresh_runtimes(&mut self, cx: &mut Context<Self>) {
        if self.runtimes_checking {
            return;
        }
        self.runtimes_checking = true;
        let answer = self.client.request(Request::RuntimeConnections);
        self.runtimes_refresh = Some(cx.spawn(async move |this, cx| {
            let runtimes = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<RuntimeInfo>>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                this.runtimes_checking = false;
                match runtimes {
                    Ok(runtimes) => this.runtimes = runtimes,
                    Err(e) => eprintln!("crew: couldn't ask which agent CLIs are ready: {e}"),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Asks again what's installed, then checks for updates.
    pub(in crate::ui) fn check_now(&mut self, cx: &mut Context<Self>) {
        self.refresh_runtimes(cx);
        if self.updates_checking {
            return;
        }
        self.updates_checking = true;
        let answer = self.client.request(Request::CheckUpdates);
        self.updates_task = Some(cx.spawn(async move |this, cx| {
            let runtimes = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<RuntimeInfo>>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                this.updates_checking = false;
                match runtimes {
                    Ok(runtimes) => this.runtimes = merge_runtimes(&this.runtimes, runtimes),
                    Err(e) => eprintln!("crew: couldn't check the CLIs for updates: {e}"),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn render_runtimes_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let cards: Vec<AnyElement> = self
            .runtimes
            .iter()
            .map(|info| {
                let id = format!("field-runtimes-{}", runtime_word(&info.runtime));
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .children(jump.mark(&id))
                    .id(SharedString::from(id))
                    .child(self.render_cli_card(info, cx))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let empty = cards.is_empty();
        let two = self.window_width >= px(TWO_COLUMNS);
        let mut cards = cards.into_iter();
        let mut rows = Vec::new();
        while let Some(first) = cards.next() {
            let second = if two { cards.next() } else { None };
            rows.push(
                div()
                    .flex()
                    .gap(ui_px(GAP))
                    .child(first)
                    .map(|row| match second {
                        Some(second) => row.child(second),
                        None if two => row.child(div().flex_1()),
                        None => row,
                    }),
            );
        }
        let checked = self.runtimes.iter().filter_map(|r| r.checked_at).max();
        let checked = checked_words(checked, now_ms());
        page_scroll("settings-runtimes", &jump)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(12.))
                    .child(div().flex_1().child(page_title("Runtimes")))
                    .child(
                        div()
                            .id("runtimes-checked")
                            .text_size(scale::text(12.))
                            .text_color(color("text-tertiary"))
                            .aria_label(checked.clone())
                            .child(checked)
                            .test_support(),
                    )
                    .child(
                        Button::new("runtimes-refresh")
                            .outline()
                            .small()
                            .icon(IconName::Redo)
                            .label(if self.runtimes_checking || self.updates_checking {
                                "Checking…"
                            } else {
                                "Check now"
                            })
                            .disabled(self.runtimes_checking || self.updates_checking)
                            .on_click(cx.listener(|this, _, _, cx| this.check_now(cx))),
                    ),
            )
            .child(
                div()
                    .id("runtimes-subtitle")
                    .aria_label(SUBTITLE)
                    .child(help(SUBTITLE))
                    .test_support(),
            )
            .child(
                div()
                    .id("runtimes-list")
                    .flex()
                    .flex_col()
                    .gap(ui_px(GAP))
                    .mt(ui_px(12.))
                    .children(rows)
                    .when(empty, |col| {
                        col.child(help("Checking which CLIs are installed…"))
                    })
                    .test_support(),
            )
            .child(super::what_works::render_what_works(
                super::what_works::Matrix::bundled(),
            ))
            .into_any_element()
    }

    fn render_cli_card(&self, info: &RuntimeInfo, cx: &mut Context<Self>) -> AnyElement {
        let key = runtime_word(&info.runtime);
        let name = runtime_name(&info.runtime);
        let (word, token) = runtime_state(info);
        let runtime = info.runtime.clone();
        let header = div()
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .min_w_0()
            .child(provider_icon(&info.runtime, 20.))
            .child(
                div()
                    .font_weight(weight(FontWeight::SEMIBOLD))
                    .flex_none()
                    .child(name),
            )
            .child(
                div()
                    .flex_none()
                    .px(ui_px(6.))
                    .rounded(ui_px(4.))
                    .bg(color("surface-200"))
                    .text_size(scale::mono(11.))
                    .font_family(code_family())
                    .text_color(color("text-secondary"))
                    .child(info.cli.clone()),
            )
            .child(div().flex_1())
            .children(info.version.as_ref().map(|v| {
                let id = SharedString::from(format!("runtime-{key}-version"));
                let prev = self.rolled.borrow_mut().from(&id, v, now_ms());
                rolling_text(id, &prev, v)
                    .flex_none()
                    .text_size(scale::mono(12.))
                    .font_family(code_family())
                    .text_color(color("text-secondary"))
                    .aria_label(v.clone())
                    .test_support()
            }));
        // On its own line, so a long one wraps inside the card.
        let pill = pill(info).map(|(text, token)| {
            let shown = div()
                .id(SharedString::from(format!("runtime-{key}-pill")))
                .max_w_full()
                .px(ui_px(8.))
                .py(ui_px(1.))
                .rounded(ui_px(10.))
                .border_1()
                .border_color(color(pill_tint(token).0))
                .bg(color(pill_tint(token).1))
                .text_size(scale::text(11.))
                .text_color(color(token))
                .aria_label(text.clone())
                .child(text.clone())
                .test_support();
            if cx.reduce_motion() {
                shown.into_any_element()
            } else {
                shown
                    .with_animation(
                        SharedString::from(format!("runtime-{key}-pill-{text}")),
                        Animation::new(Duration::from_millis(180)),
                        |pill, t| pill.opacity(t),
                    )
                    .into_any_element()
            }
        });
        let mut card = div()
            .id(SharedString::from(format!("runtime-card-{key}")))
            .flex()
            .flex_col()
            .h_full()
            .gap(ui_px(10.))
            .p(ui_px(16.))
            .min_w_0()
            .rounded(ui_px(8.))
            .border_1()
            .border_color(color("border-100"))
            .bg(color("surface-100"))
            .aria_label(format!("{name} {word}"))
            .child(header)
            .children(pill.map(|pill| div().flex().min_w_0().child(pill)));
        if !info.installed {
            let url = info.install_url.clone();
            let status = row(
                key,
                "signin",
                "Status",
                word.into(),
                token,
                format!("{name} status: {word}"),
            );
            card = card.child(status).child(
                div().flex().child(
                    Button::new(SharedString::from(format!("runtime-{key}-install")))
                        .outline()
                        .small()
                        .label(format!("Install {name}"))
                        .disabled(url.is_empty())
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                ),
            );
            return card.test_support().into_any_element();
        }
        let signed = match info.signed_in {
            Some(true) => ("Signed in", "success"),
            Some(false) => ("Signed out", "warning"),
            None => ("Couldn't tell", "text-tertiary"),
        };
        let (mcp, mcp_token) = mcp_words(info.crew_mcp);
        let models = if info.models.is_empty() {
            "None listed".to_string()
        } else {
            info.models
                .iter()
                .map(|m| m.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let connected = matches!(info.crew_mcp, CrewMcp::Connected);
        let stale = matches!(info.crew_mcp, CrewMcp::Stale);
        let available = matches!(info.update, Some(UpdateState::Available { .. }));
        let connect_label = if connected {
            "Disconnect"
        } else if stale {
            "Reconnect"
        } else {
            "Connect to Crew"
        };
        let for_connect = runtime.clone();
        card = card
            .child(row(
                key,
                "signin",
                "Sign-in",
                signed.0.into(),
                signed.1,
                format!("{name} sign-in: {}", signed.0),
            ))
            .child(row(
                key,
                "mcp",
                "Crew MCP",
                mcp.into(),
                mcp_token,
                format!("{name} Crew MCP: {mcp}"),
            ))
            .child(row(
                key,
                "models",
                "Models",
                models.clone(),
                "text-secondary",
                format!("{name} models: {models}"),
            ))
            .when_some(
                limit_line(self.state().usage_limits(), &info.runtime),
                |card, used| {
                    card.child(row(
                        key,
                        "limit",
                        "Plan limit",
                        used.clone(),
                        "warning",
                        format!("{name} plan limit: {used}"),
                    ))
                },
            )
            .child(
                div()
                    .flex()
                    .gap(ui_px(8.))
                    .pt(ui_px(4.))
                    .child(
                        Button::new(SharedString::from(format!("runtime-{key}-connect")))
                            .outline()
                            .small()
                            .label(connect_label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_cli_connect(for_connect.clone(), connected, window, cx);
                            })),
                    )
                    .when(available, |actions| {
                        actions.child(
                            Button::new(SharedString::from(format!("runtime-{key}-upgrade")))
                                .primary()
                                .small()
                                .label("Upgrade")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_cli_upgrade(runtime.clone(), window, cx);
                                })),
                        )
                    }),
            );
        card.test_support().into_any_element()
    }
}

const SUBTITLE: &str =
    "The coding CLIs on this Mac. Crew runs them for your agents and never reads their sign-in.";
/// Narrower windows get one column of cards.
const TWO_COLUMNS: f32 = 960.;
const GAP: f32 = 12.;

fn row(
    key: &str,
    part: &str,
    label: &'static str,
    value: String,
    token: &str,
    aria: String,
) -> AnyElement {
    div()
        .id(SharedString::from(format!("runtime-{key}-{part}-row")))
        .aria_label(aria)
        .flex()
        .items_start()
        .gap(ui_px(12.))
        .text_size(scale::text(12.))
        .child(
            div()
                .flex_none()
                .w(ui_px(72.))
                .text_color(color("text-tertiary"))
                .child(label),
        )
        .child(
            div()
                .id(SharedString::from(format!("runtime-{key}-{part}")))
                .flex_1()
                .min_w_0()
                .text_color(color(token))
                .aria_label(value.clone())
                .child(value)
                .test_support(),
        )
        .test_support()
        .into_any_element()
}

/// The update pill, if there is anything to say.
fn pill(info: &RuntimeInfo) -> Option<(String, &'static str)> {
    if !info.installed {
        return None;
    }
    if !info.checks_updates {
        let name = runtime_name(&info.runtime);
        return Some((
            format!("Can't check: open {name} to update"),
            "text-tertiary",
        ));
    }
    Some(match info.update.as_ref()? {
        UpdateState::Available { to: Some(to) } => (format!("Update available {to}"), "warning"),
        UpdateState::Available { to: None } => ("Update available".into(), "warning"),
        UpdateState::UpToDate => ("Up to date".into(), "success"),
        UpdateState::CouldntCheck => ("Couldn't check for updates".into(), "text-tertiary"),
    })
}

/// Border and fill of a pill in `token`.
fn pill_tint(token: &str) -> (&'static str, &'static str) {
    match token {
        "success" => ("success-border", "success-subtle"),
        "warning" => ("warning-border", "warning-subtle"),
        _ => ("border-100", "surface-200"),
    }
}

fn mcp_words(state: CrewMcp) -> (&'static str, &'static str) {
    match state {
        CrewMcp::Connected => ("Connected", "success"),
        CrewMcp::NotConnected => ("Not connected", "text-secondary"),
        CrewMcp::Stale => ("Connected to an old Crew. Reconnect.", "warning"),
        CrewMcp::Unknown => ("Couldn't tell", "text-tertiary"),
    }
}

/// "Checked for updates 5 min ago".
pub(crate) fn checked_words(at: Option<i64>, now: i64) -> String {
    let Some(at) = at else {
        return "Not checked for updates yet".into();
    };
    crate::ui::counting::ages(at, now);
    let min = (now - at).max(0) / 60_000;
    match min {
        0 => "Checked for updates just now".into(),
        1..=59 => format!("Checked for updates {min} min ago"),
        _ => format!("Checked for updates {} h ago", min / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::{runtime_name, runtime_state};
    use crew_core::agent::Runtime;
    use crew_proto::RuntimeInfo;

    #[test]
    fn the_last_check_reads_in_minutes() {
        use super::checked_words;
        assert_eq!(checked_words(None, 0), "Not checked for updates yet");
        assert_eq!(
            checked_words(Some(0), 30_000),
            "Checked for updates just now"
        );
        assert_eq!(
            checked_words(Some(0), 5 * 60_000),
            "Checked for updates 5 min ago"
        );
        assert_eq!(
            checked_words(Some(0), 125 * 60_000),
            "Checked for updates 2 h ago"
        );
    }

    #[test]
    fn runtimes_read_as_their_state() {
        let mut info = RuntimeInfo {
            runtime: Runtime::ClaudeCode,
            installed: true,
            version: Some("2.1.0".into()),
            signed_in: Some(true),
            path: Some("/usr/local/bin/claude".into()),
            models: vec![],
            update: None,
            checked_at: None,
            crew_mcp: Default::default(),
            install_url: String::new(),
            checks_updates: false,
            cli: String::new(),
            upgrade_command: Vec::new(),
        };
        assert_eq!(runtime_state(&info), ("Signed in", "success"));
        info.signed_in = None;
        assert_eq!(runtime_state(&info).0, "Installed");
        info.installed = false;
        assert_eq!(runtime_state(&info).0, "Not installed");
        assert_eq!(runtime_name(&Runtime::Codex), "Codex");
        let codex = RuntimeInfo {
            runtime: Runtime::Codex,
            installed: true,
            ..info
        };
        assert_eq!(
            runtime_state(&codex).0,
            "Installed",
            "no longer coming soon"
        );
    }
}

/// "Limit used · …" for a CLI that said its plan's limit is used up, from Crew's last runs.
pub(super) fn limit_line(view: Option<&UsageLimitsView>, runtime: &Runtime) -> Option<String> {
    let tool = match runtime {
        Runtime::ClaudeCode => Tool::Claude,
        Runtime::Codex => Tool::Codex,
        Runtime::Grok => Tool::Grok,
        Runtime::Gemini => Tool::Gemini,
    };
    view?
        .providers
        .iter()
        .find(|p| p.tool == tool && p.problem == Some(LimitProblem::UsedUp))
        .map(|p| crate::ui::usage::used_up_line(p.tool))
}

#[cfg(test)]
mod limit_tests {
    use crew_core::agent::Runtime;
    use crew_core::usage::{LimitProblem, ProviderLimits, Tool};
    use crew_proto::UsageLimitsView;

    use super::limit_line;

    #[test]
    fn grok_card_says_its_limit_is_used() {
        let used = UsageLimitsView {
            live: false,
            providers: vec![ProviderLimits {
                problem: Some(LimitProblem::UsedUp),
                ..ProviderLimits::none(Tool::Grok)
            }],
        };
        assert_eq!(
            limit_line(Some(&used), &Runtime::Grok).as_deref(),
            Some("Limit used · resets when xAI says")
        );
        assert_eq!(limit_line(Some(&used), &Runtime::Codex), None);
        let fine = UsageLimitsView {
            live: false,
            providers: vec![ProviderLimits::none(Tool::Grok)],
        };
        assert_eq!(limit_line(Some(&fine), &Runtime::Grok), None);
        assert_eq!(limit_line(None, &Runtime::Grok), None);
    }
}
