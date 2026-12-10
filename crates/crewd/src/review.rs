//! Reviews of other people's pull requests: what a review thread
//! reviews, found by a link or a number, and the read-only checkout of
//! its code the thread's runs work in.

use crew_core::ids::ChannelId;
use crew_core::store::StoredProject;
use crew_proto::{CheckState, GhStatus, PrDetails, PrLookup};

use crate::prs::GhError;
use crate::service::{Reply, Service, json};

/// A pull request as you name it.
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

/// What a pull request field holds, read.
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

/// What a lookup answers, from what `gh pr view` said.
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
    pub(crate) details: PrDetails,
}

impl Service {
    /// Answers `LookUpPr`.
    pub(crate) async fn look_up_pr(&self, channel: ChannelId, pr: String) -> Reply {
        let found = self.find_pr(channel, &pr).await?;
        json(lookup_of(&found.repo, found.details))
    }

    /// The pull request `pr` names, in the repo of `channel`'s project.
    pub(crate) async fn find_pr(&self, channel: ChannelId, pr: &str) -> Result<Found, String> {
        let named = parse_pr_ref(pr)?;
        let project = {
            let db = self.db();
            let channel = db.store.channel(channel).map_err(|e| e.to_string())?;
            db.store
                .project(channel.project)
                .map_err(|e| e.to_string())?
        };
        match self.refresh_gh_status().await {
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
                let Some((dir, _)) = repos.iter().find(|(_, name)| name.to_lowercase() == wanted)
                else {
                    return Err(format!(
                        "That pull request isn't in this project's repo ({}).",
                        names()
                    ));
                };
                self.pr_in(&project, dir, number)
                    .await?
                    .ok_or_else(|| self.not_a_pr(number, &names()))
            }
            PrRef::Number(number) => {
                let mut found = Vec::new();
                for (dir, _) in &repos {
                    if let Some(pr) = self.pr_in(&project, dir, number).await? {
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
        dir: &str,
        number: u64,
    ) -> Result<Option<Found>, String> {
        match self.gh().view(&src(project, dir), number).await {
            Ok(details) => Ok(Some(Found {
                repo: dir.to_string(),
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

/// The project's own checkout of its repo `dir`.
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
