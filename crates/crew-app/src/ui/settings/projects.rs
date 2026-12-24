use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use crew_core::ids::ProjectId;
use crew_core::policy::HandoffPolicy;
use crew_core::store::StoredChannel;
use crew_proto::Request;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agents::AUTOSAVE_PAUSE;
use super::{control, editor_field, form_error, help, segment, segmented};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::thread_settings::policy_name;
use crate::ui::title_bar::home_relative;
use crate::ui::workspace::Workspace;

const DEFAULT_BUDGET: u32 = 3;

const CHANNEL_POLICY_MIN_WIDTH: f32 = 260.;
const CHANNEL_POLICIES: [(HandoffPolicy, &str); 3] = [
    (HandoffPolicy::AskFirst, "ask"),
    (HandoffPolicy::Budget, "budget"),
    (HandoffPolicy::PerAgent, "per-agent"),
];

/// Tests replace the native one.
pub type PickFolder = Rc<dyn Fn(&mut App) -> Task<Option<PathBuf>>>;

pub fn native_picker() -> PickFolder {
    system_picker(false, "Add project")
}

pub fn native_file_picker() -> PickFolder {
    system_picker(true, "Add file")
}

fn system_picker(files: bool, prompt: &'static str) -> PickFolder {
    Rc::new(move |cx: &mut App| {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |_| {
            paths
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|p| p.into_iter().next())
        })
    })
}

/// One path per line, blank lines dropped.
pub fn copy_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// The detected folders in any order: the project keeps following detection.
pub fn follows_detection(lines: &[String], detected: &[String]) -> bool {
    folder_set(lines) == folder_set(detected)
}

fn folder_set(lines: &[String]) -> Vec<&str> {
    let mut set: Vec<&str> = lines
        .iter()
        .map(|f| f.trim().trim_end_matches('/'))
        .filter(|f| !f.is_empty())
        .collect();
    set.sort();
    set.dedup();
    set
}

/// A channel name: what you typed without a leading `#`, by the rules
/// crewd checks a renamed channel with, and new in `project`.
pub fn channel_name(text: &str, taken: &[&str], project: &str) -> Result<String, String> {
    let name = crew_core::slug::channel_name(text).map_err(str::to_string)?;
    if taken.iter().any(|t| t.eq_ignore_ascii_case(&name)) {
        return Err(format!("#{name} already exists in {project}."));
    }
    Ok(name)
}

pub const FIRST_CHANNEL: &str = "general";

#[derive(Default)]
pub struct ProjectsPage {
    pub selected: Option<ProjectId>,
    pub form: Option<ProjectForm>,
}

/// Saves of project setups, one at a time, so the last edit lands last.
#[derive(Default)]
pub struct ProjectSaves {
    busy: bool,
    /// Edits waiting for the save in flight, at most one per project: a
    /// newer edit takes the place of its project's older one.
    queued: Vec<ProjectSave>,
    /// The newest setup sent or queued per project, until crewd's copy
    /// matches it. A reopened form starts from it.
    latest: HashMap<ProjectId, Setup>,
    task: Option<Task<()>>,
}

impl ProjectSaves {
    pub fn idle(&self) -> bool {
        !self.busy && self.queued.is_empty()
    }

    fn queue(&mut self, save: ProjectSave) {
        match self.queued.iter_mut().find(|q| q.project == save.project) {
            Some(older) => *older = save,
            None => self.queued.push(save),
        }
    }
}

#[derive(Clone, PartialEq)]
struct Setup {
    setup_command: Option<String>,
    copy_files: Vec<String>,
}

struct ProjectSave {
    project: ProjectId,
    setup: Setup,
    form: EntityId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectTab {
    #[default]
    General,
    Checks,
}

pub struct ProjectForm {
    pub project: ProjectId,
    pub tab: ProjectTab,
    pub checks: super::checks::ChecksPanel,
    pub setup: Entity<InputState>,
    pub copy_files: Entity<TextareaState>,
    /// `None` until crewd says what it detected.
    pub build_folders: Option<Entity<TextareaState>>,
    build_detected: Vec<String>,
    /// The list last loaded or sent, so the same one isn't sent twice.
    build_sent: Vec<String>,
    pub new_channel: Entity<InputState>,
    pub error: Option<String>,
    pub channel_error: Option<String>,
    pub saving: bool,
    pub saved: bool,
    debounce: Option<Task<()>>,
    /// The setup last sent, so the same one isn't sent twice.
    sent: Option<Setup>,
    _edits: [Subscription; 2],
    _build_edits: Option<Subscription>,
    _build_load: Option<Task<()>>,
}

impl ProjectForm {
    fn id(&self) -> EntityId {
        self.setup.entity_id()
    }

    fn setup(&self, cx: &App) -> Setup {
        let setup = self.setup.read(cx).value().trim().to_string();
        Setup {
            setup_command: (!setup.is_empty()).then_some(setup),
            copy_files: copy_lines(&self.copy_files.read(cx).value()),
        }
    }
}

impl Workspace {
    pub(super) fn projects_page_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.settings.as_ref().map(|s| &s.projects);
        if page.is_some_and(|p| p.form.is_some()) {
            return;
        }
        if let Some(first) = self.state().projects().first().map(|p| p.id) {
            self.select_project(first, window, cx);
        }
    }

    fn projects_page(&mut self) -> Option<&mut ProjectsPage> {
        self.settings.as_mut().map(|s| &mut s.projects)
    }

    pub(crate) fn select_project(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .settings
            .as_ref()
            .and_then(|s| s.projects.form.as_ref())
            .is_some_and(|f| f.project == project);
        if open {
            return;
        }
        // What you typed in the open form goes first, so a form for the
        // same project starts from it.
        self.flush_project_save(cx);
        let Some(stored) = self.state().project(project).cloned() else {
            return;
        };
        let stored_setup = Setup {
            setup_command: stored.setup_command.clone(),
            copy_files: stored.copy_files.clone(),
        };
        // crewd may not have caught up with the newest save yet.
        let pending = match self.project_saves.latest.get(&project) {
            Some(latest) if *latest == stored_setup => {
                self.project_saves.latest.remove(&project);
                None
            }
            latest => latest.cloned(),
        };
        let shown = pending.clone().unwrap_or(stored_setup);
        let setup = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. npm ci")
                .default_value(shown.setup_command.clone().unwrap_or_default())
        });
        let copy_files = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder(".env")
                .default_value(shown.copy_files.join("\n"))
        });
        let new_channel = cx.new(|cx| InputState::new(window, cx).placeholder("bugs"));
        let edited = |this: &mut Self, event: &InputEvent, cx: &mut Context<Self>| match event {
            InputEvent::Change => this.project_changed(cx),
            InputEvent::Blur => this.flush_project_save(cx),
            _ => {}
        };
        let answer = self.client.request(Request::BuildFolders { project });
        let build_load = cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(found)) = answer
                .await
                .map(serde_json::from_value::<crew_proto::BuildFolders>)
            else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.build_folders_loaded(project, found, window, cx);
            })
            .ok();
        });
        let edits = [
            cx.subscribe(&setup, move |this, _, event, cx| edited(this, event, cx)),
            cx.subscribe(&copy_files, move |this, _, event, cx| {
                edited(this, event, cx)
            }),
        ];
        if let Some(settings) = self.settings.as_mut() {
            // A jump highlights a field of the form it opened, not the next.
            settings.drop_highlight();
        }
        if let Some(page) = self.projects_page() {
            page.selected = Some(project);
            page.form = Some(ProjectForm {
                project,
                tab: ProjectTab::General,
                checks: Default::default(),
                setup,
                copy_files,
                build_folders: None,
                build_detected: Vec::new(),
                build_sent: Vec::new(),
                new_channel,
                error: None,
                channel_error: None,
                saving: false,
                saved: true,
                debounce: None,
                sent: pending,
                _edits: edits,
                _build_edits: None,
                _build_load: Some(build_load),
            });
        }
        self.load_project_asks(project, window, cx);
        cx.notify();
    }

    pub(crate) fn show_project_tab(&mut self, tab: ProjectTab, cx: &mut Context<Self>) {
        let Some(form) = self.projects_page().and_then(|p| p.form.as_mut()) else {
            return;
        };
        form.tab = tab;
        let project = form.project;
        if tab == ProjectTab::Checks && form.checks.loaded.is_none() {
            self.load_checks(project, cx);
        }
        cx.notify();
    }

    fn build_folders_loaded(
        &mut self,
        project: ProjectId,
        found: crew_proto::BuildFolders,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .projects_page()
            .and_then(|p| p.form.as_ref())
            .is_some_and(|f| f.project == project);
        if !open {
            return;
        }
        let shown = found.chosen.unwrap_or_else(|| found.detected.clone());
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder("target")
                .default_value(shown.join("\n"))
        });
        let edits = cx.subscribe(&input, |this, _, event, cx| match event {
            InputEvent::Change => this.project_changed(cx),
            InputEvent::Blur => this.flush_project_save(cx),
            _ => {}
        });
        if let Some(form) = self.projects_page().and_then(|p| p.form.as_mut()) {
            form.build_folders = Some(input);
            form.build_detected = found.detected;
            form.build_sent = shown;
            form._build_edits = Some(edits);
        }
        cx.notify();
    }

    /// The same list as detected is saved as `None`, so the project keeps following detection.
    fn save_build_folders(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.projects_page().and_then(|p| p.form.as_mut()) else {
            return;
        };
        let Some(input) = &form.build_folders else {
            return;
        };
        let lines = copy_lines(&input.read(cx).value());
        if lines == form.build_sent {
            return;
        }
        form.build_sent = lines.clone();
        let (project, id) = (form.project, form.id());
        let folders = (!follows_detection(&lines, &form.build_detected)).then_some(lines);
        let answer = self
            .client
            .request(Request::SetBuildFolders { project, folders });
        cx.spawn(async move |this, cx| {
            let Err(e) = answer.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(f) = this
                    .projects_page()
                    .and_then(|p| p.form.as_mut())
                    .filter(|f| f.id() == id)
                {
                    f.error = Some(e);
                    f.build_sent.clear();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn focus_project_field(
        &mut self,
        field: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.projects_page().and_then(|p| p.form.as_ref()) else {
            return;
        };
        let input = match field {
            "field-project-channels" => form.new_channel.clone(),
            "field-project-setup" => form.setup.clone(),
            "field-project-files" => {
                let textarea = form.copy_files.clone();
                textarea.update(cx, |t, cx| t.focus(window, cx));
                return;
            }
            "field-project-build-folders" => {
                if let Some(textarea) = form.build_folders.clone() {
                    textarea.update(cx, |t, cx| t.focus(window, cx));
                }
                return;
            }
            _ => return,
        };
        input.update(cx, |i, cx| i.focus(window, cx));
    }

    /// Drops the newest setup kept for a project once crewd's copy holds
    /// it and no save for it is waiting, so a change made elsewhere later
    /// isn't hidden behind it.
    fn forget_landed_setups(&mut self) {
        let saves = &self.project_saves;
        let landed: Vec<ProjectId> = saves
            .latest
            .iter()
            .filter(|(project, setup)| {
                !saves.queued.iter().any(|q| q.project == **project)
                    && self.state().project(**project).is_some_and(|p| {
                        p.setup_command == setup.setup_command && p.copy_files == setup.copy_files
                    })
            })
            .map(|(project, _)| *project)
            .collect();
        for project in landed {
            self.project_saves.latest.remove(&project);
        }
    }

    pub(crate) fn sync_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_landed_setups();
        self.forget_landed_specs();
        let Some(page) = self.settings.as_ref().map(|s| &s.projects) else {
            return;
        };
        if let (Some(project), None) = (page.selected, &page.form)
            && self.state().project(project).is_some()
        {
            self.select_project(project, window, cx);
        }
    }

    fn project_changed(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.projects_page().and_then(|p| p.form.as_mut()) else {
            return;
        };
        form.saved = false;
        form.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_PAUSE).await;
            this.update(cx, |this, cx| this.autosave_project(cx)).ok();
        }));
        cx.notify();
    }

    /// Saves typed text that is still waiting for its pause: on blur, and
    /// before the form goes away.
    pub(crate) fn flush_project_save(&mut self, cx: &mut Context<Self>) {
        let waiting = self
            .settings
            .as_ref()
            .and_then(|s| s.projects.form.as_ref())
            .is_some_and(|f| f.debounce.is_some());
        if waiting {
            self.autosave_project(cx);
        }
    }

    fn autosave_project(&mut self, cx: &mut Context<Self>) {
        self.save_build_folders(cx);
        let Some(form) = self
            .settings
            .as_ref()
            .and_then(|s| s.projects.form.as_ref())
        else {
            return;
        };
        let setup = form.setup(cx);
        let Some(form) = self.projects_page().and_then(|p| p.form.as_mut()) else {
            return;
        };
        form.debounce = None;
        cx.notify();
        if form.sent.as_ref() == Some(&setup) {
            // Already sent; its answer says how it went.
            form.saved = !form.saving && form.error.is_none();
            return;
        }
        form.sent = Some(setup.clone());
        form.saving = true;
        form.error = None;
        let save = ProjectSave {
            project: form.project,
            setup,
            form: form.id(),
        };
        self.send_project_save(save, cx);
    }

    fn send_project_save(&mut self, save: ProjectSave, cx: &mut Context<Self>) {
        self.project_saves
            .latest
            .insert(save.project, save.setup.clone());
        if self.project_saves.busy {
            self.project_saves.queue(save);
            return;
        }
        self.project_saves.busy = true;
        let answer = self.client.request(Request::UpdateProject {
            project: save.project,
            setup_command: save.setup.setup_command.clone(),
            copy_files: save.setup.copy_files.clone(),
        });
        self.project_saves.task = Some(cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| this.project_save_answered(save, result, cx))
                .ok();
        }));
    }

    fn project_save_answered(
        &mut self,
        save: ProjectSave,
        result: Result<serde_json::Value, String>,
        cx: &mut Context<Self>,
    ) {
        self.project_saves.busy = false;
        let more = self
            .project_saves
            .queued
            .iter()
            .any(|q| q.form == save.form);
        if result.is_err() && self.project_saves.latest.get(&save.project) == Some(&save.setup) {
            // Refused: crewd's copy stays the one to start from.
            self.project_saves.latest.remove(&save.project);
        }
        self.forget_landed_setups();
        // A form reopened from this save while it was in flight shows
        // its refusal too.
        if let Err(e) = &result
            && let Some(f) = self
                .projects_page()
                .and_then(|p| p.form.as_mut())
                .filter(|f| f.id() != save.form && f.project == save.project)
                .filter(|f| f.sent.as_ref() == Some(&save.setup))
        {
            f.error = Some(e.clone());
            f.sent = None;
            f.saved = false;
        }
        if let Some(f) = self
            .projects_page()
            .and_then(|p| p.form.as_mut())
            .filter(|f| f.id() == save.form && !more)
        {
            f.saving = false;
            match result {
                Ok(_) => f.saved = f.debounce.is_none(),
                Err(e) => {
                    f.error = Some(e);
                    f.sent = None;
                }
            }
        }
        if !self.project_saves.queued.is_empty() {
            let next = self.project_saves.queued.remove(0);
            self.send_project_save(next, cx);
        }
        cx.notify();
    }

    fn add_channel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self
            .settings
            .as_ref()
            .and_then(|s| s.projects.form.as_ref())
        else {
            return;
        };
        let project = form.project;
        let text = form.new_channel.read(cx).value().to_string();
        let taken = self.state().channel_names(project);
        let project_name = self
            .state()
            .project(project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let checked = channel_name(&text, &taken, &project_name);
        let input = form.new_channel.clone();
        let name = match checked {
            Ok(name) => name,
            Err(e) => {
                if let Some(form) = self.projects_page().and_then(|p| p.form.as_mut()) {
                    form.channel_error = Some(e);
                }
                cx.notify();
                return;
            }
        };
        if let Some(form) = self.projects_page().and_then(|p| p.form.as_mut()) {
            form.channel_error = None;
        }
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.request(
            Request::CreateChannel {
                project,
                name,
                agents: Vec::new(),
                own_agents: false,
            },
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn render_projects_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = self.settings.as_ref().map(|s| &s.projects);
        let main = match page {
            Some(ProjectsPage {
                form: Some(form), ..
            }) => self.render_project_form(form, cx).into_any_element(),
            _ => div()
                .flex_1()
                .p(ui_px(32.))
                .child(help(
                    "Add a project to give your agents a folder to work in.",
                ))
                .into_any_element(),
        };
        div()
            .flex()
            .size_full()
            .child(self.render_project_list(page, cx))
            .child(main)
            .into_any_element()
    }

    fn render_project_list(
        &self,
        page: Option<&ProjectsPage>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = page.and_then(|p| p.selected);
        let projects = self.state().projects();
        let count = match projects.len() {
            1 => "1 project".to_string(),
            n => format!("{n} projects"),
        };
        let rows: Vec<AnyElement> = projects
            .into_iter()
            .map(|p| {
                let id = p.id;
                div()
                    .id(SharedString::from(format!("settings-project-{id}")))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .h(scale::row(44.))
                    .px(ui_px(8.))
                    .rounded(ui_px(6.))
                    .cursor_pointer()
                    .when(selected == Some(id), |row| row.bg(color("surface-300")))
                    .hover(|row| row.bg(color("surface-200")))
                    .aria_label(p.name.clone())
                    .child(
                        div()
                            .truncate()
                            .font_weight(weight(FontWeight::MEDIUM))
                            .child(p.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(scale::mono(11.))
                            .font_family(code_family())
                            .text_color(color("text-tertiary"))
                            .child(home_relative(&p.root)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_project(id, window, cx);
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        div()
            .id("settings-project-list")
            .flex()
            .flex_col()
            .flex_none()
            .w(self.sidebar_width())
            .h_full()
            .px(ui_px(8.))
            .py(scale::row(12.))
            .border_r_1()
            .border_color(color("border-100"))
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(scale::row(28.))
                    .pl(ui_px(8.))
                    .mb(ui_px(4.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(scale::text(12.))
                            .font_weight(weight(FontWeight::MEDIUM))
                            .text_color(color("text-secondary"))
                            .child(count),
                    )
                    .child(
                        Button::new("settings-add-project")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("Add project")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add_project(window, cx);
                            })),
                    ),
            )
            .children(rows)
            .test_support()
    }

    fn render_project_form(&self, form: &ProjectForm, cx: &mut Context<Self>) -> impl IntoElement {
        let jump = self.jump(cx);
        let state = self.state();
        let Some(project) = state.project(form.project) else {
            return div().into_any_element();
        };
        let channels: Vec<AnyElement> = state
            .channels(form.project)
            .into_iter()
            .map(|c| self.render_channel_settings(c, cx).into_any_element())
            .collect();
        div()
            .id("project-form")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(jump.scroll())
            .px(ui_px(32.))
            .py(ui_px(24.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(12.))
                            .pb(scale::row(16.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .id("project-form-title")
                                            .text_size(scale::text(24.))
                                            .line_height(scale::line(32.))
                                            .font_weight(weight(FontWeight::SEMIBOLD))
                                            .aria_label(project.name.clone())
                                            .child(project.name.clone())
                                            .test_support(),
                                    )
                                    .child(help(if project.main_branch.is_empty() {
                                        home_relative(&project.root)
                                    } else {
                                        format!(
                                            "{} · {}",
                                            home_relative(&project.root),
                                            project.main_branch
                                        )
                                    })),
                            )
                    )
                    .child(segmented(
                        [(ProjectTab::General, "General"), (ProjectTab::Checks, "Checks")]
                            .into_iter()
                            .map(|(tab, label)| {
                                segment(
                                    format!("project-tab-{}", label.to_lowercase()),
                                    label,
                                    form.tab == tab,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.show_project_tab(tab, cx);
                                }))
                                .test_support()
                                .into_any_element()
                            })
                            .collect(),
                    ).mb(scale::row(16.)))
                    .when(form.tab == ProjectTab::Checks, |col| {
                        col.child(self.render_checks_tab(form.project, &form.checks, cx))
                    })
                    .when(form.tab == ProjectTab::General, |col| col
                    .when_some(form.error.clone(), |col, e| {
                        col.child(form_error("project-error", e))
                    })
                    .child(editor_field(
                        &jump,
                        "field-project-channels",
                        "Channels",
                        Some("How handoffs run by default in each channel."),
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(8.))
                            .children(channels)
                            .child(
                                div()
                                    .flex()
                                    .gap(ui_px(8.))
                                    .child(div().flex_1().child(control(
                                        "project-new-channel",
                                        Input::new(&form.new_channel),
                                    )))
                                    .child(
                                        Button::new("project-add-channel")
                                            .outline()
                                            .small()
                                            .icon(IconName::Plus)
                                            .label("Add channel")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.add_channel(window, cx);
                                            })),
                                    ),
                            )
                            .when_some(form.channel_error.clone(), |col, e| {
                                col.child(form_error("project-channel-error", e))
                            }),
                    ))
                    .child(editor_field(
                        &jump,
                        "field-project-setup",
                        "Setup command",
                        Some("Runs in a new worktree before its first run."),
                        control("project-setup", Input::new(&form.setup)),
                    ))
                    .child(editor_field(
                        &jump,
                        "field-project-files",
                        "Files to copy",
                        Some("One path per line, relative to the project. Copied into each new worktree, such as .env."),
                        div()
                            .font_family(code_family())
                            .child(control("project-copy-files", Textarea::new(&form.copy_files))),
                    ))
                    .child(editor_field(
                        &jump,
                        "field-project-build-folders",
                        "Build folders to clone",
                        Some("One per line, prefilled with what Crew found. Cloned copy-on-write into each new worktree when git ignores them. Python venvs and CMake builds are never cloned."),
                        match &form.build_folders {
                            Some(input) => div()
                                .font_family(code_family())
                                .child(control("project-build-folders", Textarea::new(input)))
                                .into_any_element(),
                            None => help("Looking for build folders…").into_any_element(),
                        },
                    ))
                    .children(self.render_ask_fields(project, &jump, cx))),
            )
            .test_support()
            .into_any_element()
    }

    fn render_channel_settings(
        &self,
        channel: &StoredChannel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = channel.id;
        let (own_policy, own_budget) = self.state().channel_handoff(id);
        let policy = own_policy.unwrap_or(HandoffPolicy::AskFirst);
        let budget = own_budget.unwrap_or(DEFAULT_BUDGET);
        // Clicks build on the setting as it is when clicked, which may be
        // ahead of this drawing.
        let step = move |this: &mut Self, up: bool, window: &mut Window, cx: &mut Context<Self>| {
            let (policy, budget) = this.state().channel_handoff(id);
            let budget = budget.unwrap_or(DEFAULT_BUDGET);
            let next = if up {
                (budget + 1).min(99)
            } else {
                budget.saturating_sub(1)
            };
            this.send_channel_handoff(id, (policy, Some(next)), window, cx);
        };
        let segments: Vec<AnyElement> = CHANNEL_POLICIES
            .iter()
            .map(|(p, key)| {
                let p = *p;
                segment(
                    format!("channel-policy-{id}-{key}"),
                    policy_name(p),
                    p == policy,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    let (_, budget) = this.state().channel_handoff(id);
                    this.send_channel_handoff(id, (Some(p), budget), window, cx);
                }))
                .test_support()
                .into_any_element()
            })
            .collect();
        div()
            .id(SharedString::from(format!("channel-settings-{id}")))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(ui_px(8.))
            .aria_label(format!("#{}", channel.name))
            .child(
                div()
                    .w(ui_px(96.))
                    .flex_none()
                    .truncate()
                    .font_family(code_family())
                    .child(format!("#{}", channel.name)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(ui_px(CHANNEL_POLICY_MIN_WIDTH))
                    .child(segmented(segments)),
            )
            .child(
                Button::new(SharedString::from(format!("channel-budget-down-{id}")))
                    .outline()
                    .xsmall()
                    .icon(IconName::Minus)
                    .disabled(budget == 0)
                    .on_click(
                        cx.listener(move |this, _, window, cx| step(this, false, window, cx)),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("channel-budget-{id}")))
                    .min_w(ui_px(24.))
                    .text_center()
                    .font_family(code_family())
                    .aria_label(budget.to_string())
                    .child(budget.to_string())
                    .test_support(),
            )
            .child(
                Button::new(SharedString::from(format!("channel-budget-up-{id}")))
                    .outline()
                    .xsmall()
                    .icon(IconName::Plus)
                    .on_click(cx.listener(move |this, _, window, cx| step(this, true, window, cx))),
            )
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use super::{channel_name, copy_lines, follows_detection};

    #[test]
    fn the_detected_folders_in_any_order_keep_following_detection() {
        let detected = ["target".to_string(), "node_modules".into()];
        assert!(follows_detection(
            &["node_modules".into(), "target".into()],
            &detected
        ));
        assert!(!follows_detection(&["target".into()], &detected));
        assert!(follows_detection(
            &["target/".into(), " node_modules//".into()],
            &detected
        ));
    }

    #[test]
    fn copy_files_are_one_per_line() {
        assert_eq!(
            copy_lines(" .env \n\nconfig/local.toml\n"),
            [".env", "config/local.toml"]
        );
    }

    #[test]
    fn channel_names_drop_the_hash_and_must_be_new() {
        let bad = "Use lowercase letters, numbers and dashes.";
        assert_eq!(channel_name(" #bugs ", &[], "demo").unwrap(), "bugs");
        assert_eq!(channel_name("", &[], "demo").unwrap_err(), bad);
        assert_eq!(channel_name("two words", &[], "demo").unwrap_err(), bad);
        assert_eq!(channel_name("General", &[], "demo").unwrap_err(), bad);
        assert_eq!(
            channel_name("bugs-2", &["Bugs-2"], "demo").unwrap_err(),
            "#bugs-2 already exists in demo."
        );
    }
}
