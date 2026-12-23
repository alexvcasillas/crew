mod add_project;
mod archive;
mod channel_settings;
mod check_edit;
mod check_install;
mod clean_up;
mod cli_connect;
mod cli_upgrade;
mod discard;
mod job;
mod open_pr;
mod pr_actions;
mod project;
mod rename;
mod restore;
mod try_prs;

use crew_core::ids::{ChannelId, ProjectId, ThreadId};
use crew_core::worktree::Diff;
use crew_proto::Request;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::workspace::Workspace;
use crate::theme::color;

use crate::theme::scale::{self, ui_px, weight};
pub(crate) use add_project::AddProject;
#[cfg(test)]
pub(crate) use add_project::NOT_A_FOLDER;
#[cfg(test)]
pub(crate) use add_project::{EVERYONE, WHO, WHO_HINT};
pub(crate) use add_project::{repos_line, setup_file_in, short_remote, size_label};
pub(crate) use check_edit::thousands;
use discard::discard_label;
pub(crate) use job::JobForm;
#[cfg(test)]
pub(crate) use job::{ROW_PAD, TITLE_GAP, TITLE_LINE, next_times};
pub(crate) use project::REMOVE_BODY;
#[cfg(test)]
pub(crate) use try_prs::{COMMAND_NOTE, FORK_NOTE};
pub(crate) use try_prs::{TryPrs, build_label};

const WIDTH: f32 = 420.;
/// Room for a command with a full path in it.
const CLI_WIDTH: f32 = 560.;
/// Board 5: two template cards side by side.
const CHANNEL_WIDTH: f32 = 680.;
const PADDING_X: f32 = 20.;
const FOOTER_Y: f32 = 12.;

pub(super) struct OpenDialog {
    pub(super) kind: DialogKind,
    pub(super) error: Option<String>,
    pub(super) busy: bool,
    pub(super) task: Option<Task<()>>,
}

pub(super) enum DialogKind {
    AddProject(Box<add_project::AddProject>),
    Rename {
        thread: ThreadId,
        title: Entity<InputState>,
    },
    Archive {
        thread: ThreadId,
    },
    Discard {
        thread: ThreadId,
        diff: Option<Diff>,
        delete_branch: bool,
    },
    ChannelSettings {
        channel: ChannelId,
        name: Entity<InputState>,
        description: Entity<InputState>,
    },
    ArchiveChannel {
        channel: ChannelId,
    },
    NewChannel {
        project: ProjectId,
        name: Entity<InputState>,
        description: Entity<InputState>,
        template: crate::ui::library::templates::TemplatePick,
    },
    RenameProject {
        project: ProjectId,
        name: Entity<InputState>,
    },
    RemoveProject {
        project: ProjectId,
    },
    MergePr {
        thread: ThreadId,
        repo: String,
        number: u64,
        /// The commit that was looked at.
        head: String,
        method: crew_proto::MergeMethod,
        auto: bool,
        ready: bool,
    },
    ReviewPr {
        thread: ThreadId,
        repo: String,
        number: u64,
        verdict: crew_proto::ReviewVerdict,
        body: Entity<gpui_kit::component::input::TextareaState>,
        /// You opened it: GitHub takes a comment only.
        own: bool,
    },
    SendReview {
        thread: ThreadId,
        number: u64,
        approved: usize,
        left: usize,
        verdict: crew_proto::ReviewVerdict,
    },
    CleanUp {
        thread: ThreadId,
        blocked: String,
    },
    DeleteFolder {
        path: std::path::PathBuf,
        name: String,
    },
    OpenPr {
        thread: ThreadId,
        title: Entity<InputState>,
        /// The title it opened with or was last suggested: while it is still that, a suggestion replaces it.
        seed: String,
        body: Entity<TextareaState>,
        base: Entity<InputState>,
        repos: Vec<(String, bool)>,
        suggesting: Option<Task<()>>,
    },
    Job(Box<JobForm>),
    Restore {
        run: crew_core::ids::RunId,
        agent: String,
        since: Option<crew_core::worktree::SinceCheckpoint>,
    },
    TryPrs(Box<TryPrs>),
    CliUpgrade(Box<cli_upgrade::CliUpgrade>),
    CliConnect(Box<cli_connect::CliConnect>),
    CheckEdit(Box<check_edit::CheckEdit>),
    CheckInstall(Box<check_install::CheckInstall>),
}

impl Workspace {
    pub(super) fn open_send_review(
        &mut self,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state();
        let Some(number) = state.thread_review(thread).map(|r| r.number) else {
            return;
        };
        let drafts = state.drafts(thread);
        let approved = drafts
            .iter()
            .filter(|d| d.approved && !d.changed_by_agent)
            .count();
        let left = drafts.len() - approved;
        let verdict = state
            .verdict_draft(thread)
            .map(|v| v.verdict)
            .unwrap_or_default();
        self.show_dialog(
            DialogKind::SendReview {
                thread,
                number,
                approved,
                left,
                verdict,
            },
            window,
            cx,
        );
    }

    pub(in crate::ui) fn show_dialog(
        &mut self,
        kind: DialogKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog = Some(OpenDialog {
            kind,
            error: None,
            busy: false,
            task: None,
        });
        let (width, top) = match self.dialog.as_ref().map(|d| &d.kind) {
            Some(DialogKind::AddProject(_)) => (add_project::WIDTH, None),
            Some(DialogKind::Job(_)) => (job::WIDTH, Some(job::TOP)),
            Some(DialogKind::TryPrs(_)) => (try_prs::WIDTH, None),
            Some(DialogKind::NewChannel { .. }) => (CHANNEL_WIDTH, None),
            Some(
                DialogKind::CliUpgrade(_)
                | DialogKind::CliConnect(_)
                | DialogKind::CheckEdit(_)
                | DialogKind::CheckInstall(_),
            ) => (CLI_WIDTH, None),
            _ => (WIDTH, None),
        };
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let closed = this.clone();
            let confirmed = this.clone();
            let dialog = dialog
                .w(ui_px(width))
                .px(ui_px(PADDING_X))
                .pb(ui_px(FOOTER_Y))
                .when_some(top, |d, top| d.margin_top(ui_px(top)))
                // ↵ confirms. The dialog closes once crewd says it's done.
                .on_ok(move |_, window, cx| {
                    confirmed
                        .update(cx, |ws, cx| ws.confirm_dialog(window, cx))
                        .ok();
                    false
                })
                .on_close(move |_, _, cx| {
                    closed.update(cx, |ws, _| ws.dialog = None).ok();
                });
            let Some(ws) = this.upgrade() else {
                return dialog;
            };
            ws.read(cx).build_dialog(dialog, this.clone(), cx)
        });
        cx.notify();
    }

    fn build_dialog(&self, dialog: Dialog, this: WeakEntity<Self>, cx: &App) -> Dialog {
        let Some(open) = &self.dialog else {
            return dialog;
        };
        let body = match &open.kind {
            DialogKind::AddProject(add) => self.add_project_body(add, this.clone(), cx),
            DialogKind::Rename { thread, title, .. } => self.rename_body(*thread, title),
            DialogKind::Archive { thread } => self.archive_dialog_body(*thread),
            DialogKind::Restore { agent, since, .. } => self.restore_body(agent, since.as_ref()),
            DialogKind::Discard {
                thread,
                diff,
                delete_branch,
            } => self.discard_body(*thread, diff.as_ref(), *delete_branch, this.clone()),
            DialogKind::ChannelSettings {
                channel,
                name,
                description,
            } => self.channel_settings_body(*channel, name, description, this.clone()),
            DialogKind::ArchiveChannel { channel } => self.archive_channel_body(*channel),
            DialogKind::NewChannel {
                project,
                name,
                description,
                template,
            } => self.new_channel_body(*project, name, description, template, this.clone()),
            DialogKind::RenameProject { name, .. } => self.rename_project_body(name),
            DialogKind::RemoveProject { project } => self.remove_project_body(*project),
            DialogKind::CleanUp { blocked, .. } => clean_up::body(blocked),
            DialogKind::DeleteFolder { name, .. } => {
                let text = "No thread owns this folder. Everything in it is deleted, and it can't be recovered.";
                heading(
                    "delete-folder-dialog",
                    format!("Delete {name}?"),
                    Some(text.into_any_element()),
                    format!("Delete {name}? {text}"),
                )
            }
            DialogKind::SendReview {
                number,
                approved,
                left,
                verdict,
                ..
            } => {
                let says = match verdict {
                    crew_proto::ReviewVerdict::Approve => "approves",
                    crew_proto::ReviewVerdict::RequestChanges => "requests changes",
                    crew_proto::ReviewVerdict::Comment => "comments",
                };
                let comments = match approved {
                    1 => "1 comment".to_string(),
                    n => format!("{n} comments"),
                };
                let mut text = format!(
                    "It goes to GitHub in your name as one review that {says}, with {comments}."
                );
                if *left > 0 {
                    text.push_str(&format!(" {left} not approved stay in Crew."));
                }
                heading(
                    "send-review-dialog",
                    format!("Send your review of #{number}?"),
                    Some(text.clone().into_any_element()),
                    format!("Send your review of #{number}? {text}"),
                )
            }
            DialogKind::MergePr {
                number,
                method,
                auto,
                ready,
                ..
            } => self.merge_pr_body(*number, *method, *auto, *ready, this.clone()),
            DialogKind::ReviewPr {
                number,
                verdict,
                body,
                own,
                ..
            } => self.review_pr_body(*number, *verdict, body, *own, this.clone()),
            DialogKind::OpenPr {
                title,
                body,
                base,
                repos,
                ..
            } => self.open_pr_body(title, body, base, repos, this.clone(), cx),
            DialogKind::Job(form) => self.job_form_body(form, this.clone(), cx),
            DialogKind::TryPrs(form) => self.try_prs_body(form, this.clone(), cx),
            DialogKind::CliUpgrade(u) => self.cli_upgrade_body(u),
            DialogKind::CliConnect(c) => self.cli_connect_body(c, this.clone()),
            DialogKind::CheckEdit(e) => self.check_edit_body(e, this.clone(), cx),
            DialogKind::CheckInstall(i) => self.check_install_body(i),
        };
        let (confirm, danger) = match &open.kind {
            DialogKind::AddProject(_) => ("Add project".to_string(), false),
            DialogKind::Rename { .. } => ("Rename".to_string(), false),
            DialogKind::Archive { .. } => ("Archive".to_string(), false),
            DialogKind::Restore { since, .. } => (
                restore::restore_label(since.as_ref().map(|s| s.files.len())),
                true,
            ),
            DialogKind::Discard { thread, diff, .. } => (
                discard_label(self.discard_count(*thread, diff.as_ref())),
                true,
            ),
            DialogKind::ChannelSettings { .. } => ("Save".to_string(), false),
            DialogKind::ArchiveChannel { channel } => (
                channel_settings::archive_label(self.state().live_runs_in(*channel)).to_string(),
                true,
            ),
            DialogKind::NewChannel { template, .. } => {
                (self.new_channel_confirm_label(template), false)
            }
            DialogKind::RenameProject { .. } => ("Rename".to_string(), false),
            DialogKind::RemoveProject { .. } => ("Remove".to_string(), true),
            DialogKind::CleanUp { .. } => ("Remove anyway".to_string(), true),
            DialogKind::DeleteFolder { .. } => ("Delete".to_string(), true),
            DialogKind::SendReview { .. } => ("Send review".to_string(), false),
            DialogKind::MergePr { method, auto, .. } => {
                (pr_actions::merge_label(*method, *auto).to_string(), false)
            }
            DialogKind::ReviewPr { verdict, .. } => {
                (pr_actions::review_label(*verdict).to_string(), false)
            }
            DialogKind::OpenPr { .. } => ("Open PR".to_string(), false),
            DialogKind::Job(form) if form.editing().is_some() => ("Save".to_string(), false),
            DialogKind::Job(_) => ("Create job".to_string(), false),
            DialogKind::TryPrs(form) => (build_label(form.picked().len()), false),
            DialogKind::CliUpgrade(u) => (u.confirm_label().to_string(), false),
            DialogKind::CliConnect(c) => (
                c.confirm_label(self.connect_stale(&c.runtime)).to_string(),
                false,
            ),
            DialogKind::CheckEdit(_) => ("Save".to_string(), false),
            DialogKind::CheckInstall(_) => (String::new(), false),
        };
        let busy = open.busy;
        let confirm = match &open.kind {
            _ if !busy => confirm,
            DialogKind::OpenPr { .. } => "Opening PR…".to_string(),
            DialogKind::CleanUp { .. } => "Removing…".to_string(),
            DialogKind::DeleteFolder { .. } => "Deleting…".to_string(),
            DialogKind::Restore { .. } => "Restoring…".to_string(),
            DialogKind::ArchiveChannel { .. } => "Archiving…".to_string(),
            DialogKind::SendReview { .. } => "Sending…".to_string(),
            DialogKind::MergePr { auto: false, .. } => "Merging…".to_string(),
            DialogKind::MergePr { .. } | DialogKind::ReviewPr { .. } => "Sending…".to_string(),
            DialogKind::AddProject(_) => "Adding…".to_string(),
            DialogKind::TryPrs(_) => "Starting…".to_string(),
            DialogKind::CliUpgrade(_) => "Starting…".to_string(),
            DialogKind::CliConnect(c) if c.disconnect => "Disconnecting…".to_string(),
            DialogKind::CliConnect(_) => "Connecting…".to_string(),
            _ => confirm,
        };
        let job = self.job_form_ready(cx);
        let off = busy
            || matches!(open.kind, DialogKind::Restore { since: None, .. })
            || (matches!(open.kind, DialogKind::AddProject(_)) && !self.add_project_ready())
            || job.is_some_and(|(ready, _)| !ready)
            || matches!(&open.kind, DialogKind::TryPrs(form) if !form.ready(cx))
            || matches!(&open.kind, DialogKind::CliConnect(c) if !c.ready());
        let cancel = this.clone();
        let test_run = this.clone();
        let remove_check = this.clone();
        let editing_check = matches!(&open.kind, DialogKind::CheckEdit(e) if e.original.is_some());
        let install_footer = match &open.kind {
            DialogKind::CheckInstall(i) => Some(self.check_install_footer(i, this.clone())),
            _ => None,
        };
        dialog
            .when(danger, |d| d.border_color(color("danger-border")))
            .child(
                div()
                    .id("dialog-body")
                    .flex()
                    .flex_col()
                    .gap(ui_px(14.))
                    .child(body)
                    .children(open.error.clone().map(|error| {
                        div()
                            .id("dialog-error")
                            .text_size(scale::text(12.))
                            .text_color(color("danger"))
                            .aria_label(error.clone())
                            .child(error)
                            .test_support()
                    }))
                    .test_support(),
            )
            .footer(install_footer.unwrap_or_else(|| {
                DialogFooter::new()
                    .mx(ui_px(-PADDING_X))
                    .px(ui_px(PADDING_X))
                    .pt(ui_px(FOOTER_Y))
                    .border_t_1()
                    .border_color(color("border-100"))
                    .when(editing_check, |footer| {
                        footer
                            .child(
                                Button::new("check-edit-remove")
                                    .ghost()
                                    .label("Remove check")
                                    .on_click(move |_, window, cx| {
                                        remove_check
                                            .update(cx, |ws, cx| ws.remove_check_edit(window, cx))
                                            .ok();
                                    }),
                            )
                            .child(div().flex_1())
                    })
                    .when_some(job.filter(|(_, new)| *new), |footer, (ready, _)| {
                        footer
                            .child(
                                Button::new("job-test-run")
                                    .ghost()
                                    .label("Test run now")
                                    .disabled(busy || !ready)
                                    .on_click(move |_, window, cx| {
                                        test_run
                                            .update(cx, |ws, cx| ws.test_run_job(window, cx))
                                            .ok();
                                    }),
                            )
                            .child(div().flex_1())
                    })
                    .child(
                        Button::new("dialog-cancel")
                            .map(|b| {
                                if job.is_some() {
                                    b.outline()
                                } else {
                                    b.ghost()
                                }
                            })
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                cancel.update(cx, |ws, _| ws.dialog = None).ok();
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("dialog-confirm")
                            .map(|b| if danger { b.danger() } else { b.primary() })
                            .label(confirm)
                            .disabled(off)
                            .loading(busy)
                            .on_click(move |_, window, cx| {
                                this.update(cx, |ws, cx| ws.confirm_dialog(window, cx)).ok();
                            }),
                    )
            }))
    }

    pub(super) fn confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.dialog else {
            return;
        };
        if open.busy {
            return;
        }
        // A CLI's config and install change only when a person confirms.
        let cli = matches!(
            open.kind,
            DialogKind::CliUpgrade(_) | DialogKind::CliConnect(_)
        );
        if cli && crate::ui::review_drafts::DRIVEN.with(std::cell::Cell::get) {
            if let Some(open) = self.dialog.as_mut() {
                open.error = Some("Only you can change a CLI, in Crew.".into());
            }
            cx.notify();
            return;
        }
        // A new channel's name and description, set once it is made.
        let mut new_channel: Option<(String, String)> = None;
        let mut templated = None;
        let checked = match &open.kind {
            DialogKind::AddProject(_) => return self.confirm_add_project(window, cx),
            DialogKind::CliUpgrade(_) => return self.confirm_cli_upgrade(window, cx),
            DialogKind::CheckEdit(_) => return self.confirm_check_edit(window, cx),
            DialogKind::CheckInstall(_) => return self.confirm_check_install(window, cx),
            DialogKind::CliConnect(c) => {
                if !c.ready() {
                    return;
                }
                Ok(c.request())
            }
            DialogKind::Rename { thread, title, .. } => {
                let title = title.read(cx).value().trim().to_string();
                if title.is_empty() {
                    Err("Give the thread a title.".to_string())
                } else {
                    Ok(Request::RenameThread {
                        thread: *thread,
                        title,
                    })
                }
            }
            DialogKind::Restore { since: None, .. } => {
                Err("Wait until the files to restore are read.".to_string())
            }
            DialogKind::Restore { run, .. } => Ok(Request::RestoreRun { run: *run }),
            DialogKind::Archive { thread } => Ok(Request::ArchiveThread {
                thread: *thread,
                archived: true,
            }),
            DialogKind::ArchiveChannel { channel } => Ok(Request::ArchiveChannel {
                channel: *channel,
                stop_runs: self.state().live_runs_in(*channel) > 0,
            }),
            DialogKind::Discard {
                thread,
                delete_branch,
                ..
            } => Ok(Request::Discard {
                thread: *thread,
                repos: None,
                delete_branch: *delete_branch,
            }),
            DialogKind::ChannelSettings {
                channel,
                name,
                description,
                ..
            } => checked_channel_name(
                &name.read(cx).value(),
                self.state().channel(*channel).map(|c| c.name.as_str()),
            )
            .map(|name| Request::UpdateChannel {
                channel: *channel,
                name,
                description: description.read(cx).value().trim().to_string(),
            }),
            DialogKind::NewChannel {
                project,
                name,
                description,
                template,
            } => {
                let state = self.state();
                let taken = state.channel_names(*project);
                let project_name = state
                    .project(*project)
                    .map(|p| p.name.as_str())
                    .unwrap_or_default();
                super::settings::projects::channel_name(
                    &name.read(cx).value(),
                    &taken,
                    project_name,
                )
                .map(|name| {
                    let description = description.read(cx).value().trim().to_string();
                    new_channel = Some((name.clone(), description));
                    Request::CreateChannel {
                        project: *project,
                        name,
                        agents: Vec::new(),
                        own_agents: true,
                    }
                })
                .inspect(|_| templated = Some((*project, template.clone())))
            }
            DialogKind::RenameProject { project, name } => {
                let name = name.read(cx).value().trim().to_string();
                if name.is_empty() {
                    Err("Give the project a name.".to_string())
                } else {
                    Ok(Request::RenameProject {
                        project: *project,
                        name,
                    })
                }
            }
            DialogKind::RemoveProject { project } => {
                Ok(Request::RemoveProject { project: *project })
            }
            DialogKind::CleanUp { thread, .. } => Ok(Request::CleanUp {
                thread: *thread,
                force: true,
            }),
            DialogKind::DeleteFolder { path, .. } => Ok(Request::FreeDisk {
                path: path.clone(),
                what: crew_proto::FreeWhat::Folder,
            }),
            DialogKind::SendReview { thread, .. } => Ok(Request::SendReview { thread: *thread }),
            DialogKind::MergePr {
                thread,
                repo,
                head,
                method,
                auto,
                ..
            } => Ok(Request::PrAct {
                thread: *thread,
                repo: repo.clone(),
                action: crew_proto::PrAction::Merge {
                    method: *method,
                    auto: *auto,
                    head: head.clone(),
                },
            }),
            DialogKind::ReviewPr {
                thread,
                repo,
                verdict,
                body,
                ..
            } => pr_actions::checked_review(*thread, repo, *verdict, &body.read(cx).value()),
            DialogKind::OpenPr {
                thread,
                title,
                body,
                base,
                repos,
                ..
            } => open_pr::checked(
                *thread,
                &title.read(cx).value(),
                &body.read(cx).value(),
                &base.read(cx).value(),
                repos,
            ),
            DialogKind::Job(form) => {
                if !form.ready(cx) {
                    return;
                }
                form.request(cx)
            }
            DialogKind::TryPrs(form) => {
                if !form.ready(cx) {
                    return;
                }
                form.request(cx)
            }
        };
        let request = match checked {
            Ok(request) => request,
            Err(error) => {
                if let Some(open) = &mut self.dialog {
                    open.error = Some(error);
                }
                self.focus_dialog_field(window, cx);
                cx.notify();
                return;
            }
        };
        if let (Some((project, template)), Some((name, description))) =
            (templated, new_channel.clone())
        {
            return self.confirm_new_channel(project, name, description, template, window, cx);
        }
        // A pull request acted on is read again once GitHub answered.
        let acted_on = match &open.kind {
            DialogKind::MergePr { thread, repo, .. }
            | DialogKind::ReviewPr { thread, repo, .. } => Some((*thread, repo.clone())),
            _ => None,
        };
        let deleted_folder = matches!(open.kind, DialogKind::DeleteFolder { .. });
        let started_build = matches!(open.kind, DialogKind::TryPrs(_));
        let answer = self.client.request(request);
        let client = self.client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut result = answer.await;
            let mut made = None;
            let mut described = Ok(serde_json::Value::Null);
            if let (Ok(value), Some((name, description))) = (&result, new_channel) {
                match serde_json::from_value::<ChannelId>(value.clone()) {
                    Ok(channel) => {
                        made = Some(channel);
                        if !description.is_empty() {
                            described = client
                                .request(Request::UpdateChannel {
                                    channel,
                                    name,
                                    description,
                                })
                                .await;
                        }
                    }
                    Err(e) => result = Err(e.to_string()),
                }
            }
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(_) => {
                        this.dialog = None;
                        window.close_dialog(cx);
                        if let Some((thread, repo)) = acted_on {
                            this.load_pr_details(thread, repo, cx);
                        }
                        if deleted_folder {
                            this.refresh_disk(cx);
                            if let Ok(said) = &result {
                                this.show_notice(said, window, cx);
                            }
                        }
                        if started_build {
                            this.show_running(window, cx);
                        }
                        if let Some(channel) = made {
                            this.leave_pages(cx);
                            this.select_channel(channel, window, cx);
                        }
                        if let Err(error) = described {
                            this.show_error(error, window, cx);
                        }
                    }
                    Err(error) => {
                        if let Some(open) = &mut this.dialog {
                            open.busy = false;
                            open.error = Some(error);
                            open.task = None;
                        }
                        this.focus_dialog_field(window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(open) = &mut self.dialog {
            open.busy = true;
            open.error = None;
            open.task = Some(task);
        }
        cx.notify();
    }

    fn focus_dialog_field(&self, window: &mut Window, cx: &mut Context<Self>) {
        let field = match self.dialog.as_ref().map(|d| &d.kind) {
            Some(DialogKind::Rename { title, .. }) => title.clone(),
            Some(DialogKind::ChannelSettings { name, .. }) => name.clone(),
            Some(DialogKind::NewChannel { name, .. }) => name.clone(),
            Some(DialogKind::RenameProject { name, .. }) => name.clone(),
            Some(DialogKind::OpenPr { title, base, .. }) => {
                // The one that is wrong, else the first.
                if !title.read(cx).value().trim().is_empty()
                    && base.read(cx).value().trim().is_empty()
                {
                    base.clone()
                } else {
                    title.clone()
                }
            }
            Some(DialogKind::Job(form)) => form.name.clone(),
            Some(DialogKind::TryPrs(form)) => form.command.clone(),
            _ => return,
        };
        field.update(cx, |input, cx| input.focus(window, cx));
    }

    /// The selected card, else the one under the pointer; none while a dialog is open or cards are hidden.
    fn shortcut_card(&self, window: &mut Window, cx: &mut App) -> Option<ThreadId> {
        if window.has_active_dialog(cx) {
            return None;
        }
        self.own_thread().or_else(|| self.card_for_shortcuts())
    }

    /// [`Self::shortcut_card`], dialogs aside: what ⌘R and ⌘⌫ from the palette act on once it closes.
    pub(super) fn card_for_shortcuts(&self) -> Option<ThreadId> {
        self.shown_channel()?;
        if self.composer_mode() != super::composer::ComposerMode::Reply {
            return None;
        }
        let view = &self.channel_view;
        [view.selected, view.hovered]
            .into_iter()
            .flatten()
            .find(|t| view.card_in_view(*t))
    }

    pub(super) fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(thread) = self.shortcut_card(window, cx) {
            self.open_rename_dialog(thread, window, cx);
        }
    }

    pub(super) fn archive_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.shortcut_card(window, cx) else {
            return;
        };
        let archived = self
            .state()
            .thread(thread)
            .is_some_and(|t| t.archived_at.is_some());
        if archived {
            self.unarchive_thread(thread, window, cx);
        } else {
            self.open_archive_dialog(thread, window, cx);
        }
    }
}

/// The name as typed if unchanged from the stored one (even a pre-rules name, as crewd allows), else checked by the rules.
fn checked_channel_name(typed: &str, stored: Option<&str>) -> Result<String, String> {
    let trimmed = typed.trim();
    let bare = trimmed.strip_prefix('#').unwrap_or(trimmed);
    match stored {
        Some(stored) if bare == stored => Ok(stored.to_string()),
        _ => crew_core::slug::channel_name(typed).map_err(str::to_string),
    }
}

fn field_label(text: &'static str) -> Div {
    div()
        .text_size(scale::text(12.))
        .font_weight(weight(FontWeight::MEDIUM))
        .text_color(color("text-secondary"))
        .child(text)
}

/// A command shown exactly as it will run.
fn command_box(command: String) -> AnyElement {
    div()
        .id("cli-command")
        .p(ui_px(10.))
        .rounded(ui_px(6.))
        .border_1()
        .border_color(color("border-100"))
        .bg(color("surface-200"))
        .font_family(crate::theme::scale::code_family())
        .text_size(scale::mono(12.))
        .line_height(scale::line(18.))
        .aria_label(command.clone())
        .child(command)
        .test_support()
        .into_any_element()
}

fn hint() -> Div {
    div()
        .text_size(scale::text(12.))
        .line_height(scale::line(18.))
        .text_color(color("text-tertiary"))
}

fn heading(id: &'static str, title: String, body: Option<AnyElement>, label: String) -> AnyElement {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(ui_px(4.))
        .aria_label(label)
        .child(
            div()
                .text_size(scale::text(15.))
                .line_height(scale::line(22.))
                .font_weight(weight(FontWeight::SEMIBOLD))
                .child(title),
        )
        .children(body.map(|body| {
            div()
                .line_height(scale::line(20.))
                .text_color(color("text-secondary"))
                .child(body)
        }))
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::archive::{archive_body, uncommitted_note};
    use super::checked_channel_name;
    use super::discard::{discard_label, more_files};

    #[test]
    fn an_unchanged_old_name_skips_the_rules() {
        assert_eq!(
            checked_channel_name(" #Bugs ", Some("Bugs")).unwrap(),
            "Bugs"
        );
        assert_eq!(
            checked_channel_name("#bugs-2", Some("Bugs")).unwrap(),
            "bugs-2"
        );
        assert_eq!(
            checked_channel_name("Bugs Two", Some("Bugs")).unwrap_err(),
            "Use lowercase letters, numbers and dashes."
        );
    }

    #[test]
    fn archive_copy_names_the_thread_and_its_files() {
        assert_eq!(
            archive_body("Fix the login", "general"),
            "“Fix the login” moves to Archived in #general. You can bring it back any time."
        );
        assert_eq!(
            uncommitted_note(6),
            "The worktree and its 6 uncommitted files stay on disk. Discard it separately if you don't need them."
        );
        assert_eq!(
            uncommitted_note(1),
            "The worktree and its 1 uncommitted file stay on disk. Discard it separately if you don't need them."
        );
    }

    #[test]
    fn discard_counts_its_files() {
        assert_eq!(discard_label(0), "Discard worktree");
        assert_eq!(discard_label(1), "Discard 1 file");
        assert_eq!(discard_label(6), "Discard 6 files");
        assert_eq!(more_files(1), "and 1 more file");
        assert_eq!(more_files(4), "and 4 more files");
    }
}
