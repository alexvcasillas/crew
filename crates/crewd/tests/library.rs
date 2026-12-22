#[path = "library/mod.rs"]
mod support;

use crew_core::agent::{PermissionMode, Runtime};
use crew_core::ids::{AgentId, ChannelId, ProjectId};
use crew_core::store::StoredAgent;
use crew_library::Kind;
use crew_library::{IndexFile, sha256_hex, skill_hash};
use crew_proto::{
    LIBRARY_NAME_TAKEN, LIBRARY_UNREACHABLE, LibraryContents, LibraryIndexInfo, LibraryUpdate,
    MemberChoice, Request, TeamMember, TeamTemplateInfo,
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
        hash: library_hash(slug),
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
    let hash = s
        .fixture
        .index()
        .items
        .into_iter()
        .find(|e| e.slug == slug)
        .unwrap()
        .hash;
    let started = std::time::Instant::now();
    while !updates(c).await.iter().any(|u| u.hash == hash) {
        assert!(started.elapsed() < WAIT, "the update never showed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn agent_adding_copies_the_library_text_with_the_users_choices() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    let all = agents(&mut c).await;
    let a = all.iter().find(|a| a.id == id).unwrap();
    assert_eq!(a.spec.name, "Security-Engineer", "one @mentionable word");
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
        "Forge-2",
        "made one @mentionable word"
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
    assert_eq!(u.name, "Security-Engineer");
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
        hash: u.hash.clone(),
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
            hash: list[0].hash.clone(),
        })
        .await
        .unwrap_err(),
        "Your edits would be replaced."
    );
    assert_eq!(agents(&mut c).await[0].spec, spec);
    c.call(Request::ApplyLibraryUpdate {
        agent: id,
        replace_edits: true,
        hash: list[0].hash.clone(),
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
    let shown = updates(&mut c).await;
    assert_eq!(shown.len(), 1);
    c.call(Request::KeepLibraryVersion {
        agent: id,
        hash: shown[0].hash.clone(),
    })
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
            hash: library_hash("security-engineer"),
        })
        .await
        .is_err()
    );
    d.stop().await;
}

fn choice(slug: &str) -> MemberChoice {
    MemberChoice {
        slug: slug.into(),
        hash: library_hash(slug),
        runtime: Runtime::ClaudeCode,
        model: "sonnet".into(),
        permission_mode: PermissionMode::EditFiles,
    }
}

/// Adds a library team that isn't one of the three built in.
fn publish_team(s: &Setup, slug: &str, name: &str, agents: &[&str]) {
    let json = serde_json::json!({
        "name": name,
        "description": "A team for tests.",
        "agents": agents,
    });
    std::fs::write(
        s.fixture.root().join(format!("teams/{slug}.json")),
        serde_json::to_string_pretty(&json).unwrap() + "\n",
    )
    .unwrap();
    s.fixture.publish();
}

async fn add_team(
    c: &mut support::Client,
    slug: &str,
    members: Vec<MemberChoice>,
) -> Result<Vec<AgentId>, String> {
    c.call(Request::AddLibraryTeam {
        slug: slug.into(),
        members,
    })
    .await
    .map(|v| serde_json::from_value(v).unwrap())
}

async fn resolve(c: &mut support::Client, agents: &[&str]) -> Vec<TeamMember> {
    c.ok(Request::ResolveTeam {
        agents: agents.iter().map(|a| a.to_string()).collect(),
    })
    .await
}

async fn bundled(c: &mut support::Client, slug: &str) -> AgentId {
    c.ok(add_req(slug, None, true)).await
}

async fn hand_made(c: &mut support::Client, name: &str) -> AgentId {
    c.ok(Request::CreateAgent {
        spec: crew_core::agent::AgentSpec {
            name: name.into(),
            role: "dev".into(),
            runtime: Runtime::ClaudeCode,
            model: "sonnet".into(),
            instructions: String::new(),
            permission_mode: PermissionMode::ReadOnly,
            allowed_tools: Vec::new(),
            handoff_policy: None,
            handoff_budget: None,
            max_run_minutes: 0,
            effort: None,
            compact_at: None,
        },
    })
    .await
}

async fn project(s: &Setup, c: &mut support::Client) -> ProjectId {
    let root = s.tmp.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    c.ok(Request::CreateProject {
        name: "demo".into(),
        root: root.to_string_lossy().into_owned(),
        main_branch: String::new(),
        work_mode: None,
        copy_files: vec![],
        setup_command: None,
    })
    .await
}

async fn channel_agents(c: &mut support::Client, channel: ChannelId) -> Vec<AgentId> {
    c.ok(Request::ChannelAgents { channel }).await
}

#[tokio::test]
async fn team_the_built_in_teams_come_first_and_stored_ones_after() {
    let s = Setup::new();
    publish_team(
        &s,
        "web-team",
        "Web team",
        &["frontend-developer", "sentinel"],
    );
    let d = s.start().await;
    let mut c = d.client().await;
    let before: Vec<TeamTemplateInfo> = c.ok(Request::TeamTemplates).await;
    let slugs: Vec<&str> = before.iter().map(|t| t.slug.as_str()).collect();
    assert_eq!(
        slugs,
        ["ship-a-feature", "explore-a-codebase", "security-pass"]
    );
    assert!(before.iter().all(|t| t.builtin));
    assert_eq!(before[0].agents, ["forge", "sentinel"]);
    add_team(
        &mut c,
        "web-team",
        vec![choice("frontend-developer"), choice("sentinel")],
    )
    .await
    .unwrap();
    add_team(&mut c, "security-pass", vec![choice("security-engineer")])
        .await
        .unwrap();
    let after: Vec<TeamTemplateInfo> = c.ok(Request::TeamTemplates).await;
    let slugs: Vec<(&str, bool)> = after.iter().map(|t| (t.slug.as_str(), t.builtin)).collect();
    assert_eq!(
        slugs,
        [
            ("ship-a-feature", true),
            ("explore-a-codebase", true),
            ("security-pass", true),
            ("web-team", false),
        ]
    );
    assert_eq!(after[3].name, "Web team");
    assert_eq!(after[3].agents, ["frontend-developer", "sentinel"]);
    d.stop().await;
}

#[tokio::test]
async fn team_resolving_matches_provenance_before_name() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let named = hand_made(&mut c, "Security Engineer 2").await;
    let sec = add(&mut c, "security-engineer", Some("Sec")).await.unwrap();
    let sentinel = hand_made(&mut c, "sentinel").await;
    let _ = named;
    let got = resolve(&mut c, &["security-engineer", "sentinel"]).await;
    assert_eq!(got[0].slug, "security-engineer");
    assert_eq!(got[0].agent, Some(sec));
    assert_eq!(got[1].agent, Some(sentinel));
    assert_eq!(got[1].name, "Sentinel");
    d.stop().await;
}

#[tokio::test]
async fn team_resolving_matches_an_agent_by_its_mentionable_name() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    open(&mut c, false).await.unwrap();
    let named = hand_made(&mut c, "Security-Engineer").await;
    let got = resolve(&mut c, &["security-engineer"]).await;
    assert_eq!(got[0].agent, Some(named));
    d.stop().await;
}

#[tokio::test]
async fn team_a_missing_member_resolves_to_none_with_its_library_name() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    open(&mut c, false).await.unwrap();
    let got = resolve(
        &mut c,
        &["security-engineer", "scout", "not-in-the-library"],
    )
    .await;
    let names: Vec<(&str, Option<AgentId>)> =
        got.iter().map(|m| (m.name.as_str(), m.agent)).collect();
    assert_eq!(
        names,
        [
            ("Security Engineer", None),
            ("Scout", None),
            ("not-in-the-library", None),
        ]
    );
    assert_eq!(
        got[0].runtime,
        Some(crew_library::SuggestedRuntime::ClaudeCode),
        "the library's suggestion"
    );
    assert_eq!(got[2].runtime, None);
    d.stop().await;
}

#[tokio::test]
async fn team_adding_adds_only_missing_agents_and_remembers_it() {
    let s = Setup::new();
    publish_team(
        &s,
        "web-team",
        "Web team",
        &["frontend-developer", "sentinel"],
    );
    let d = s.start().await;
    let mut c = d.client().await;
    let sentinel = bundled(&mut c, "sentinel").await;
    let ids = add_team(
        &mut c,
        "web-team",
        vec![choice("frontend-developer"), choice("sentinel")],
    )
    .await
    .unwrap();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[1], sentinel);
    let all = agents(&mut c).await;
    assert_eq!(all.len(), 2);
    let fe = all.iter().find(|a| a.id == ids[0]).unwrap();
    assert_eq!(fe.spec.name, "Frontend-Developer");
    assert_eq!(fe.spec.runtime, Runtime::ClaudeCode);
    assert_eq!(fe.spec.permission_mode, PermissionMode::EditFiles);
    let again = add_team(&mut c, "web-team", vec![]).await.unwrap();
    assert_eq!(again, ids);
    assert_eq!(agents(&mut c).await.len(), 2);
    let ships = add_team(&mut c, "ship-a-feature", vec![choice("forge")])
        .await
        .unwrap();
    assert_eq!(ships.len(), 2);
    assert_eq!(ships[1], sentinel);
    d.stop().await;
    let st = store(&s);
    let teams = st.team_templates().unwrap();
    assert_eq!(teams.len(), 1, "built-in teams aren't stored");
    assert_eq!(teams[0].slug, "web-team");
    assert_eq!(
        st.library_item(ids[0]).unwrap().unwrap().slug,
        "frontend-developer"
    );
}

#[tokio::test]
async fn team_adding_is_all_or_nothing() {
    let s = Setup::new();
    publish_team(
        &s,
        "two-team",
        "Two",
        &["frontend-developer", "ui-designer"],
    );
    s.fixture
        .fetcher
        .put_file("agents/ui-designer.md", "tampered");
    let d = s.start().await;
    let mut c = d.client().await;
    assert_eq!(
        add_team(
            &mut c,
            "two-team",
            vec![choice("frontend-developer"), choice("ui-designer")],
        )
        .await
        .unwrap_err(),
        "Couldn't download UI Designer, try again."
    );
    assert!(
        add_team(&mut c, "two-team", vec![choice("frontend-developer")])
            .await
            .is_err(),
        "a missing member without a choice"
    );
    assert!(agents(&mut c).await.is_empty());
    d.stop().await;
    assert!(store(&s).team_templates().unwrap().is_empty());
}

#[tokio::test]
async fn channel_made_from_a_team_keeps_its_agents_in_order() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let p = project(&s, &mut c).await;
    let a = bundled(&mut c, "forge").await;
    let b = bundled(&mut c, "sentinel").await;
    let channel: ChannelId = c
        .ok(Request::CreateChannel {
            project: p,
            name: "ship".into(),
            agents: vec![b, a, AgentId::new()],
            own_agents: false,
        })
        .await;
    assert_eq!(channel_agents(&mut c, channel).await, [b, a]);
    d.stop().await;
}

#[tokio::test]
async fn channel_a_deleted_member_is_skipped_not_an_error() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let p = project(&s, &mut c).await;
    let a = bundled(&mut c, "forge").await;
    let b = bundled(&mut c, "sentinel").await;
    let channel: ChannelId = c
        .ok(Request::CreateChannel {
            project: p,
            name: "ship".into(),
            agents: vec![a, b],
            own_agents: false,
        })
        .await;
    c.call(Request::DeleteAgent { agent: a }).await.unwrap();
    assert_eq!(channel_agents(&mut c, channel).await, [b]);
    let got = resolve(&mut c, &["forge", "sentinel"]).await;
    assert_eq!(got[0].agent, None);
    assert_eq!(got[0].name, "Forge");
    assert_eq!(got[1].agent, Some(b));
    d.stop().await;
}

#[tokio::test]
async fn channel_adding_agents_appends_the_new_and_live_ones() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let p = project(&s, &mut c).await;
    let a = bundled(&mut c, "forge").await;
    let b = bundled(&mut c, "sentinel").await;
    let channel: ChannelId = c
        .ok(Request::CreateChannel {
            project: p,
            name: "ship".into(),
            agents: vec![b],
            own_agents: false,
        })
        .await;
    let all: Vec<AgentId> = c
        .ok(Request::AddChannelAgents {
            channel,
            agents: vec![b, a, AgentId::new()],
        })
        .await;
    assert_eq!(all, [b, a]);
    assert_eq!(channel_agents(&mut c, channel).await, [b, a]);
    let everyone: ChannelId = c
        .ok(Request::CreateChannel {
            project: p,
            name: "general".into(),
            agents: vec![],
            own_agents: false,
        })
        .await;
    let kept: Vec<AgentId> = c
        .ok(Request::AddChannelAgents {
            channel: everyone,
            agents: vec![a],
        })
        .await;
    assert!(kept.is_empty(), "a channel with every agent stays that way");
    d.stop().await;
}

#[tokio::test]
async fn channel_without_agents_is_unchanged() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let p = project(&s, &mut c).await;
    let old = serde_json::json!({"type": "create_channel", "project": p, "name": "general"});
    let req: Request = serde_json::from_value(old).unwrap();
    let channel: ChannelId = c.ok(req).await;
    assert!(channel_agents(&mut c, channel).await.is_empty());
    assert!(
        c.call(Request::ChannelAgents {
            channel: ChannelId::new()
        })
        .await
        .is_err()
    );
    d.stop().await;
}

#[tokio::test]
async fn agent_adding_is_pinned_to_the_version_the_user_saw() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let pinned = |slug: &str, hash: &str, bundled: bool| Request::AddLibraryAgent {
        slug: slug.into(),
        name: None,
        runtime: Runtime::Codex,
        model: "gpt-5.5".into(),
        permission_mode: PermissionMode::ReadOnly,
        bundled,
        hash: hash.into(),
    };
    assert_eq!(
        c.call(pinned("security-engineer", "0000", false))
            .await
            .unwrap_err(),
        crew_proto::LIBRARY_CHANGED
    );
    assert!(agents(&mut c).await.is_empty());
    let hash = s
        .fixture
        .index()
        .items
        .into_iter()
        .find(|e| e.slug == "security-engineer")
        .unwrap()
        .hash;
    c.call(pinned("security-engineer", &hash, false))
        .await
        .unwrap();
    let forge = crew_library::sha256_hex(crew_library::starter_text("forge").unwrap().as_bytes());
    c.call(pinned("forge", &forge, true)).await.unwrap();
    assert_eq!(agents(&mut c).await.len(), 2);
    d.stop().await;
}

#[tokio::test]
async fn item_a_hash_that_is_a_path_is_refused_without_reading_it() {
    let s = Setup::new();
    let fifo = s.tmp.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let mut index = s.fixture.index();
    let e = index
        .items
        .iter_mut()
        .find(|e| e.slug == "security-engineer")
        .unwrap();
    e.files[0].sha256 = fifo.to_str().unwrap().into();
    e.hash = e.files[0].sha256.clone();
    s.fixture.serve_index(&index);
    let d = s.start().await;
    let mut c = d.client().await;
    let got = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        item(&mut c, Kind::Agent, "security-engineer"),
    )
    .await
    .expect("crewd read the pipe");
    assert!(got.is_err());
    assert_eq!(s.fixture.fetcher.file_requests(), 0);
    d.stop().await;
}

#[tokio::test]
async fn update_and_keep_mine_refuse_when_the_library_moved_since_the_screen() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let id = add(&mut c, "security-engineer", None).await.unwrap();
    library_changes(&s, &mut c, "security-engineer", "One.").await;
    let shown = updates(&mut c).await;
    assert_eq!(shown.len(), 1);
    assert_eq!(
        shown[0].hash,
        s.fixture
            .index()
            .items
            .iter()
            .find(|e| e.slug == "security-engineer")
            .unwrap()
            .hash
    );
    library_changes(&s, &mut c, "security-engineer", "Two.").await;
    let before = agents(&mut c).await[0].spec.clone();
    assert_eq!(
        c.call(Request::ApplyLibraryUpdate {
            agent: id,
            replace_edits: true,
            hash: shown[0].hash.clone(),
        })
        .await
        .unwrap_err(),
        crew_proto::LIBRARY_CHANGED
    );
    assert_eq!(
        c.call(Request::KeepLibraryVersion {
            agent: id,
            hash: shown[0].hash.clone(),
        })
        .await
        .unwrap_err(),
        crew_proto::LIBRARY_CHANGED
    );
    assert_eq!(agents(&mut c).await[0].spec, before);
    assert_eq!(updates(&mut c).await.len(), 1);
    d.stop().await;
}

#[tokio::test]
async fn team_a_member_that_changed_since_the_preview_adds_nothing() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    let stale = MemberChoice {
        hash: "0".repeat(64),
        ..choice("security-engineer")
    };
    assert_eq!(
        add_team(&mut c, "security-pass", vec![stale, choice("sentinel")])
            .await
            .unwrap_err(),
        crew_proto::LIBRARY_CHANGED
    );
    assert!(agents(&mut c).await.is_empty());
    d.stop().await;
}

#[tokio::test]
async fn a_card_says_runs_code_when_the_files_include_a_script() {
    let s = Setup::new();
    let script = "#!/bin/sh\necho hi\n";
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
    let info = open(&mut c, false).await.unwrap();
    let card = info.items.iter().find(|e| e.slug == "test-plan").unwrap();
    assert!(card.runs_code);
    s.advance(2 * HOUR);
    s.fixture.fetcher.offline(true);
    let cached = open(&mut c, false).await.unwrap();
    assert!(
        cached
            .items
            .iter()
            .find(|e| e.slug == "test-plan")
            .unwrap()
            .runs_code
    );
    d.stop().await;
}

#[tokio::test]
async fn update_opening_answers_before_updated_files_download() {
    let s = Setup::new();
    let d = s.start().await;
    let mut c = d.client().await;
    add(&mut c, "security-engineer", None).await.unwrap();
    c.call(Request::SubscribeAll).await.unwrap();
    s.fixture.edit("agents/security-engineer.md", |t| {
        format!("{t}\nOne more.\n")
    });
    s.fixture.publish();
    s.fixture.fetcher.slow.lock().unwrap().insert(
        format!("{RAW_BASE}/{SHA}/library/agents/security-engineer.md"),
        std::time::Duration::from_secs(3),
    );
    let started = std::time::Instant::now();
    open(&mut c, true).await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));
    loop {
        if let crew_proto::ServerMsg::LibraryUpdatesReady = c.read().await {
            break;
        }
    }
    assert_eq!(updates(&mut c).await.len(), 1);
    d.stop().await;
}

#[tokio::test]
async fn team_a_starter_is_added_as_the_library_has_it_now() {
    let s = Setup::new();
    s.fixture.edit("agents/sentinel.md", |t| {
        format!("{t}\nA rule added on main.\n")
    });
    s.fixture.publish();
    let d = s.start().await;
    let mut c = d.client().await;
    open(&mut c, false).await.unwrap();
    let previewed = s
        .fixture
        .index()
        .items
        .into_iter()
        .find(|e| e.slug == "sentinel")
        .unwrap()
        .hash;
    assert_ne!(previewed, library_hash("sentinel"));
    let ids = add_team(
        &mut c,
        "ship-a-feature",
        vec![
            choice("forge"),
            MemberChoice {
                hash: previewed.clone(),
                ..choice("sentinel")
            },
        ],
    )
    .await
    .unwrap();
    let all = agents(&mut c).await;
    let sentinel = all.iter().find(|a| a.id == ids[1]).unwrap();
    assert_eq!(sentinel.spec.instructions, instructions_of(&s, "sentinel"));
    assert!(sentinel.spec.instructions.contains("A rule added on main."));
    d.stop().await;
    assert_eq!(
        store(&s).library_item(ids[1]).unwrap().unwrap().hash,
        previewed
    );
}
