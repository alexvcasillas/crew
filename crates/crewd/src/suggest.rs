//! Commit messages and pull requests written by the model picked for thread titles, run as a title run is.

use std::path::PathBuf;
use std::time::Duration;

use crew_core::ids::ThreadId;
use crew_core::store::{Author, TitleMode, TitleModel};
use crew_core::worktree;
use crew_proto::{GhStatus, RepoChanges, SuggestedMessage, SuggestedPr, ThreadChanges};

use crate::folders::{Work, copied_in, prefix};
use crate::service::{Reply, Service, blocking, json, log};
use crate::titles;

/// A diff, a title and some subjects take longer to read than a first message.
const TIMEOUT: Duration = Duration::from_secs(60);
const SUBJECT_MAX: usize = 72;
const BODY_WIDTH: usize = 72;
const BODY_MAX_LINES: usize = 24;
const DIFF_MAX: usize = 12_000;
const REQUEST_MAX: usize = 2_000;
const RECENT: usize = 20;

const COMMIT_PROMPT: &str = "Write a git commit message for the diff below. Match the style \
of the repository's recent commit subjects listed below: if they use Conventional Commits \
(such as \"feat(app): ...\"), use it too, with a scope that fits. Reply with the message only: \
a subject of at most 72 characters, then a blank line and a short body that says what changed \
and why. Leave the body out if the subject says it all. Plain text only: no Markdown, no \
headings, no bold, no backticks, no code blocks.";

const PR_PROMPT: &str = "Write the title and description of a pull request for the branch \
below. Match the style of the repository's recent pull request titles, or of its commit \
subjects when there are none. Reply with the title on the first line, at most 72 characters, \
then a blank line and a short description that says what changed and why. Plain text only: \
no Markdown headings, no bold, no backticks, no code blocks; a list may use \"- \".";

impl Service {
    pub(crate) async fn suggest_commit(&self, thread: ThreadId) -> Reply {
        let Some(model) = self.suggest_model() else {
            return json(Vec::<SuggestedMessage>::new());
        };
        let changes: ThreadChanges = serde_json::from_value(self.thread_changes(thread).await?)
            .map_err(|e| e.to_string())?;
        if changes.review.is_some() {
            return json(Vec::<SuggestedMessage>::new());
        }
        let (title, request) = self.thread_words(thread)?;
        let stored = self.db().store.thread(thread).map_err(|e| e.to_string())?;
        let (project, work) = self.work_of(thread, stored.worktree)?;
        let mut out = Vec::new();
        for repo in changes.repos.iter().filter(|r| !r.diff.patch.is_empty()) {
            let top = match &work {
                Work::Copy(wt) => wt.path.clone(),
                Work::InPlace => project.root.clone(),
                Work::None => continue,
            };
            let dir = repo_dir(top, &repo.repo);
            let in_place = matches!(work, Work::InPlace);
            let own = own_files(repo);
            let shown = prefix(&repo.repo);
            let (subjects, patch) = blocking(move || {
                let subjects = worktree::recent_subjects(&dir, RECENT).unwrap_or_default();
                // In place the repo holds others' changes too: only the thread's own go.
                let patch = match in_place {
                    true => worktree::diff_scoped(&dir, "HEAD", &[], Some(&own), &shown)?.patch,
                    false => String::new(),
                };
                Ok::<_, worktree::WorktreeError>((subjects, patch))
            })
            .await?;
            let patch = match in_place {
                true => patch,
                false => repo.diff.patch.clone(),
            };
            if patch.is_empty() {
                continue;
            }
            let prompt = commit_prompt(&title, &request, &subjects, &patch);
            let answer = titles::ask(self.bins(), model, &prompt, TIMEOUT, "commit message").await;
            if let Some(text) = answer.as_deref().and_then(message) {
                out.push(SuggestedMessage {
                    repo: repo.repo.clone(),
                    text,
                });
            }
        }
        json(out)
    }

    pub(crate) async fn suggest_pr(&self, thread: ThreadId) -> Reply {
        let Some(model) = self.suggest_model() else {
            return json(None::<SuggestedPr>);
        };
        let (title, request) = self.thread_words(thread)?;
        let stored = self.db().store.thread(thread).map_err(|e| e.to_string())?;
        let (project, work) = self.work_of(thread, stored.worktree)?;
        let Work::Copy(wt) = work else {
            return json(None::<SuggestedPr>);
        };
        let repos: Vec<(String, String)> = match wt.repos.is_empty() {
            true => vec![(String::new(), wt.base.clone())],
            false => wt
                .repos
                .iter()
                .map(|r| (r.repo.clone(), r.base.clone()))
                .collect(),
        };
        let mut commits = Vec::new();
        let mut patch = String::new();
        let mut src = None;
        for (repo, base) in repos {
            let dir = repo_dir(wt.path.clone(), &repo);
            if !dir.is_dir() {
                continue;
            }
            let copied = copied_in(&project.copy_files, &repo);
            let shown = prefix(&repo);
            let onto = project.main_branch.clone();
            let (subjects, diff) = blocking(move || {
                let base = worktree::fork_point(&dir, &onto, &base);
                Ok::<_, worktree::WorktreeError>((
                    worktree::commit_subjects(&dir, &base)?,
                    worktree::diff_scoped(&dir, &base, &copied, None, &shown)?,
                ))
            })
            .await?;
            if subjects.is_empty() && diff.patch.is_empty() {
                continue;
            }
            src.get_or_insert_with(|| repo_dir(project.root.clone(), &repo));
            commits.extend(subjects);
            patch.push_str(&diff.patch);
        }
        let Some(src) = src else {
            return json(None::<SuggestedPr>);
        };
        let merged = match self.gh_status() {
            GhStatus::Missing | GhStatus::SignedOut => Vec::new(),
            _ => self
                .gh()
                .merged_titles(&src, RECENT)
                .await
                .unwrap_or_else(|e| {
                    log(format!("couldn't read the repo's merged PR titles: {e}"));
                    Vec::new()
                }),
        };
        let recent = match merged.is_empty() {
            true => blocking(move || worktree::recent_subjects(&src, RECENT))
                .await
                .unwrap_or_default(),
            false => Vec::new(),
        };
        let prompt = pr_prompt(&title, &request, &merged, &recent, &commits, &patch);
        let answer = titles::ask(self.bins(), model, &prompt, TIMEOUT, "pull request").await;
        json(answer.as_deref().and_then(pull_request))
    }

    /// The model picked for titles; `None` when titles are first lines, or tests turn these runs off.
    fn suggest_model(&self) -> Option<TitleModel> {
        if self.bins().no_title_runs {
            return None;
        }
        match self.db().store.title_settings() {
            Ok(titles) => (titles.mode == TitleMode::Generated).then_some(titles.model),
            Err(e) => {
                log(format!("couldn't read the title settings: {e}"));
                None
            }
        }
    }

    /// The thread's title and the first thing you asked in it.
    fn thread_words(&self, thread: ThreadId) -> Result<(String, String), String> {
        let db = self.db();
        let title = db.store.thread(thread).map_err(|e| e.to_string())?.title;
        let request = db
            .store
            .messages(thread)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|m| m.author == Author::You && !m.body.trim().is_empty())
            .map(|m| m.body)
            .unwrap_or_default();
        Ok((title, request))
    }
}

/// The repo's changed files the thread made, untracked ones included only if it created them.
fn own_files(repo: &RepoChanges) -> Vec<String> {
    repo.diff
        .files
        .iter()
        .map(|f| f.path.clone())
        .filter(|p| !repo.outside_thread.contains(p))
        .collect()
}

fn repo_dir(top: PathBuf, repo: &str) -> PathBuf {
    match repo {
        "" => top,
        repo => top.join(repo),
    }
}

fn commit_prompt(title: &str, request: &str, subjects: &[String], patch: &str) -> String {
    format!(
        "{COMMIT_PROMPT}\n\nThread title: {title}\n\nFirst request:\n{}\n\n\
         Recent commit subjects:\n{}\n\nDiff:\n{}",
        cut(request.trim(), REQUEST_MAX),
        listed(subjects, RECENT),
        trimmed_diff(patch),
    )
}

fn pr_prompt(
    title: &str,
    request: &str,
    merged: &[String],
    recent: &[String],
    commits: &[String],
    patch: &str,
) -> String {
    let style = match merged.is_empty() {
        false => format!("Recent pull request titles:\n{}", listed(merged, RECENT)),
        true => format!("Recent commit subjects:\n{}", listed(recent, RECENT)),
    };
    format!(
        "{PR_PROMPT}\n\nThread title: {title}\n\nFirst request:\n{}\n\n{style}\n\n\
         Commits on the branch:\n{}\n\nDiff:\n{}",
        cut(request.trim(), REQUEST_MAX),
        listed(commits, RECENT),
        trimmed_diff(patch),
    )
}

/// At most `max` lines, then how many were left out.
fn listed(lines: &[String], max: usize) -> String {
    if lines.is_empty() {
        return "(none)".to_string();
    }
    let mut out = lines[..lines.len().min(max)].join("\n");
    if lines.len() > max {
        out.push_str(&format!("\n[{} more]", lines.len() - max));
    }
    out
}

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Whole lines, at most [`DIFF_MAX`] bytes, saying how many were left out.
fn trimmed_diff(patch: &str) -> String {
    if patch.len() <= DIFF_MAX {
        return patch.to_string();
    }
    let mut out = String::new();
    let mut lines = patch.lines();
    for line in lines.by_ref() {
        if out.len() + line.len() + 1 > DIFF_MAX {
            let left = 1 + lines.count();
            out.push_str(&format!("[{left} more lines of the diff left out]\n"));
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A model's answer as a commit message: the subject at most [`SUBJECT_MAX`] characters, cut between words;
/// a plain-text body, its lines wrapped at [`BODY_WIDTH`]. `None` if there is no subject.
pub(crate) fn message(raw: &str) -> Option<String> {
    let lines = plain_lines(raw);
    let mut lines = lines.iter().skip_while(|l| l.is_empty());
    let subject = subject(lines.next()?)?;
    let mut body: Vec<String> = Vec::new();
    for line in lines.skip_while(|l| l.is_empty()) {
        if line.is_empty() && body.last().is_some_and(String::is_empty) {
            continue;
        }
        body.extend(wrap(line, BODY_WIDTH));
    }
    while body.last().is_some_and(String::is_empty) {
        body.pop();
    }
    body.truncate(BODY_MAX_LINES);
    while body.last().is_some_and(String::is_empty) {
        body.pop();
    }
    Some(match body.is_empty() {
        true => subject,
        false => format!("{subject}\n\n{}", body.join("\n")),
    })
}

/// A model's answer as a pull request: the title as a commit subject; the description in plain text,
/// neither wrapped nor cut, as GitHub wraps it.
pub(crate) fn pull_request(raw: &str) -> Option<SuggestedPr> {
    let lines = plain_lines(raw);
    let mut lines = lines.iter().skip_while(|l| l.is_empty());
    let title = subject(lines.next()?)?;
    let mut body: Vec<&str> = Vec::new();
    for line in lines.skip_while(|l| l.is_empty()) {
        if !(line.is_empty() && body.last().is_some_and(|l| l.is_empty())) {
            body.push(line);
        }
    }
    while body.last().is_some_and(|l| l.is_empty()) {
        body.pop();
    }
    Some(SuggestedPr {
        title,
        body: body.join("\n"),
    })
}

fn plain_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .filter(|l| !l.trim_start().starts_with("```"))
        .map(plain)
        .collect()
}

/// A line without Markdown: no heading marks, bold, backticks or quote marks; `*` and `+` lists become `-`.
fn plain(line: &str) -> String {
    let line = line.trim_end();
    let indent = &line[..line.len() - line.trim_start().len()];
    let mut rest = line.trim_start();
    let unmarked = rest.trim_start_matches('#');
    if unmarked.len() < rest.len() && (unmarked.is_empty() || unmarked.starts_with(' ')) {
        rest = unmarked.trim_start();
    }
    let rest = rest.strip_prefix("> ").unwrap_or(rest);
    let rest = match rest.strip_prefix("* ").or_else(|| rest.strip_prefix("+ ")) {
        Some(item) => format!("- {item}"),
        None => rest.to_string(),
    };
    let rest = rest.replace("**", "").replace('`', "");
    format!("{indent}{rest}").trim_end().to_string()
}

fn subject(line: &str) -> Option<String> {
    const QUOTES: &[char] = &['"', '\'', '“', '”', '‘', '’'];
    let line = line.trim();
    let line = ["Subject:", "subject:", "Title:", "title:"]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        .unwrap_or(line);
    let line = line
        .trim()
        .trim_matches(QUOTES)
        .trim()
        .trim_end_matches('.');
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= SUBJECT_MAX {
        return Some(line.to_string());
    }
    let head: String = line.chars().take(SUBJECT_MAX + 1).collect();
    let cut = match head.rfind(' ') {
        Some(at) if at > 0 => &head[..at],
        _ => {
            &head[..head
                .char_indices()
                .nth(SUBJECT_MAX)
                .map_or(head.len(), |(i, _)| i)]
        }
    };
    Some(cut.trim_end_matches([',', ';', ':', '-', ' ']).to_string())
}

/// Breaks between words; a word longer than `width` keeps its own line. List items keep their hanging indent.
fn wrap(line: &str, width: usize) -> Vec<String> {
    if line.chars().count() <= width {
        return vec![line.to_string()];
    }
    let hang = match line.trim_start().starts_with("- ") {
        true => " ".repeat(line.len() - line.trim_start().len() + 2),
        false => String::new(),
    };
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in line.split(' ') {
        let len = current.chars().count();
        if len > 0 && len + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut current));
            current.push_str(&hang);
        }
        if !current.is_empty() && !current.ends_with(' ') {
            current.push(' ');
        }
        current.push_str(word);
    }
    out.push(current);
    out
}

#[cfg(test)]
mod tests {
    use super::{DIFF_MAX, commit_prompt, message, pr_prompt, trimmed_diff};

    #[test]
    fn the_prompt_carries_the_repos_recent_subjects() {
        let prompt = commit_prompt(
            "Fix the login",
            "the login drops the email",
            &["feat(app): show it".into(), "fix(core): keep it".into()],
            "diff --git a/x b/x\n",
        );
        assert!(prompt.contains("Recent commit subjects:\nfeat(app): show it\nfix(core): keep it"));
        assert!(prompt.contains("Thread title: Fix the login"));
        assert!(prompt.contains("First request:\nthe login drops the email"));
        assert!(prompt.ends_with("Diff:\ndiff --git a/x b/x\n"));
    }

    #[test]
    fn a_pr_prompt_prefers_merged_titles() {
        let merged = pr_prompt("t", "r", &["feat: a (#1)".into()], &[], &["c".into()], "");
        assert!(merged.contains("Recent pull request titles:\nfeat: a (#1)"));
        assert!(!merged.contains("Recent commit subjects"));
        let none = pr_prompt("t", "r", &[], &["fix: b".into()], &[], "");
        assert!(none.contains("Recent commit subjects:\nfix: b"));
        assert!(none.contains("Commits on the branch:\n(none)"));
    }

    #[test]
    fn a_long_list_of_commits_is_capped() {
        let commits: Vec<String> = (1..=30).map(|i| format!("fix: step {i}")).collect();
        let prompt = pr_prompt("t", "r", &[], &[], &commits, "");
        assert!(prompt.contains("fix: step 20\n[10 more]\n"), "{prompt}");
        assert!(!prompt.contains("fix: step 21"));
    }

    #[test]
    fn a_long_diff_is_cut_between_lines() {
        let patch = "+a line of the diff\n".repeat(2000);
        let cut = trimmed_diff(&patch);
        assert!(cut.len() <= DIFF_MAX + 50);
        assert!(
            cut.ends_with("more lines of the diff left out]\n"),
            "{}",
            &cut[cut.len() - 60..]
        );
        assert!(cut.lines().rev().nth(1) == Some("+a line of the diff"));
    }

    #[test]
    fn a_message_is_plain_text() {
        assert_eq!(
            message("```\n**feat(app): keep it.**\n\n## Why\n* It used `x`.\n\n\n> Done\n```")
                .as_deref(),
            Some("feat(app): keep it\n\nWhy\n- It used x.\n\nDone")
        );
        assert_eq!(message("Subject: \"Fix it\"").as_deref(), Some("Fix it"));
        assert_eq!(
            message("Fix it\n\n#123 is closed by __init__.").as_deref(),
            Some("Fix it\n\n#123 is closed by __init__.")
        );
        assert_eq!(message("  \n``` \n```"), None);
    }

    #[test]
    fn a_subject_is_never_cut_mid_word() {
        let long =
            "fix(app): the fix isn't committed because the review drafts a message from chat";
        let got = message(long).unwrap();
        assert_eq!(
            got,
            "fix(app): the fix isn't committed because the review drafts a message"
        );
        let one_word = "x".repeat(100);
        assert_eq!(message(&one_word).unwrap().chars().count(), 72);
    }

    #[test]
    fn a_long_body_line_wraps_between_words() {
        let line = "word ".repeat(30);
        let got = message(&format!("Fix it\n\n- {line}")).unwrap();
        let body: Vec<&str> = got.lines().skip(2).collect();
        assert!(body.len() > 1);
        assert!(body.iter().all(|l| l.chars().count() <= 72), "{body:?}");
        assert!(body[1].starts_with("  word"), "{body:?}");
    }
}
