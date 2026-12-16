#[path = "library/mod.rs"]
mod support;

use crew_core::agent::{PermissionMode, Runtime};
use crew_core::ids::AgentId;
use crew_core::store::StoredAgent;
use crew_library::Kind;
use crew_library::{IndexFile, sha256_hex, skill_hash};
use crew_proto::{
    LIBRARY_NAME_TAKEN, LIBRARY_UNREACHABLE, LibraryContents, LibraryIndexInfo, LibraryUpdate,
    Request,
};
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

fn add_req(slug: &str, name: Option<&str>, bundled: bool) -> Request {
    Request::AddLibraryAgent {
        slug: slug.into(),
        name: name.map(str::to_string),
        runtime: Runtime::Codex,
        model: "gpt-5.5".into(),
        permission_mode: PermissionMode::ReadOnly,
        bundled,
    }
}

async fn add(c: &mut support::Client, slug: &str, name: Option<&str>) -> Result<AgentId, String> {
    c.call(add_req(slug, name, false))
        .await
        .map(|v| serde_json::from_value(v).unwrap())
}

async fn agents(c: &mut support::Client) -> Vec<StoredAgent> {
    c.ok(Request::ListAgents {
        include_deleted: false,
    })
    .await
}

async fn updates(c: &mut support::Client) -> Vec<LibraryUpdate> {
    c.ok(Request::LibraryUpdates).await
}

fn store(s: &Setup) -> crew_core::store::Store {
    crew_core::store::Store::open(&s.home().join("crew.db")).unwrap()
}

fn instructions_of(s: &Setup, slug: &str) -> String {
    let text = std::fs::read_to_string(s.fixture.root().join(format!("agents/{slug}.md"))).unwrap();
    crew_library::parse_agent_text(slug, &text)
        .unwrap()
        .instructions
}

/// Changes the library's copy of `slug` and opens the library again.
async fn library_changes(s: &Setup, c: &mut support::Client, slug: &str, line: &str) {
    s.fixture
        .edit(&format!("agents/{slug}.md"), |t| format!("{t}\n{line}\n"));
    s.fixture.publish();
    open(c, true).await.unwrap();
}

#[tokio::test]
async fn agent_adding_copies_the_library_text_with_the_users_choices() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    let all = agents(&mut c).await;
    let a = all.iter().find(|a| a.id == id).unwrap();
    assert_eq!(a.spec.name, "Security Engineer");
    assert_eq!(a.spec.role, "Security reviewer");
    assert_eq!(
        a.spec.instructions,
        instructions_of(&s, "security-engineer")
    );
    assert_eq!(a.spec.runtime, Runtime::Codex);
    assert_eq!(a.spec.model, "gpt-5.5");
    assert_eq!(a.spec.permission_mode, PermissionMode::ReadOnly);
    d.stop().await;
}

#[tokio::test]
async fn agent_provenance_records_slug_hash_and_text() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    let entry = s
        .fixture
        .index()
        .items
        .into_iter()
        .find(|e| e.slug == "security-engineer")
        .unwrap();
    d.stop().await;
    let item = store(&s).library_item(id).unwrap().unwrap();
    assert_eq!(item.slug, "security-engineer");
    assert_eq!(item.hash, entry.hash);
    assert_eq!(item.text, instructions_of(&s, "security-engineer"));
    assert_eq!(item.added_at_ms, NOW);
    assert_eq!(item.dismissed_hash, None);
}

#[tokio::test]
async fn agent_a_taken_name_is_refused_and_nothing_is_written() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    add(&mut c, "security-engineer", None).await.unwrap();
    assert_eq!(
        add(&mut c, "security-engineer", None).await.unwrap_err(),
        LIBRARY_NAME_TAKEN
    );
    assert_eq!(
        add(&mut c, "forge", Some("security engineer"))
            .await
            .unwrap_err(),
        LIBRARY_NAME_TAKEN
    );
    let existing = agents(&mut c).await[0].spec.clone();
    c.call(Request::CreateAgent {
        spec: crew_core::agent::AgentSpec {
            name: "Forge".into(),
            ..existing
        },
    })
    .await
    .unwrap();
    assert_eq!(
        c.call(add_req("forge", None, true)).await.unwrap_err(),
        LIBRARY_NAME_TAKEN
    );
    assert_eq!(
        c.call(add_req("forge", Some("forge"), true))
            .await
            .unwrap_err(),
        LIBRARY_NAME_TAKEN
    );
    assert_eq!(agents(&mut c).await.len(), 2);
    d.stop().await;
    assert_eq!(store(&s).library_items().unwrap().len(), 1);
}

#[tokio::test]
async fn agent_renaming_on_add_works() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    c.call(add_req("forge", None, true)).await.unwrap();
    let id: AgentId = c.ok(add_req("forge", Some("Forge 2"), true)).await;
    let all = agents(&mut c).await;
    assert_eq!(
        all.iter().find(|a| a.id == id).unwrap().spec.name,
        "Forge 2"
    );
    d.stop().await;
    assert_eq!(store(&s).library_item(id).unwrap().unwrap().slug, "forge");
}

#[tokio::test]
async fn agent_a_starter_adds_offline_from_the_bundled_file() {
    let s = Setup::new();
    s.fixture.fetcher.offline(true);
    let d = s.start().await;
    let mut c = d.client().await;
    let id: AgentId = c.ok(add_req("sentinel", None, true)).await;
    let all = agents(&mut c).await;
    let file = crew_library::starter("sentinel").unwrap();
    assert_eq!(all[0].spec.name, "Sentinel");
    assert_eq!(all[0].spec.instructions, file.instructions);
    assert_eq!(s.fixture.fetcher.count(), 0);
    assert!(updates(&mut c).await.is_empty());
    d.stop().await;
    let item = store(&s).library_item(id).unwrap().unwrap();
    assert_eq!(
        item.hash,
        crew_library::sha256_hex(crew_library::starter_text("sentinel").unwrap().as_bytes())
    );
}

#[tokio::test]
async fn agent_bundled_is_refused_for_a_non_starter() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    assert!(
        c.call(add_req("security-engineer", None, true))
            .await
            .is_err()
    );
    assert!(agents(&mut c).await.is_empty());
    assert_eq!(s.fixture.fetcher.count(), 0);
    d.stop().await;
}

#[tokio::test]
async fn agent_a_download_failure_adds_nothing() {
    let s = Setup::new();
    s.fixture
        .fetcher
        .put_file("agents/security-engineer.md", "tampered");
    let d = s.start().await;
    let mut c = d.client().await;
    assert_eq!(
        add(&mut c, "security-engineer", None).await.unwrap_err(),
        "Couldn't download Security Engineer, try again."
    );
    assert!(agents(&mut c).await.is_empty());
    d.stop().await;
}

#[tokio::test]
async fn update_shows_when_the_library_changes() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    let old = instructions_of(&s, "security-engineer");
    assert!(updates(&mut c).await.is_empty());
    library_changes(&s, &mut c, "security-engineer", "Check the logs too.").await;
    let new = instructions_of(&s, "security-engineer");
    let requests = s.fixture.fetcher.count();
    let list = updates(&mut c).await;
    assert_eq!(
        s.fixture.fetcher.count(),
        requests,
        "no network for the list"
    );
    assert_eq!(list.len(), 1);
    let u = &list[0];
    assert_eq!(u.agent, id);
    assert_eq!(u.slug, "security-engineer");
    assert_eq!(u.name, "Security Engineer");
    assert!(!u.edited);
    assert_eq!(u.added_at_ms, NOW);
    assert_eq!(u.old_text, old);
    assert_eq!(u.new_text, new);
    assert_eq!(u.mine_text, old);
    assert_eq!(u.old_tokens, crew_library::estimate_tokens(&old));
    assert_eq!(u.new_tokens, crew_library::estimate_tokens(&new));
    c.call(Request::ApplyLibraryUpdate {
        agent: id,
        replace_edits: false,
    })
    .await
    .unwrap();
    assert!(updates(&mut c).await.is_empty());
    let a = agents(&mut c)
        .await
        .into_iter()
        .find(|a| a.id == id)
        .unwrap();
    assert_eq!(a.spec.instructions, new);
    d.stop().await;
}

#[tokio::test]
async fn update_an_edited_agent_is_flagged_and_not_replaced_without_consent() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    let mut spec = agents(&mut c).await[0].spec.clone();
    spec.instructions.push_str("\nMy own rule.\n");
    spec.name = "Sec".into();
    c.call(Request::UpdateAgent {
        agent: id,
        spec: spec.clone(),
    })
    .await
    .unwrap();
    library_changes(&s, &mut c, "security-engineer", "Check the logs too.").await;
    let list = updates(&mut c).await;
    assert_eq!(list.len(), 1);
    assert!(list[0].edited);
    assert_eq!(list[0].mine_text, spec.instructions);
    assert_eq!(list[0].name, "Sec");
    assert_eq!(
        c.call(Request::ApplyLibraryUpdate {
            agent: id,
            replace_edits: false,
        })
        .await
        .unwrap_err(),
        "Your edits would be replaced."
    );
    assert_eq!(agents(&mut c).await[0].spec, spec);
    c.call(Request::ApplyLibraryUpdate {
        agent: id,
        replace_edits: true,
    })
    .await
    .unwrap();
    let after = agents(&mut c).await[0].spec.clone();
    assert_eq!(after.instructions, instructions_of(&s, "security-engineer"));
    assert_eq!(
        crew_core::agent::AgentSpec {
            instructions: spec.instructions.clone(),
            ..after
        },
        spec
    );
    assert!(updates(&mut c).await.is_empty());
    d.stop().await;
}

#[tokio::test]
async fn keep_mine_hides_the_notice_until_the_library_changes_again() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    library_changes(&s, &mut c, "security-engineer", "One.").await;
    assert_eq!(updates(&mut c).await.len(), 1);
    c.call(Request::KeepLibraryVersion { agent: id })
        .await
        .unwrap();
    assert!(updates(&mut c).await.is_empty());
    open(&mut c, true).await.unwrap();
    assert!(updates(&mut c).await.is_empty());
    library_changes(&s, &mut c, "security-engineer", "Two.").await;
    assert_eq!(updates(&mut c).await.len(), 1);
    d.stop().await;
}

#[tokio::test]
async fn update_a_deleted_agent_leaves_no_update() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    library_changes(&s, &mut c, "security-engineer", "One.").await;
    assert_eq!(updates(&mut c).await.len(), 1);
    c.call(Request::DeleteAgent { agent: id }).await.unwrap();
    assert!(updates(&mut c).await.is_empty());
    assert!(
        c.call(Request::ApplyLibraryUpdate {
            agent: id,
            replace_edits: true,
        })
        .await
        .is_err()
    );
    d.stop().await;
}
