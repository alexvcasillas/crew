//! `crew debug`: checks of Crew itself that read a database directly.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::Subcommand;
use crew_core::store::Store;

#[derive(Subcommand)]
pub enum DebugCommand {
    /// Run the lean migration on a copy of a database and print what each agent keeps.
    LeanPreview {
        /// A copy, never the live database.
        #[arg(long)]
        db: PathBuf,
    },
}

pub fn run(cmd: DebugCommand, home: &Path) -> Result<()> {
    match cmd {
        DebugCommand::LeanPreview { db } => lean_preview(&db, home),
    }
}

fn same(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn lean_preview(db: &Path, home: &Path) -> Result<()> {
    if same(db, &home.join("crew.db")) {
        bail!("That's the live database. Back it up and pass the copy.");
    }
    let store = Store::open(db)?;
    crew_core::lean::migrate_lean(&store)?;
    for (id, spec) in store.agents()? {
        let tools = store.agent_tools(id)?;
        let kept = if tools.mcp_servers.is_empty() {
            "(none)".to_string()
        } else {
            tools.mcp_servers.join(", ")
        };
        let plugins = if tools.user_plugins {
            "\tplugins on"
        } else {
            ""
        };
        println!("{}\t{}{plugins}", spec.name, kept);
    }
    Ok(())
}
