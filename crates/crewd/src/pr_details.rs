//! Reading what `gh pr view --json` prints into a [`PrDetails`].

use chrono::{DateTime, Utc};
use crew_proto::{
    CheckState, Mergeable, PrCheck, PrComment, PrCommit, PrDetails, PrReview, ReviewDecision,
    ReviewState,
};
use serde::Deserialize;

/// The fields asked of `gh pr view`.
pub(crate) const FIELDS: &str = "additions,assignees,author,baseRefName,body,changedFiles,comments,commits,createdAt,deletions,headRefName,headRefOid,isDraft,labels,latestReviews,mergeStateStatus,mergeable,mergedAt,mergedBy,milestone,number,reviewDecision,reviewRequests,state,statusCheckRollup,title,updatedAt,url";

type Time = Option<DateTime<Utc>>;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Who {
    login: String,
    /// A team asked for a review has a name and no login.
    name: String,
    slug: String,
}

impl Who {
    fn named(self) -> String {
        [self.login, self.slug, self.name]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Named {
    name: String,
    title: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Commit {
    oid: String,
    message_headline: String,
    committed_date: Time,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Check {
    name: String,
    workflow_name: String,
    status: String,
    conclusion: String,
    details_url: String,
    started_at: Time,
    completed_at: Time,
    /// A commit status has these instead.
    context: String,
    state: String,
    target_url: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Review {
    author: Option<Who>,
    state: String,
    body: String,
    submitted_at: Time,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Comment {
    author: Option<Who>,
    body: String,
    created_at: Time,
    url: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Viewed {
    number: u64,
    url: String,
    title: String,
    state: String,
    is_draft: bool,
    author: Option<Who>,
    base_ref_name: String,
    head_ref_name: String,
    head_ref_oid: String,
    body: String,
    created_at: Time,
    updated_at: Time,
    merged_at: Time,
    merged_by: Option<Who>,
    additions: u32,
    deletions: u32,
    changed_files: u32,
    commits: Vec<Commit>,
    status_check_rollup: Vec<Check>,
    latest_reviews: Vec<Review>,
    review_requests: Vec<Who>,
    review_decision: String,
    mergeable: String,
    merge_state_status: String,
    labels: Vec<Named>,
    assignees: Vec<Who>,
    milestone: Option<Named>,
    comments: Vec<Comment>,
}

/// Unix ms. GitHub's "no time yet" is year 1, which counts as none.
fn ms(time: Time) -> Option<i64> {
    time.map(|t| t.timestamp_millis()).filter(|ms| *ms > 0)
}

fn who(who: Option<Who>) -> String {
    who.map(Who::named).unwrap_or_default()
}

fn check_state(c: &Check) -> CheckState {
    // A commit status says it all in `state`.
    if !c.state.is_empty() {
        return match c.state.as_str() {
            "SUCCESS" => CheckState::Passed,
            "FAILURE" | "ERROR" => CheckState::Failed,
            _ => CheckState::Running,
        };
    }
    match (c.status.as_str(), c.conclusion.as_str()) {
        ("COMPLETED", "SUCCESS") => CheckState::Passed,
        ("COMPLETED", "CANCELLED") => CheckState::Cancelled,
        ("COMPLETED", "SKIPPED") => CheckState::Skipped,
        ("COMPLETED", "NEUTRAL" | "STALE") => CheckState::Neutral,
        ("COMPLETED", _) => CheckState::Failed,
        ("IN_PROGRESS", _) => CheckState::Running,
        _ => CheckState::Queued,
    }
}

/// What `gh pr view --json` printed, read at `now` (Unix ms).
pub(crate) fn parse(json: &[u8], now: i64) -> Result<PrDetails, String> {
    let v: Viewed = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    Ok(PrDetails {
        number: v.number,
        url: v.url,
        title: v.title,
        state: v.state.to_lowercase(),
        draft: v.is_draft,
        author: who(v.author),
        base: v.base_ref_name,
        head: v.head_ref_name,
        body: v.body,
        created_at: ms(v.created_at).unwrap_or(0),
        updated_at: ms(v.updated_at).unwrap_or(0),
        merged_at: ms(v.merged_at),
        merged_by: v.merged_by.map(Who::named).filter(|s| !s.is_empty()),
        additions: v.additions,
        deletions: v.deletions,
        changed_files: v.changed_files,
        commits: v
            .commits
            .into_iter()
            .map(|c| PrCommit {
                sha: c.oid,
                headline: c.message_headline,
                at: ms(c.committed_date).unwrap_or(0),
            })
            .collect(),
        checks: v
            .status_check_rollup
            .into_iter()
            .map(|c| {
                let state = check_state(&c);
                let status = c.name.is_empty();
                PrCheck {
                    name: if status { c.context } else { c.name },
                    workflow: c.workflow_name,
                    state,
                    url: if status { c.target_url } else { c.details_url },
                    started_at: ms(c.started_at),
                    completed_at: ms(c.completed_at),
                }
            })
            .collect(),
        reviews: v
            .latest_reviews
            .into_iter()
            .map(|r| PrReview {
                author: who(r.author),
                state: match r.state.as_str() {
                    "APPROVED" => ReviewState::Approved,
                    "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
                    "DISMISSED" => ReviewState::Dismissed,
                    "PENDING" => ReviewState::Pending,
                    _ => ReviewState::Commented,
                },
                body: r.body,
                at: ms(r.submitted_at).unwrap_or(0),
            })
            .collect(),
        review_requests: v
            .review_requests
            .into_iter()
            .map(Who::named)
            .filter(|s| !s.is_empty())
            .collect(),
        review_decision: match v.review_decision.as_str() {
            "APPROVED" => Some(ReviewDecision::Approved),
            "CHANGES_REQUESTED" => Some(ReviewDecision::ChangesRequested),
            "REVIEW_REQUIRED" => Some(ReviewDecision::ReviewRequired),
            _ => None,
        },
        mergeable: match v.mergeable.as_str() {
            "MERGEABLE" => Mergeable::Yes,
            "CONFLICTING" => Mergeable::Conflicts,
            _ => Mergeable::Unknown,
        },
        merge_state: v.merge_state_status,
        labels: v.labels.into_iter().map(|l| l.name).collect(),
        assignees: v.assignees.into_iter().map(Who::named).collect(),
        milestone: v.milestone.map(|m| m.title).filter(|t| !t.is_empty()),
        comments: v
            .comments
            .into_iter()
            .map(|c| PrComment {
                id: String::new(),
                author: who(c.author),
                body: c.body,
                at: ms(c.created_at).unwrap_or(0),
                url: c.url,
            })
            .collect(),
        fetched_at: now,
        viewer: String::new(),
        head_sha: v.head_ref_oid,
    })
}

/// The ids of the Actions runs whose checks failed, each once, read off
/// the checks' pages (`…/actions/runs/<id>/job/<job>`).
pub(crate) fn failed_runs(details: &PrDetails) -> Vec<String> {
    let mut runs: Vec<String> = Vec::new();
    for check in &details.checks {
        if check.state != CheckState::Failed {
            continue;
        }
        let Some(rest) = check.url.split("/actions/runs/").nth(1) else {
            continue;
        };
        let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !id.is_empty() && !runs.contains(&id) {
            runs.push(id);
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `gh pr view` prints it, cut down.
    const OPEN: &str = r#"{
      "additions": 770, "deletions": 5537, "changedFiles": 187,
      "assignees": [{"login": "mara"}],
      "author": {"id": "x", "is_bot": false, "login": "alexvcasillas", "name": "Alex"},
      "baseRefName": "main", "headRefName": "crew/sentinel", "headRefOid": "60db6bd0",
      "body": "Why\n\n- one",
      "comments": [{"author": {"login": "mara"}, "body": "Nice.", "createdAt": "2026-12-10T10:30:00Z", "url": "https://github.com/a/b/pull/31#issuecomment-1"}],
      "commits": [{"authoredDate": "2026-12-10T10:16:39Z", "committedDate": "2026-12-10T10:16:39Z", "messageBody": "", "messageHeadline": "feat: optimize", "oid": "60db6bd0"}],
      "createdAt": "2026-12-10T10:16:54Z", "updatedAt": "2026-12-10T10:20:00Z",
      "isDraft": true,
      "labels": [{"id": "l", "name": "performance", "color": "fff"}],
      "latestReviews": [
        {"author": {"login": "mara"}, "state": "CHANGES_REQUESTED", "body": "The loop still polls.", "submittedAt": "2026-12-10T10:40:00Z"},
        {"author": {"login": "jonas"}, "state": "APPROVED", "body": "", "submittedAt": "2026-12-10T10:41:00Z"}
      ],
      "mergeStateStatus": "UNSTABLE", "mergeable": "MERGEABLE",
      "mergedAt": null, "mergedBy": null,
      "milestone": {"number": 1, "title": "v0.2"},
      "number": 31,
      "reviewDecision": "CHANGES_REQUESTED",
      "reviewRequests": [{"__typename": "User", "login": "kim"}, {"__typename": "Team", "name": "Core", "slug": "core"}],
      "state": "OPEN",
      "statusCheckRollup": [
        {"__typename": "CheckRun", "completedAt": "0001-01-01T00:00:00Z", "conclusion": "", "detailsUrl": "https://github.com/a/b/actions/runs/1/job/2", "name": "check", "startedAt": "2026-12-10T10:17:02Z", "status": "IN_PROGRESS", "workflowName": "CI"},
        {"__typename": "CheckRun", "completedAt": "2026-12-10T10:21:02Z", "conclusion": "SUCCESS", "detailsUrl": "u2", "name": "clippy", "startedAt": "2026-12-10T10:17:02Z", "status": "COMPLETED", "workflowName": "CI"},
        {"__typename": "CheckRun", "completedAt": "2026-12-10T10:21:02Z", "conclusion": "FAILURE", "detailsUrl": "u3", "name": "test", "startedAt": "2026-12-10T10:17:02Z", "status": "COMPLETED", "workflowName": "CI"},
        {"__typename": "CheckRun", "conclusion": "", "name": "deploy", "status": "QUEUED", "workflowName": "CD"},
        {"__typename": "CheckRun", "conclusion": "SKIPPED", "name": "docs", "status": "COMPLETED"},
        {"__typename": "CheckRun", "conclusion": "CANCELLED", "name": "bench", "status": "COMPLETED"},
        {"__typename": "StatusContext", "context": "vercel", "state": "SUCCESS", "targetUrl": "https://vercel.com/x", "startedAt": "2026-12-10T10:17:02Z"},
        {"__typename": "StatusContext", "context": "coverage", "state": "PENDING", "targetUrl": ""},
        {"__typename": "StatusContext", "context": "lint", "state": "ERROR", "targetUrl": ""}
      ],
      "title": "Optimize Crew", "url": "https://github.com/a/b/pull/31"
    }"#;

    #[test]
    fn an_open_pull_request_is_read() {
        let d = parse(OPEN.as_bytes(), 99).unwrap();
        assert_eq!((d.number, d.title.as_str()), (31, "Optimize Crew"));
        assert_eq!(d.state, "open");
        assert!(d.draft);
        assert_eq!(d.author, "alexvcasillas");
        assert_eq!(
            (d.base.as_str(), d.head.as_str()),
            ("main", "crew/sentinel")
        );
        assert_eq!(d.body, "Why\n\n- one");
        assert_eq!(
            (d.additions, d.deletions, d.changed_files),
            (770, 5537, 187)
        );
        assert_eq!(d.created_at, 1_796_897_814_000);
        assert_eq!((d.merged_at, d.merged_by.as_deref()), (None, None));
        assert_eq!(d.commits.len(), 1);
        assert_eq!(d.commits[0].headline, "feat: optimize");
        assert_eq!(d.labels, ["performance"]);
        assert_eq!(d.assignees, ["mara"]);
        assert_eq!(d.milestone.as_deref(), Some("v0.2"));
        assert_eq!(d.review_requests, ["kim", "core"]);
        assert_eq!(d.review_decision, Some(ReviewDecision::ChangesRequested));
        assert_eq!(d.mergeable, Mergeable::Yes);
        assert_eq!(d.merge_state, "UNSTABLE");
        assert_eq!(d.fetched_at, 99);
        assert_eq!(d.head_sha, "60db6bd0");

        let reviews: Vec<(&str, ReviewState)> = d
            .reviews
            .iter()
            .map(|r| (r.author.as_str(), r.state))
            .collect();
        assert_eq!(
            reviews,
            [
                ("mara", ReviewState::ChangesRequested),
                ("jonas", ReviewState::Approved)
            ]
        );
        assert_eq!(d.reviews[0].body, "The loop still polls.");
        assert_eq!(d.comments[0].author, "mara");
        assert_eq!(d.comments[0].body, "Nice.");
    }

    #[test]
    fn checks_and_statuses_read_as_one_list() {
        let d = parse(OPEN.as_bytes(), 0).unwrap();
        let checks: Vec<(&str, CheckState)> = d
            .checks
            .iter()
            .map(|c| (c.name.as_str(), c.state))
            .collect();
        assert_eq!(
            checks,
            [
                ("check", CheckState::Running),
                ("clippy", CheckState::Passed),
                ("test", CheckState::Failed),
                ("deploy", CheckState::Queued),
                ("docs", CheckState::Skipped),
                ("bench", CheckState::Cancelled),
                ("vercel", CheckState::Passed),
                ("coverage", CheckState::Running),
                ("lint", CheckState::Failed),
            ]
        );
        // A check still running has no end: GitHub's year 1 isn't one.
        assert_eq!(d.checks[0].completed_at, None);
        assert!(d.checks[0].started_at.is_some());
        assert_eq!(d.checks[0].workflow, "CI");
        assert_eq!(
            d.checks[0].url,
            "https://github.com/a/b/actions/runs/1/job/2"
        );
        assert_eq!(d.checks[6].url, "https://vercel.com/x");
    }

    #[test]
    fn failed_checks_name_their_runs_once() {
        let mut d = parse(OPEN.as_bytes(), 0).unwrap();
        // "test" failed with the page `u3`, which names no run.
        assert!(failed_runs(&d).is_empty());
        for (ix, url) in [
            "https://github.com/a/b/actions/runs/77/job/1",
            "https://github.com/a/b/actions/runs/77/job/2",
            "https://github.com/a/b/actions/runs/91/job/3",
        ]
        .into_iter()
        .enumerate()
        {
            d.checks[ix].state = CheckState::Failed;
            d.checks[ix].url = url.into();
        }
        assert_eq!(failed_runs(&d), ["77", "91"]);
    }

    #[test]
    fn a_merged_one_says_who_and_when() {
        let json = r#"{"number": 29, "state": "MERGED", "mergeable": "UNKNOWN",
            "mergedAt": "2026-12-08T14:10:00Z", "mergedBy": {"login": "alexvcasillas"},
            "reviewDecision": "", "milestone": null, "author": null}"#;
        let d = parse(json.as_bytes(), 0).unwrap();
        assert_eq!(d.state, "merged");
        assert_eq!(d.merged_by.as_deref(), Some("alexvcasillas"));
        assert!(d.merged_at.is_some());
        assert_eq!(d.mergeable, Mergeable::Unknown);
        assert_eq!(d.review_decision, None);
        assert_eq!(d.author, "", "a deleted account");
        assert!(parse(b"not json", 0).is_err());
    }
}
