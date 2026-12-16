#[path = "library/mod.rs"]
mod support;

use crew_library::Kind;
use crew_proto::{LIBRARY_UNREACHABLE, LibraryIndexInfo, Request};
use support::*;

async fn open(c: &mut support::Client, refresh: bool) -> Result<LibraryIndexInfo, String> {
    c.call(Request::LibraryIndex { refresh })
        .await
        .map(|v| serde_json::from_value(v).unwrap())
}

#[tokio::test]
async fn opening_the_library_pins_one_commit_then_reads_everything_at_it() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let info = open(&mut c, false).await.unwrap();
    assert_eq!(info.commit, SHA);
    assert!(!info.from_cache);
    assert_eq!(info.fetched_at_ms, NOW);
    assert!(
        info.items
            .iter()
            .any(|e| e.slug == "security-engineer" && e.kind == Kind::Agent)
    );
    let urls = s.fixture.fetcher.urls();
    assert_eq!(urls[0], COMMIT_URL);
    assert!(urls.len() > 1);
    assert!(urls[1..].iter().all(|u| u.contains(SHA)), "{urls:?}");
    d.stop().await;
}

#[tokio::test]
async fn a_fresh_cache_makes_no_request() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    open(&mut c, false).await.unwrap();
    let before = s.fixture.fetcher.count();
    s.advance(HOUR / 2);
    let again = open(&mut c, false).await.unwrap();
    assert_eq!(s.fixture.fetcher.count(), before);
    assert_eq!(again.fetched_at_ms, NOW);
    open(&mut c, true).await.unwrap();
    assert_eq!(s.fixture.fetcher.count(), before + 2);
    d.stop().await;
}

#[tokio::test]
async fn a_stale_cache_is_used_when_github_is_down() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let first = open(&mut c, false).await.unwrap();
    s.advance(2 * HOUR);
    s.fixture.fetcher.offline(true);
    let cached = open(&mut c, false).await.unwrap();
    assert!(cached.from_cache);
    assert_eq!(cached.items, first.items);
    assert_eq!(cached.commit, SHA);
    assert_eq!(cached.fetched_at_ms, NOW);
    d.stop().await;
}

#[tokio::test]
async fn no_cache_and_no_network_says_cant_reach_the_library() {
    let s = Setup::new();
    s.fixture.fetcher.offline(true);
    let d = s.start().await;
    let mut c = d.client().await;
    assert_eq!(open(&mut c, false).await.unwrap_err(), LIBRARY_UNREACHABLE);
    d.stop().await;
}

#[tokio::test]
async fn a_bad_sha_or_an_index_that_does_not_parse_is_unreachable_not_a_panic() {
    let s = Setup::new();
    s.fixture.fetcher.put(COMMIT_URL, "not-a-sha");
    let d = s.start().await;
    let mut c = d.client().await;
    assert_eq!(open(&mut c, true).await.unwrap_err(), LIBRARY_UNREACHABLE);
    s.fixture.fetcher.put(COMMIT_URL, SHA);
    s.fixture.fetcher.put_file("index.json", "{");
    assert_eq!(open(&mut c, true).await.unwrap_err(), LIBRARY_UNREACHABLE);
    assert!(!s.home().join("library/index.json").exists());
    d.stop().await;
}

#[tokio::test]
async fn items_needing_a_newer_crew_are_hidden() {
    let s = Setup::new();
    let mut index = s.fixture.index();
    let base = index.items[0].clone();
    for (slug, min) in [("from-the-future", "99.0.0"), ("from-the-past", "0.1.0")] {
        let mut e = base.clone();
        e.slug = slug.into();
        e.min_crew = Some(min.into());
        index.items.push(e);
    }
    s.fixture.serve_index(&index);
    let d = s.start().await;
    let mut c = d.client().await;
    let info = open(&mut c, false).await.unwrap();
    let slugs: Vec<&str> = info.items.iter().map(|e| e.slug.as_str()).collect();
    assert!(slugs.contains(&"from-the-past"));
    assert!(!slugs.contains(&"from-the-future"));
    s.advance(2 * HOUR);
    s.fixture.fetcher.offline(true);
    let cached = open(&mut c, false).await.unwrap();
    assert!(!cached.items.iter().any(|e| e.slug == "from-the-future"));
    d.stop().await;
}

#[tokio::test]
async fn nothing_else_leaves_the_machine() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    open(&mut c, false).await.unwrap();
    open(&mut c, true).await.unwrap();
    let requests = s.fixture.fetcher.requests.lock().unwrap().clone();
    let home = s.tmp.path().to_str().unwrap().to_string();
    for (url, accept) in &requests {
        assert!(
            url == COMMIT_URL || url.starts_with(&format!("{RAW_BASE}/{SHA}/library/")),
            "{url}"
        );
        assert!(!url.contains(&home));
        match accept.as_deref() {
            None => {}
            Some(a) => assert_eq!(a, SHA_ACCEPT),
        }
        if url == COMMIT_URL {
            assert_eq!(accept.as_deref(), Some(SHA_ACCEPT));
        }
    }
    d.stop().await;
}
