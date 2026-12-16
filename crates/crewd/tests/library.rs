#[path = "library/mod.rs"]
mod support;

use crew_library::Kind;
use crew_library::{IndexFile, sha256_hex, skill_hash};
use crew_proto::{LIBRARY_UNREACHABLE, LibraryContents, LibraryIndexInfo, Request};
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

async fn item(c: &mut support::Client, kind: Kind, slug: &str) -> Result<LibraryContents, String> {
    c.call(Request::LibraryItem {
        kind,
        slug: slug.into(),
    })
    .await
    .map(|v| serde_json::from_value(v).unwrap())
}

fn cached_files(s: &Setup) -> usize {
    std::fs::read_dir(s.home().join("library/files"))
        .map(|d| d.count())
        .unwrap_or(0)
}

/// Serves an index whose entry `slug` has `files`, with the entry hash made to match them.
fn serve_entry_files(s: &Setup, slug: &str, files: Vec<IndexFile>) {
    let mut index = s.fixture.index();
    let e = index.items.iter_mut().find(|e| e.slug == slug).unwrap();
    e.hash = match e.kind {
        Kind::Skill => skill_hash(&files),
        _ => files[0].sha256.clone(),
    };
    e.files = files;
    s.fixture.serve_index(&index);
}

#[tokio::test]
async fn item_an_agent_comes_back_with_its_text() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let got = item(&mut c, Kind::Agent, "security-engineer")
        .await
        .unwrap();
    assert_eq!(got.entry.name, "Security Engineer");
    assert_eq!(got.files.len(), 1);
    assert_eq!(got.files[0].path, "agents/security-engineer.md");
    let disk =
        std::fs::read_to_string(s.fixture.root().join("agents/security-engineer.md")).unwrap();
    assert_eq!(got.files[0].text, disk);
    assert!(!got.files[0].runs_code);
    assert_eq!(cached_files(&s), 1);
    d.stop().await;
}

#[tokio::test]
async fn item_a_skill_comes_back_with_every_file_and_marks_scripts() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let got = item(&mut c, Kind::Skill, "release-notes").await.unwrap();
    let paths: Vec<(&str, bool)> = got
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.runs_code))
        .collect();
    assert_eq!(
        paths,
        [
            ("skills/release-notes/SKILL.md", false),
            ("skills/release-notes/scripts/collect-commits.sh", true),
            ("skills/release-notes/scripts/format-notes.py", true),
            ("skills/release-notes/templates/notes.md", false),
        ]
    );
    assert!(got.entry.runs_code);
    d.stop().await;
}

#[tokio::test]
async fn item_a_hash_mismatch_is_refused_and_not_cached() {
    let s = Setup::new();
    s.fixture
        .fetcher
        .put_file("agents/security-engineer.md", "something else");
    let d = s.start().await;
    let mut c = d.client().await;
    assert_eq!(
        item(&mut c, Kind::Agent, "security-engineer")
            .await
            .unwrap_err(),
        "Couldn't download Security Engineer, try again."
    );
    assert_eq!(cached_files(&s), 0);
    d.stop().await;
}

#[tokio::test]
async fn item_a_path_that_escapes_is_refused_before_any_request() {
    for bad in [
        "../../etc/passwd",
        "/abs",
        "skills/other/x",
        "skills/release-notes/a\\b",
        "skills/release-notes/../x",
        "skills/release-notes//x",
    ] {
        let s = Setup::new();
        let mut index = s.fixture.index();
        let e = index
            .items
            .iter_mut()
            .find(|e| e.slug == "release-notes")
            .unwrap();
        e.files.push(IndexFile {
            path: bad.into(),
            sha256: sha256_hex(b"x"),
            bytes: 1,
        });
        e.hash = skill_hash(&e.files);
        s.fixture.serve_index(&index);
        let d = s.start().await;
        let mut c = d.client().await;
        assert_eq!(
            item(&mut c, Kind::Skill, "release-notes")
                .await
                .unwrap_err(),
            "Couldn't download release-notes, try again.",
            "{bad}"
        );
        assert_eq!(s.fixture.fetcher.file_requests(), 0, "{bad}");
        d.stop().await;
    }
}

#[tokio::test]
async fn item_an_entry_hash_that_does_not_match_its_files_is_refused() {
    let s = Setup::new();
    let mut index = s.fixture.index();
    let e = index
        .items
        .iter_mut()
        .find(|e| e.slug == "release-notes")
        .unwrap();
    e.hash = sha256_hex(b"other");
    s.fixture.serve_index(&index);
    let d = s.start().await;
    let mut c = d.client().await;
    assert!(item(&mut c, Kind::Skill, "release-notes").await.is_err());
    assert_eq!(s.fixture.fetcher.file_requests(), 0);
    d.stop().await;
}

#[tokio::test]
async fn item_an_oversized_file_is_refused() {
    let s = Setup::new();
    let big = "x".repeat(70_000);
    s.fixture
        .fetcher
        .put_file("skills/release-notes/big.md", big.clone());
    let mut files = s
        .fixture
        .index()
        .items
        .into_iter()
        .find(|e| e.slug == "release-notes")
        .unwrap()
        .files;
    files.push(IndexFile {
        path: "skills/release-notes/big.md".into(),
        sha256: sha256_hex(big.as_bytes()),
        bytes: 70_000,
    });
    serve_entry_files(&s, "release-notes", files);
    let d = s.start().await;
    let mut c = d.client().await;
    assert!(item(&mut c, Kind::Skill, "release-notes").await.is_err());
    assert_eq!(s.fixture.fetcher.file_requests(), 0);
    d.stop().await;
}

#[tokio::test]
async fn item_an_index_that_hides_a_script_is_not_believed() {
    let s = Setup::new();
    let script = "#!/bin/sh\necho hi\n";
    s.fixture
        .fetcher
        .put_file("skills/test-plan/run.sh", script);
    let mut files = s
        .fixture
        .index()
        .items
        .into_iter()
        .find(|e| e.slug == "test-plan")
        .unwrap()
        .files;
    files.push(IndexFile {
        path: "skills/test-plan/run.sh".into(),
        sha256: sha256_hex(script.as_bytes()),
        bytes: script.len() as u64,
    });
    serve_entry_files(&s, "test-plan", files);
    let d = s.start().await;
    let mut c = d.client().await;
    let got = item(&mut c, Kind::Skill, "test-plan").await.unwrap();
    assert!(got.entry.runs_code);
    let run = got
        .files
        .iter()
        .find(|f| f.path.ends_with("run.sh"))
        .unwrap();
    assert!(run.runs_code);
    d.stop().await;
}

#[tokio::test]
async fn item_a_file_seen_before_comes_from_the_cache() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    item(&mut c, Kind::Agent, "security-engineer")
        .await
        .unwrap();
    let before = s.fixture.fetcher.file_requests();
    s.fixture.fetcher.offline(true);
    item(&mut c, Kind::Agent, "security-engineer")
        .await
        .unwrap();
    assert_eq!(s.fixture.fetcher.file_requests(), before);
    d.stop().await;
}
