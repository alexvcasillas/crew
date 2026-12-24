//! Worktrees go in one step: the folder is renamed to `<home>/removing/<uuid>` and deleted from
//! there, so a stopped crewd never leaves half of one in place.

use std::path::{Path, PathBuf};

use crate::service::{Service, log};

/// `own` is the folder of Crew's worktrees. A folder that stays where it is, such as a locked
/// worktree, is left to git.
pub(crate) fn set_aside(own: &Path, dir: &Path) {
    if !dir.starts_with(own) || !dir.exists() || is_locked(dir) {
        return;
    }
    let root = removing(own);
    let to = root.join(uuid::Uuid::new_v4().to_string());
    let moved = std::fs::create_dir_all(&root).and_then(|()| std::fs::rename(dir, &to));
    match moved {
        Ok(()) => delete(vec![to]),
        Err(e) => log(format!("couldn't move {} away: {e}", dir.display())),
    }
}

fn removing(own: &Path) -> PathBuf {
    own.parent().unwrap_or(own).join("removing")
}

fn is_locked(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(".git"))
        .ok()
        .and_then(|s| Some(dir.join(s.strip_prefix("gitdir:")?.trim()).join("locked")))
        .is_some_and(|lock| lock.exists())
}

/// In the background when there is a runtime.
fn delete(dirs: Vec<PathBuf>) {
    let delete = move || {
        for dir in dirs {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                log(format!("couldn't remove {}: {e}", dir.display()));
            }
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => drop(rt.spawn_blocking(delete)),
        Err(_) => delete(),
    }
}

impl Service {
    /// Deletes what a stopped crewd had moved away. Only at startup.
    pub(crate) fn sweep_removing(&self) {
        let Ok(read) = std::fs::read_dir(removing(self.worktrees())) else {
            return;
        };
        let left: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
        if !left.is_empty() {
            delete(left);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_goes_whole_and_a_locked_or_foreign_one_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let own = tmp.path().join("worktrees");
        let make = |dir: &Path, git: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(".git"), git).unwrap();
        };
        let record = tmp.path().join("record");
        std::fs::create_dir_all(&record).unwrap();
        let gitdir = format!("gitdir: {}\n", record.display());
        let (free, foreign) = (own.join("p/free"), tmp.path().join("foreign"));
        make(&free, &gitdir);
        make(&foreign, &gitdir);
        set_aside(&own, &free);
        set_aside(&own, &foreign);
        assert!(!free.exists());
        assert!(foreign.exists());
        let left = std::fs::read_dir(tmp.path().join("removing")).unwrap();
        assert_eq!(left.count(), 0);

        std::fs::write(record.join("locked"), "").unwrap();
        make(&free, &gitdir);
        set_aside(&own, &free);
        assert!(free.join(".git").exists());
    }
}
