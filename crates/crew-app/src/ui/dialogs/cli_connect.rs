use crew_core::agent::Runtime;
use crew_proto::{ConnectScopes, CrewMcp, Request};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::*;

use super::super::workspace::Workspace;
use super::{DialogKind, command_box, heading, hint};
use crate::theme::scale::ui_px;

pub(crate) const FOOTNOTE: &str =
    "Merges, approvals and anything posted to GitHub still need you in Crew.";

const SCOPES: [(&str, &str); 3] = [
    ("read", "Read: projects, threads, changes and pull requests"),
    (
        "work",
        "Work: post, start and stop runs, commit and open pull requests",
    ),
    (
        "window",
        "Window control: see and click Crew's window. AI control must be on in General.",
    ),
];

pub(crate) struct CliConnect {
    pub runtime: Runtime,
    pub disconnect: bool,
    pub scopes: ConnectScopes,
    /// Empty until crewd says what it would run.
    pub command: Vec<String>,
    task: Option<Task<()>>,
}

impl CliConnect {
    pub fn confirm_label(&self, stale: bool) -> &'static str {
        match (self.disconnect, stale) {
            (true, _) => "Disconnect",
            (false, true) => "Reconnect",
            (false, false) => "Connect",
        }
    }

    pub fn ready(&self) -> bool {
        let s = self.scopes;
        !self.command.is_empty() && (self.disconnect || s.read || s.work || s.window)
    }

    pub fn request(&self) -> Request {
        if self.disconnect {
            Request::DisconnectCli {
                runtime: self.runtime.clone(),
            }
        } else {
            Request::ConnectCli {
                runtime: self.runtime.clone(),
                scopes: self.scopes,
            }
        }
    }
}

impl Workspace {
    /// `disconnect` opens it to remove Crew's entry instead.
    pub(in crate::ui) fn open_cli_connect(
        &mut self,
        runtime: Runtime,
        disconnect: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connect = CliConnect {
            runtime,
            disconnect,
            scopes: ConnectScopes::default(),
            command: Vec::new(),
            task: None,
        };
        self.show_dialog(DialogKind::CliConnect(Box::new(connect)), window, cx);
        self.ask_connect_command(cx);
    }

    fn ask_connect_command(&mut self, cx: &mut Context<Self>) {
        let Some(DialogKind::CliConnect(c)) = self.dialog.as_mut().map(|d| &mut d.kind) else {
            return;
        };
        c.command.clear();
        let answer = self.client.request(Request::ConnectCommand {
            runtime: c.runtime.clone(),
            scopes: (!c.disconnect).then_some(c.scopes),
        });
        c.task = Some(cx.spawn(async move |this, cx| {
            let answer = answer
                .await
                .and_then(|v| serde_json::from_value::<Vec<String>>(v).map_err(|e| e.to_string()));
            this.update(cx, |this, cx| {
                let Some(open) = &mut this.dialog else { return };
                match (&mut open.kind, answer) {
                    (DialogKind::CliConnect(c), Ok(command)) => c.command = command,
                    (DialogKind::CliConnect(_), Err(e)) => open.error = Some(e),
                    _ => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn set_connect_scope(&mut self, scope: &str, on: bool, cx: &mut Context<Self>) {
        let Some(DialogKind::CliConnect(c)) = self.dialog.as_mut().map(|d| &mut d.kind) else {
            return;
        };
        match scope {
            "read" => c.scopes.read = on,
            "work" => c.scopes.work = on,
            _ => c.scopes.window = on,
        }
        self.ask_connect_command(cx);
    }

    pub(super) fn connect_stale(&self, runtime: &Runtime) -> bool {
        self.runtimes
            .iter()
            .any(|r| r.runtime == *runtime && r.crew_mcp == CrewMcp::Stale)
    }

    pub(super) fn cli_connect_body(&self, c: &CliConnect, this: WeakEntity<Self>) -> AnyElement {
        let name = c.runtime.label();
        let (title, text) = if c.disconnect {
            (
                format!("Disconnect {name} from Crew"),
                format!("Crew removes its MCP server from {name}'s own config with this command."),
            )
        } else {
            (
                format!("Connect {name} to Crew"),
                format!(
                    "Crew adds its MCP server to {name}'s own config with this command. Disconnect removes it."
                ),
            )
        };
        let command = if c.command.is_empty() {
            "…".to_string()
        } else {
            c.command.join(" ")
        };
        let scopes = (!c.disconnect).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(ui_px(6.))
                .children(SCOPES.iter().map(|(key, label)| {
                    let on = match *key {
                        "read" => c.scopes.read,
                        "work" => c.scopes.work,
                        _ => c.scopes.window,
                    };
                    let this = this.clone();
                    let key = *key;
                    Checkbox::new(SharedString::from(format!("connect-scope-{key}")))
                        .small()
                        .label(*label)
                        .checked(on)
                        .on_click(move |checked: &bool, _, cx| {
                            let checked = *checked;
                            this.update(cx, |ws, cx| ws.set_connect_scope(key, checked, cx))
                                .ok();
                        })
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(ui_px(12.))
            .child(heading(
                "cli-connect-dialog",
                title.clone(),
                Some(
                    div()
                        .id("cli-dialog-text")
                        .aria_label(text.clone())
                        .child(text.clone())
                        .test_support()
                        .into_any_element(),
                ),
                format!("{title}. {text}"),
            ))
            .child(command_box(command))
            .children(scopes)
            .children((!c.disconnect).then(|| {
                hint()
                    .id("cli-connect-footnote")
                    .aria_label(FOOTNOTE)
                    .child(FOOTNOTE)
                    .test_support()
            }))
            .into_any_element()
    }
}
