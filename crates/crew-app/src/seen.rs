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
    /// Unix ms. Stays settled until something new happens in the thread.
    pub settled: HashMap<ThreadId, i64>,
    /// The cleanup of each thread the app settled it for, by when crewd
    /// did it, so each cleanup settles its thread once.
    pub cleaned: HashMap<ThreadId, i64>,
}

impl Seen {
    pub fn load(crew_home: &Path) -> Seen {
        crate::prefs::read(crew_home, KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    /// Blocks, so call it off the UI thread.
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

    #[test]
    fn cleaned_round_trips() {
        let home = tempfile::tempdir().unwrap();
        let mut seen = Seen::default();
        let thread = ThreadId::new();
        seen.cleaned.insert(thread, 40);
        seen.save(home.path()).unwrap();
        assert_eq!(Seen::load(home.path()).cleaned.get(&thread), Some(&40));
    }

    #[test]
    fn an_old_file_without_cleaned_loads() {
        let home = tempfile::tempdir().unwrap();
        let thread = ThreadId::new();
        let old = serde_json::json!({
            "channels": {},
            "threads": {},
            "settled": { thread.to_string(): 30 },
        });
        crate::prefs::write(home.path(), super::KEY, old).unwrap();
        let seen = Seen::load(home.path());
        assert_eq!(seen.settled.get(&thread), Some(&30));
        assert!(seen.cleaned.is_empty());
    }
}
