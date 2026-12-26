mod activity;
mod agent_view;
mod approval_card;
mod asks;
#[cfg(test)]
mod asks_tests;
mod attach;
mod changes;
mod channel_view;
mod check_rows;
mod common;
pub mod composer;
mod connect;
pub(crate) mod context;
#[cfg(test)]
mod context_tests;
mod counting;
#[cfg(debug_assertions)]
mod dev_hooks;
pub(crate) mod dialogs;
pub(crate) mod dictate;
pub mod diff_view;
mod first_launch;
mod folder;
mod from_reply;
mod half_written;
mod images;
mod inspector;
mod job_panel;
mod job_runs;
mod job_thread;
mod library;
mod markdown_view;
mod mention_menu;
mod motion;
mod notify;
mod overlay;
mod pace;
pub mod palette;
mod pictures;
mod pr_view;
mod project_view;
mod queued;
mod restore;
pub(crate) mod review_drafts;
mod run_card;
pub mod running_view;
mod runs_with;
mod scheduled_view;
mod service_control;
pub mod settings;
pub(crate) mod sidebar;
mod skills_cache;
mod slash_menu;
mod status_bar;
pub(crate) mod talk_bar;
mod terminal_tab;
mod terminal_view;
mod test_build;
mod thread_settings;
mod thread_view;
mod thread_window;
mod title_bar;
mod usage;
mod voice;
#[cfg(test)]
mod voice_tests;
pub mod workspace;

#[cfg(test)]
mod add_project_tests;
#[cfg(test)]
mod agent_autosave_tests;
#[cfg(test)]
mod agent_tools_tests;
#[cfg(test)]
mod appearance_tests;
#[cfg(test)]
mod attach_tests;
#[cfg(test)]
mod auto_tests;
#[cfg(test)]
mod channel_tests;
#[cfg(test)]
mod checks_tests;
#[cfg(test)]
mod codex_tests;
#[cfg(test)]
mod dialog_tests;
#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod first_launch_tests;
#[cfg(test)]
mod folder_tests;
#[cfg(test)]
mod from_reply_tests;
#[cfg(test)]
mod gemini_tests;
#[cfg(test)]
mod grok_tests;
#[cfg(test)]
mod images_tests;
#[cfg(test)]
mod inspector_tests;
#[cfg(test)]
mod job_form_tests;
#[cfg(test)]
mod job_thread_tests;
#[cfg(test)]
mod library_motion_tests;
#[cfg(test)]
mod library_tests;
#[cfg(test)]
mod motion_tests;
#[cfg(test)]
mod notify_tests;
#[cfg(test)]
mod onboarding_tests;
#[cfg(test)]
mod pages_tests;
#[cfg(test)]
mod palette_catalog_tests;
#[cfg(test)]
mod palette_tests;
#[cfg(test)]
mod pr_chip_tests;
#[cfg(test)]
mod pr_tests;
#[cfg(test)]
mod queued_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod running_tests;
#[cfg(test)]
mod runtimes_tests;
#[cfg(test)]
mod scheduled_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod sidebar_tests;
#[cfg(test)]
mod skills_tests;
#[cfg(test)]
mod suggest_tests;
#[cfg(test)]
mod terminal_tab_tests;
#[cfg(test)]
mod terminal_tests;
#[cfg(test)]
mod test_build_tests;
#[cfg(test)]
mod test_ui;
#[cfg(test)]
mod themes_tests;
#[cfg(test)]
mod thread_tests;
#[cfg(test)]
mod thread_window_tests;
#[cfg(test)]
mod thread_window_unsent_tests;
#[cfg(test)]
mod threads_sidebar_tests;
#[cfg(test)]
mod titles_tests;
#[cfg(test)]
mod usage_reach_tests;
#[cfg(test)]
mod usage_tests;

pub use crate::app::run;
pub use notify::listen_to_notifications;
pub(crate) use overlay::open_window;
pub(crate) use thread_window::Windows;
pub use thread_window::listen_to_dock;

pub fn title_bar_height() -> gpui_kit::Pixels {
    crate::theme::scale::chrome(title_bar::TITLE_BAR_HEIGHT)
}
