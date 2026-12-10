//! What a thread changed, said the same way on the Done card, in the
//! Changes tab and in the review: the files of its working copy as git
//! sees them, and apart from those the files its agents edited outside
//! the repo, which no commit takes.

use crew_core::worktree::FileChange as Tracked;

use super::run_card::FileChange;

/// How many files a Done card lists before "and N more".
pub const TOP: usize = 5;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changed {
    /// In the repo, in git's order.
    pub files: Vec<FileChange>,
    /// `files` are all committed on the thread's branch: nothing is
    /// left uncommitted.
    pub committed: bool,
    /// Edited by an agent outside the repo.
    pub outside: Vec<FileChange>,
}

/// Whether `path`, as a run names it, lies outside the folder it ran in.
pub fn outside_repo(path: &str) -> bool {
    path.starts_with('/') || path.starts_with("~/") || path.starts_with("../")
}

/// The changes of a thread whose working copy holds `worktree`
/// uncommitted, whose branch holds `committed`, and whose runs edited
/// `edited`. What isn't committed yet comes first; with none of it, what
/// the branch holds; without a working copy to ask, the runs' own edits.
pub fn changed(
    worktree: Option<&[Tracked]>,
    committed: &[Tracked],
    edited: &[FileChange],
) -> Changed {
    let (outside, inside): (Vec<FileChange>, Vec<FileChange>) =
        edited.iter().cloned().partition(|f| outside_repo(&f.path));
    let plain = |tracked: &[Tracked]| -> Vec<FileChange> {
        tracked
            .iter()
            .map(|f| FileChange {
                path: f.path.clone(),
                added: f.added,
                removed: f.removed,
            })
            .collect()
    };
    let (files, committed) = match worktree.filter(|w| !w.is_empty()) {
        Some(tracked) => (plain(tracked), false),
        None if !committed.is_empty() => (plain(committed), true),
        None => (inside, false),
    };
    Changed {
        files,
        outside,
        committed,
    }
}

impl Changed {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.outside.is_empty()
    }

    pub fn added(&self) -> u32 {
        self.files.iter().map(|f| f.added).sum()
    }

    pub fn removed(&self) -> u32 {
        self.files.iter().map(|f| f.removed).sum()
    }

    /// `187 files · +770 −5537`, of the files in the repo.
    pub fn counts(&self) -> Option<String> {
        let n = self.files.len();
        // Said when that is all of it: nothing is left uncommitted.
        let committed = if self.committed { " · committed" } else { "" };
        (n > 0).then(|| {
            format!(
                "{} · +{} −{}{committed}",
                files_count(n),
                self.added(),
                self.removed()
            )
        })
    }

    /// The [`TOP`] files with the most changed lines, and how many more
    /// there are.
    pub fn top(&self) -> (Vec<&FileChange>, usize) {
        let mut files: Vec<&FileChange> = self.files.iter().collect();
        files.sort_by_key(|f| std::cmp::Reverse(f.added + f.removed));
        let more = files.len().saturating_sub(TOP);
        files.truncate(TOP);
        (files, more)
    }
}

/// `1 file` or `3 files`.
pub fn files_count(n: usize) -> String {
    format!("{n} {}", if n == 1 { "file" } else { "files" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(path: &str, added: u32, removed: u32) -> FileChange {
        FileChange {
            path: path.into(),
            added,
            removed,
        }
    }

    fn tracked(path: &str, added: u32, removed: u32) -> Tracked {
        Tracked {
            path: path.into(),
            status: 'M',
            added,
            removed,
        }
    }

    #[test]
    fn the_working_copy_says_what_changed_in_the_repo() {
        let edited = [edit("/tmp/notes.md", 53, 0), edit("src/lib.rs", 1, 1)];
        let worktree = [tracked("src/lib.rs", 4, 2), tracked("src/main.rs", 0, 9)];
        let c = changed(Some(&worktree), &[tracked("old.rs", 1, 0)], &edited);
        assert_eq!(
            c.files,
            [edit("src/lib.rs", 4, 2), edit("src/main.rs", 0, 9)]
        );
        assert!(!c.committed, "what isn't committed comes first");
        assert_eq!(c.outside, [edit("/tmp/notes.md", 53, 0)]);
        assert_eq!(c.counts().as_deref(), Some("2 files · +4 −11"));
    }

    #[test]
    fn without_a_working_copy_the_runs_edits_stand_in() {
        let edited = [edit("../other/a.rs", 2, 0), edit("src/lib.rs", 1, 1)];
        for worktree in [None, Some(&[][..])] {
            let c = changed(worktree, &[], &edited);
            assert_eq!(c.files, [edit("src/lib.rs", 1, 1)]);
            assert_eq!(c.outside, [edit("../other/a.rs", 2, 0)]);
            assert_eq!(c.counts().as_deref(), Some("1 file · +1 −1"));
        }
        assert!(changed(None, &[], &[]).is_empty());
        assert_eq!(changed(None, &[], &[edit("~/x", 1, 0)]).counts(), None);
    }

    #[test]
    fn with_nothing_uncommitted_the_branch_says_what_it_holds() {
        let edited = [edit("/tmp/notes.md", 53, 0), edit("src/lib.rs", 1, 1)];
        let branch = [tracked("src/lib.rs", 4, 2), tracked("src/main.rs", 0, 9)];
        for worktree in [None, Some(&[][..])] {
            let c = changed(worktree, &branch, &edited);
            assert_eq!(c.files.len(), 2);
            assert!(c.committed);
            assert_eq!(c.outside, [edit("/tmp/notes.md", 53, 0)]);
            assert_eq!(c.counts().as_deref(), Some("2 files · +4 −11 · committed"));
        }
    }

    #[test]
    fn the_top_files_are_the_most_changed() {
        let worktree: Vec<Tracked> = (1..=7)
            .map(|n| tracked(&format!("f{n}.txt"), n, 0))
            .chain([tracked("tie.txt", 0, 7)])
            .collect();
        let c = changed(Some(&worktree), &[], &[]);
        let (top, more) = c.top();
        let names: Vec<&str> = top.iter().map(|f| f.path.as_str()).collect();
        // Equal ones keep git's order.
        assert_eq!(names, ["f7.txt", "tie.txt", "f6.txt", "f5.txt", "f4.txt"]);
        assert_eq!(more, 3);
        assert_eq!(changed(None, &[], &[edit("a", 1, 0)]).top().1, 0);
    }
}
