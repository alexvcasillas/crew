use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use crew_core::event::RunStatus;
use crew_core::ids::{AgentId, ApprovalId, ChannelId, MessageId, ProjectId, RunId, ThreadId};
use crew_proto::{Request, RuntimeInfo};
use futures::StreamExt as _;
use futures::channel::mpsc::UnboundedReceiver;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::select::SelectState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::approval_card::BriefEditor;
use super::attach::AttachedFile;
use super::channel_view::ChannelView;
use super::common::{RollMemory, now_ms, rolling_text, runtime_chip};
use super::composer::{Composer, ComposerEvent, ComposerMode};
use super::diff_view::{CommitSuggestions, Review, SavedMessage};
use super::first_launch::FirstLaunch;
use super::inspector::Inspector;
use super::markdown_view::DocCache;
use super::mention_menu::MentionAgent;
use super::running_view::RunningView;
use super::service_control::ServiceAction;
use super::settings::projects::{PickFolder, native_file_picker, native_picker};
use super::settings::{Page, SettingsView, editor_items};
use super::terminal_view::TerminalView;
use super::thread_window::{Concerns, Kind, PrActing, Shared, Unsent, Waiting, Windows};
use super::voice::Voice;
use crate::app::{
    AddProject, ApproveLatest, ArchiveThread, BackToChannel, CloseWindow, CompactContext,
    NewScheduledJob, NewThread, OpenInWindow, OpenSettings, RenameThread, Search, ShowRunning,
    ShowScheduled, ShowThreads, ShowUsage, Speak, StartFresh, StopAll, TryPrsTogether,
};
use crate::client::{self, ClientEvent, ClientHandle};
use crate::connection::{ConnectionConfig, ConnectionState};
use crate::model::{Handoff, State};
use crate::prefs::Appearance;
use crate::recents::Recents;
use crate::theme::color;
use crate::theme::scale::{self, ui_family, weight};

pub const SIDEBAR_WIDTH: f32 = 264.;
/// For big text and zoom in a small window.
const SIDEBAR_MAX_SHARE: f32 = 0.4;
pub const INSPECTOR_MIN_WINDOW: f32 = 1200.;
/// Longest thread title taken from a first message.
pub const TITLE_MAX: usize = 80;

/// Only the looked-at and settled times are saved, as [`crate::seen::Seen`].
#[derive(Default)]
pub(super) struct Nav {
    pub(super) channel: Option<ChannelId>,
    pub(super) thread: Option<ThreadId>,
    pub(super) drafting: bool,
    /// [`Workspace::reply_draft`] is on screen.
    pub(super) from_reply: bool,
    /// When you last looked at each channel, in Unix ms.
    pub(super) viewed: HashMap<ChannelId, i64>,
    /// When you last had each thread open, in Unix ms.
    pub(super) thread_viewed: HashMap<ThreadId, i64>,
    /// When you settled each thread, in Unix ms.
    pub(super) settled: HashMap<ThreadId, i64>,
    pub(super) cleaned: HashMap<ThreadId, i64>,
    pub(super) scroll: ScrollHandle,
    /// Messages in the open thread when last drawn, to scroll on new ones.
    seen_messages: usize,
    /// The thread was just opened: show its end whatever the scroll.
    pub(super) stick_to_bottom: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum DraftKey {
    Thread(ThreadId),
    NewThread(ChannelId),
    FromReply(MessageId),
}

const RUNTIMES_EVERY: Duration = Duration::from_secs(10 * 60);

const PRS_EVERY: Duration = Duration::from_secs(30);

/// How close to the end, in px, still counts as reading the end.
const NEAR_BOTTOM: f32 = 40.;

pub struct Workspace {
    pub(super) conn: ConnectionConfig,
    pub(super) kind: Kind,
    pub(super) windows: Windows,
    /// The one copy, shared by every window. Changed only through [`Self::change_state`].
    pub(super) state: Rc<State>,
    pub(super) client: ClientHandle,
    _client_events: Option<Task<()>>,
    pub(super) starting: bool,
    pub(super) composer: Entity<Composer>,
    _composer_events: Subscription,
    pub(super) voice: Entity<Voice>,
    _voice_events: Subscription,
    pub(super) speak_key: bool,
    pub(super) voice_seen: super::talk_bar::Seen,
    pub(super) talk_focus: FocusHandle,
    _speak_lost: [Subscription; 2],
    pub(super) focus: FocusHandle,
    pub(super) nav: Nav,
    drafts: HashMap<DraftKey, String>,
    pub(super) hovered_queued: Option<RunId>,
    pub(super) queued_edit: Option<super::queued::QueuedEdit>,
    /// From windows that closed, until the thread opens again.
    half_written: HashMap<ThreadId, super::half_written::HalfWritten>,
    /// Put back with the text if the send fails.
    sent_picks: HashMap<DraftKey, super::composer::Picked>,
    draft_picks: HashMap<DraftKey, super::composer::Picked>,
    pub(super) draft_files: HashMap<DraftKey, Vec<AttachedFile>>,
    pub(super) reply_draft: Option<super::from_reply::ReplyDraft>,
    pub(super) earlier: Option<super::from_reply::Earlier>,
    pub(super) creating: Option<ChannelId>,
    open_pending: Option<ThreadId>,
    pub(super) terminal: Option<TerminalView>,
    terminal_pending: Option<String>,
    palette_pending: Option<String>,
    pub(super) setting_pending: Option<(String, Option<String>)>,
    job_form_pending: Option<Option<crew_core::ids::JobId>>,
    pub(super) ticker: super::counting::Ticker,
    /// Not hidden, minimized or fully covered.
    pub(super) visible: bool,
    /// Of a thread's window, as macOS lists it.
    pub(super) window_title: String,
    pub(in crate::ui) rolled: RefCell<RollMemory>,
    requests: HashMap<u64, Task<()>>,
    pub(super) cleaning: HashSet<ThreadId>,
    pub(super) ai_approval_refused: bool,
    ui_control: Option<crate::ui_control::UiControl>,
    pub(super) pr_acting: Waiting<PrActing>,
    next_request: u64,
    pub(super) service_task: Option<Task<()>>,
    /// A dev build starts the crewd beside it instead.
    pub(super) bundled_crewd: Option<std::path::PathBuf>,
    /// An out-of-date crewd was restarted, or found busy, once already.
    pub(super) auto_restarted: bool,
    pub(super) last_error: Option<SharedString>,
    pub(super) last_notice: Option<SharedString>,
    pub(super) inspector: Inspector,
    pub(super) docs: DocCache,
    pub(super) editing: Option<BriefEditor>,
    pub(super) open_inputs: HashSet<ApprovalId>,
    pub(super) deciding: Waiting<ApprovalId>,
    pub(super) ask_picks: super::asks::Picks,
    /// Until you do, it follows the window's width.
    pub(super) context: super::context::ContextPopover,
    pub(super) inspector_open: Option<bool>,
    pub(super) inspector_shown: bool,
    pub(super) review: Option<Review>,
    /// Review changes shows lines side by side. Kept while the app runs.
    pub(super) diff_split: bool,
    /// Kept in memory only.
    pub(super) viewed: HashMap<ThreadId, HashSet<String>>,
    review_pending: Option<ThreadId>,
    pub(super) commit_messages: HashMap<ThreadId, SavedMessage>,
    pub(super) repo_messages: HashMap<(ThreadId, String), SavedMessage>,
    pub(super) commit_suggestions: HashMap<ThreadId, CommitSuggestions>,
    /// Numbers the thread diff reads, so only the latest lands.
    pub(super) diff_seq: u64,
    pub(super) running: Option<RunningView>,
    /// The Running page's tab, kept while the page is closed.
    pub(super) running_section: super::running_view::Section,
    pub(super) scheduled: Option<super::scheduled_view::ScheduledView>,
    job_open_pending: Option<crew_core::ids::JobId>,
    pub(super) job_run_shown: Option<crew_core::ids::RunId>,
    pub(super) job_folds_open: HashSet<crew_core::ids::MessageId>,
    pub(super) stopping_all: bool,
    pub(super) runtimes: Vec<RuntimeInfo>,
    runtimes_task: Option<Task<()>>,
    pub(super) runtimes_checking: bool,
    pub(super) runtimes_refresh: Option<Task<()>>,
    pub(super) updates_checking: bool,
    pub(super) updates_task: Option<Task<()>>,
    pub(super) disk: Vec<crew_proto::DiskEntry>,
    pub(super) disk_loading: bool,
    pub(super) disk_task: Option<Task<()>>,
    pub(super) disk_freeing: HashSet<std::path::PathBuf>,
    /// Asks a notification went out for, or that were already seen.
    pub(super) notified: HashSet<(crew_core::ids::ApprovalId, ThreadId)>,
    pub(super) notify_seeded: bool,
    /// Runs whose end was already told: crewd sends a run's end again when its project is re-added.
    pub(super) notified_runs: HashSet<RunId>,
    pub(in crate::ui) notify_prefs: crate::prefs::NotifyPrefs,
    pub(super) settings: Option<SettingsView>,
    pub(super) limits_error: Option<String>,
    pub(super) first_launch: Option<FirstLaunch>,
    pub(crate) library: Option<super::library::LibraryState>,
    pub(crate) team_templates: Vec<crew_proto::TeamTemplateInfo>,
    pub(crate) team_members: HashMap<String, crew_proto::TeamMember>,
    /// A team being added from an empty channel's "Add a team:" chips.
    pub(crate) team_join: Option<super::library::templates::TeamJoin>,
    /// Add project, kept while its "Browse the library for more teams" is open.
    pub(crate) parked_add_project: Option<Box<super::dialogs::AddProject>>,
    channel_agents_asked: HashSet<ChannelId>,
    pub(crate) library_updates: Vec<crew_proto::LibraryUpdate>,
    pub(crate) update_busy: Option<AgentId>,
    pub(crate) update_error: Option<String>,
    pub(crate) update_collapse: Option<crew_proto::LibraryUpdate>,
    pub(crate) update_diffs: Vec<std::rc::Rc<super::library::update::UpdateDiff>>,
    pub(crate) update_height: std::rc::Rc<std::cell::Cell<f32>>,
    snapshot_seen: bool,
    pub(super) pick_folder: PickFolder,
    pub(super) pick_file: PickFolder,
    pub(super) theme_files: super::settings::themes::ThemeFiles,
    pub(super) folder_task: Option<Task<()>>,
    pub(super) dragged_paths: Option<ExternalPaths>,
    pub(super) editor_choice: Option<String>,
    pub(super) editors: Vec<String>,
    pub(super) opener: crate::editor::Opener,
    pub(super) editor_select: Entity<EditorSelect>,
    _editor_events: Subscription,
    pub(super) channel_view: ChannelView,
    pub(super) dialog: Option<super::dialogs::OpenDialog>,
    /// The pictures open in the viewer, and which one shows.
    pub(super) pictures: Option<(Vec<super::images::Picture>, usize)>,
    pub(super) sidebar: super::sidebar::Sidebar,
    pub(super) page: Option<super::project_view::OpenPage>,
    /// Shown at once when a project opens again while a fresh one loads.
    pub(super) overviews: HashMap<ProjectId, crew_proto::ProjectOverview>,
    pub(super) preloading: HashSet<ProjectId>,
    preload_all: Option<Task<()>>,
    pub(super) palette: Option<Entity<super::palette::Palette>>,
    pub(super) recents: Recents,
    pub(super) skills: super::skills_cache::SkillsCache,
    recents_task: Option<Task<()>>,
    /// The last save of when you looked at channels and threads, and
    /// what it saved, by [`seen_mark`].
    seen_task: Option<Task<()>>,
    seen_saved: i64,
    pub(super) agent_saves: super::settings::agents::AgentSaves,
    pub(super) project_saves: super::settings::projects::ProjectSaves,
    _appearance: Subscription,
    _system_appearance: Subscription,
    _activation: Subscription,
    prs_checked: Option<std::time::Instant>,
    pub(super) window_width: Pixels,
    /// Where the traffic lights were put, to move them only on a change.
    traffic_lights: Option<Point<Pixels>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Thread(ThreadId),
    Channel(ChannelId),
    Agent(AgentId),
    Project(ProjectId),
}

pub(super) type EditorSelect = SelectState<Vec<SharedString>>;

impl Workspace {
    pub(super) fn rolling(&self, id: impl Into<SharedString>, cur: &str) -> Stateful<Div> {
        let id = id.into();
        let prev = self.rolled.borrow_mut().from(&id, cur, now_ms());
        rolling_text(id, &prev, cur)
    }

    pub fn new(conn: ConnectionConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.background_executor()
            .spawn(async { super::attach::clean_old_pastes() })
            .detach();
        let (client, events) = client::spawn(conn.clone());
        let shared = Shared {
            kind: Kind::Main,
            windows: Windows::default(),
            state: Rc::default(),
            client,
            editors: crate::editor::detect_installed(),
            runtimes: Vec::new(),
            deciding: Waiting::default(),
            ask_picks: Default::default(),
            pr_acting: Waiting::default(),
            voice: cx.new(|cx| Voice::new(conn.crew_home.clone(), cx)),
        };
        shared
            .windows
            .set_main(window.window_handle(), cx.weak_entity());
        let mut this = Self::build(conn, shared, dev_hooks(), window, cx);
        this._client_events = Some(Self::take_in_events(events, window, cx));
        this.bundled_crewd = std::env::current_exe()
            .ok()
            .and_then(|exe| crate::launchd::bundled_crewd(&exe));
        if this.bundled_crewd.is_some() {
            // Loads crewd's LaunchAgent, which starts it if needed.
            cx.defer_in(window, |this, window, cx| {
                this.service(ServiceAction::Start, window, cx)
            });
        }
        this
    }

    pub(super) fn build(
        conn: ConnectionConfig,
        shared: Shared,
        hooks: StartupHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let appearance = cx.observe_global_in::<Appearance>(window, |this, window, cx| {
            this.remeasure_lists();
            this.sync_font_selects(window, cx);
            cx.notify();
        });
        let system_appearance = cx.observe_window_appearance(window, |_, window, cx| {
            crate::theme::system_appearance_changed(crate::theme::is_dark(window.appearance()), cx);
        });
        // Coming back to the app is when a merge on GitHub matters.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                crate::app::follow_reduce_motion(cx);
                this.check_prs(cx);
                this.rearm_context(cx);
                this.rearm_ticker(cx);
            } else {
                this.speak_key_up(cx);
            }
        });
        let this = cx.weak_entity();
        window
            .observe_window_visibility(move |visibility, window, cx| {
                this.update(cx, |this, cx| {
                    this.visibility_changed(visibility.is_visible(), window, cx)
                })
                .ok();
            })
            .detach();
        let composer = cx.new(|cx| Composer::new(window, cx));
        let composer_events =
            cx.subscribe_in(
                &composer,
                window,
                |this, _, event, window, cx| match event {
                    ComposerEvent::Send(out) => this.send(out.clone(), window, cx),
                    ComposerEvent::SkillsWanted => this.skills_wanted(cx),
                    ComposerEvent::ManageSkills => {
                        this.open_settings(Page::Skills, window, cx);
                    }
                    ComposerEvent::Cancel => this.cancel_new_thread(window, cx),
                    ComposerEvent::EditLastQueued => this.edit_last_queued(window, cx),
                    ComposerEvent::Attach(files) => {
                        this.attach_files(files.clone(), window, cx);
                    }
                    ComposerEvent::LookUpPr(pr) => this.look_up_pr(pr.clone(), cx),
                    ComposerEvent::StartReview { pr, message } => {
                        this.start_review(pr.clone(), message.clone(), window, cx);
                    }
                    ComposerEvent::OpenAgentSettings => {
                        let open =
                            |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                                this.open_settings(Page::Agents, window, cx);
                                this.new_agent(window, cx);
                            };
                        if !this.in_main(cx, open) {
                            open(this, window, cx);
                        }
                    }
                },
            );
        let voice_events = cx.subscribe_in(&shared.voice, window, Self::voice_event);
        composer.update(cx, |composer, cx| {
            composer.set_voice(shared.voice.clone(), window, cx);
        });
        let closing = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            closing
                .update(cx, |this, cx| this.may_close(window, cx))
                .unwrap_or(true)
        });
        let editor_choice = crate::editor::load_choice(&conn.crew_home);
        let recents = Recents::load(&conn.crew_home);
        let seen = crate::seen::Seen::load(&conn.crew_home);
        let editors = shared.editors;
        let editor_select = cx.new(|cx| {
            let (labels, ix) = editor_items(editor_choice.as_deref(), &editors);
            SelectState::new(labels, ix, window, cx)
        });
        let editor_events = cx.subscribe_in(&editor_select, window, Self::editor_picked);
        let channel_view = ChannelView::new(window, cx);
        let sidebar = super::sidebar::Sidebar::new(&conn.crew_home, window, cx);
        let notify_prefs = crate::prefs::NotifyPrefs::load(&conn.crew_home);
        if hooks.scheduled {
            cx.defer_in(window, |this, window, cx| this.show_scheduled(window, cx));
        }
        // Window-wide shortcuts such as Stop all need a focused element
        // inside the workspace, even before anything is clicked.
        let focus = cx.focus_handle();
        let speak_lost = [
            cx.on_focus_out(&focus, window, |this, _, _, cx| this.speak_key_up(cx)),
            cx.observe_in(&shared.voice, window, |this, voice, window, cx| {
                this.voice_changed(&voice, window, cx);
            }),
        ];
        let running = hooks.running.then(|| {
            RunningView::new(
                cx.focus_handle(),
                crate::prefs::UsagePrefs::load(&conn.crew_home),
            )
        });
        let settings = hooks
            .settings
            .map(|page| SettingsView::new(page, cx.focus_handle()));
        running
            .as_ref()
            .map(|r| &r.focus)
            .or(settings.as_ref().map(|s| &s.focus))
            .unwrap_or(&focus)
            .focus(window, cx);
        Self {
            conn,
            kind: shared.kind,
            windows: shared.windows,
            state: shared.state,
            client: shared.client,
            _client_events: None,
            starting: false,
            composer,
            _composer_events: composer_events,
            voice: shared.voice,
            _voice_events: voice_events,
            speak_key: false,
            voice_seen: Default::default(),
            talk_focus: cx.focus_handle(),
            _speak_lost: speak_lost,
            focus,
            nav: Nav {
                viewed: seen.channels,
                thread_viewed: seen.threads,
                settled: seen.settled,
                cleaned: seen.cleaned,
                ..Nav::default()
            },
            drafts: HashMap::new(),
            hovered_queued: None,
            queued_edit: None,
            half_written: HashMap::new(),
            sent_picks: HashMap::new(),
            draft_files: HashMap::new(),
            draft_picks: HashMap::new(),
            reply_draft: None,
            earlier: None,
            creating: None,
            open_pending: hooks.review.or(hooks.open_thread),
            terminal: None,
            terminal_pending: hooks.terminal,
            palette_pending: hooks.palette,
            setting_pending: hooks.setting,
            job_form_pending: hooks.job_form,
            ticker: Default::default(),
            visible: window.is_visible(),
            window_title: String::new(),
            rolled: RefCell::default(),
            requests: HashMap::new(),
            cleaning: HashSet::new(),
            ai_approval_refused: false,
            pr_acting: shared.pr_acting,
            ui_control: None,
            next_request: 0,
            service_task: None,
            bundled_crewd: None,
            auto_restarted: false,
            last_error: None,
            last_notice: None,
            inspector: Inspector::default(),
            docs: DocCache::default(),
            editing: None,
            open_inputs: HashSet::new(),
            deciding: shared.deciding,
            ask_picks: shared.ask_picks,
            context: super::context::ContextPopover::new(cx.focus_handle()),
            inspector_open: None,
            inspector_shown: false,
            review: None,
            diff_split: false,
            viewed: HashMap::new(),
            review_pending: hooks.review,
            commit_messages: HashMap::new(),
            repo_messages: HashMap::new(),
            commit_suggestions: HashMap::new(),
            diff_seq: 0,
            running,
            running_section: super::running_view::Section::All,
            scheduled: None,
            job_open_pending: None,
            job_folds_open: HashSet::new(),
            job_run_shown: None,
            stopping_all: false,
            runtimes: shared.runtimes,
            runtimes_task: None,
            runtimes_checking: false,
            updates_checking: false,
            updates_task: None,
            runtimes_refresh: None,
            disk: Vec::new(),
            disk_loading: false,
            disk_task: None,
            disk_freeing: HashSet::new(),
            notified: HashSet::new(),
            notify_seeded: false,
            notified_runs: HashSet::new(),
            notify_prefs,
            settings,
            limits_error: None,
            first_launch: None,
            library: None,
            team_templates: Vec::new(),
            team_members: HashMap::new(),
            team_join: None,
            parked_add_project: None,
            channel_agents_asked: HashSet::new(),
            library_updates: Vec::new(),
            update_busy: None,
            update_error: None,
            update_collapse: None,
            update_diffs: Vec::new(),
            update_height: Default::default(),
            snapshot_seen: false,
            pick_folder: native_picker(),
            pick_file: native_file_picker(),
            theme_files: super::settings::themes::native_theme_files(),
            folder_task: None,
            dragged_paths: None,
            editor_choice,
            editors,
            opener: crate::editor::system_opener(),
            editor_select,
            _editor_events: editor_events,
            channel_view,
            dialog: None,
            pictures: None,
            sidebar,
            page: None,
            overviews: HashMap::new(),
            preloading: HashSet::new(),
            preload_all: None,
            palette: None,
            recents,
            skills: Default::default(),
            recents_task: None,
            seen_task: None,
            seen_saved: 0,
            agent_saves: Default::default(),
            project_saves: Default::default(),
            _appearance: appearance,
            _system_appearance: system_appearance,
            _activation: activation,
            prs_checked: None,
            traffic_lights: None,
            window_width: px(f32::MAX),
        }
    }

    pub(super) fn sidebar_width(&self) -> Pixels {
        scale::chrome(SIDEBAR_WIDTH).min((self.window_width * SIDEBAR_MAX_SHARE).floor())
    }

    fn remeasure_lists(&mut self) {
        self.inspector.list.remeasure();
        self.inspector.term_list.remeasure();
        self.channel_view.list.remeasure();
        self.sidebar.list.remeasure();
        if let Some(terminal) = &self.terminal {
            terminal.list.remeasure();
        }
        if let Some(review) = &self.review {
            review.remeasure();
        }
    }

    #[cfg(test)]
    pub(super) fn set_folder_picker(&mut self, pick: PickFolder) {
        self.pick_folder = pick;
    }

    #[cfg(test)]
    pub(super) fn set_file_picker(&mut self, pick: PickFolder) {
        self.pick_file = pick;
    }

    #[cfg(test)]
    pub(super) fn focus_window(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The other windows give their handles back first, so the one copy changes in place.
    pub(super) fn change_state<R>(
        &mut self,
        cx: &mut App,
        change: impl FnOnce(&mut State) -> R,
    ) -> R {
        let others = self.windows.others(self.kind);
        if !others.is_empty() {
            let none = Rc::new(State::default());
            for other in &others {
                other.update(cx, |ws, _| ws.state = none.clone()).ok();
            }
        }
        let state = Rc::get_mut(&mut self.state).expect("only windows hold the state");
        let result = change(state);
        for other in &others {
            other.update(cx, |ws, _| ws.state = self.state.clone()).ok();
        }
        result
    }

    #[cfg(test)]
    pub(super) fn open_job_form_when_known(
        &mut self,
        job: Option<crew_core::ids::JobId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.job_form_pending = Some(job);
        self.open_if_known(window, cx);
    }

    #[cfg(test)]
    pub(super) fn open_when_known(
        &mut self,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_pending = Some(thread);
        self.open_if_known(window, cx);
    }

    pub(super) fn open_job_thread_when_known(
        &mut self,
        job: crew_core::ids::JobId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.job_open_pending = Some(job);
        self.open_if_known(window, cx);
    }

    fn open_if_known(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.jump_if_known(window, cx);
        if let Some(query) = self.palette_pending.take() {
            self.open_palette(window, cx);
            if let Some(palette) = self.palette.clone() {
                palette.update(cx, |palette, cx| palette.type_query(&query, window, cx));
            }
        }
        if let Some(session) = &self.terminal_pending
            && self.state.terminal_session(session).is_some()
        {
            let session = session.clone();
            self.terminal_pending = None;
            self.open_terminal(session, window, cx);
        }
        if let Some(job) = self.job_form_pending
            && self.snapshot_seen
            && job.is_none_or(|job| self.state.job(job).is_some())
        {
            self.job_form_pending = None;
            self.open_job_form(job, None, window, cx);
        }
        if let Some(job) = self.job_open_pending
            && let Some(thread) = self.state.job(job).map(|j| j.thread)
        {
            self.job_open_pending = None;
            self.open_pending = Some(thread);
        }
        if let Some(thread) = self.open_pending
            && self.state.thread(thread).is_some()
        {
            self.open_pending = None;
            self.open_thread(thread, window, cx);
            if self.review_pending == Some(thread) {
                self.review_pending = None;
                self.open_review(thread, window, cx);
            }
        }
    }

    pub fn open_thread_id(&self) -> Option<ThreadId> {
        self.nav.thread
    }

    pub(super) fn starting(&self) -> bool {
        self.starting
    }

    fn take_in_events(
        mut events: UnboundedReceiver<ClientEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let mut batch = vec![event];
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                let applied = this.update_in(cx, |this, window, cx| this.apply(batch, window, cx));
                if applied.is_err() {
                    break;
                }
            }
        })
    }

    #[cfg(test)]
    pub(super) fn take_in(
        &mut self,
        events: Vec<ClientEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply(events, window, cx);
    }

    fn apply(&mut self, events: Vec<ClientEvent>, window: &mut Window, cx: &mut Context<Self>) {
        let mut connected = false;
        let mut snapshot = false;
        let mut terminal_gone = false;
        let mut run_ended = false;
        let mut runs_ended = Vec::new();
        let mut removed = Vec::new();
        let mut archived = false;
        let mut touched = Vec::new();
        let mut stale = Vec::new();
        let mut job_runs_ended = Vec::new();
        let mut prs_changed = false;
        let mut usage_changed = false;
        let mut concerns = Concerns::default();
        for event in events {
            concerns.add(&event);
            usage_changed |= matches!(
                event,
                ClientEvent::Msg(crew_proto::ServerMsg::UsageChanged { .. })
            );
            prs_changed |= matches!(
                event,
                ClientEvent::Msg(
                    crew_proto::ServerMsg::ThreadPrChanged { .. }
                        | crew_proto::ServerMsg::Snapshot { .. }
                )
            );
            if let ClientEvent::Msg(msg) = &event {
                touched.extend(touched_thread(msg));
                job_runs_ended.extend(self.job_runs_ending(msg));
            }
            if let ClientEvent::Msg(crew_proto::ServerMsg::ChannelOverviewStale { channel }) =
                &event
            {
                stale.push(*channel);
            }
            // Only crewd saying so closes the open session: a snapshot
            // just after crewd starts may not list it yet.
            if let ClientEvent::Msg(crew_proto::ServerMsg::TerminalSessionRemoved { id }) = &event
                && self.terminal.as_ref().is_some_and(|t| t.session == *id)
            {
                terminal_gone = true;
            }
            if let ClientEvent::Msg(crew_proto::ServerMsg::ProjectRemoved { project }) = &event {
                removed.push(*project);
            }
            if let ClientEvent::Msg(
                crew_proto::ServerMsg::ChannelArchived { channel }
                | crew_proto::ServerMsg::ChannelRestored { channel },
            ) = &event
            {
                stale.push(channel.id);
                archived |= channel.archived_at.is_some();
            }
            if let ClientEvent::Msg(crew_proto::ServerMsg::RunStatus { status, run, .. }) = &event {
                run_ended |= !matches!(status, RunStatus::Queued | RunStatus::Working);
                let was_live = self
                    .state()
                    .run(*run)
                    .is_none_or(|r| matches!(r.status, RunStatus::Queued | RunStatus::Working));
                if matches!(status, RunStatus::Done | RunStatus::Failed) && was_live {
                    runs_ended.push(*run);
                }
            }
            connected |= event == ClientEvent::Connected;
            snapshot |= matches!(
                event,
                ClientEvent::Msg(crew_proto::ServerMsg::Snapshot { .. })
            );
            if let ClientEvent::Msg(crew_proto::ServerMsg::LibrarySkillFile {
                slug, path, ..
            }) = &event
            {
                self.library_skill_file(slug, path, cx);
            }
            if let ClientEvent::Msg(crew_proto::ServerMsg::LibraryUpdatesReady) = &event {
                self.load_library_updates(cx);
            }
            // An edited agent's notice offers to replace the edits instead.
            if let ClientEvent::Msg(crew_proto::ServerMsg::AgentChanged { agent }) = &event
                && self.library_updates.iter().any(|u| u.agent == agent.id)
            {
                self.load_library_updates(cx);
            }
            if let ClientEvent::Msg(crew_proto::ServerMsg::RuntimesChanged { runtimes }) = &event {
                self.runtimes = runtimes.clone();
                self.library_runtimes_changed(cx);
            }
            if let ClientEvent::Msg(
                msg @ (crew_proto::ServerMsg::UpgradeOutput { .. }
                | crew_proto::ServerMsg::UpgradeDone { .. }),
            ) = &event
            {
                self.upgrade_said(msg);
            }
            self.change_state(cx, |state| event.apply_to(state));
        }
        self.tell_windows(&concerns, cx);
        if concerns.steps.iter().any(|t| self.shows_step_of(*t)) {
            cx.notify();
        }
        let open = self.nav.thread;
        if !concerns.wider && !open.is_some_and(|t| concerns.thread(t, &self.state)) {
            return;
        }
        if connected {
            self.load_plan_limits(cx);
            self.load_usage_limits(cx);
            self.load_test_builds(cx);
            usage_changed = true;
            self.watch_runtimes(cx);
            self.prs_checked = None;
            self.check_prs(cx);
        }
        if prs_changed {
            self.settle_cleaned(cx);
        }
        if usage_changed {
            self.load_usage(cx);
        }
        if matches!(
            self.state.connection(),
            Some(ConnectionState::VersionMismatch { .. })
        ) && self.bundled_crewd.is_some()
            && !self.starting
            && !std::mem::replace(&mut self.auto_restarted, true)
        {
            self.service(ServiceAction::AutoRestart, window, cx);
        }
        // Only the first snapshot decides: an empty install starts with
        // the first launch.
        if snapshot && !std::mem::replace(&mut self.snapshot_seen, true) {
            if self.state.projects().is_empty() {
                self.open_first_launch(cx);
            }
            self.page_opened(window, cx);
            self.reopen_windows(window, cx);
            self.preload_all = Some(self.preload_overviews(cx));
        }
        // Today's runs change when one ends, and may have while away.
        if run_ended || snapshot {
            self.refresh_usage(cx);
            self.refresh_history(cx);
        }
        for run in job_runs_ended {
            self.notify_found_run(run, window, cx);
        }
        self.tell_voice(&runs_ended, window, cx);
        self.notify_after(&runs_ended, snapshot, window, cx);
        self.threads_touched(&touched, &stale, snapshot, cx);
        self.channel_touched(&touched, &stale, snapshot);
        self.page_touched(&touched, &stale, snapshot);
        if !removed.is_empty() || archived {
            self.leave_removed(&removed, window, cx);
        }
        self.sync_composer_mode(cx);
        self.sync_settings(window, cx);
        self.sync(cx);
        self.sync_inspector(window, cx);
        self.sync_review_comments(cx);
        self.sync_review_summary(window, cx);
        self.open_if_known(window, cx);
        let open = self.terminal.as_ref().map(|t| t.session.as_str());
        if terminal_gone && open.is_some_and(|id| self.state.terminal_session(id).is_none()) {
            self.close_terminal(cx);
        }
        self.sync_terminal();
        cx.notify();
    }

    /// Whether a channel card or a row of Running tells the thread's latest step.
    fn shows_step_of(&self, thread: ThreadId) -> bool {
        self.running.is_some()
            || self
                .shown_channel()
                .is_some_and(|c| self.state.thread(thread).is_some_and(|t| t.channel == c))
    }

    fn leave_removed(
        &mut self,
        removed: &[ProjectId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for project in removed {
            self.overviews.remove(project);
        }
        if self
            .terminal
            .as_ref()
            .is_some_and(|t| self.state.terminal_session(&t.session).is_none())
        {
            self.close_terminal(cx);
        }
        if self
            .review
            .as_ref()
            .is_some_and(|r| self.state.thread(r.thread).is_none())
        {
            self.drop_review(cx);
        }
        let open = |c: ChannelId| {
            self.state
                .channel(c)
                .is_some_and(|c| c.archived_at.is_none())
        };
        let thread_gone = self
            .nav
            .thread
            .is_some_and(|t| self.state.thread(t).is_none_or(|t| !open(t.channel)));
        let channel_gone = self.nav.channel.is_some_and(|c| !open(c));
        // The archived channel's project first.
        let home = self
            .nav
            .channel
            .and_then(|c| self.state.channel(c))
            .map(|c| c.project);
        let page_gone = self
            .page_project()
            .is_some_and(|p| self.state.project(p).is_none());
        if page_gone {
            self.page = None;
        }
        if thread_gone || channel_gone || page_gone {
            let next = home
                .and_then(|p| self.state.channels(p).first().map(|c| c.id))
                .or_else(|| {
                    self.state
                        .projects()
                        .into_iter()
                        .find_map(|p| self.state.channels(p.id).first().map(|c| c.id))
                });
            match next {
                Some(channel) => self.select_channel(channel, window, cx),
                None => {
                    self.close_thread(cx);
                    self.nav.channel = None;
                    self.nav.drafting = false;
                }
            }
        }
        if self.reply_draft.is_some_and(|d| !self.can_draft_from(d)) {
            self.reply_draft = None;
        }
        if let Some(palette) = self.palette.clone() {
            palette.update(cx, |palette, cx| {
                for project in removed {
                    palette.project_removed(*project, cx);
                }
            });
        }
    }

    /// Reads the open channel's own agents once.
    fn load_channel_agents(&mut self, cx: &mut Context<Self>) {
        let Some(channel) = self.nav.channel else {
            return;
        };
        if self.state.knows_channel_agents(channel) || !self.channel_agents_asked.insert(channel) {
            return;
        }
        self.load_channel_templates(cx);
        let answer = self
            .client
            .request(crew_proto::Request::ChannelAgents { channel });
        cx.spawn(async move |this, cx| {
            let Ok(agents) = answer
                .await
                .and_then(|v| serde_json::from_value::<Vec<AgentId>>(v).map_err(|e| e.to_string()))
            else {
                return;
            };
            this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.set_channel_agents(channel, agents));
                this.sync(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn channel_agents_changed(
        &mut self,
        channel: ChannelId,
        agents: Vec<AgentId>,
        cx: &mut Context<Self>,
    ) {
        self.change_state(cx, |s| s.set_channel_agents(channel, agents));
        self.sync(cx);
    }

    /// A reply that mentions no one goes to it.
    pub(super) fn last_agent(&self) -> Option<String> {
        if let Some(draft) = self.open_draft() {
            return self.state.agent(draft.agent).map(|a| a.spec.name.clone());
        }
        let thread = self.nav.thread?;
        let agents = self.state.agents();
        let known = |agent: AgentId| agents.iter().any(|a| a.id == agent);
        let run = self.state.last_made_run(thread, known)?;
        agents
            .iter()
            .find(|a| a.id == run.agent)
            .map(|a| a.spec.name.clone())
    }

    pub(super) fn sync(&mut self, cx: &mut Context<Self>) {
        if self.kind == Kind::Main {
            self.save_seen(cx);
            self.sync_ui_control(cx);
        }
        self.sync_earlier(cx);
        let project = self
            .nav
            .channel
            .and_then(|c| self.state.channel(c))
            .and_then(|c| self.state.project(c.project))
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let names: Vec<&str> = self
            .state
            .agents()
            .into_iter()
            .map(|a| a.spec.name.as_str())
            .collect();
        super::common::set_agent_names(&names);
        self.load_channel_agents(cx);
        let own = self
            .nav
            .channel
            .map(|c| self.state.channel_agents(c))
            .unwrap_or_default();
        let mut ordered = self.state.agents();
        ordered.sort_by_key(|a| own.iter().position(|id| *id == a.id).unwrap_or(usize::MAX));
        let agents: Vec<MentionAgent> = ordered
            .into_iter()
            .map(|a| MentionAgent {
                id: a.id,
                model: a.spec.model.clone(),
                name: a.spec.name.clone(),
                role: a.spec.role.clone(),
                chip: runtime_chip(&a.spec),
                runtime: a.spec.runtime.clone(),
                status: self.state.agent_status(a.id),
            })
            .collect();
        let live = self
            .nav
            .thread
            .map(|t| self.state.live_runs(t))
            .unwrap_or_default();
        let working: Vec<String> = live
            .iter()
            .filter(|r| r.status == RunStatus::Working)
            .filter_map(|r| self.state.agent(r.agent).map(|a| a.spec.name.clone()))
            .collect();
        let queued = self
            .nav
            .thread
            .and_then(|t| super::folder::queue_hint(&self.state, t));
        let job_thread = self
            .nav
            .thread
            .is_some_and(|t| self.state.thread_job(t).is_some());
        let hint = if self.nav.from_reply {
            self.draft_hint()
        } else if live.is_empty() && job_thread {
            Some(super::job_thread::JOB_HINT.to_string())
        } else if live.is_empty() {
            self.last_agent().map(|name| reply_hint(&name))
        } else {
            let waiting = live
                .iter()
                .filter(|r| r.status == RunStatus::Queued)
                .count();
            queued.or_else(|| working_hint(&working, waiting))
        };
        let busy = self.creating.is_some()
            && match self.draft_key() {
                Some(DraftKey::NewThread(c)) => self.creating == Some(c),
                Some(DraftKey::FromReply(_)) => true,
                _ => false,
            };
        let base = self
            .nav
            .channel
            .and_then(|c| self.state.channel(c))
            .and_then(|c| self.state.project(c.project))
            .map(|p| p.main_branch.clone())
            .unwrap_or_default();
        let reply_to = self.last_agent();
        let models = vec![
            (
                crew_core::agent::Runtime::ClaudeCode,
                super::settings::agents::MODELS
                    .iter()
                    .map(|(id, label)| crew_proto::ModelInfo {
                        id: (*id).into(),
                        label: (*label).into(),
                    })
                    .collect(),
            ),
            (
                crew_core::agent::Runtime::Codex,
                super::settings::agents::models_of(
                    &self.runtimes,
                    &crew_core::agent::Runtime::Codex,
                )
                .to_vec(),
            ),
        ];
        let recent = self.recents.skills.clone();
        let skills_from = self.current_project().and_then(|p| {
            self.skills
                .projects
                .get(&p)
                .filter(|s| s.fetched.is_some())
                .map(|s| (p, s.rev))
        });
        let skills = &self.skills;
        let review_agent = self.reviewing_agent();
        self.composer.update(cx, |composer, cx| {
            composer.set_context(agents, project, hint, cx);
            composer.set_review_agent(review_agent.clone());
            composer.set_busy(busy, cx);
            composer.set_base(base, cx);
            composer.set_skill_context(recent, models, reply_to, cx);
            if composer.skills_from() != skills_from {
                let list = skills_from
                    .and_then(|(p, _)| skills.projects.get(&p))
                    .map(|s| s.list.as_slice())
                    .unwrap_or_default();
                composer.set_skills(skills_from, list, cx);
            }
        });

        if self.kind == Kind::Main {
            self.sync_channel(cx);
            self.sync_page(cx);
            self.sync_thread_summaries(cx);
        }

        let messages = self.nav.thread.map_or(0, |t| self.state.messages(t).len());
        if messages != self.nav.seen_messages {
            self.nav.seen_messages = messages;
            // The scroll handle still measures the content drawn last.
            let scroll = &self.nav.scroll;
            let at_end = near_bottom(scroll.offset().y.as_f32(), scroll.max_offset().y.as_f32());
            if std::mem::take(&mut self.nav.stick_to_bottom) || at_end {
                scroll.scroll_to_bottom();
            }
        }
    }

    pub fn watch_thread(&mut self, thread: ThreadId, cx: &mut App) {
        self.change_state(cx, |s| s.watch(thread));
        self.client.watch_thread(thread);
    }

    /// Unless its own window shows it now.
    pub fn unwatch_thread(&mut self, thread: ThreadId, cx: &mut App) {
        if self.windows.of(thread).is_some() {
            return;
        }
        self.change_state(cx, |s| s.unwatch(thread));
        self.client.unwatch_thread(thread);
    }

    pub(super) fn select_channel(
        &mut self,
        channel: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_main(cx, move |ws, window, cx| {
            ws.select_channel(channel, window, cx)
        }) {
            return;
        }
        self.stash_draft(cx);
        self.close_thread(cx);
        self.page = None;
        self.scheduled = None;
        self.running = None;
        self.nav.drafting = false;
        self.look_at(Some(channel));
        if self.recents.visited_channel(channel) {
            self.save_recents(cx);
        }
        self.reset_channel_view(channel, window, cx);
        self.sync_composer_mode(cx);
        if self.composer_mode() != ComposerMode::Empty {
            // The composer isn't shown, so its shortcuts go to the view.
            self.focus.focus(window, cx);
        }
        self.load_draft(window, cx);
        self.sync(cx);
        cx.notify();
    }

    pub(super) fn open_thread(
        &mut self,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_window_of(thread, cx, move |ws, window, cx| {
            ws.open_thread(thread, window, cx);
        }) {
            return;
        }
        if self.own_thread().is_some() {
            self.composer
                .update(cx, |composer, cx| composer.focus(window, cx));
            return;
        }
        self.stash_draft(cx);
        self.page = None;
        self.scheduled = None;
        self.running = None;
        self.nav
            .thread_viewed
            .insert(thread, super::common::now_ms());
        if self.nav.thread != Some(thread) {
            self.close_thread(cx);
            self.watch_thread(thread, cx);
            self.nav.thread = Some(thread);
            self.channel_view.selected = Some(thread);
            self.nav.seen_messages = 0;
            self.nav.stick_to_bottom = true;
            self.sync_inspector(window, cx);
        }
        self.nav.drafting = false;
        let channel = self.state.thread(thread).map(|t| t.channel);
        self.look_at(channel.or(self.nav.channel));
        if self.recents.opened_thread(thread) {
            self.save_recents(cx);
        }
        self.sync_composer_mode(cx);
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        self.load_draft(window, cx);
        self.sync(cx);
        if let Some(half) = self.half_written.remove(&thread) {
            self.go_on_writing(thread, half, window, cx);
        }
        cx.notify();
    }

    pub(super) fn back_to_channel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let channel = self
            .nav
            .thread
            .and_then(|t| self.state.thread(t))
            .map(|t| t.channel);
        if let Some(channel) = channel {
            self.open_place(Place::Channel(channel), window, cx);
        }
    }

    /// Every way to a thread, channel, agent or project from the palette goes through here.
    pub(super) fn open_place(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let elsewhere = match place {
            Place::Thread(thread) => self.in_window_of(thread, cx, move |ws, window, cx| {
                ws.open_place(place, window, cx);
            }),
            _ => self.in_main(cx, move |ws, window, cx| ws.open_place(place, window, cx)),
        };
        if elsewhere {
            return;
        }
        self.leave_pages(cx);
        match place {
            Place::Thread(thread) => self.open_thread(thread, window, cx),
            Place::Channel(channel) => self.select_channel(channel, window, cx),
            Place::Agent(agent) => {
                if self.state.agent(agent).is_none() {
                    return;
                }
                if self.recents.visited_agent(agent) {
                    self.save_recents(cx);
                }
                self.open_page(super::project_view::PageKind::Agent(agent), window, cx);
            }
            Place::Project(project) => self.open_project_page(project, false, window, cx),
        }
    }

    pub(super) fn leave_pages(&mut self, cx: &mut Context<Self>) {
        self.flush_agent_save(cx);
        self.flush_project_save(cx);
        self.settings = None;
        self.parked_add_project = None;
        self.running = None;
        self.scheduled = None;
        self.drop_review(cx);
        cx.notify();
    }

    /// Off the UI thread, after any write still pending, so none is dropped and the latest lands last.
    pub(super) fn save_seen(&mut self, cx: &mut Context<Self>) {
        let mark = seen_mark(&self.nav);
        if mark == self.seen_saved {
            return;
        }
        self.seen_saved = mark;
        let seen = crate::seen::Seen {
            channels: self.nav.viewed.clone(),
            threads: self.nav.thread_viewed.clone(),
            settled: self.nav.settled.clone(),
            cleaned: self.nav.cleaned.clone(),
        };
        let home = self.conn.crew_home.clone();
        let pending = self.seen_task.take();
        self.seen_task = Some(cx.background_executor().spawn(async move {
            if let Some(pending) = pending {
                pending.await;
            }
            if let Err(e) = seen.save(&home) {
                eprintln!("crew: couldn't save what you read: {e}");
            }
        }));
    }

    pub(super) fn save_recents(&mut self, cx: &mut Context<Self>) {
        let recents = self.recents.clone();
        let home = self.conn.crew_home.clone();
        let pending = self.recents_task.take();
        self.recents_task = Some(cx.background_executor().spawn(async move {
            if let Some(pending) = pending {
                pending.await;
            }
            if let Err(e) = recents.save(&home) {
                eprintln!("crew: couldn't save recent places: {e}");
            }
        }));
    }

    pub(super) fn new_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main(cx, move |ws, window, cx| ws.new_thread(window, cx)) {
            return;
        }
        if self.nav.channel.is_none() {
            return;
        }
        self.stash_draft(cx);
        self.close_thread(cx);
        self.nav.drafting = true;
        self.sync_composer_mode(cx);
        // A new thread starts as a task: a review named elsewhere, or
        // in another channel, doesn't carry over.
        self.composer.update(cx, |composer, cx| {
            composer.forget_review(window, cx);
            composer.focus(window, cx);
        });
        self.load_draft(window, cx);
        self.sync(cx);
        cx.notify();
    }

    pub(super) fn cancel_new_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.nav.drafting || self.creating.is_some() {
            return;
        }
        if let Some(channel) = self.nav.channel {
            self.drafts.remove(&DraftKey::NewThread(channel));
        }
        self.composer.update(cx, |composer, cx| {
            composer.set_text("", window, cx);
            super::attach::discard(composer.take_files());
        });
        self.nav.drafting = false;
        self.sync_composer_mode(cx);
        self.focus.focus(window, cx);
        self.sync(cx);
        cx.notify();
    }

    pub(super) fn composer_mode(&self) -> ComposerMode {
        if self.nav.from_reply {
            return ComposerMode::FromReply;
        }
        match (self.nav.thread, self.nav.channel) {
            (Some(_), _) => ComposerMode::Reply,
            (None, Some(channel)) if self.channel_is_empty(channel) => ComposerMode::Empty,
            (None, Some(_)) if self.nav.drafting => ComposerMode::NewThread,
            _ => ComposerMode::Reply,
        }
    }

    /// Archived or not.
    pub(super) fn channel_is_empty(&self, channel: ChannelId) -> bool {
        self.state.channel(channel).is_some()
            && self.state.threads_with_archived(channel).is_empty()
    }

    /// A first message you were writing in an empty channel that gets a thread meanwhile stays.
    pub(super) fn sync_composer_mode(&mut self, cx: &mut Context<Self>) {
        let was = self.composer.read(cx).mode();
        let mut mode = self.composer_mode();
        if was == ComposerMode::Empty
            && mode == ComposerMode::Reply
            && self.nav.thread.is_none()
            && self.terminal.is_none()
            && {
                let composer = self.composer.read(cx);
                !composer.text(cx).trim().is_empty() || !composer.files().is_empty()
            }
        {
            self.nav.drafting = true;
            mode = ComposerMode::NewThread;
        }
        self.composer
            .update(cx, |composer, cx| composer.set_mode(mode, cx));
    }

    pub(super) fn draft_key(&self) -> Option<DraftKey> {
        if let Some(draft) = self.open_draft() {
            return Some(DraftKey::FromReply(draft.message));
        }
        match (self.nav.thread, self.nav.channel) {
            (Some(thread), _) => Some(DraftKey::Thread(thread)),
            (None, Some(channel))
                if self.nav.drafting
                    || (self.terminal.is_none() && self.channel_is_empty(channel)) =>
            {
                Some(DraftKey::NewThread(channel))
            }
            _ => None,
        }
    }

    pub(super) fn take_unsent(&mut self, thread: ThreadId) -> Unsent {
        let key = DraftKey::Thread(thread);
        let repos: Vec<String> = self
            .repo_messages
            .keys()
            .filter(|(t, _)| *t == thread)
            .map(|(_, repo)| repo.clone())
            .collect();
        Unsent {
            text: self.drafts.remove(&key),
            picked: self.draft_picks.remove(&key),
            files: self.draft_files.remove(&key).unwrap_or_default(),
            commit: self.commit_messages.remove(&thread),
            repos: repos
                .into_iter()
                .filter_map(|repo| {
                    let saved = self.repo_messages.remove(&(thread, repo.clone()))?;
                    Some((repo, saved))
                })
                .collect(),
            viewed: self.viewed.remove(&thread),
            half: self.half_written.remove(&thread),
        }
    }

    pub(super) fn keep_unsent(&mut self, thread: ThreadId, unsent: Unsent) {
        let key = DraftKey::Thread(thread);
        self.drafts.extend(unsent.text.map(|t| (key, t)));
        self.draft_picks.extend(unsent.picked.map(|p| (key, p)));
        if !unsent.files.is_empty() {
            self.draft_files.insert(key, unsent.files);
        }
        self.commit_messages
            .extend(unsent.commit.map(|m| (thread, m)));
        self.repo_messages
            .extend(unsent.repos.into_iter().map(|(r, m)| ((thread, r), m)));
        self.viewed.extend(unsent.viewed.map(|v| (thread, v)));
        self.half_written.extend(unsent.half.map(|h| (thread, h)));
    }

    pub(super) fn stash_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.draft_key() {
            match self.composer.read(cx).picked() {
                Some(picked) => self.draft_picks.insert(key, picked),
                None => self.draft_picks.remove(&key),
            };
            let files = self.composer.read(cx).files().to_vec();
            if !files.is_empty() {
                self.draft_files.insert(key, files);
            }
            let text = self.composer.read(cx).text(cx);
            if text.is_empty() {
                self.drafts.remove(&key);
            } else {
                self.drafts.insert(key, text);
            }
        }
    }

    pub(super) fn load_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.draft_key();
        let text = key
            .and_then(|key| self.drafts.remove(&key))
            .unwrap_or_default();
        let picked = key.and_then(|key| self.draft_picks.remove(&key));
        let files = key
            .and_then(|key| self.draft_files.remove(&key))
            .unwrap_or_default();
        self.composer.update(cx, |composer, cx| {
            composer.set_text(&text, window, cx);
            composer.set_files(files, cx);
            if let Some(picked) = picked {
                composer.restore_pick(picked, window, cx);
            }
        });
    }

    /// crewd took the message sent from `key`: its skill leads Recent.
    fn sent(
        &mut self,
        key: DraftKey,
        skill_key: Option<String>,
        files: Vec<AttachedFile>,
        cx: &mut Context<Self>,
    ) {
        self.sent_picks.remove(&key);
        super::attach::discard(files);
        if let Some(used) = skill_key
            && self.recents.used_skill(&used)
        {
            self.save_recents(cx);
            self.sync(cx);
        }
    }

    /// Unless you have written something else there since. Whether files came
    /// back into the message box.
    fn restore_draft(
        &mut self,
        key: DraftKey,
        text: String,
        files: Vec<AttachedFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.draft_key() == Some(key) {
            let empty = {
                let composer = self.composer.read(cx);
                composer.text(cx).trim().is_empty()
                    && composer.skill().is_none()
                    && composer.files().is_empty()
            };
            if empty {
                let picked = self.sent_picks.remove(&key);
                let with_files = !files.is_empty();
                self.composer.update(cx, |composer, cx| {
                    composer.set_text(&text, window, cx);
                    composer.set_files(files, cx);
                    if let Some(picked) = picked {
                        composer.restore_pick(picked, window, cx);
                    }
                });
                return with_files;
            }
        } else {
            self.drafts.entry(key).or_insert(text);
            if let Some(picked) = self.sent_picks.remove(&key) {
                self.draft_picks.entry(key).or_insert(picked);
            }
            self.draft_files.entry(key).or_insert(files);
        }
        false
    }

    /// Into the thread's message box, after what is there.
    pub(super) fn put_back(
        &mut self,
        thread: ThreadId,
        text: String,
        files: Vec<AttachedFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.windows.of(thread).is_some() && self.own_thread() != Some(thread) {
            self.with_window_of(thread, cx, move |ws, window, cx| {
                ws.put_back(thread, text, files, window, cx);
            });
            return;
        }
        let key = DraftKey::Thread(thread);
        if self.draft_key() == Some(key) {
            let text = joined(&self.composer.read(cx).text(cx), &text);
            self.composer.update(cx, |composer, cx| {
                composer.set_text(&text, window, cx);
                composer.add_files(files, cx);
                composer.focus(window, cx);
            });
        } else {
            self.draft_files.entry(key).or_default().extend(files);
            self.add_to_draft(key, &text);
        }
    }

    fn add_to_draft(&mut self, key: DraftKey, text: &str) {
        let draft = self.drafts.entry(key).or_default();
        *draft = joined(draft, text);
    }

    /// The message box shows something else from now on: what was said and not sent stays with
    /// its thread.
    pub(super) fn leave_voice(&mut self, cx: &mut App) {
        let place = self.composer.entity_id();
        let said = self.voice.update(cx, |voice, cx| voice.leave(place, cx));
        if let (Some(thread), Some(said)) = (self.nav.thread, said) {
            self.add_to_draft(DraftKey::Thread(thread), &said);
        }
    }

    pub(super) fn leave_for_terminal(&mut self, cx: &mut Context<Self>) {
        self.stash_draft(cx);
        self.close_thread(cx);
        self.page = None;
        self.scheduled = None;
        self.running = None;
        self.nav.drafting = false;
        self.look_at(None);
        self.sync(cx);
    }

    fn can_draft_from(&self, draft: super::from_reply::ReplyDraft) -> bool {
        self.state.thread(draft.thread).is_some()
            && self
                .state
                .channel(draft.channel)
                .is_some_and(|c| c.archived_at.is_none())
    }

    /// A draft you wrote nothing in goes when you leave it.
    fn leave_reply_draft(&mut self) {
        if !std::mem::take(&mut self.nav.from_reply) || self.creating.is_some() {
            return;
        }
        self.reply_draft = self.reply_draft.filter(|draft| {
            let key = DraftKey::FromReply(draft.message);
            self.drafts.contains_key(&key)
                || self.draft_picks.contains_key(&key)
                || self.draft_files.get(&key).is_some_and(|f| !f.is_empty())
        });
    }

    pub(super) fn close_thread(&mut self, cx: &mut App) {
        self.leave_voice(cx);
        self.leave_reply_draft();
        self.close_terminal(cx);
        self.drop_review(cx);
        if let Some(open) = self.nav.thread.take() {
            self.nav.thread_viewed.insert(open, super::common::now_ms());
            self.unwatch_thread(open, cx);
            self.inspector.reset();
            self.context.close();
            self.job_run_shown = None;
            self.editing = None;
        }
        self.queued_edit = None;
        self.hovered_queued = None;
    }

    pub(super) fn look_at(&mut self, channel: Option<ChannelId>) {
        let now = super::common::now_ms();
        if let Some(left) = self.nav.channel {
            self.nav.viewed.insert(left, now);
        }
        if let Some(channel) = channel {
            self.nav.viewed.insert(channel, now);
        }
        self.nav.channel = channel;
    }

    /// A new thread opens when crewd made it, if you are still on its draft.
    fn send(
        &mut self,
        out: super::composer::Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(key) = self.draft_key() {
            self.send_from(key, out, window, cx);
        }
    }

    /// The main window sends for all: it outlives the others, so a message crewd refuses comes
    /// back even if its window closed meanwhile.
    pub(super) fn send_from(
        &mut self,
        key: DraftKey,
        out: super::composer::Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind != Kind::Main {
            self.by_main(cx, move |main, window, cx| {
                main.send_from(key, out, window, cx);
            });
            return;
        }
        let client = self.client.clone();
        let super::composer::Outgoing {
            text,
            skill,
            model_override,
            skill_key,
            picked,
            files,
            spoken,
        } = out;
        // Kept until crewd takes the message, to put back if it doesn't.
        match picked {
            Some(picked) => self.sent_picks.insert(key, *picked),
            None => self.sent_picks.remove(&key),
        };
        let first_file = files.first().map(|f| f.name.clone());
        let attachments: Vec<_> = files.iter().map(|f| f.path.clone()).collect();
        match key {
            DraftKey::NewThread(channel) => {
                if self.creating.is_some() {
                    return;
                }
                self.creating = Some(channel);
                // The thread may land before its answer: stay on its draft.
                self.nav.drafting = true;
                self.sync_composer_mode(cx);
                self.sync(cx);
                let title = first_title(&text, skill.as_ref(), first_file);
                self.spawn_request(window, cx, async move |this, cx| {
                    let made = client
                        .request(Request::CreateThread {
                            channel,
                            title,
                            first_line: true,
                        })
                        .await
                        .and_then(|v| {
                            serde_json::from_value::<ThreadId>(v).map_err(|e| e.to_string())
                        });
                    let still_here = this
                        .update_in(cx, |this, window, cx| {
                            this.creating = None;
                            let here = this.draft_key() == Some(key);
                            if let (Ok(thread), true) = (&made, here) {
                                this.open_thread(*thread, window, cx);
                            }
                            this.sync(cx);
                            here
                        })
                        .unwrap_or(false);
                    let thread = match made {
                        Ok(thread) => thread,
                        Err(e) => return Err((e, Some((key, text, files)))),
                    };
                    let posted = client
                        .request(Request::PostMessage {
                            thread,
                            body: text.clone(),
                            skill: skill.clone(),
                            model_override: model_override.clone(),
                            attachments,
                        })
                        .await;
                    let back = if still_here {
                        DraftKey::Thread(thread)
                    } else {
                        key
                    };
                    if let Err(e) = posted {
                        this.update(cx, |this, _| {
                            if let Some(picked) = this.sent_picks.remove(&key) {
                                this.sent_picks.insert(back, picked);
                            }
                        })
                        .ok();
                        return Err((e, Some((back, text, files))));
                    }
                    this.update(cx, |this, cx| this.sent(key, skill_key, files, cx))
                        .ok();
                    Ok(())
                });
            }
            DraftKey::FromReply(message) => {
                if self.creating.is_some() {
                    return;
                }
                self.creating = self.nav.channel;
                self.sync(cx);
                let title = first_title(&text, skill.as_ref(), first_file);
                self.spawn_request(window, cx, async move |this, cx| {
                    let made = client
                        .request(Request::StartFromReply {
                            message,
                            title,
                            body: text.clone(),
                            skill,
                            model_override,
                            attachments,
                        })
                        .await
                        .and_then(|v| {
                            serde_json::from_value::<ThreadId>(v).map_err(|e| e.to_string())
                        });
                    this.update_in(cx, |this, window, cx| {
                        this.creating = None;
                        let Ok(thread) = &made else {
                            this.sync(cx);
                            return;
                        };
                        if this.draft_key() == Some(key) {
                            this.open_thread(*thread, window, cx);
                        }
                        if this.reply_draft.is_some_and(|d| d.message == message) {
                            this.reply_draft = None;
                        }
                        this.sync(cx);
                        cx.notify();
                    })
                    .ok();
                    if let Err(e) = made {
                        return Err((e, Some((key, text, files))));
                    }
                    this.update(cx, |this, cx| this.sent(key, skill_key, files, cx))
                        .ok();
                    Ok(())
                });
            }
            DraftKey::Thread(thread) => {
                self.spawn_request(window, cx, async move |this, cx| {
                    let posted = client
                        .request(Request::PostMessage {
                            thread,
                            body: text.clone(),
                            skill: skill.clone(),
                            model_override: model_override.clone(),
                            attachments,
                        })
                        .await;
                    let id = match posted {
                        Ok(id) => id,
                        Err(e) => return Err((e, Some((key, text, files)))),
                    };
                    this.update(cx, |this, cx| {
                        if spoken && let Ok(id) = serde_json::from_value(id) {
                            this.voice.update(cx, |v, cx| v.mark_spoken(id, cx));
                        }
                        this.sent(key, skill_key, files, cx);
                    })
                    .ok();
                    Ok(())
                });
            }
        }
    }

    pub(super) fn stop_run(&mut self, run: RunId, window: &mut Window, cx: &mut Context<Self>) {
        self.request(Request::StopRun { run }, window, cx);
    }

    /// Sent once until crewd answers.
    pub(super) fn stop_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stopping_all {
            return;
        }
        self.stopping_all = true;
        let answer = self.client.request(Request::StopAll);
        self.spawn_request(window, cx, async move |this, cx| {
            let result = answer.await.map(drop);
            this.update(cx, |this, cx| {
                this.stopping_all = false;
                cx.notify();
            })
            .ok();
            result.map_err(|e| (e, None))
        });
        cx.notify();
    }

    /// crewd keeps them in memory, so a fresh one has none until a run reports.
    fn load_plan_limits(&mut self, cx: &mut Context<Self>) {
        let asked_at = crate::ui::common::now_ms();
        let answer = self.client.request(Request::PlanLimits);
        cx.spawn(async move |this, cx| {
            let Ok(reports) = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<crew_proto::RuntimeLimits>>(v)
                    .map_err(|e| e.to_string())
            }) else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.replace_plan_limits(reports, asked_at));
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_usage_limits(&mut self, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::UsageLimits);
        cx.spawn(async move |this, cx| {
            let Ok(view) = answer.await.and_then(|v| {
                serde_json::from_value::<crew_proto::UsageLimitsView>(v).map_err(|e| e.to_string())
            }) else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.change_state(cx, |s| s.set_usage_limits(view));
                cx.notify();
            });
        })
        .detach();
    }

    /// A new connection starts over.
    fn watch_runtimes(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        self.runtimes_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let answer = client.request(Request::Runtimes).await;
                let runtimes = answer.and_then(|v| {
                    serde_json::from_value::<Vec<RuntimeInfo>>(v).map_err(|e| e.to_string())
                });
                // A failed ask keeps what was known; the next one may work.
                match runtimes {
                    Ok(runtimes) => {
                        let kept = this.update(cx, |this, cx| {
                            this.runtimes = merge_runtimes(&this.runtimes, runtimes);
                            this.library_runtimes_changed(cx);
                            this.add_starters(cx);
                            cx.notify();
                        });
                        if kept.is_err() {
                            break;
                        }
                    }
                    Err(e) => eprintln!("crew: couldn't ask which agent CLIs are ready: {e}"),
                }
                cx.background_executor().timer(RUNTIMES_EVERY).await;
            }
        }));
    }

    pub(super) fn focus_workspace(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn check_prs(&mut self, cx: &mut Context<Self>) {
        if self.prs_checked.is_some_and(|at| at.elapsed() < PRS_EVERY) {
            return;
        }
        self.prs_checked = Some(std::time::Instant::now());
        let answer = self.client.request(Request::CheckPrs);
        cx.background_spawn(async move {
            // crewd tries again by itself; nothing to show.
            let _ = answer.await;
        })
        .detach();
    }

    fn sync_ui_control(&mut self, cx: &mut Context<Self>) {
        let on = self.state.control();
        if on == self.ui_control.is_some() {
            return;
        }
        self.ui_control = None;
        if on {
            let path = crate::ui_control::socket_path(&self.conn.crew_home);
            match crate::ui_control::start(path, self.windows.clone(), cx) {
                Ok(listening) => self.ui_control = Some(listening),
                Err(e) => eprintln!("crew: couldn't open the control socket: {e}"),
            }
        }
    }

    fn reviewing_agent(&self) -> Option<String> {
        let state = &self.state;
        let project = self
            .nav
            .channel
            .and_then(|c| state.channel(c))
            .map(|c| c.project);
        let last = state
            .all_runs()
            .filter(|r| {
                !r.compact && project.is_some() && state.thread_project(r.thread) == project
            })
            .max_by_key(|r| r.started_at)
            .and_then(|r| state.agent(r.agent))
            .map(|a| a.spec.name.clone());
        let agents = state.agents();
        last.or_else(|| {
            agents
                .iter()
                .find(|a| a.spec.permission_mode == crew_core::agent::PermissionMode::ReadOnly)
                .or(agents.first())
                .map(|a| a.spec.name.clone())
        })
    }

    fn look_up_pr(&mut self, pr: String, cx: &mut Context<Self>) {
        let Some(channel) = self.nav.channel else {
            return;
        };
        let answer = self.client.request(Request::LookUpPr {
            channel,
            pr: pr.clone(),
        });
        let composer = self.composer.clone();
        cx.spawn(async move |_, cx| {
            let found = answer.await.and_then(|v| {
                serde_json::from_value::<crew_proto::PrLookup>(v).map_err(|e| e.to_string())
            });
            composer.update(cx, |composer, cx| composer.set_lookup(&pr, found, cx));
        })
        .detach();
    }

    fn start_review(
        &mut self,
        pr: String,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(channel) = self.nav.channel else {
            return;
        };
        if self.creating.is_some() {
            return;
        }
        self.creating = Some(channel);
        // Busy at once: the button says it is starting.
        self.sync(cx);
        let answer = self.client.request(Request::StartReview {
            channel,
            pr,
            message,
        });
        self.spawn_request(window, cx, async move |this, cx| {
            let made = answer
                .await
                .and_then(|v| serde_json::from_value::<ThreadId>(v).map_err(|e| e.to_string()));
            this.update_in(cx, |this, window, cx| {
                this.creating = None;
                if let Ok(thread) = &made {
                    this.composer
                        .update(cx, |composer, cx| composer.reset_review(window, cx));
                    this.open_thread(*thread, window, cx);
                }
                this.sync(cx);
            })
            .ok();
            made.map(drop).map_err(|e| (e, None))
        });
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn composer_can_start(&self, cx: &App) -> bool {
        self.composer.read(cx).can_start(cx)
    }

    /// Once per cleanup, even one from while the app was closed; unsettling afterwards sticks.
    fn settle_cleaned(&mut self, cx: &mut Context<Self>) {
        let new: Vec<(ThreadId, i64)> = self
            .state
            .cleanups()
            .into_iter()
            .filter(|(thread, at)| self.nav.cleaned.get(thread).is_none_or(|seen| at > seen))
            .collect();
        for (thread, at) in new {
            self.nav.cleaned.insert(thread, at);
            self.settle_thread(thread, true, cx);
        }
    }

    #[cfg(test)]
    pub(super) fn forget_pr_check(&mut self) {
        self.prs_checked = None;
    }

    pub(super) fn request(&mut self, req: Request, window: &mut Window, cx: &mut Context<Self>) {
        let answer = self.client.request(req);
        self.spawn_request(window, cx, async move |_, _| {
            answer.await.map(drop).map_err(|e| (e, None))
        });
    }

    /// It shows at once and stays until crewd reports it, so quick clicks build on each other.
    pub(super) fn send_channel_handoff(
        &mut self,
        channel: ChannelId,
        (policy, budget): Handoff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_state(cx, |s| s.expect_channel_handoff(channel, (policy, budget)));
        let answer = self.client.request(Request::SetChannelHandoff {
            channel,
            policy,
            budget,
        });
        self.spawn_request(window, cx, async move |this, cx| {
            let result = answer.await.map(drop);
            if result.is_err() {
                this.update(cx, |this, cx| {
                    this.change_state(cx, |s| s.drop_channel_handoff(channel));
                    cx.notify();
                })
                .ok();
            }
            result.map_err(|e| (e, None))
        });
        cx.notify();
    }

    pub(super) fn send_thread_handoff(
        &mut self,
        thread: ThreadId,
        (policy, budget): Handoff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_state(cx, |s| s.expect_thread_handoff(thread, (policy, budget)));
        let answer = self.client.request(Request::SetThreadHandoff {
            thread,
            policy,
            budget,
        });
        let (windows, kind) = (self.windows.clone(), self.kind);
        self.spawn_request(window, cx, async move |_, cx| {
            let result = answer.await.map(drop);
            if result.is_err() {
                windows.answer(kind, cx, move |this, _, cx| {
                    this.change_state(cx, |s| s.drop_thread_handoff(thread));
                    cx.notify();
                });
            }
            result.map_err(|e| (e, None))
        });
        cx.notify();
    }

    /// An error is shown, and its text and files, if any, go back to the draft it came from.
    pub(super) fn spawn_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(
            WeakEntity<Self>,
            &mut AsyncWindowContext,
        )
            -> Result<(), (String, Option<(DraftKey, String, Vec<AttachedFile>)>)>
        + 'static,
    ) {
        let id = self.next_request;
        self.next_request += 1;
        let (windows, kind) = (self.windows.clone(), self.kind);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = work(this.clone(), cx).await;
            if let Err((error, draft)) = result {
                windows.answer(kind, cx, move |this, window, cx| {
                    this.request_failed(error, draft, window, cx);
                });
            }
            this.update(cx, |this, _| this.requests.remove(&id)).ok();
        });
        match self.kind {
            Kind::Main => drop(self.requests.insert(id, task)),
            // Its window may close first.
            Kind::Thread(_) => task.detach(),
        }
    }

    fn request_failed(
        &mut self,
        error: String,
        draft: Option<(DraftKey, String, Vec<AttachedFile>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((key @ DraftKey::Thread(thread), ..)) = draft
            && self.windows.of(thread).is_some()
            && self.kind == Kind::Main
        {
            let picked = self.sent_picks.remove(&key);
            self.with_window_of(thread, cx, move |ws, window, cx| {
                ws.sent_picks.extend(picked.map(|p| (key, p)));
                ws.request_failed(error, draft, window, cx);
            });
            return;
        }
        if let Some((key, text, files)) = draft
            && self.restore_draft(key, text, files, window, cx)
        {
            self.last_error = Some(error.clone().into());
            self.composer.update(cx, |composer, cx| {
                composer.set_file_error(Some(error), cx);
            });
        } else {
            self.show_error(error, window, cx);
        }
    }

    pub(super) fn show_error(
        &mut self,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hidden = self.kind == Kind::Main && self.windows.main_hidden();
        if hidden && let Some(thread) = self.windows.shown().first() {
            self.with_window_of(*thread, cx, |ws, window, cx| {
                ws.show_error(error, window, cx);
            });
            return;
        }
        self.last_error = Some(error.clone().into());
        window.push_notification(Notification::error(error), cx);
    }

    /// Shows what crewd said, when a request answers with a sentence.
    pub(super) fn show_notice(
        &mut self,
        said: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = said.as_str() else {
            return;
        };
        self.last_notice = Some(text.to_string().into());
        window.push_notification(Notification::info(text.to_string()), cx);
    }
}

fn joined(before: &str, text: &str) -> String {
    if before.trim().is_empty() {
        text.to_string()
    } else if text.trim().is_empty() {
        before.to_string()
    } else {
        format!("{before}\n\n{text}")
    }
}

fn touched_thread(msg: &crew_proto::ServerMsg) -> Option<ThreadId> {
    use crew_proto::ServerMsg;
    match msg {
        ServerMsg::Message { thread, .. }
        | ServerMsg::MessageRemoved { thread, .. }
        | ServerMsg::RunRemoved { thread, .. }
        | ServerMsg::RunStatus { thread, .. }
        | ServerMsg::Approval { thread, .. } => Some(*thread),
        ServerMsg::ThreadCreated { thread, .. } | ServerMsg::ThreadChanged { thread } => {
            Some(thread.id)
        }
        _ => None,
    }
}

fn first_title(
    text: &str,
    skill: Option<&crew_proto::SkillRef>,
    first_file: Option<String>,
) -> String {
    match skill {
        Some(skill) if text.trim().is_empty() => format!("/{}", skill.name),
        None if text.trim().is_empty() => thread_title(&first_file.unwrap_or_default()),
        _ => thread_title(text),
    }
}

/// A thread's title from its first message: the first line, at most
/// [`TITLE_MAX`] characters, ending in "…" when cut.
pub fn thread_title(text: &str) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim();
    if line.chars().count() <= TITLE_MAX {
        return line.to_string();
    }
    let cut: String = line.chars().take(TITLE_MAX - 1).collect();
    format!("{}…", cut.trim_end())
}

/// `offset` is negative as content moves up.
pub(super) fn near_bottom(offset: f32, max: f32) -> bool {
    -offset >= max - NEAR_BOTTOM
}

#[derive(Default)]
pub(super) struct StartupHooks {
    open_thread: Option<ThreadId>,
    review: Option<ThreadId>,
    running: bool,
    scheduled: bool,
    settings: Option<Page>,
    terminal: Option<String>,
    palette: Option<String>,
    setting: Option<(String, Option<String>)>,
    job_form: Option<Option<crew_core::ids::JobId>>,
}

/// `CREW_APP_OPEN_THREAD` and
/// `CREW_APP_SHOW=diff:<thread>|running|scheduled|terminal:<session>|palette:<query>|job-form[:<job>]`,
/// in debug builds only.
fn dev_hooks() -> StartupHooks {
    #[cfg(debug_assertions)]
    {
        let hooks = super::dev_hooks::read(|k| std::env::var(k).ok());
        StartupHooks {
            open_thread: hooks.open_thread,
            review: hooks.review,
            running: hooks.running,
            scheduled: hooks.scheduled,
            settings: hooks.settings,
            terminal: hooks.terminal,
            palette: hooks.palette,
            setting: hooks.setting,
            job_form: hooks.job_form,
        }
    }
    #[cfg(not(debug_assertions))]
    {
        StartupHooks::default()
    }
}

fn reply_hint(name: &str) -> String {
    format!("Replying to {name}. Type @ to bring in someone else, / for a skill.")
}

fn working_hint(names: &[String], queued: usize) -> Option<String> {
    match names {
        [] => None,
        [one] if queued > 0 => Some(format!(
            "{one} is working · {queued} queued. New messages to @{one} queue after them."
        )),
        [one] => Some(format!(
            "{one} is working. Replies without @{one} become context for its next turn."
        )),
        [rest @ .., last] => Some(format!(
            "{} and {last} are working. Replies without an @mention become context for their next turns.",
            rest.join(", ")
        )),
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        super::common::test_motion::RENDERS
            .with(|r| *r.borrow_mut().entry(cx.entity_id()).or_default() += 1);
        // A dimmed list, or the switch's tip, which lies over the first rows.
        let covered = self.sidebar.menu_open
            || self.sidebar.switch_hovered
            || self.composer_mode() == super::composer::ComposerMode::NewThread;
        super::overlay::begin(!covered, window);
        self.tell_voice_what_shows(cx);
        self.window_width = window.viewport_size().width;
        let wide = self.wide();
        let lights = crate::app::traffic_lights();
        if self.traffic_lights != Some(lights) {
            self.traffic_lights = Some(lights);
            window.set_traffic_light_position(lights);
        }
        // A job's panel shows whenever the window is wide; narrower, the
        // header's toggle opens it.
        let job_thread = self
            .nav
            .thread
            .is_some_and(|t| self.state.thread_job(t).is_some());
        self.inspector_shown = if self.kind != Kind::Main {
            self.inspector_open == Some(true)
        } else if job_thread {
            wide || self.inspector_open == Some(true)
        } else {
            self.inspector_open.unwrap_or(wide)
        };
        if self.kind == Kind::Main {
            self.refresh_channel_rows(cx);
            self.refresh_sidebars(cx);
        }
        let title_bar = match self.own_thread() {
            Some(thread) if self.review.is_none() => self.render_own_title_bar(thread, cx),
            _ => self
                .render_title_bar(window.viewport_size().width, cx)
                .into_any_element(),
        };
        let root = div().id("workspace");
        self.add_project_drop_target(root, cx)
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &NewThread, window, cx| this.new_thread(window, cx)))
            .on_action(
                cx.listener(|this, _: &ApproveLatest, window, cx| this.approve_latest(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &RenameThread, window, cx| this.rename_selected(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ArchiveThread, window, cx| {
                    this.archive_selected(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &CompactContext, window, cx| {
                    this.compact_context(window, cx)
                }),
            )
            .when(self.closes_by_key(), |root| {
                root.on_action(
                    cx.listener(|this, _: &CloseWindow, window, cx| this.close_window(window, cx)),
                )
            })
            .when(self.thread_to_move_out().is_some(), |root| {
                root.on_action(cx.listener(|this, _: &OpenInWindow, window, cx| {
                    if !window.has_active_dialog(cx)
                        && let Some(thread) = this.thread_to_move_out()
                    {
                        this.open_in_window(thread, window, cx);
                    }
                }))
            })
            .on_action(cx.listener(|this, _: &StartFresh, window, cx| this.start_fresh(window, cx)))
            .on_action(cx.listener(|this, _: &StopAll, window, cx| this.stop_all(window, cx)))
            .on_action(
                cx.listener(|this, _: &ShowRunning, window, cx| this.show_running(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowUsage, window, cx| this.show_usage(window, cx)))
            .on_action(
                cx.listener(|this, _: &ShowThreads, window, cx| this.show_threads(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &BackToChannel, window, cx| this.back_to_channel(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowScheduled, window, cx| this.show_scheduled(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewScheduledJob, window, cx| {
                this.open_job_form(None, None, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &TryPrsTogether, window, cx| this.try_prs_here(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &AddProject, window, cx| this.open_add_project(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Speak, window, cx| this.speak(window, cx)))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                if event.keystroke.key == "v" {
                    this.speak_key_up(cx);
                }
            }))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                if !event.modifiers.control {
                    this.speak_key_up(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Search, window, cx| this.open_palette(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(Page::General, window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(color("bg-100"))
            .text_color(color("text-primary"))
            .font_family(ui_family())
            .text_size(scale::text(13.))
            .font_weight(weight(FontWeight::NORMAL))
            .line_height(scale::relative_line())
            .child(title_bar)
            .child(if self.settings.is_some() {
                self.render_settings(cx)
            } else if self.running.is_some() {
                self.render_running(cx)
            } else if self.review.is_some() {
                self.render_review(cx)
            } else if self.scheduled.is_some() {
                self.render_scheduled(cx)
            } else if self.first_launch.is_some() && self.inspector_connected() {
                self.render_first_launch(cx)
            } else {
                self.render_body(cx)
            })
            .children((self.kind == Kind::Main).then(|| self.render_status_bar(cx)))
    }
}

impl Workspace {
    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .children((self.kind == Kind::Main).then(|| self.render_sidebar(cx)))
            .child(
                div()
                    .id("main")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.render_main(cx)),
            )
            .children(
                self.inspector_thread()
                    .filter(|_| self.inspector_shown)
                    .map(|t| match self.state.thread_job(t).map(|j| j.id) {
                        Some(job) if self.job_run_shown.is_none() => {
                            self.render_job_panel(job, cx).into_any_element()
                        }
                        _ => self.render_inspector(t, cx).into_any_element(),
                    }),
            )
            .into_any_element()
    }
}

impl Workspace {
    pub(super) fn wide(&self) -> bool {
        self.window_width >= scale::chrome(INSPECTOR_MIN_WINDOW)
    }

    pub(super) fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.inspector_open = Some(!self.inspector_shown);
        cx.notify();
    }

    pub(super) fn inspector_connected(&self) -> bool {
        matches!(
            self.state.connection(),
            Some(ConnectionState::Connected | ConnectionState::Reconnecting)
        )
    }

    fn show_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main(cx, move |ws, window, cx| ws.show_threads(window, cx)) {
            return;
        }
        self.close_settings(window, cx);
        self.close_running(window, cx);
        if self.scheduled.take().is_some() {
            cx.notify();
        }
    }

    fn inspector_thread(&self) -> Option<ThreadId> {
        let shown = self.inspector_connected();
        self.nav
            .thread
            .filter(|t| shown && self.state.thread(*t).is_some())
    }

    fn render_main(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.state.connection() {
            None => div().into_any_element(),
            Some(ConnectionState::Connected | ConnectionState::Reconnecting) => {
                if self.terminal.is_some() {
                    return self.render_terminal(cx);
                }
                match self.page.as_ref().map(|p| p.kind) {
                    Some(super::project_view::PageKind::Project(p)) => {
                        return self.render_project_page(p, cx);
                    }
                    Some(super::project_view::PageKind::Agent(a)) => {
                        return self.render_agent_page(a, cx);
                    }
                    None => {}
                }
                if let Some(draft) = self.open_draft() {
                    return self.render_reply_draft(draft, cx);
                }
                match (self.nav.thread, self.nav.channel) {
                    (Some(thread), _) if self.state.thread(thread).is_some() => {
                        self.render_thread(thread, cx).into_any_element()
                    }
                    (_, Some(channel))
                        if self
                            .state
                            .channel(channel)
                            .is_some_and(|c| c.archived_at.is_none()) =>
                    {
                        self.render_channel_view(channel, cx)
                    }
                    _ => render_nothing_selected().into_any_element(),
                }
            }
            Some(state) => self.render_connect(state, cx).into_any_element(),
        }
    }
}

fn render_nothing_selected() -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id("nothing-selected")
                .text_color(color("text-tertiary"))
                .aria_label("Nothing selected")
                .child("Nothing selected")
                .test_support(),
        )
}

/// Keeps a known version and sign-in where the answer has neither for an installed CLI.
/// A slow check answers with only what it found, and its RuntimesChanged may land first.
pub(in crate::ui) fn merge_runtimes(
    known: &[RuntimeInfo],
    answer: Vec<RuntimeInfo>,
) -> Vec<RuntimeInfo> {
    answer
        .into_iter()
        .map(|new| {
            let bare = new.installed && new.version.is_none() && new.signed_in.is_none();
            let fuller = known.iter().find(|k| {
                k.runtime == new.runtime
                    && k.installed
                    && (k.version.is_some() || k.signed_in.is_some())
            });
            match fuller {
                Some(k) if bare => RuntimeInfo {
                    update: new.update.or_else(|| k.update.clone()),
                    checked_at: new.checked_at.or(k.checked_at),
                    ..k.clone()
                },
                _ => new,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{merge_runtimes, near_bottom, reply_hint, thread_title, working_hint};
    use crew_core::agent::Runtime;
    use crew_proto::RuntimeInfo;

    fn info(runtime: Runtime, version: Option<&str>, signed_in: Option<bool>) -> RuntimeInfo {
        RuntimeInfo {
            runtime,
            installed: true,
            version: version.map(Into::into),
            signed_in,
            path: Some("/usr/local/bin/x".into()),
            models: vec![],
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
    fn a_bare_runtimes_answer_keeps_what_is_known() {
        let known = vec![
            info(Runtime::ClaudeCode, Some("2.1.0"), Some(true)),
            info(Runtime::Codex, None, None),
        ];
        let bare = vec![
            info(Runtime::ClaudeCode, None, None),
            info(Runtime::Codex, Some("0.5.0"), None),
        ];
        assert_eq!(
            merge_runtimes(&known, bare),
            vec![
                info(Runtime::ClaudeCode, Some("2.1.0"), Some(true)),
                info(Runtime::Codex, Some("0.5.0"), None),
            ]
        );
        let gone = RuntimeInfo {
            installed: false,
            path: None,
            ..info(Runtime::ClaudeCode, None, None)
        };
        assert_eq!(merge_runtimes(&known, vec![gone.clone()]), vec![gone]);
    }

    #[test]
    fn a_bare_answer_still_brings_its_update() {
        let known = vec![info(Runtime::Grok, Some("1.0.104"), Some(true))];
        let available = crew_proto::UpdateState::Available {
            to: Some("1.0.112".into()),
        };
        let bare = vec![RuntimeInfo {
            update: Some(available.clone()),
            checked_at: Some(5),
            ..info(Runtime::Grok, None, None)
        }];
        let merged = merge_runtimes(&known, bare);
        assert_eq!(merged[0].version.as_deref(), Some("1.0.104"));
        assert_eq!(merged[0].update, Some(available));
        assert_eq!(merged[0].checked_at, Some(5));
    }

    #[test]
    fn a_title_is_the_first_line_cut_to_80() {
        assert_eq!(
            thread_title("Fix the login\nIt fails on Safari"),
            "Fix the login"
        );
        assert_eq!(thread_title("\n  @Forge look  \nmore"), "@Forge look");
        let long = thread_title(&"x".repeat(100));
        assert_eq!(long.chars().count(), 80);
        assert!(long.ends_with('…'));
        assert_eq!(thread_title(&"y".repeat(80)), "y".repeat(80));
    }

    #[test]
    fn new_messages_scroll_only_from_near_the_bottom() {
        // Offsets are negative as content scrolls up.
        assert!(near_bottom(-500., 500.));
        assert!(near_bottom(-470., 500.), "within 40 px");
        assert!(!near_bottom(-400., 500.), "you scrolled up to read");
        assert!(near_bottom(0., 0.), "nothing to scroll");
    }

    #[test]
    fn the_hint_names_who_a_reply_goes_to() {
        assert_eq!(
            reply_hint("Forge"),
            "Replying to Forge. Type @ to bring in someone else, / for a skill."
        );
    }

    #[test]
    fn the_hint_names_who_is_working() {
        assert_eq!(working_hint(&[], 0), None);
        assert_eq!(
            working_hint(&["Forge".into()], 0).as_deref(),
            Some("Forge is working. Replies without @Forge become context for its next turn.")
        );
        assert_eq!(
            working_hint(&["Forge".into()], 2).as_deref(),
            Some("Forge is working · 2 queued. New messages to @Forge queue after them.")
        );
        assert_eq!(
            working_hint(&["Forge".into(), "Scout".into(), "Prism".into()], 0).as_deref(),
            Some(
                "Forge, Scout and Prism are working. Replies without an @mention become context for their next turns."
            )
        );
    }
}

#[cfg(test)]
mod gpui_tests {
    use super::super::test_ui::{click, has, notifications, open, shows, wait_to_show, wait_until};
    use crate::client;
    use crate::connection::ConnectionConfig;
    use crate::test_support::{Daemon, refuse_hello, short_home};
    use crew_core::ids::{ChannelId, ProjectId, ThreadId};
    use crew_proto::Request;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::Workspace;
    use crate::connection::ConnectionState;

    fn wait_connected(cx: &mut TestAppContext, ws: &Entity<Workspace>) {
        wait_until(cx, "the connection", |cx| {
            ws.read_with(cx, |ws, _| {
                ws.state().connection() == Some(&ConnectionState::Connected)
            })
        });
    }

    #[gpui_kit::test]
    fn window_opens_with_title_bar_and_status_bar(cx: &mut TestAppContext) {
        let home = short_home();
        let (window, _) = open(cx, home.path());
        assert!(has(cx, window, "title-bar"));
        assert!(has(cx, window, "status-bar"));
        assert!(shows(cx, window, "Crew"), "the app name");
        assert!(shows(cx, window, "Search threads, agents, files…"));
        assert!(shows(cx, window, "Filter options"), "the sidebar");
    }

    #[gpui_kit::test]
    fn no_daemon_shows_the_start_screen(cx: &mut TestAppContext) {
        let home = short_home();
        let (window, _) = open(cx, home.path());
        wait_to_show(cx, window, "Not connected");
        assert!(shows(
            cx,
            window,
            "Crew's background service isn't running."
        ));
        assert!(has(cx, window, "connect-start"));
        assert!(!shows(cx, window, "Nothing selected"));
    }

    /// The test binary lives in `target/*/deps`, where there is no file
    /// named `crewd`.
    #[gpui_kit::test]
    fn start_without_crewd_beside_the_app_says_to_reinstall(cx: &mut TestAppContext) {
        let exe = std::env::current_exe().unwrap();
        assert!(!exe.with_file_name("crewd").exists());
        let home = short_home();
        let (window, ws) = open(cx, home.path());
        wait_to_show(cx, window, "Not connected");
        assert_eq!(notifications(cx, window), 0);
        click(cx, window, "connect-start");
        assert_eq!(notifications(cx, window), 1);
        ws.read_with(cx, |ws, _| {
            assert_eq!(
                ws.last_error.as_deref(),
                Some("crewd wasn't found next to Crew. Reinstall Crew.")
            );
            assert!(!ws.starting);
        });
        assert!(has(cx, window, "connect-start"));
        assert!(shows(cx, window, "Not connected"));
    }

    #[gpui_kit::test]
    fn out_of_date_daemon_offers_a_restart(cx: &mut TestAppContext) {
        let home = short_home();
        let server = refuse_hello(&home.path().join("crewd.sock"), 2);
        let (window, _) = open(cx, home.path());
        wait_to_show(cx, window, "Service out of date");
        server.join().unwrap();
        assert!(shows(cx, window, "Crew's service is out of date."));
        assert!(has(cx, window, "connect-restart"));
        assert!(!has(cx, window, "connect-start"));
    }

    fn one_project(home: &std::path::Path) {
        let (other, _events) = client::spawn(ConnectionConfig {
            crew_home: home.to_path_buf(),
        });
        // crewd only takes a folder that exists.
        let root = home.join("demo");
        std::fs::create_dir_all(&root).unwrap();
        futures::executor::block_on(other.request(Request::CreateProject {
            name: "demo".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        }))
        .unwrap();
    }

    fn wait_for_projects(cx: &mut TestAppContext, ws: &Entity<Workspace>) {
        wait_until(cx, "the snapshot", |cx| {
            ws.read_with(cx, |ws, _| !ws.state().projects().is_empty())
        });
    }

    #[gpui_kit::test]
    fn connected_daemon_shows_the_workspace(cx: &mut TestAppContext) {
        let home = short_home();
        let _daemon = Daemon::start(home.path().to_path_buf());
        one_project(home.path());
        let (window, ws) = open(cx, home.path());
        wait_connected(cx, &ws);
        wait_for_projects(cx, &ws);
        assert!(shows(cx, window, "Nothing selected"));
        assert!(
            !shows(cx, window, "Your crew is getting ready"),
            "not a first launch"
        );
        assert!(!has(cx, window, "connect-start"));
        assert!(
            !has(cx, window, "status-connection"),
            "connected says nothing"
        );
    }

    #[gpui_kit::test]
    fn a_lost_connection_keeps_the_workspace_while_reconnecting(cx: &mut TestAppContext) {
        let home = short_home();
        let daemon = Daemon::start(home.path().to_path_buf());
        one_project(home.path());
        let (window, ws) = open(cx, home.path());
        wait_connected(cx, &ws);
        wait_for_projects(cx, &ws);

        drop(daemon);
        let _silent =
            std::os::unix::net::UnixListener::bind(home.path().join("crewd.sock")).unwrap();
        wait_to_show(cx, window, "Reconnecting…");
        assert!(shows(cx, window, "Nothing selected"));
        assert!(!has(cx, window, "connect-start"));
        assert!(!shows(
            cx,
            window,
            "Crew's background service isn't running."
        ));
    }

    #[gpui_kit::test]
    fn a_removed_project_closes_what_was_open_in_it(cx: &mut TestAppContext) {
        let home = short_home();
        let _daemon = Daemon::start(home.path().to_path_buf());
        let (other, _other_events) = client::spawn(ConnectionConfig {
            crew_home: home.path().to_path_buf(),
        });
        let ask = |req: Request| futures::executor::block_on(other.request(req)).unwrap();
        let add = |name: &str| -> (ProjectId, ChannelId) {
            let root = home.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            let project: ProjectId = serde_json::from_value(ask(Request::CreateProject {
                name: name.into(),
                root: root.to_string_lossy().into_owned(),
                main_branch: "main".into(),
                work_mode: None,
                copy_files: vec![],
                setup_command: None,
            }))
            .unwrap();
            let channel = serde_json::from_value(ask(Request::CreateChannel {
                project,
                name: "general".into(),
                agents: Vec::new(),
                own_agents: false,
            }))
            .unwrap();
            (project, channel)
        };
        let (gone, gone_channel) = add("gone");
        let (kept, kept_channel) = add("kept");
        let thread: ThreadId = serde_json::from_value(ask(Request::CreateThread {
            channel: gone_channel,
            title: "fix the login".into(),
            first_line: false,
        }))
        .unwrap();

        let (window, ws) = open(cx, home.path());
        wait_connected(cx, &ws);
        wait_until(cx, "the thread", |cx| {
            ws.read_with(cx, |ws, _| ws.state().thread(thread).is_some())
        });
        cx.update_window(window, |_, window, cx| {
            ws.update(cx, |ws, cx| {
                ws.open_thread(thread, window, cx);
                ws.open_review(thread, window, cx);
                ws.open_palette(window, cx);
            });
        })
        .unwrap();
        ws.read_with(cx, |ws, cx| {
            assert!(ws.review.is_some());
            assert_eq!(ws.palette().unwrap().read(cx).scope(), Some(gone));
        });

        ask(Request::RemoveProject { project: gone });
        wait_until(cx, "leaving the removed project", |cx| {
            ws.read_with(cx, |ws, _| ws.nav.thread.is_none())
        });
        ws.read_with(cx, |ws, cx| {
            assert_eq!(ws.nav.channel, Some(kept_channel), "the first channel left");
            assert!(ws.review.is_none());
            assert_eq!(ws.palette().unwrap().read(cx).scope(), None, "all projects");
        });

        ask(Request::RemoveProject { project: kept });
        wait_until(cx, "nothing selected", |cx| {
            ws.read_with(cx, |ws, _| ws.nav.channel.is_none())
        });
        ws.read_with(cx, |ws, _| assert!(ws.nav.thread.is_none()));
    }

    #[gpui_kit::test]
    fn workspace_reflects_a_thread_another_client_creates(cx: &mut TestAppContext) {
        let home = short_home();
        let _daemon = Daemon::start(home.path().to_path_buf());
        let (_, ws) = open(cx, home.path());
        wait_connected(cx, &ws);

        let (other, _other_events) = client::spawn(ConnectionConfig {
            crew_home: home.path().to_path_buf(),
        });
        let ask = |req: Request| futures::executor::block_on(other.request(req)).unwrap();
        let root = home.path().join("demo");
        std::fs::create_dir_all(&root).unwrap();
        let project: ProjectId = serde_json::from_value(ask(Request::CreateProject {
            name: "demo".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: "main".into(),
            work_mode: None,
            copy_files: vec![],
            setup_command: None,
        }))
        .unwrap();
        let channel: ChannelId = serde_json::from_value(ask(Request::CreateChannel {
            project,
            name: "general".into(),
            agents: Vec::new(),
            own_agents: false,
        }))
        .unwrap();
        let thread: ThreadId = serde_json::from_value(ask(Request::CreateThread {
            channel,
            title: "fix the login".into(),
            first_line: false,
        }))
        .unwrap();

        wait_until(cx, "the new thread", |cx| {
            ws.read_with(cx, |ws, _| ws.state().thread(thread).is_some())
        });
        ws.read_with(cx, |ws, _| {
            let state = ws.state();
            assert_eq!(state.projects().len(), 1);
            assert_eq!(state.channels(project).len(), 1);
            let titles: Vec<&str> = state
                .threads(channel)
                .iter()
                .map(|t| t.title.as_str())
                .collect();
            assert_eq!(titles, ["fix the login"]);
        });
    }
}

/// The times only go up, so their sum does too.
fn seen_mark(nav: &Nav) -> i64 {
    nav.viewed
        .values()
        .chain(nav.thread_viewed.values())
        .fold(0i64, |sum, t| sum.wrapping_add(*t))
        .wrapping_add(settled_mark(&nav.settled))
        .wrapping_add(settled_mark(&nav.cleaned))
}

pub(super) fn settled_mark(settled: &HashMap<ThreadId, i64>) -> i64 {
    settled.values().fold(settled.len() as i64, |sum, t| {
        sum.wrapping_add(t.rotate_left(1))
    })
}
