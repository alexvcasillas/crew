//! When you last looked at each channel and thread, so what you read
//! stays read after Crew restarts, and when you settled each thread.
//! Kept in the app prefs file under `seen`.

use std::collections::HashMap;
use std::path::Path;

use crew_core::ids::{ChannelId, ThreadId};
use serde::{Deserialize, Serialize};

const KEY: &str = "seen";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Seen {
    /// Unix ms.
    pub channels: HashMap<ChannelId, i64>,
    /// Unix ms.
    pub threads: HashMap<ThreadId, i64>,
    /// When you settled each thread, in Unix ms. It stays settled until
    /// something new happens in it.
    pub settled: HashMap<ThreadId, i64>,
}

impl Seen {
    /// What the prefs file in `crew_home` holds, or nothing.
    pub fn load(crew_home: &Path) -> Seen {
        crate::prefs::read(crew_home, KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    /// Writes it to the prefs file. Blocks, so call it off the UI thread.
    pub fn save(&self, crew_home: &Path) -> std::io::Result<()> {
        let value = serde_json::to_value(self).map_err(std::io::Error::other)?;
        crate::prefs::write(crew_home, KEY, value)
    }
}

#[cfg(test)]
mod tests {
    use crew_core::ids::{ChannelId, ThreadId};

    use super::Seen;

    #[test]
    fn it_reads_back_what_it_saved() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(Seen::load(home.path()), Seen::default());
        let mut seen = Seen::default();
        seen.channels.insert(ChannelId::new(), 10);
        seen.threads.insert(ThreadId::new(), 20);
        seen.settled.insert(ThreadId::new(), 30);
        seen.save(home.path()).unwrap();
        assert_eq!(Seen::load(home.path()), seen);
    }
}
