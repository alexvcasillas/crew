use std::path::PathBuf;
use std::time::Duration;

use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::ids::{AgentId, ChannelId, ProjectId};
use crew_library::{AgentFile, SuggestedPermission};
use crew_proto::{Request, RuntimeInfo};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::common::{monogram, runtime_badge_for, spinner};
use super::settings::Page;
use super::settings::agents::{
    INSTALL_CLAUDE, auto_allowed, blank_spec, default_codex_model, models_of,
};
use super::settings::projects::FIRST_CHANNEL;
use super::settings::runtimes::runtime_name;
use super::workspace::{Place, Workspace};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

pub fn permission_of(s: SuggestedPermission) -> PermissionMode {
    match s {
        SuggestedPermission::ReadOnly => PermissionMode::ReadOnly,
        SuggestedPermission::EditFiles => PermissionMode::EditFiles,
        SuggestedPermission::Auto => PermissionMode::Auto,
    }
}

/// Forge, Sentinel and Scout from the bundled library files, on Claude Code unless it isn't
/// installed and Codex is.
pub fn starter_specs(runtimes: &[RuntimeInfo]) -> [AgentSpec; 3] {
    let codex = only_codex(runtimes).is_some();
    let codex_model = default_codex_model(models_of(runtimes, &Runtime::Codex));
    starters().map(|file| {
        let (runtime, model) = if codex {
            (Runtime::Codex, codex_model.clone())
        } else {
            (
                Runtime::ClaudeCode,
                file.model.clone().unwrap_or_else(|| "sonnet".into()),
            )
        };
        let wanted = file
            .permission
            .map_or(PermissionMode::EditFiles, permission_of);
        let permission_mode = if wanted == PermissionMode::Auto && !auto_allowed(&runtime, &model) {
            PermissionMode::EditFiles
        } else {
            wanted
        };
        AgentSpec {
            name: file.name,
            role: file.role,
            runtime,
            model,
            instructions: file.instructions,
            permission_mode,
            ..blank_spec()
        }
    })
}

fn starters() -> [AgentFile; 3] {
    crew_library::starters()
        .try_into()
        .unwrap_or_else(|_| unreachable!("three bundled starters"))
}

pub const CODEX_LOGIN_FIRST: &str = "Run `codex login` in a terminal, then come back.";

/// `None` unless Claude Code is known missing and Codex installed; then whether Codex can run
/// the starters (it isn't known to be signed out).
fn only_codex(runtimes: &[RuntimeInfo]) -> Option<bool> {
    let find = |runtime: Runtime| runtimes.iter().find(|r| r.runtime == runtime);
    match (find(Runtime::ClaudeCode), find(Runtime::Codex)) {
        (Some(claude), Some(codex)) if !claude.installed && codex.installed => {
            Some(codex.signed_in != Some(false))
        }
        _ => None,
    }
}

pub fn starter_note(runtimes: &[RuntimeInfo]) -> Option<&'static str> {
    (only_codex(runtimes) == Some(false)).then_some(CODEX_LOGIN_FIRST)
}

pub const STARTER_GAP: Duration = Duration::from_millis(120);
pub const SETTLE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Default, PartialEq)]
pub enum StarterState {
    #[default]
    Waiting,
    Adding,
    Added,
    Failed(String),
}

impl StarterState {
    fn word(&self) -> &'static str {
        match self {
            StarterState::Waiting => "Waiting",
            StarterState::Adding => "Adding",
            StarterState::Added => "Added",
            StarterState::Failed(_) => "Failed",
        }
    }
}

#[derive(Default)]
pub struct FirstLaunch {
    /// Only a new user gets the starters: no projects, no agents, and no first launch before.
    pub with_starters: bool,
    pub starters: [StarterState; 3],
    adding: Option<Task<()>>,
    pub project: Option<ProjectId>,
    pub channel: Option<ChannelId>,
    pub added: Option<AddedFolder>,
    pub error: Option<String>,
    pub busy: bool,
}

impl FirstLaunch {
    fn ready(&self) -> bool {
        !self.with_starters || self.starters.iter().all(|s| *s == StarterState::Added)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AddedFolder {
    pub name: String,
    pub root: PathBuf,
    pub branch: Option<String>,
}

/// The app pref saying how far the starters got: "adding", then "done".
pub const STARTERS_KEY: &str = "starter_crew";

impl Workspace {
    /// Called once, on the first snapshot of an install with no projects.
    pub(super) fn open_first_launch(&mut self, cx: &mut Context<Self>) {
        let pref = crate::prefs::read(&self.conn.crew_home, STARTERS_KEY);
        let with_starters = match pref.as_ref().and_then(|v| v.as_str()) {
            Some("done") => false,
            Some("adding") => true,
            _ => self.state().agents().is_empty(),
        };
        if with_starters && pref.is_none() {
            self.remember_starters("adding", cx);
        }
        self.first_launch = Some(FirstLaunch {
            with_starters,
            ..FirstLaunch::default()
        });
        self.add_starters(cx);
    }

    fn remember_starters(&self, value: &'static str, cx: &mut Context<Self>) {
        let home = self.conn.crew_home.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = crate::prefs::write(&home, STARTERS_KEY, serde_json::json!(value)) {
                    eprintln!("crew: couldn't save the first launch's progress: {e}");
                }
            })
            .detach();
    }

    /// Adds the starters that are missing, one after another, once the runtimes are known.
    pub(super) fn add_starters(&mut self, cx: &mut Context<Self>) {
        if self.runtimes.is_empty() {
            return;
        }
        let specs = starter_specs(&self.runtimes);
        let state = self.state();
        let exists = |name: &str| {
            state
                .agents()
                .iter()
                .any(|a| a.spec.name.eq_ignore_ascii_case(name))
        };
        let present: Vec<bool> = specs.iter().map(|s| exists(&s.name)).collect();
        let Some(first) = self.first_launch.as_mut().filter(|f| f.with_starters) else {
            return;
        };
        let idle = first.adding.is_none()
            && !first
                .starters
                .iter()
                .any(|s| matches!(s, StarterState::Failed(_)));
        if !idle || first.ready() {
            return;
        }
        let mut queue = Vec::new();
        for (i, spec) in specs.into_iter().enumerate() {
            if first.starters[i] == StarterState::Added {
                continue;
            }
            if present[i] {
                first.starters[i] = StarterState::Added;
            } else {
                queue.push((i, spec));
            }
        }
        if queue.is_empty() {
            self.remember_starters("done", cx);
            cx.notify();
            return;
        }
        let client = self.client.clone();
        let set = |this: &mut Self, i: usize, to: StarterState| {
            if let Some(first) = this.first_launch.as_mut() {
                first.starters[i] = to;
            }
        };
        first.adding = Some(cx.spawn(async move |this, cx| {
            let mut all_added = true;
            for (n, (i, spec)) in queue.into_iter().enumerate() {
                if n > 0 {
                    cx.background_executor().timer(STARTER_GAP).await;
                }
                let updated = this.update(cx, |this, cx| {
                    set(this, i, StarterState::Adding);
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
                let made = client
                    .request(Request::AddLibraryAgent {
                        slug: crew_library::STARTER_SLUGS[i].to_string(),
                        name: None,
                        runtime: spec.runtime,
                        model: spec.model,
                        permission_mode: spec.permission_mode,
                        bundled: true,
                        hash: crew_library::sha256_hex(
                            crew_library::starter_text(crew_library::STARTER_SLUGS[i])
                                .unwrap_or_default()
                                .as_bytes(),
                        ),
                    })
                    .await
                    .and_then(|v| serde_json::from_value::<AgentId>(v).map_err(|e| e.to_string()));
                let failed = made.is_err();
                this.update(cx, |this, cx| {
                    set(
                        this,
                        i,
                        made.map_or_else(StarterState::Failed, |_| StarterState::Added),
                    );
                    cx.notify();
                })
                .ok();
                if failed {
                    all_added = false;
                    break;
                }
            }
            this.update(cx, |this, cx| {
                if let Some(first) = this.first_launch.as_mut() {
                    first.adding = None;
                }
                if all_added {
                    this.remember_starters("done", cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Starters still being added finish in the background.
    fn end_first_launch(&mut self) {
        if let Some(task) = self.first_launch.take().and_then(|f| f.adding) {
            task.detach();
        }
    }

    fn retry_starters(&mut self, cx: &mut Context<Self>) {
        if let Some(first) = self.first_launch.as_mut() {
            for s in &mut first.starters {
                if matches!(s, StarterState::Failed(_)) {
                    *s = StarterState::Waiting;
                }
            }
        }
        self.add_starters(cx);
    }

    /// If the project was added already, the first launch ends and `project` opens.
    pub(super) fn first_launch_added(
        &mut self,
        project: ProjectId,
        channel: Option<ChannelId>,
        added: AddedFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.first_launch.as_mut() {
            Some(first) if first.project.is_none() => {
                first.project = Some(project);
                first.channel = channel;
                first.added = Some(added);
                first.error = None;
                self.finish_first_launch(window, cx);
            }
            _ => {
                self.end_first_launch();
                let place = match channel {
                    Some(channel) => Place::Channel(channel),
                    None => Place::Project(project),
                };
                self.open_place(place, window, cx);
            }
        }
        cx.notify();
    }

    /// Lands in the project's #general, made if it has no channel yet, with a new thread.
    fn finish_first_launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project, made_channel)) = self
            .first_launch
            .as_ref()
            .filter(|f| !f.busy)
            .and_then(|f| Some((f.project?, f.channel)))
        else {
            return;
        };
        if let Some(first) = self.first_launch.as_mut() {
            first.busy = true;
            first.error = None;
        }
        let channels = self.state().channels(project);
        let existing = made_channel.or_else(|| {
            channels
                .iter()
                .find(|c| c.name == FIRST_CHANNEL)
                .or(channels.first())
                .map(|c| c.id)
        });
        let client = self.client.clone();
        self.spawn_request(window, cx, async move |this, cx| {
            let made = match existing {
                Some(channel) => Ok(channel),
                None => client
                    .request(Request::CreateChannel {
                        project,
                        name: FIRST_CHANNEL.into(),
                        agents: Vec::new(),
                        own_agents: false,
                    })
                    .await
                    .and_then(|v| {
                        serde_json::from_value::<ChannelId>(v).map_err(|e| e.to_string())
                    }),
            };
            this.update_in(cx, |this, window, cx| match made {
                Ok(channel) => {
                    this.end_first_launch();
                    this.select_channel(channel, window, cx);
                    this.new_thread(window, cx);
                }
                Err(e) => {
                    if let Some(first) = this.first_launch.as_mut() {
                        first.busy = false;
                        first.error = Some(e);
                    }
                    cx.notify();
                }
            })
            .ok();
            Ok(())
        });
        cx.notify();
    }

    fn skip_first_launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_first_launch();
        self.open_settings(Page::Projects, window, cx);
    }

    pub(super) fn render_first_launch(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(first) = &self.first_launch else {
            return div().into_any_element();
        };
        let specs = starter_specs(&self.runtimes);
        let cards = specs
            .iter()
            .zip(starters())
            .zip(&first.starters)
            .filter(|_| first.with_starters)
            .map(|((spec, file), state)| starter_card(spec, &file, state).into_any_element());
        let (title, subtitle) = if first.with_starters {
            (TITLE, SUBTITLE)
        } else {
            (NO_STARTERS_TITLE, NO_STARTERS_SUBTITLE)
        };
        let failed = first
            .starters
            .iter()
            .any(|s| matches!(s, StarterState::Failed(_)));
        let claude_missing = specs[0].runtime == Runtime::ClaudeCode
            && self
                .runtimes
                .iter()
                .any(|r| r.runtime == Runtime::ClaudeCode && !r.installed);
        let note = starter_note(&self.runtimes)
            .or(claude_missing.then_some(INSTALL_CLAUDE))
            .filter(|_| first.with_starters);
        let ready = first.ready() && first.adding.is_none();

        div()
            .id("first-launch")
            .flex()
            .flex_1()
            .min_h_0()
            .justify_center()
            .items_center()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(ui_px(680.))
                    .py(ui_px(32.))
                    .px(ui_px(24.))
                    .gap(ui_px(24.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(6.))
                            .child(
                                div()
                                    .id("first-launch-title")
                                    .text_size(scale::text(28.))
                                    .line_height(scale::line(36.))
                                    .font_weight(weight(FontWeight::SEMIBOLD))
                                    .aria_label(title)
                                    .child(title)
                                    .test_support(),
                            )
                            .child(
                                div()
                                    .text_size(scale::text(14.))
                                    .line_height(scale::line(22.))
                                    .text_color(color("text-secondary"))
                                    .child(subtitle),
                            ),
                    )
                    .child(div().flex().flex_col().gap(ui_px(10.)).children(cards))
                    .when_some(note, |col, note| {
                        col.child(
                            div()
                                .id("first-launch-starter-note")
                                .text_color(color("warning"))
                                .aria_label(note)
                                .child(note)
                                .test_support(),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(14.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_px(10.))
                                    .child(
                                        Button::new("first-launch-add-project")
                                            .primary()
                                            .label("Add your first project")
                                            .disabled(!ready || first.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_add_project_and_pick(window, cx);
                                            })),
                                    )
                                    .when(failed, |row| {
                                        row.child(
                                            Button::new("first-launch-retry")
                                                .outline()
                                                .label("Try again")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.retry_starters(cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(scale::text(12.))
                                            .text_color(color("text-tertiary"))
                                            .child("You can change or remove any of them later in Settings."),
                                    ),
                            )
                            .when_some(first.error.clone(), |col, e| {
                                col.child(super::settings::form_error("first-launch-error", e))
                            })
                            .child(
                                div()
                                    .id("first-launch-library")
                                    .text_color(color("text-secondary"))
                                    .cursor_pointer()
                                    .role(Role::Link)
                                    .aria_label("Browse the library for more")
                                    .child("Browse the library for more")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.end_first_launch();
                                        this.open_settings(Page::Agents, window, cx);
                                        this.open_library(window, cx);
                                    }))
                                    .test_support(),
                            )
                            .child(
                                div()
                                    .id("first-launch-skip")
                                    .text_color(color("text-secondary"))
                                    .cursor_pointer()
                                    .role(Role::Link)
                                    .aria_label("Set up in Settings instead")
                                    .child("Set up in Settings instead")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.skip_first_launch(window, cx);
                                    }))
                                    .test_support(),
                            ),
                    ),
            )
            .test_support()
            .into_any_element()
    }
}

const TITLE: &str = "Your crew is getting ready";
pub const NO_STARTERS_TITLE: &str = "Add a project to start";
const NO_STARTERS_SUBTITLE: &str =
    "A folder on this Mac: a git repo, a folder of repos or a plain folder.";
const SUBTITLE: &str = "Three agents come with Crew. They know how Crew works: handoffs, review drafts, pull requests and tests.";

fn starter_card(spec: &AgentSpec, file: &AgentFile, state: &StarterState) -> impl IntoElement {
    let slug = file.slug.clone();
    let status = match state {
        StarterState::Waiting => div().into_any_element(),
        StarterState::Adding => div()
            .flex()
            .items_center()
            .gap(ui_px(6.))
            .text_size(scale::text(12.))
            .text_color(color("text-secondary"))
            .child(spinner(
                SharedString::from(format!("first-launch-spin-{slug}")),
                12.,
                "accent-blue",
            ))
            .child("Adding")
            .into_any_element(),
        StarterState::Added => crate::ui::motion::fade_slide(
            SharedString::from(format!("first-launch-settle-{slug}")),
            format!("first-launch-card-{slug}-settle"),
            div()
                .flex()
                .items_center()
                .gap(ui_px(4.))
                .text_size(scale::text(12.))
                .text_color(color("success"))
                .child("✓")
                .child("Added"),
            2.,
            SETTLE,
        )
        .into_any_element(),
        StarterState::Failed(reason) => div()
            .id(SharedString::from(format!(
                "first-launch-card-error-{slug}"
            )))
            .text_size(scale::text(12.))
            .text_color(color("danger"))
            .aria_label(reason.clone())
            .child(format!("Couldn't add: {reason}"))
            .test_support()
            .into_any_element(),
    };
    let can = file.can.clone().unwrap_or_default();
    let chip = format!("{} · {can}", runtime_name(&spec.runtime));
    div()
        .id(SharedString::from(format!("first-launch-card-{slug}")))
        .flex()
        .items_center()
        .gap(ui_px(14.))
        .px(ui_px(16.))
        .py(ui_px(14.))
        .border_1()
        .border_color(color("border-100"))
        .rounded(ui_px(10.))
        .bg(color("surface-100"))
        .aria_label(format!("{} {}", spec.name, state.word()))
        .child(monogram(&spec.name, 40.).rounded_full())
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(ui_px(2.))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(ui_px(8.))
                        .child(
                            div()
                                .text_size(scale::text(15.))
                                .font_weight(weight(FontWeight::SEMIBOLD))
                                .child(spec.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(scale::text(13.))
                                .text_color(color("text-secondary"))
                                .child(spec.role.clone()),
                        ),
                )
                .child(
                    div()
                        .text_size(scale::text(13.))
                        .line_height(scale::line(20.))
                        .text_color(color("text-secondary"))
                        .child(file.description.clone()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_end()
                .gap(ui_px(6.))
                .w(ui_px(230.))
                .child(status)
                .child(runtime_badge_for(&spec.runtime, chip)),
        )
        .test_support()
}

#[cfg(test)]
mod tests {
    use super::super::settings::agents::default_codex_model;
    use super::{CODEX_LOGIN_FIRST, permission_of, starter_note, starter_specs};
    use crew_core::agent::{PermissionMode, Runtime};
    use crew_library::SuggestedPermission;
    use crew_proto::{ModelInfo, RuntimeInfo};

    fn info(runtime: Runtime, installed: bool) -> RuntimeInfo {
        RuntimeInfo {
            runtime,
            installed,
            version: None,
            signed_in: None,
            path: None,
            models: vec![
                ModelInfo {
                    id: "gpt-6.1-sol".into(),
                    label: "GPT-6.1-Sol".into(),
                },
                ModelInfo {
                    id: "gpt-6-luna".into(),
                    label: "GPT-6-Luna".into(),
                },
            ],
            update: None,
            checked_at: None,
            crew_mcp: Default::default(),
            install_url: String::new(),
            checks_updates: false,
            cli: String::new(),
            upgrade_command: Vec::new(),
        }
    }

    #[test]
    fn the_starters_are_forge_sentinel_and_scout() {
        let specs = starter_specs(&[]);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        let roles: Vec<&str> = specs.iter().map(|s| s.role.as_str()).collect();
        assert_eq!(names, ["Forge", "Sentinel", "Scout"]);
        assert_eq!(roles, ["Engineer", "Reviewer", "Explorer"]);
        for (spec, file) in specs.iter().zip(crew_library::starters()) {
            assert_eq!(spec.instructions, file.instructions);
            assert!(!spec.instructions.is_empty());
            assert_eq!(spec.model, "sonnet");
            assert_eq!(spec.runtime, Runtime::ClaudeCode);
        }
    }

    #[test]
    fn permissions_follow_the_files() {
        assert_eq!(
            permission_of(SuggestedPermission::ReadOnly),
            PermissionMode::ReadOnly
        );
        assert_eq!(
            permission_of(SuggestedPermission::EditFiles),
            PermissionMode::EditFiles
        );
        assert_eq!(
            permission_of(SuggestedPermission::Auto),
            PermissionMode::Auto
        );
        let modes: Vec<PermissionMode> = starter_specs(&[])
            .iter()
            .map(|s| s.permission_mode.clone())
            .collect();
        assert_eq!(
            modes,
            [
                PermissionMode::EditFiles,
                PermissionMode::Auto,
                PermissionMode::ReadOnly
            ]
        );
    }

    #[test]
    fn all_three_run_on_codex_when_only_codex_is_installed() {
        let both = [info(Runtime::ClaudeCode, true), info(Runtime::Codex, true)];
        assert_eq!(starter_specs(&both), starter_specs(&[]));
        let codex_only = [info(Runtime::ClaudeCode, false), info(Runtime::Codex, true)];
        let specs = starter_specs(&codex_only);
        for spec in &specs {
            assert_eq!(spec.runtime, Runtime::Codex, "{}", spec.name);
            assert_eq!(spec.model, default_codex_model(&codex_only[1].models));
        }
        assert_eq!(specs[0].permission_mode, PermissionMode::EditFiles);
        assert_eq!(specs[1].permission_mode, PermissionMode::Auto);
        assert_eq!(specs[2].permission_mode, PermissionMode::ReadOnly);
        let neither = [
            info(Runtime::ClaudeCode, false),
            info(Runtime::Codex, false),
        ];
        assert_eq!(starter_specs(&neither), starter_specs(&[]));
    }

    #[test]
    fn a_signed_out_codex_still_gets_the_note() {
        let both = [info(Runtime::ClaudeCode, true), info(Runtime::Codex, true)];
        let codex_only = [info(Runtime::ClaudeCode, false), info(Runtime::Codex, true)];
        let mut signed_out = codex_only.clone();
        signed_out[1].signed_in = Some(false);
        assert!(
            starter_specs(&signed_out)
                .iter()
                .all(|s| s.runtime == Runtime::Codex)
        );
        assert_eq!(starter_note(&signed_out), Some(CODEX_LOGIN_FIRST));
        assert_eq!(starter_note(&codex_only), None);
        assert_eq!(starter_note(&both), None);
    }
}
