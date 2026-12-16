//! Crew: a macOS app where coding-agent CLIs work as chat members.

pub mod checks;
pub mod client;
pub mod comments;
pub mod connection;
pub mod diff_parse;
pub mod editor;
pub mod markdown;
pub mod model;
pub mod prefs;
pub mod recents;
pub mod seen;

#[cfg(all(feature = "ui-control", not(debug_assertions)))]
compile_error!(
    "ui-control is for debug builds only: build release with --no-default-features (scripts/bundle.sh --release does)"
);

#[cfg(test)]
mod test_support;

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod fonts;
#[cfg(target_os = "macos")]
pub mod launchd;
#[cfg(target_os = "macos")]
mod theme;
#[cfg(target_os = "macos")]
pub mod ui;
#[cfg(all(target_os = "macos", any(feature = "ui-control", test)))]
pub mod ui_control;
