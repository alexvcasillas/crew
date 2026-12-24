use crew_core::build_folders;
use crew_core::ids::{ChannelId, ThreadId};
use crew_core::store::{Author, PrState, StoredProject, ThreadReview};
use crew_core::worktree::{self, At};
use crew_proto::{
    CheckState, FindingsTarget, GhStatus, PrDetails, PrLookup, ServerMsg, ThreadChanges,
};

use crate::build_folders::for_repo;
use crate::prs::GhError;
use crate::removals::set_aside;
use crate::service::{Reply, Service, blocking, json, log, now_ms, project_slug};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrRef {
    /// `#1766` or `1766`: in the project's repo.
    Number(u64),
    /// `https://github.com/<owner>/<repo>/pull/<number>`.
    Link {
        owner: String,
        repo: String,
        number: u64,
    },
}

pub(crate) fn parse_pr_ref(text: &str) -> Result<PrRef, String> {
    let text = text.trim();
    let digits = text.strip_prefix('#').unwrap_or(text);
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        return digits
            .parse()
            .map(PrRef::Number)
            .map_err(|_| UNREADABLE.to_string());
    }
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .unwrap_or(text);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    if rest.starts_with("gitlab.com/") || rest.contains("/-/merge_requests/") {
        return Err("GitLab isn't supported yet.".into());
    }
    let Some(path) = rest.strip_prefix("github.com/") else {
        return Err(UNREADABLE.into());
    };
    // What follows the address (`#discussion_r1`, `?w=1`) isn't part of it.
    let path = path.split(['#', '?']).next().unwrap_or(path);
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        [owner, repo, "pull", number, ..] if !owner.is_empty() && !repo.is_empty() => number
            .parse()
            .map(|number| PrRef::Link {
                owner: owner.to_string(),
                repo: repo.to_string(),
                number,
            })
            .map_err(|_| UNREADABLE.to_string()),
        _ => Err(UNREADABLE.into()),
    }
}

const UNREADABLE: &str = "Paste a GitHub pull request link or #number.";

/// A pull request's checks in a line: `2 passed · 1 failed`.
fn checks_line(details: &PrDetails) -> String {
    [
        (CheckState::Passed, "passed"),
        (CheckState::Failed, "failed"),
        (CheckState::Running, "running"),
        (CheckState::Queued, "queued"),
    ]
    .into_iter()
    .filter_map(|(state, word)| {
        let n = details.checks.iter().filter(|c| c.state == state).count();
        (n > 0).then(|| format!("{n} {word}"))
    })
    .collect::<Vec<_>>()
    .join(" · ")
}

fn lookup_of(repo: &str, details: PrDetails) -> PrLookup {
    PrLookup {
        repo: repo.to_string(),
        checks: checks_line(&details),
        number: details.number,
        url: details.url,
        title: details.title,
        author: details.author,
        state: details.state,
        draft: details.draft,
        base: details.base,
        head_ref: details.head,
        changed_files: details.changed_files,
        additions: details.additions,
        deletions: details.deletions,
    }
}

/// A pull request found: the repo it is in (relative to the project
/// folder), and what GitHub says of it.
pub(crate) struct Found {
    pub(crate) repo: String,
    /// The repo as GitHub names it, `owner/name`.
    pub(crate) name: String,
    pub(crate) details: PrDetails,
}

impl Service {
    pub(crate) async fn look_up_pr(&self, channel: ChannelId, pr: String) -> Reply {
        let found = self.find_pr(channel, &pr).await?;
        json(lookup_of(&found.repo, found.details))
    }

    pub(crate) async fn find_pr(&self, channel: ChannelId, pr: &str) -> Result<Found, String> {
        let named = parse_pr_ref(pr)?;
        let project = {
            let db = self.db();
            let channel = db.store.channel(channel).map_err(|e| e.to_string())?;
            db.store
                .project(channel.project)
                .map_err(|e| e.to_string())?
        };
        // Known to work: no need to ask `gh` again before each lookup.
        let status = match self.gh_status() {
            GhStatus::Ready => GhStatus::Ready,
            _ => self.refresh_gh_status().await,
        };
        match status {
            GhStatus::Ready => {}
            GhStatus::Missing => return Err("Install GitHub's gh to review pull requests.".into()),
            GhStatus::SignedOut | GhStatus::Unknown => {
                return Err("GitHub's gh isn't signed in. Run gh auth login.".into());
            }
        }
        let repos = self.github_repos(&project).await;
        let names = || {
            repos
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        match named {
            PrRef::Link {
                owner,
                repo,
                number,
            } => {
                let wanted = format!("{owner}/{repo}").to_lowercase();
                let Some(found) = repos.iter().find(|(_, name)| name.to_lowercase() == wanted)
                else {
                    return Err(format!(
                        "That pull request isn't in this project's repo ({}).",
                        names()
                    ));
                };
                self.pr_in(&project, found, number)
                    .await?
                    .ok_or_else(|| self.not_a_pr(number, &names()))
            }
            PrRef::Number(number) => {
                let mut found = Vec::new();
                for repo in &repos {
                    if let Some(pr) = self.pr_in(&project, repo, number).await? {
                        found.push(pr);
                    }
                }
                match found.len() {
                    0 => {
                        for (dir, _) in &repos {
                            if self.gh().is_issue(&src(&project, dir), number).await {
                                return Err(format!("#{number} is an issue, not a pull request."));
                            }
                        }
                        Err(self.not_a_pr(number, &names()))
                    }
                    1 => Ok(found.remove(0)),
                    _ => {
                        let where_: Vec<&str> = found.iter().map(|f| f.repo.as_str()).collect();
                        Err(format!(
                            "#{number} is a pull request in {}. Paste its link.",
                            and_list(&where_)
                        ))
                    }
                }
            }
        }
    }

    fn not_a_pr(&self, number: u64, names: &str) -> String {
        format!("No pull request #{number} in {names}.")
    }

    /// Pull request `number` in the repo `dir` of `project`, or `None`
    /// when it has none. `gh` being unusable is an error.
    async fn pr_in(
        &self,
        project: &StoredProject,
        (dir, name): &(String, String),
        number: u64,
    ) -> Result<Option<Found>, String> {
        match self.gh().view(&src(project, dir), number).await {
            Ok(details) => Ok(Some(Found {
                repo: dir.clone(),
                name: name.clone(),
                details,
            })),
            Err(GhError::Failed(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The project's repos with their names on GitHub, `owner/repo`.
    /// Repos `gh` can't name are left out.
    async fn github_repos(&self, project: &StoredProject) -> Vec<(String, String)> {
        let mut named = Vec::new();
        for dir in project.kind.repos() {
            if let Ok(name) = self.gh().repo_name(&src(project, &dir)).await {
                named.push((dir, name));
            }
        }
        named
    }
}

impl Service {
    pub(crate) async fn start_review(
        &self,
        channel: ChannelId,
        pr: String,
        message: String,
    ) -> Reply {
        let found = self.find_pr(channel, &pr).await?;
        let (project, slug) = {
            let db = self.db();
            let channel = db.store.channel(channel).map_err(|e| e.to_string())?;
            let project = db
                .store
                .project(channel.project)
                .map_err(|e| e.to_string())?;
            // Removed ones too, so slugs stay as they were.
            let all = db.store.all_projects().map_err(|e| e.to_string())?;
            let slug = project_slug(&all, project.id);
            (project, slug)
        };
        let number = found.details.number;
        let dir = self.worktrees().join(slug);
        let src = src(&project, &found.repo);
        let (chosen, repo) = (self.chosen_build_folders(project.id), found.repo.clone());
        let base = found.details.base.clone();
        let (name, expected) = (found.name.clone(), found.details.head_sha.clone());
        let (path, head) = blocking(move || {
            let from = worktree::remote_named(&src, &name);
            let head = worktree::fetch_pull_with_base(&src, &from, number, &base)
                .map_err(|e| e.to_string())?;
            // Not the commits GitHub describes: some other repo's #N.
            if !expected.is_empty() && head != expected {
                return Err(not_its_head(number, &name));
            }
            let path = free_path(&dir, number);
            worktree::add_detached(&src, &path, &head).map_err(|e| e.to_string())?;
            build_folders::clone(&src, &path, &for_repo(&src, chosen.as_deref(), &repo));
            Ok::<_, String>((path, head))
        })
        .await
        .map_err(|e| {
            if e.starts_with("The code fetched") {
                e
            } else {
                format!("Couldn't check #{number} out: {e}")
            }
        })?;
        let title = format!("Review #{number} · {}", found.details.title);
        let thread = match self.create_thread(channel, &title, true) {
            Ok(thread) => thread,
            Err(e) => {
                let (src, gone) = (self::src(&project, &found.repo), path.clone());
                let _ = blocking(move || worktree::remove_review(&src, &gone, number)).await;
                return Err(e.to_string());
            }
        };
        let review = ThreadReview {
            thread,
            repo: found.repo.clone(),
            number,
            url: found.details.url.clone(),
            title: found.details.title.clone(),
            author: found.details.author.clone(),
            base: found.details.base.clone(),
            head_ref: found.details.head.clone(),
            head_sha: head.clone(),
            latest_sha: None,
            new_commits: 0,
            state: pr_state(&found.details.state),
            path,
            checked_out: true,
            checked_at: now_ms(),
        };
        self.save_review(&review)?;
        self.note(thread, &checked_out_note(number, &head));
        if !message.trim().is_empty() {
            self.post_message(thread, &message, None, None)?;
        }
        json(thread)
    }

    /// Checks the pull request a thread reviews out again, at its newest
    /// head, where it was: for a run in a thread whose checkout was
    /// removed.
    pub(crate) async fn check_out_review(&self, thread: ThreadId) -> Result<ThreadReview, String> {
        let (mut review, project) = {
            let db = self.db();
            let review = db
                .store
                .thread_review(thread)
                .map_err(|e| e.to_string())?
                .ok_or("This thread reviews no pull request.")?;
            let project = db
                .store
                .project_of_thread(thread)
                .map_err(|e| e.to_string())?;
            (review, project)
        };
        let (src, path, number, base) = (
            src(&project, &review.repo),
            review.path.clone(),
            review.number,
            review.base.clone(),
        );
        let ours = review.checked_out;
        let name = repo_of_url(&review.url);
        let (chosen, repo) = (self.chosen_build_folders(project.id), review.repo.clone());
        let (head, path) = blocking(move || {
            let from = worktree::remote_named(&src, &name);
            let head = worktree::fetch_pull_with_base(&src, &from, number, &base)?;
            // Only our own checkout is moved. A folder removed once may
            // be someone else's by now: then a new one is made.
            if ours && path.is_dir() && worktree::is_detached_worktree(&src, &path) {
                worktree::move_detached(&path, &head)?;
                return Ok((head, path));
            }
            let dir = path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default();
            let path = if path.exists() {
                free_path(&dir, number)
            } else {
                path
            };
            worktree::add_detached(&src, &path, &head)?;
            build_folders::clone(&src, &path, &for_repo(&src, chosen.as_deref(), &repo));
            Ok::<_, worktree::WorktreeError>((head, path))
        })
        .await
        .map_err(|e| e.to_string())?;
        review.path = path;
        review.head_sha = head.clone();
        review.latest_sha = None;
        review.new_commits = 0;
        review.checked_out = true;
        self.save_review(&review)?;
        self.note(thread, &checked_out_note(number, &head));
        Ok(review)
    }

    pub(crate) fn save_review(&self, review: &ThreadReview) -> Result<(), String> {
        let mut db = self.db();
        db.store
            .upsert_thread_review(review)
            .map_err(|e| e.to_string())?;
        self.publish_global(
            &mut db,
            ServerMsg::ThreadReviewChanged {
                review: Box::new(review.clone()),
            },
        );
        Ok(())
    }

    pub(crate) fn note(&self, thread: ThreadId, body: &str) {
        let mut db = self.db();
        if let Err(e) = self.add_message(&mut db, thread, Author::System, body, None) {
            log(format!("couldn't note in thread {thread}: {e}"));
        }
    }
}

impl Service {
    pub(crate) async fn update_review(&self, thread: ThreadId) -> Reply {
        let (project, work) = self.claim_work(thread, |name| format!("Stop {name} first."))?;
        let done = self.check_out_review(thread).await;
        self.after_change(thread, &project, &work);
        let review = done?;
        let short = review.head_sha.get(..7).unwrap_or(&review.head_sha);
        self.note(thread, &format!("Updated to {short}."));
        // Line comments read on the older commit may point elsewhere now.
        let marked = {
            let db = self.db();
            let mut marked = false;
            for mut d in db.store.drafts(thread).map_err(|e| e.to_string())? {
                if d.reply_to.is_none() && d.head_sha != review.head_sha && !d.outdated {
                    d.outdated = true;
                    db.store.upsert_draft(&d).map_err(|e| e.to_string())?;
                    marked = true;
                }
            }
            marked
        };
        if marked {
            self.drafts_changed(thread)?;
        }
        Ok(serde_json::Value::Null)
    }

    /// Removes a review thread's checkout, saving `state` when given.
    /// Left in place while a run in the thread is live. Whether it was
    /// removed now.
    pub(crate) async fn remove_review_checkout(
        &self,
        thread: ThreadId,
        state: Option<PrState>,
    ) -> bool {
        let found = {
            let db = self.db();
            match (
                db.store.thread_review(thread),
                db.store.project_of_thread(thread),
            ) {
                (Ok(Some(review)), Ok(project)) => Some((review, project)),
                _ => None,
            }
        };
        let Some((mut review, project)) = found else {
            return false;
        };
        // Removed already: the folder may be someone else's by now.
        if !review.checked_out {
            return false;
        }
        let claimed = match self.claim_work(thread, |name| format!("{name} is working there.")) {
            Ok(claimed) => claimed,
            Err(e) => {
                log(format!(
                    "left the checkout of #{} in place: {e}",
                    review.number
                ));
                return false;
            }
        };
        let (src, path, head, number) = (
            src(&project, &review.repo),
            review.path.clone(),
            review.head_sha.clone(),
            review.number,
        );
        let own = self.worktrees().to_path_buf();
        let removed = blocking(move || {
            // Only our own checkout goes; a folder that isn't one is left.
            if path.exists() && !worktree::is_detached_worktree(&src, &path) {
                log(format!(
                    "{} isn't the checkout of #{number}: left alone",
                    path.display()
                ));
                return Ok(());
            }
            set_aside(&own, &src, &path, At::Commit(&head));
            worktree::remove_review(&src, &path, number)
        })
        .await;
        self.after_change(thread, &claimed.0, &claimed.1);
        if let Err(e) = removed {
            log(format!("couldn't remove the checkout of #{number}: {e}"));
            return false;
        }
        self.remove_scratch(&self.db(), thread);
        review.checked_out = false;
        if let Some(state) = state {
            review.state = state;
        }
        if let Err(e) = self.save_review(&review) {
            log(e);
        }
        true
    }

    /// Looks at each open pull request a thread reviews: new commits are
    /// told once per head, and a merged or closed one loses its checkout.
    /// `all` looks at every one now; else each waits its turn.
    pub(crate) async fn check_reviews(&self, all: bool) {
        let reviews = match self.db().store.thread_reviews() {
            Ok(reviews) => reviews,
            Err(e) => return log(format!("couldn't read reviews: {e}")),
        };
        let now = now_ms();
        // A merged or closed one whose checkout couldn't go yet (a run
        // was live) is tried again, with no need to ask GitHub.
        let (open, ended): (Vec<ThreadReview>, Vec<ThreadReview>) =
            reviews.into_iter().partition(|r| r.state == PrState::Open);
        for review in ended.into_iter().filter(|r| r.checked_out) {
            if self.remove_review_checkout(review.thread, None).await {
                self.note(review.thread, &ended_note(&review, review.state));
            }
        }
        let due: Vec<ThreadReview> = open
            .into_iter()
            .filter(|r| all || now - r.checked_at >= crate::prs::OPEN_EVERY_MS)
            .collect();
        if due.is_empty() {
            return;
        }
        let mut status = self.gh_status();
        if status == GhStatus::Unknown {
            status = self.refresh_gh_status().await;
        }
        if status != GhStatus::Ready {
            return;
        }
        for review in due {
            if let Err(e) = self.check_review(review, now).await {
                log(e);
            }
        }
    }

    async fn check_review(&self, review: ThreadReview, now: i64) -> Result<(), String> {
        let project = self
            .db()
            .store
            .project_of_thread(review.thread)
            .map_err(|e| e.to_string())?;
        let src = src(&project, &review.repo);
        let details = self
            .gh()
            .view(&src, review.number)
            .await
            .map_err(|e| e.to_string())?;
        let (thread, number) = (review.thread, review.number);
        let state = pr_state(&details.state);
        // Asking GitHub took a while: what is written goes on what is
        // saved now, not on what this round read before it asked.
        if state != PrState::Open {
            // Saved whether or not its checkout can go now.
            let Some(now_saved) = self.change_review(thread, |r| {
                r.state = state;
                r.checked_at = now;
            })?
            else {
                return Ok(());
            };
            if now_saved.checked_out && self.remove_review_checkout(thread, None).await {
                self.note(thread, &ended_note(&now_saved, state));
            }
            return Ok(());
        }
        let head = details.head_sha;
        let current = self
            .db()
            .store
            .thread_review(thread)
            .map_err(|e| e.to_string())?
            .ok_or("The review is gone.")?;
        let known = current.latest_sha.as_deref().unwrap_or(&current.head_sha);
        if head.is_empty() || head == known {
            self.change_review(thread, |r| r.checked_at = now)?;
            return Ok(());
        }
        let (from, src2) = (current.head_sha.clone(), src.clone());
        let name = repo_of_url(&current.url);
        let fetched = blocking(move || {
            let remote = worktree::remote_named(&src2, &name);
            let fetched = worktree::fetch_pull(&src2, &remote, number)?;
            worktree::commits_between(&src2, &from, &fetched)
        })
        .await
        .map_err(|e| e.to_string())?;
        let latest = head.clone();
        let changed = self.change_review(thread, move |r| {
            // An update to this very head landed meanwhile: nothing new.
            if r.head_sha != latest {
                r.latest_sha = Some(latest);
                r.new_commits = fetched;
            }
            r.checked_at = now;
        })?;
        if changed.is_some_and(|r| r.latest_sha.as_deref() == Some(head.as_str())) {
            let word = if fetched == 1 { "commit" } else { "commits" };
            self.note(thread, &format!("{fetched} new {word} on #{number}."));
        }
        Ok(())
    }

    /// Changes what is saved of `thread`'s review with `change`, reading
    /// and writing under one lock, and tells every client. `None` when
    /// it reviews nothing any more.
    fn change_review(
        &self,
        thread: ThreadId,
        change: impl FnOnce(&mut ThreadReview),
    ) -> Result<Option<ThreadReview>, String> {
        let mut db = self.db();
        let Some(mut review) = db.store.thread_review(thread).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        change(&mut review);
        db.store
            .upsert_thread_review(&review)
            .map_err(|e| e.to_string())?;
        self.publish_global(
            &mut db,
            ServerMsg::ThreadReviewChanged {
                review: Box::new(review.clone()),
            },
        );
        Ok(Some(review))
    }
}

fn not_its_head(number: u64, name: &str) -> String {
    format!(
        "The code fetched for #{number} isn't its head on GitHub. Is a remote of this repo {name}?"
    )
}

impl Service {
    /// What a review thread's changes are: its pull request's diff against
    /// where it branched from its base, read from the project's repo, so
    /// it is there with or without the checkout.
    pub(crate) async fn review_changes(&self, thread: ThreadId, review: ThreadReview) -> Reply {
        json(self.review_diff(thread, &review).await?)
    }

    pub(crate) async fn review_diff(
        &self,
        thread: ThreadId,
        review: &ThreadReview,
    ) -> Result<ThreadChanges, String> {
        let project = self
            .db()
            .store
            .project_of_thread(thread)
            .map_err(|e| e.to_string())?;
        let dir = src(&project, &review.repo);
        let name = repo_of_url(&review.url);
        let (number, base, repo) = (review.number, review.base.clone(), review.repo.clone());
        // The commit under review, not whatever GitHub has newest.
        let head = review.head_sha.clone();
        let prefix = if review.repo.is_empty() {
            String::new()
        } else {
            format!("{}/", review.repo)
        };
        let changes = blocking(move || {
            let from = worktree::remote_named(&dir, &name);
            let base_ref = format!("{from}/{base}");
            // Crew's ref of the pull request goes with the checkout.
            let diff = match worktree::pull_diff(&dir, &base_ref, &head, &prefix) {
                Ok(diff) => diff,
                Err(_) => {
                    worktree::fetch_pull_with_base(&dir, &from, number, &base)?;
                    worktree::pull_diff(&dir, &base_ref, &head, &prefix)?
                }
            };
            let mut out = ThreadChanges {
                review: Some(number),
                ..Default::default()
            };
            crate::folders::push_repo(&mut out, &repo, None, diff, Vec::new());
            Ok::<_, anyhow::Error>(out)
        })
        .await?;
        Ok(changes)
    }
}

fn repo_of_url(url: &str) -> String {
    url.split("github.com/")
        .nth(1)
        .and_then(|rest| rest.split("/pull/").next())
        .unwrap_or_default()
        .to_string()
}

/// "#1766 merged · checkout removed".
fn ended_note(review: &ThreadReview, state: PrState) -> String {
    let word = if state == PrState::Merged {
        "merged"
    } else {
        "closed"
    };
    format!("#{} {word} · checkout removed", review.number)
}

/// "Checked out #1766 at 4f2c9a1, read-only."
fn checked_out_note(number: u64, head: &str) -> String {
    let short = head.get(..7).unwrap_or(head);
    format!("Checked out #{number} at {short}, read-only.")
}

fn pr_state(state: &str) -> PrState {
    match state {
        "merged" => PrState::Merged,
        "closed" => PrState::Closed,
        _ => PrState::Open,
    }
}

/// `<dir>/review-<number>`, or `review-<number>-2` and on when taken.
fn free_path(dir: &std::path::Path, number: u64) -> std::path::PathBuf {
    let first = dir.join(format!("review-{number}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("review-{number}-{n}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

pub(crate) fn src(project: &StoredProject, dir: &str) -> std::path::PathBuf {
    match dir {
        "" => project.root.clone(),
        dir => project.root.join(dir),
    }
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

impl Service {
    /// Posts `thread`'s drafts in the thread whose PR it reviews, mentioning the agent that
    /// last ran there.
    pub(crate) fn send_findings(&self, thread: ThreadId) -> Reply {
        let (author, agent, body, count) = {
            let db = self.db();
            let store = &db.store;
            let review = store
                .thread_review(thread)
                .map_err(|e| e.to_string())?
                .ok_or("This isn't a review thread.")?;
            let FindingsTarget {
                thread: author,
                agent,
                ..
            } = findings_target(store, &review)?;
            let drafts = store.drafts(thread).map_err(|e| e.to_string())?;
            if drafts.is_empty() {
                return Err("There are no findings to send.".into());
            }
            let title = store.thread(thread).map_err(|e| e.to_string())?.title;
            let list: Vec<String> = drafts
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    format!(
                        "{}. `{}:{}` {}",
                        i + 1,
                        d.path,
                        d.line,
                        crate::prs::quiet_mentions(&first_paragraph(&d.body))
                    )
                })
                .collect();
            let body = format!(
                "@{agent} findings from the review of #{} in “{title}”. Fix what holds up, push, \
                 and say what you left and why:\n\n{}",
                review.number,
                list.join("\n")
            );
            let author_title = store.thread(author).map_err(|e| e.to_string())?.title;
            (author, agent, body, (drafts.len(), author_title))
        };
        self.post_message(author, &body, None, None)?;
        let (count, author_title) = count;
        let what = if count == 1 { "finding" } else { "findings" };
        self.note(
            thread,
            &format!("Sent {count} {what} to {agent} in “{author_title}”."),
        );
        Ok(serde_json::Value::Null)
    }
}

impl Service {
    pub(crate) fn findings_target_of(&self, thread: ThreadId) -> Reply {
        let db = self.db();
        let review = db
            .store
            .thread_review(thread)
            .map_err(|e| e.to_string())?
            .ok_or("This isn't a review thread.")?;
        json(findings_target(&db.store, &review).ok())
    }
}

/// The thread in the review's project that opened the reviewed PR, and its latest agent.
fn findings_target(
    store: &crew_core::store::Store,
    review: &ThreadReview,
) -> Result<FindingsTarget, String> {
    let project = store
        .project_of_thread(review.thread)
        .map_err(|e| e.to_string())?
        .id;
    let author = store
        .thread_prs()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|pr| pr.number == review.number && pr.repo == review.repo)
        .filter(|pr| {
            store
                .project_of_thread(pr.thread)
                .is_ok_and(|p| p.id == project)
        })
        .max_by_key(|pr| store.thread(pr.thread).map_or(0, |t| t.created_at))
        .map(|pr| pr.thread)
        .ok_or_else(|| {
            format!(
                "#{} wasn't opened from a Crew thread, so there's no agent to send to.",
                review.number
            )
        })?;
    let agent = store
        .last_worked(author)
        .map_err(|e| e.to_string())?
        .and_then(|r| store.agent(r.agent).ok())
        .map(|a| a.spec.name)
        .ok_or("No agent has worked in the thread that opened this PR.")?;
    let title = store.thread(author).map_err(|e| e.to_string())?.title;
    Ok(FindingsTarget {
        thread: author,
        agent,
        title,
    })
}

fn first_paragraph(body: &str) -> String {
    let para = body.trim().split("\n\n").next().unwrap_or("");
    para.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::{PrRef, and_list, parse_pr_ref};

    #[test]
    fn parse_pr_ref_reads_numbers_and_links() {
        assert_eq!(parse_pr_ref("#1766"), Ok(PrRef::Number(1766)));
        assert_eq!(parse_pr_ref(" 1766 "), Ok(PrRef::Number(1766)));
        let link = |owner: &str, repo: &str, number| PrRef::Link {
            owner: owner.into(),
            repo: repo.into(),
            number,
        };
        for text in [
            "https://github.com/ueberdosis/tiptap/pull/1766",
            "github.com/ueberdosis/tiptap/pull/1766/files",
            "https://www.github.com/ueberdosis/tiptap/pull/1766#discussion_r1",
        ] {
            assert_eq!(
                parse_pr_ref(text),
                Ok(link("ueberdosis", "tiptap", 1766)),
                "{text}"
            );
        }
        for text in [
            "",
            "#",
            "#12a",
            "the login one",
            "https://github.com/a/b/issues/3",
        ] {
            assert_eq!(
                parse_pr_ref(text),
                Err("Paste a GitHub pull request link or #number.".into()),
                "{text}"
            );
        }
        assert_eq!(
            parse_pr_ref("https://gitlab.com/a/b/-/merge_requests/4"),
            Err("GitLab isn't supported yet.".into())
        );
        assert_eq!(and_list(&["api", "web"]), "api and web");
        assert_eq!(and_list(&["a", "b", "c"]), "a, b and c");
    }
}
