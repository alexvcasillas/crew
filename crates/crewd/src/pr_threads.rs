//! A pull request's comment threads on GitHub, read with GraphQL.

use crew_proto::{PrComment, PrThread, Side};
use serde_json::Value;

/// One page of review threads, a hundred at a time.
pub(crate) const THREADS: &str = "query reviewThreads($owner: String!, $name: String!, $number: Int!, $after: String) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { id isResolved isOutdated path line originalLine diffSide comments(first: 100) { nodes { id author { login } body createdAt url } } } } } } }";

/// `owner` and `name` out of a pull request's address on GitHub.
pub(crate) fn owner_name(url: &str) -> Option<(String, String)> {
    let rest = url.split("github.com/").nth(1)?;
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    (!owner.is_empty() && !name.is_empty()).then(|| (owner.to_string(), name.to_string()))
}

/// The threads of one page, and the cursor of the next page if there is
/// one.
pub(crate) fn parse_page(page: &Value) -> (Vec<PrThread>, Option<String>) {
    let threads = &page["data"]["repository"]["pullRequest"]["reviewThreads"];
    let nodes = threads["nodes"].as_array().cloned().unwrap_or_default();
    let list = nodes.iter().map(thread).collect();
    let info = &threads["pageInfo"];
    let next = if info["hasNextPage"].as_bool() == Some(true) {
        info["endCursor"].as_str().map(str::to_string)
    } else {
        None
    };
    (list, next)
}

fn thread(node: &Value) -> PrThread {
    let outdated = node["isOutdated"].as_bool().unwrap_or(false);
    let line = |key: &str| node[key].as_u64().map(|n| n as u32);
    let at_line = line("line");
    PrThread {
        id: node["id"].as_str().unwrap_or_default().to_string(),
        path: node["path"].as_str().unwrap_or_default().to_string(),
        line: if outdated || at_line.is_none() {
            at_line.or(line("originalLine"))
        } else {
            at_line
        },
        side: match node["diffSide"].as_str() {
            Some("LEFT") => Side::Left,
            _ => Side::Right,
        },
        outdated,
        resolved: node["isResolved"].as_bool().unwrap_or(false),
        comments: node["comments"]["nodes"]
            .as_array()
            .map(|c| c.iter().map(comment).collect())
            .unwrap_or_default(),
    }
}

fn comment(node: &Value) -> PrComment {
    PrComment {
        id: node["id"].as_str().unwrap_or_default().to_string(),
        author: node["author"]["login"]
            .as_str()
            .unwrap_or("ghost")
            .to_string(),
        body: node["body"].as_str().unwrap_or_default().to_string(),
        at: node["createdAt"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp_millis())
            .unwrap_or(0),
        url: node["url"].as_str().unwrap_or_default().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_threads_page_is_read() {
        let page: Value = serde_json::from_str(
            r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{
            "pageInfo":{"hasNextPage":true,"endCursor":"c1"},
            "nodes":[
              {"id":"T1","isResolved":false,"isOutdated":false,"path":"a.rs","line":12,"originalLine":10,"diffSide":"RIGHT",
               "comments":{"nodes":[{"id":"C1","author":{"login":"nick"},"body":"Why?","createdAt":"2026-12-10T14:31:27Z","url":"u1"}]}},
              {"id":"T2","isResolved":true,"isOutdated":true,"path":"b.rs","line":null,"originalLine":7,"diffSide":"LEFT",
               "comments":{"nodes":[{"id":"C2","author":null,"body":"Gone","createdAt":"2026-12-10T14:31:27Z","url":"u2"}]}}
            ]}}}}}"#,
        )
        .unwrap();
        let (threads, next) = parse_page(&page);
        assert_eq!(next.as_deref(), Some("c1"));
        assert_eq!(threads.len(), 2);
        assert_eq!(
            (threads[0].line, threads[0].side, threads[0].outdated),
            (Some(12), Side::Right, false)
        );
        assert_eq!(threads[0].comments[0].author, "nick");
        assert_eq!(threads[0].comments[0].id, "C1");
        assert!(threads[0].comments[0].at > 0);
        assert_eq!(
            (threads[1].line, threads[1].side, threads[1].resolved),
            (Some(7), Side::Left, true)
        );
        assert_eq!(threads[1].comments[0].author, "ghost");
    }

    #[test]
    fn owner_and_name_come_from_the_address() {
        assert_eq!(
            owner_name("https://github.com/ueberdosis/tiptap/pull/8971"),
            Some(("ueberdosis".into(), "tiptap".into()))
        );
        assert_eq!(owner_name("https://gitlab.com/a/b"), None);
    }
}
