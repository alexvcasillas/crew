use crew_core::agent::Runtime;
use crew_proto::{Request, UpgradeAnswer};
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::workspace::Workspace;
use super::{DialogKind, command_box, heading, hint};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px};

/// What the dialog keeps of the updater's output.
pub(crate) const MAX_LINES: usize = 200;

pub(crate) struct CliUpgrade {
    pub runtime: Runtime,
    pub phase: Phase,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Phase {
    Ready,
    /// The agents whose runs it waits for.
    Waiting(Vec<String>),
    Running,
    Done {
        ok: bool,
        version: Option<String>,
    },
}

impl CliUpgrade {
    pub fn push(&mut self, line: String) {
        if !matches!(self.phase, Phase::Done { .. }) {
            self.phase = Phase::Running;
        }
        self.lines.push(line);
        if self.lines.len() > MAX_LINES {
            let extra = self.lines.len() - MAX_LINES;
            self.lines.drain(..extra);
        }
    }

    pub fn confirm_label(&self) -> &'static str {
        match self.phase {
            Phase::Ready => "Upgrade",
            Phase::Waiting(_) | Phase::Running => "Close",
            Phase::Done { .. } => "Done",
        }
    }
}

/// "Waiting: Forge is working with Codex. The upgrade starts when its run ends."
pub(crate) fn waiting_words(agents: &[String], cli: &str) -> String {
    let (who, verb, runs) = match agents {
        [one] => (one.clone(), "is", "its run ends"),
        [rest @ .., last] => (
            format!("{} and {last}", rest.join(", ")),
            "are",
            "their runs end",
        ),
        [] => ("An agent".into(), "is", "its run ends"),
    };
    format!("Waiting: {who} {verb} working with {cli}. The upgrade starts when {runs}.")
}

impl Workspace {
    pub(in crate::ui) fn open_cli_upgrade(
        &mut self,
        runtime: Runtime,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let upgrade = CliUpgrade {
            runtime,
            phase: Phase::Ready,
            lines: Vec::new(),
        };
        self.show_dialog(DialogKind::CliUpgrade(Box::new(upgrade)), window, cx);
    }

    pub(super) fn cli_upgrade_body(&self, u: &CliUpgrade) -> AnyElement {
        let name = u.runtime.label();
        let info = self.runtimes.iter().find(|r| r.runtime == u.runtime);
        let cli = info.map_or("the CLI", |i| i.cli.as_str());
        let text = format!(
            "Crew runs {cli}'s own updater and shows what it prints. Nothing else changes on your Mac."
        );
        let versions = info.and_then(|i| {
            let from = i.version.clone()?;
            match &i.update {
                Some(crew_proto::UpdateState::Available { to: Some(to) }) => {
                    Some(format!("{from} → {to}"))
                }
                _ => None,
            }
        });
        let command = info
            .map(|i| i.upgrade_command.join(" "))
            .unwrap_or_default();
        let done = match &u.phase {
            Phase::Done { ok: true, version } => Some(match version {
                Some(v) => format!("{name} is now {v}."),
                None => format!("{name} upgraded."),
            }),
            Phase::Done { ok: false, .. } => {
                Some("The upgrade didn't finish. What it printed is above.".into())
            }
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(ui_px(12.))
            .child(heading(
                "cli-upgrade-dialog",
                format!("Upgrade {name}"),
                Some(
                    div()
                        .id("cli-dialog-text")
                        .aria_label(text.clone())
                        .child(text.clone())
                        .test_support()
                        .into_any_element(),
                ),
                format!("Upgrade {name}. {text}"),
            ))
            .children(versions.map(|v| hint().child(v)))
            .child(command_box(command))
            .when_some(
                match &u.phase {
                    Phase::Waiting(agents) => Some(waiting_words(agents, name)),
                    _ => None,
                },
                |col, words| {
                    col.child(
                        div()
                            .id("cli-upgrade-waiting")
                            .px(ui_px(12.))
                            .py(ui_px(8.))
                            .rounded(ui_px(6.))
                            .border_1()
                            .border_color(color("warning-border"))
                            .bg(color("warning-subtle"))
                            .text_size(scale::text(12.))
                            .aria_label(words.clone())
                            .child(words)
                            .test_support(),
                    )
                },
            )
            .when(!u.lines.is_empty(), |col| {
                col.child(
                    div()
                        .id("cli-upgrade-output")
                        .max_h(ui_px(180.))
                        .overflow_y_scroll()
                        .p(ui_px(10.))
                        .rounded(ui_px(6.))
                        .bg(color("surface-200"))
                        .font_family(code_family())
                        .text_size(scale::mono(12.))
                        .text_color(color("text-secondary"))
                        .children(u.lines.iter().map(|l| div().child(l.clone())))
                        .test_support(),
                )
            })
            .children(done.map(|d| {
                div()
                    .id("cli-upgrade-done")
                    .text_size(scale::text(12.))
                    .aria_label(d.clone())
                    .child(d)
                    .test_support()
            }))
            .into_any_element()
    }

    pub(super) fn confirm_cli_upgrade(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &mut self.dialog else { return };
        let DialogKind::CliUpgrade(u) = &mut open.kind else {
            return;
        };
        if u.phase != Phase::Ready {
            self.dialog = None;
            window.close_dialog(cx);
            return;
        }
        let runtime = u.runtime.clone();
        open.busy = true;
        open.error = None;
        let answer = self.client.request(Request::UpgradeCli {
            runtime: runtime.clone(),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await.and_then(|v| {
                serde_json::from_value::<UpgradeAnswer>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                let Some(open) = &mut this.dialog else { return };
                open.busy = false;
                let DialogKind::CliUpgrade(u) = &mut open.kind else {
                    return;
                };
                match answer {
                    Ok(UpgradeAnswer::UpgradeQueued { waiting_on }) => {
                        u.phase = Phase::Waiting(waiting_on)
                    }
                    Ok(_) if u.phase == Phase::Ready => u.phase = Phase::Running,
                    Ok(_) => {}
                    Err(e) => open.error = Some(e),
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(open) = &mut self.dialog {
            open.task = Some(task);
        }
        cx.notify();
    }

    /// From crewd's notifications, for the open dialog.
    pub(in crate::ui) fn upgrade_said(&mut self, msg: &crew_proto::ServerMsg) {
        let Some(DialogKind::CliUpgrade(u)) = self.dialog.as_mut().map(|d| &mut d.kind) else {
            return;
        };
        match msg {
            crew_proto::ServerMsg::UpgradeOutput { runtime, line } if *runtime == u.runtime => {
                u.push(line.clone())
            }
            crew_proto::ServerMsg::UpgradeDone {
                runtime,
                ok,
                version,
            } if *runtime == u.runtime => {
                u.phase = Phase::Done {
                    ok: *ok,
                    version: version.clone(),
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CliUpgrade, MAX_LINES, Phase, waiting_words};
    use crew_core::agent::Runtime;

    #[test]
    fn the_banner_names_who_it_waits_for() {
        assert_eq!(
            waiting_words(&["Forge".into()], "Gemini"),
            "Waiting: Forge is working with Gemini. The upgrade starts when its run ends."
        );
        assert_eq!(
            waiting_words(&["Forge".into(), "Astra".into()], "Codex"),
            "Waiting: Forge and Astra are working with Codex. The upgrade starts when their runs end."
        );
    }

    #[test]
    fn output_keeps_the_last_lines() {
        let mut u = CliUpgrade {
            runtime: Runtime::Grok,
            phase: Phase::Ready,
            lines: Vec::new(),
        };
        for i in 0..250 {
            u.push(i.to_string());
        }
        assert_eq!(u.lines.len(), MAX_LINES);
        assert_eq!(u.lines[0], "50");
        assert_eq!(u.phase, Phase::Running);
    }
}
