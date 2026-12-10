//! The Crew daemon: runs agent processes and serves clients.

mod approvals;
mod codex_asks;
pub mod codex_runner;
mod folders;
mod jobs;
mod overview;
mod peer;
mod power;
mod pr_details;
mod pr_threads;
mod profile;
mod prs;
mod review;
mod review_drafts;
pub mod runner;
mod runtimes;
mod search;
pub mod server;
pub mod service;
mod skills;
mod terminal;
mod titles;

pub use server::{AlreadyRunning, ServeOptions, claude_home_from, serve, serve_until};
