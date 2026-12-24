use std::path::{Path, PathBuf};

use chrono::NaiveTime;
use crew_core::agent::{AgentSpec, PermissionMode, Runtime};
use crew_core::attachment::{Attachment, AttachmentKind};
use crew_core::event::{Event, RunStatus, Spend};
use crew_core::ids::{AttachmentId, ProjectId, RunId, ThreadId};
use crew_core::policy::HandoffPolicy;
use crew_core::project_kind::{ProjectKind, WorkMode};
use crew_core::schedule::Repeat;
use crew_core::store::{
    AgentPriority, ApprovalKind, ApprovalStatus, Author, JobPatch, LibraryItem, Limits, Missed,
    NewJob, OnAsk, OriginFiles, RepoWorktree, RunFilter, Store, StoreError, StoredMessage,
    StoredTeam, Tell, ThreadOrigin, ThreadWorktree, TitleMode, TitleModel, TitleSettings,
    TitleSource,
};
use crew_core::store::{FileStat, ScanProgress, UsageChunk};
use crew_core::usage::{TokenCounts, Tool, UsageEvent};

fn spec(name: &str) -> AgentSpec {
    AgentSpec {
        name: name.into(),
        role: "dev".into(),
        runtime: Runtime::ClaudeCode,
        model: "claude-haiku-4-5".into(),
        instructions: "be brief".into(),
        permission_mode: PermissionMode::ReadOnly,
        allowed_tools: vec!["Read".into()],
        handoff_policy: None,
        handoff_budget: None,
        max_run_minutes: 20,
        effort: None,
        compact_at: None,
    }
}

#[test]
fn round_trips_project_channel_thread_messages() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "first").unwrap();
    assert_eq!(store.thread_cwd(t).unwrap(), Path::new("/work/demo"));
    let a = store.create_agent(&spec("Ada")).unwrap();

    store.add_message(t, Author::You, "hello", None).unwrap();
    store.add_message(t, Author::Agent(a), "hi", None).unwrap();
    store.add_message(t, Author::System, "note", None).unwrap();
    let msgs = store.messages(t).unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].author, Author::You);
    assert_eq!(msgs[0].body, "hello");
    assert_eq!(msgs[1].author, Author::Agent(a));
    assert_eq!(msgs[2].author, Author::System);
    assert!(msgs.iter().all(|m| m.thread == t && m.created_at > 0));

    let agents = store.agents().unwrap();
    assert_eq!(agents, vec![(a, spec("Ada"))]);
    assert!(matches!(
        store.thread_cwd(crew_core::ids::ThreadId::new()),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn agent_names_are_unique_ignoring_case() {
    let store = Store::open_in_memory().unwrap();
    store.create_agent(&spec("Ada")).unwrap();
    let err = store.create_agent(&spec("aDA")).unwrap_err();
    assert!(matches!(err, StoreError::DuplicateAgentName(n) if n == "aDA"));
}

fn setup_run(store: &Store) -> (crew_core::ids::ThreadId, crew_core::ids::AgentId) {
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "t").unwrap();
    let a = store.create_agent(&spec("Ada")).unwrap();
    (t, a)
}

#[test]
fn events_keep_order_and_resume_from_seq() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = store.create_run(t, a).unwrap();
    let r2 = store.create_run(t, a).unwrap();
    for i in 0..5 {
        let seq = store
            .append_event(
                r,
                &Event::Message {
                    text: format!("m{i}"),
                },
            )
            .unwrap();
        assert_eq!(seq, i);
    }
    assert_eq!(
        store
            .append_event(r2, &Event::Raw { line: "x".into() })
            .unwrap(),
        0
    );
    let all = store.events(r, 0).unwrap();
    assert_eq!(all.len(), 5);
    let tail = store.events(r, 3).unwrap();
    assert_eq!(
        tail,
        vec![
            (3, Event::Message { text: "m3".into() }),
            (4, Event::Message { text: "m4".into() }),
        ]
    );
}

#[test]
fn runs_start_queued_then_get_a_session() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = store.create_run(t, a).unwrap();
    let queued = store.run(r).unwrap();
    assert_eq!(queued.status, RunStatus::Queued);
    assert_eq!(queued.session_id, "");
    assert!(queued.ended_at.is_none());

    store.start_run(r, &Runtime::ClaudeCode, "sess-1").unwrap();
    let started = store.run(r).unwrap();
    assert_eq!(started.status, RunStatus::Working);
    assert_eq!(started.session_id, "sess-1");
    assert!(started.started_at >= queued.started_at);
    assert!(started.ended_at.is_none());

    assert!(matches!(
        store.start_run(crew_core::ids::RunId::new(), &Runtime::ClaudeCode, "x"),
        Err(StoreError::NotFound("run"))
    ));

    assert_eq!(started.runtime, Runtime::ClaudeCode);
    let r2 = store.create_run(t, a).unwrap();
    store.start_run(r2, &Runtime::Codex, "").unwrap();
    assert_eq!(store.run(r2).unwrap().runtime, Runtime::Codex);

    store.set_run_session(r, "thr-1").unwrap();
    let named = store.run(r).unwrap();
    assert_eq!(named.session_id, "thr-1");
    assert_eq!(named.status, RunStatus::Working);
    assert_eq!(named.started_at, started.started_at);
    assert!(matches!(
        store.set_run_session(crew_core::ids::RunId::new(), "x"),
        Err(StoreError::NotFound("run"))
    ));
    assert!(store.has_run_session("thr-1").unwrap());
    assert!(!store.has_run_session("sess-1").unwrap());
    assert!(!store.has_run_session("nobody").unwrap());
}

#[test]
fn beginning_a_run_starts_its_clock() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = store.create_run(t, a).unwrap();
    let queued_at = store.run(r).unwrap().started_at;
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.begin_run(r).unwrap();
    let run = store.run(r).unwrap();
    assert_eq!(run.status, RunStatus::Working);
    assert!(run.started_at > queued_at);
    assert!(run.session_id.is_empty());
    assert!(matches!(
        store.begin_run(crew_core::ids::RunId::new()),
        Err(StoreError::NotFound("run"))
    ));
}

/// A run cut off by a restart ends at its last sign of life, not when
/// crewd came back, so a night away doesn't count as run time.
#[test]
fn an_interrupted_run_ends_at_its_last_activity() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let talked = store.create_run(t, a).unwrap();
    store.start_run(talked, &Runtime::ClaudeCode, "s1").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let said = store
        .add_message(t, Author::Agent(a), "half way", Some(talked))
        .unwrap();
    let said_at = store
        .messages(t)
        .unwrap()
        .into_iter()
        .find(|m| m.id == said)
        .unwrap()
        .created_at;
    let silent = store.create_run(t, a).unwrap();
    store.start_run(silent, &Runtime::ClaudeCode, "s2").unwrap();
    let silent_start = store.run(silent).unwrap().started_at;
    let queued = store.create_run(t, a).unwrap();
    let queued_at = store.run(queued).unwrap().started_at;

    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(store.mark_unfinished_runs_interrupted().unwrap(), 3);

    assert_eq!(store.run(talked).unwrap().ended_at, Some(said_at));
    assert_eq!(store.run(silent).unwrap().ended_at, Some(silent_start));
    assert_eq!(store.run(queued).unwrap().ended_at, Some(queued_at));
}

#[test]
fn unfinished_runs_become_interrupted_on_startup() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r1 = store.create_run(t, a).unwrap();
    let r2 = store.create_run(t, a).unwrap();
    let r3 = store.create_run(t, a).unwrap();
    store.start_run(r1, &Runtime::ClaudeCode, "s1").unwrap();
    assert_eq!(store.run(r1).unwrap().status, RunStatus::Working);
    assert_eq!(store.run(r2).unwrap().status, RunStatus::Queued);
    store.set_run_status(r3, RunStatus::Done).unwrap();
    let done = store.run(r3).unwrap();
    assert!(done.ended_at.is_some());

    assert_eq!(store.mark_unfinished_runs_interrupted().unwrap(), 2);
    for r in [r1, r2] {
        let run = store.run(r).unwrap();
        assert_eq!(run.status, RunStatus::Interrupted);
        assert!(run.ended_at.is_some());
    }
    assert_eq!(store.run(r3).unwrap(), done);

    let interrupted = store
        .runs(RunFilter {
            status: Some(RunStatus::Interrupted),
            thread: None,
        })
        .unwrap();
    assert_eq!(interrupted.len(), 2);
    let by_thread = store
        .runs(RunFilter {
            status: None,
            thread: Some(t),
        })
        .unwrap();
    assert_eq!(by_thread.len(), 3);
}

#[test]
fn reopening_file_db_keeps_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let t = {
        let store = Store::open(&path).unwrap();
        let (t, a) = setup_run(&store);
        store.add_message(t, Author::You, "kept", None).unwrap();
        let r = store.create_run(t, a).unwrap();
        store
            .append_event(r, &Event::Raw { line: "x".into() })
            .unwrap();
        t
    };
    let store = Store::open(&path).unwrap();
    assert_eq!(store.messages(t).unwrap()[0].body, "kept");
    assert_eq!(store.agents().unwrap().len(), 1);
    assert_eq!(store.runs(RunFilter::default()).unwrap().len(), 1);
}

#[test]
fn newer_database_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    drop(Store::open(&path).unwrap());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    let err = Store::open(&path).err().expect("newer schema must fail");
    assert!(matches!(err, StoreError::NewerSchema));
    assert_eq!(
        err.to_string(),
        "This database was written by a newer Crew."
    );
}

#[test]
fn author_serialises_snake_case_with_kind() {
    let a = crew_core::ids::AgentId::new();
    assert_eq!(
        serde_json::to_value(Author::You).unwrap(),
        serde_json::json!({"kind": "you"})
    );
    assert_eq!(
        serde_json::to_value(Author::System).unwrap(),
        serde_json::json!({"kind": "system"})
    );
    let agent = serde_json::to_value(Author::Agent(a)).unwrap();
    assert_eq!(
        agent,
        serde_json::json!({"kind": "agent", "id": a.to_string()})
    );
    assert_eq!(
        serde_json::from_value::<Author>(agent).unwrap(),
        Author::Agent(a)
    );
}

#[test]
fn agent_spec_enums_serialise_snake_case() {
    let json = serde_json::to_value(spec("Ada")).unwrap();
    assert_eq!(json["runtime"], "claude_code");
    assert_eq!(json["permission_mode"], "read_only");
    let mut edit = spec("Bo");
    edit.permission_mode = PermissionMode::EditFiles;
    let json = serde_json::to_value(&edit).unwrap();
    assert_eq!(json["permission_mode"], "edit_files");
    assert_eq!(serde_json::from_value::<AgentSpec>(json).unwrap(), edit);
}

const SCHEMA_V1: &str = include_str!("../src/store/schema_v1.sql");

/// A table name and its columns as (name, type, not null).
type TableShape = (String, Vec<(String, String, bool)>);

fn table_shapes(conn: &rusqlite::Connection) -> Vec<TableShape> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|t| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT name, type, \"notnull\" FROM pragma_table_info('{t}')"
                ))
                .unwrap();
            let cols = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (t, cols)
        })
        .collect()
}

#[test]
fn migrates_v1_db_to_latest_keeping_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let (p, c, t, a, r) = (
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
        "00000000-0000-4000-8000-000000000004",
        "00000000-0000-4000-8000-000000000005",
    );
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        // A spec written before the handoff and time limit fields existed.
        let old_spec = r#"{"name":"Ada","role":"dev","runtime":"claude_code","model":"m","instructions":"","permission_mode":"edit_files","allowed_tools":[]}"#;
        conn.execute_batch(&format!(
            "INSERT INTO projects VALUES ('{p}', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels VALUES ('{c}', '{p}', 'general', 2);
             INSERT INTO agents VALUES ('{a}', 'Ada', '{old_spec}', 3);
             INSERT INTO threads VALUES ('{t}', '{c}', 'first', 4);
             INSERT INTO messages VALUES ('00000000-0000-4000-8000-000000000006', '{t}', 'you', NULL, 'hello', 5, 0);
             INSERT INTO runs VALUES ('{r}', '{t}', '{a}', 'sess', 'done', 6, 7, 0);
             INSERT INTO events VALUES ('{r}', 0, '{{\"type\":\"raw\",\"line\":\"x\"}}');"
        ))
        .unwrap();
    }

    let store = Store::open(&path).unwrap();

    let projects = store.projects().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "demo");
    assert_eq!(projects[0].root, PathBuf::from("/work/demo"));
    assert_eq!(projects[0].setup_command, None);
    assert!(projects[0].copy_files.is_empty());
    let channels = store.channels(projects[0].id).unwrap();
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].name, "general");
    assert_eq!(channels[0].handoff_policy, None);
    let threads = store.threads(channels[0].id).unwrap();
    assert_eq!(threads.len(), 1);
    let thread = &threads[0];
    assert_eq!(thread.title, "first");
    assert_eq!(thread.worktree, None);
    assert_eq!(thread.handoffs_used, 0);
    assert_eq!(store.project_of_thread(thread.id).unwrap(), projects[0]);

    let msgs = store.messages(thread.id).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].body, "hello");
    assert_eq!(msgs[0].run, None);

    let agents = store.agents().unwrap();
    assert_eq!(agents[0].1.name, "Ada");
    assert_eq!(agents[0].1.max_run_minutes, 0, "no limit");
    assert_eq!(agents[0].1.handoff_policy, None);

    let runs = store.runs(RunFilter::default()).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, RunStatus::Done);
    assert_eq!(
        store.events(runs[0].id, 0).unwrap(),
        vec![(0, Event::Raw { line: "x".into() })]
    );
    assert!(store.pending_approvals(None).unwrap().is_empty());
    drop(store);

    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));

    let store = Store::open(&path).unwrap();
    assert_eq!(store.projects().unwrap().len(), 1);
}

#[test]
fn threads_keep_worktree_and_handoff_settings() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "first").unwrap();
    let fresh = store.thread(t).unwrap();
    assert_eq!(fresh.id, t);
    assert_eq!(fresh.channel, c);
    assert_eq!(fresh.worktree, None);
    assert_eq!(fresh.handoff_policy, None);
    assert_eq!(fresh.handoff_budget, None);
    assert_eq!(fresh.handoffs_used, 0);

    let wt = ThreadWorktree {
        path: PathBuf::from("/work/crew/worktrees/demo/first"),
        branch: "crew/first".into(),
        base: "abc123".into(),
        ready: false,
        repos: vec![],
    };
    let root = store.thread_cwd(t).unwrap();
    store.set_thread_worktree(t, Some(&wt)).unwrap();
    assert_eq!(store.thread_cwd(t).unwrap(), wt.path);
    assert!(!store.thread(t).unwrap().worktree.unwrap().ready);
    let ready = ThreadWorktree {
        ready: true,
        ..wt.clone()
    };
    store.set_thread_worktree(t, Some(&ready)).unwrap();
    assert!(store.thread(t).unwrap().worktree.unwrap().ready);
    store.set_thread_worktree(t, Some(&wt)).unwrap();
    store
        .set_thread_handoff(t, Some(HandoffPolicy::Budget), Some(5))
        .unwrap();
    assert_eq!(store.bump_handoffs_used(t).unwrap(), 1);
    assert_eq!(store.bump_handoffs_used(t).unwrap(), 2);
    let got = store.thread(t).unwrap();
    assert_eq!(got.worktree, Some(wt));
    assert_eq!(got.handoff_policy, Some(HandoffPolicy::Budget));
    assert_eq!(got.handoff_budget, Some(5));
    assert_eq!(got.handoffs_used, 2);
    assert_eq!(store.threads(c).unwrap(), vec![got]);

    store.set_thread_worktree(t, None).unwrap();
    assert_eq!(store.thread(t).unwrap().worktree, None);
    assert_eq!(store.thread_cwd(t).unwrap(), root);

    store
        .set_project_setup(p, Some("make setup"), &[".env".into()])
        .unwrap();
    let project = store.project_of_thread(t).unwrap();
    assert_eq!(project.setup_command.as_deref(), Some("make setup"));
    assert_eq!(project.copy_files, vec![".env".to_string()]);
    assert_eq!(project.main_branch, "main");

    let missing = crew_core::ids::ThreadId::new();
    assert!(matches!(
        store.thread(missing),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.bump_handoffs_used(missing),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn messages_carry_the_run_that_wrote_them() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = store.create_run(t, a).unwrap();
    store
        .add_message(t, Author::Agent(a), "done", Some(r))
        .unwrap();
    let msgs = store.messages(t).unwrap();
    assert_eq!(msgs[0].run, Some(r));
    let json = serde_json::to_value(&msgs[0]).unwrap();
    assert_eq!(json["run"], r.to_string());
}

#[test]
fn asking_for_another_way_declines_a_stopped_call_and_says_so() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = store.create_run(t, a).unwrap();
    let kind = ApprovalKind::Blocked {
        tool: "Bash".into(),
        input: serde_json::json!({"command": "rm -rf build"}),
        reason: String::new(),
        another_way: false,
    };
    let id = store.create_approval(t, r, &kind).unwrap();
    let asked = store.ask_another_way(id).unwrap();
    assert_eq!(asked.status, ApprovalStatus::Declined);
    assert!(matches!(
        asked.kind,
        ApprovalKind::Blocked {
            another_way: true,
            ..
        }
    ));
    assert_eq!(store.approval(id).unwrap(), asked);
    assert!(store.ask_another_way(id).is_err(), "only once");

    let handoff = store
        .create_approval(
            t,
            r,
            &ApprovalKind::Handoff {
                from: a,
                to: a,
                brief: String::new(),
                paused: false,
            },
        )
        .unwrap();
    assert!(
        store.ask_another_way(handoff).is_err(),
        "only a stopped call"
    );
    assert_eq!(
        store.approval(handoff).unwrap().status,
        ApprovalStatus::Pending
    );
}

#[test]
fn approvals_are_created_decided_and_cancelled() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let b = store.create_agent(&spec("Bo")).unwrap();
    let r = store.create_run(t, a).unwrap();
    let r2 = store.create_run(t, a).unwrap();

    let handoff = store
        .create_approval(
            t,
            r,
            &ApprovalKind::Handoff {
                from: a,
                to: b,
                brief: "check it".into(),
                paused: false,
            },
        )
        .unwrap();
    let ask = store
        .create_approval(
            t,
            r2,
            &ApprovalKind::Permission {
                tool: "Bash".into(),
                input: serde_json::json!({"command": "touch x"}),
                tool_use_id: Some("toolu_1".into()),
            },
        )
        .unwrap();
    let pending = store.pending_approvals(Some(t)).unwrap();
    assert_eq!(
        pending.iter().map(|p| p.id).collect::<Vec<_>>(),
        vec![handoff, ask]
    );
    assert!(
        pending.iter().all(|p| p.status == ApprovalStatus::Pending
            && p.decided_at.is_none()
            && p.thread == t)
    );
    assert_eq!(pending[0].run, r);
    assert!(
        store
            .pending_approvals(Some(crew_core::ids::ThreadId::new()))
            .unwrap()
            .is_empty()
    );

    let decided = store
        .decide_approval(
            handoff,
            ApprovalStatus::Approved,
            Some("check it well".into()),
        )
        .unwrap();
    assert_eq!(decided.status, ApprovalStatus::Approved);
    assert!(decided.decided_at.is_some());
    assert_eq!(
        decided.kind,
        ApprovalKind::Handoff {
            from: a,
            to: b,
            brief: "check it well".into(),
            paused: false,
        }
    );
    assert!(matches!(
        store.decide_approval(handoff, ApprovalStatus::Declined, None),
        Err(StoreError::NotFound(_))
    ));

    assert_eq!(store.cancel_approvals_for_run(r).unwrap(), 0);
    assert_eq!(store.cancel_approvals_for_run(r2).unwrap(), 1);
    assert!(store.pending_approvals(None).unwrap().is_empty());

    assert_eq!(
        serde_json::to_value(&decided.kind).unwrap(),
        serde_json::json!({"kind": "handoff", "from": a.to_string(), "to": b.to_string(), "brief": "check it well", "paused": false})
    );
    // Rows saved before `paused` existed still read.
    let old: ApprovalKind = serde_json::from_value(
        serde_json::json!({"kind": "handoff", "from": a.to_string(), "to": b.to_string(), "brief": "check it well"}),
    )
    .unwrap();
    assert_eq!(old, decided.kind);
    assert_eq!(
        serde_json::to_value(ApprovalStatus::Cancelled).unwrap(),
        "cancelled"
    );

    let all = store.approvals(t).unwrap();
    assert_eq!(all.iter().map(|a| a.id).collect::<Vec<_>>(), [handoff, ask]);
    assert_eq!(all[1].status, ApprovalStatus::Cancelled);
    assert_eq!(
        all[1].kind,
        ApprovalKind::Permission {
            tool: "Bash".into(),
            input: serde_json::json!({"command": "touch x"}),
            tool_use_id: Some("toolu_1".into()),
        }
    );

    store
        .add_approval_message(t, "Ada wants to run Bash: touch x", r2, ask)
        .unwrap();
    store.add_message(t, Author::You, "hi", None).unwrap();
    let msgs = store.messages(t).unwrap();
    assert_eq!(msgs[0].author, Author::System);
    assert_eq!(msgs[0].run, Some(r2));
    assert_eq!(msgs[0].approval, Some(ask));
    assert_eq!(msgs[1].approval, None);
}

#[test]
fn channels_keep_handoff_settings() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    store
        .set_channel_handoff(c, Some(HandoffPolicy::PerAgent), Some(4))
        .unwrap();
    let got = &store.channels(p).unwrap()[0];
    assert_eq!(got.handoff_policy, Some(HandoffPolicy::PerAgent));
    assert_eq!(got.handoff_budget, Some(4));
    store.set_channel_handoff(c, None, None).unwrap();
    let got = &store.channels(p).unwrap()[0];
    assert_eq!((got.handoff_policy, got.handoff_budget), (None, None));
    assert!(matches!(
        store.set_channel_handoff(crew_core::ids::ChannelId::new(), None, None),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn agent_spec_defaults_new_fields() {
    let json = serde_json::json!({
        "name": "Ada", "role": "dev", "runtime": "claude_code", "model": "m",
        "instructions": "", "permission_mode": "read_only", "allowed_tools": []
    });
    let spec: AgentSpec = serde_json::from_value(json).unwrap();
    assert_eq!(spec.max_run_minutes, 0, "no limit");
    assert_eq!(spec.handoff_policy, None);
    assert_eq!(spec.handoff_budget, None);
    let mut per_agent = spec.clone();
    per_agent.handoff_policy = Some(HandoffPolicy::PerAgent);
    assert_eq!(
        serde_json::to_value(&per_agent).unwrap()["handoff_policy"],
        "per_agent"
    );
}

#[test]
fn agents_are_updated_and_soft_deleted() {
    let store = Store::open_in_memory().unwrap();
    let (t, ada) = setup_run(&store);
    let bo = store.create_agent(&spec("Bo")).unwrap();

    let mut changed = spec("Ada");
    changed.model = "claude-opus-4-5".into();
    store.update_agent(ada, &changed).unwrap();
    assert_eq!(store.agent(ada).unwrap().spec.model, "claude-opus-4-5");
    let err = store.update_agent(bo, &spec("ADA")).unwrap_err();
    assert!(matches!(err, StoreError::DuplicateAgentName(n) if n == "ADA"));
    assert!(matches!(
        store.update_agent(crew_core::ids::AgentId::new(), &spec("X")),
        Err(StoreError::NotFound(_))
    ));

    let msg = store
        .add_message(t, Author::Agent(ada), "hi", None)
        .unwrap();
    store.delete_agent(ada).unwrap();
    let live: Vec<_> = store
        .agents()
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert!(!live.contains(&ada));
    assert!(live.contains(&bo));
    let all = store.all_agents().unwrap();
    let deleted = all.iter().find(|a| a.id == ada).unwrap();
    assert_eq!(deleted.spec.name, "Ada");
    assert!(deleted.deleted_at.is_some());
    assert!(store.agent(ada).unwrap().deleted_at.is_some());
    assert!(
        store
            .agents_with_deleted()
            .unwrap()
            .iter()
            .any(|(id, _)| *id == ada)
    );
    assert!(store.messages(t).unwrap().iter().any(|m| m.id == msg));
    assert!(matches!(
        store.update_agent(ada, &spec("Ada")),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.delete_agent(ada),
        Err(StoreError::NotFound(_))
    ));
    let again = store.create_agent(&spec("ada")).unwrap();
    assert_ne!(again, ada);
}

#[test]
fn threads_are_renamed() {
    let store = Store::open_in_memory().unwrap();
    let (t, _) = setup_run(&store);
    store.rename_thread(t, "better").unwrap();
    assert_eq!(store.thread(t).unwrap().title, "better");
    assert!(matches!(
        store.rename_thread(crew_core::ids::ThreadId::new(), "x"),
        Err(StoreError::NotFound(_))
    ));
}

const SCHEMA_V2: &str = include_str!("../src/store/schema_v2.sql");

#[test]
fn migrates_v2_db_to_v3_keeping_agents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let (p, c, t, a, r) = (
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
        "00000000-0000-4000-8000-000000000004",
        "00000000-0000-4000-8000-000000000005",
    );
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V2).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        let spec = serde_json::to_string(&spec("Ada")).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO projects (id, name, root, main_branch, created_at) VALUES ('{p}', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at) VALUES ('{c}', '{p}', 'general', 2);
             INSERT INTO agents VALUES ('{a}', 'Ada', '{spec}', 3);
             INSERT INTO threads (id, channel_id, title, created_at) VALUES ('{t}', '{c}', 'first', 4);
             INSERT INTO runs VALUES ('{r}', '{t}', '{a}', 'sess', 'done', 6, 7, 0);
             INSERT INTO messages (id, thread_id, author_kind, author_agent, body, created_at, ord, run_id)
                 VALUES ('00000000-0000-4000-8000-000000000006', '{t}', 'agent', '{a}', 'done', 8, 0, '{r}');"
        ))
        .unwrap();
    }

    let store = Store::open(&path).unwrap();
    let agents = store.agents().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(
        agents[0].1,
        AgentSpec {
            max_run_minutes: 0,
            effort: None,
            compact_at: None,
            ..spec("Ada")
        }
    );
    let runs = store.runs(RunFilter::default()).unwrap();
    assert_eq!(runs[0].agent, agents[0].0);
    let msgs = store.messages(runs[0].thread).unwrap();
    assert_eq!(msgs[0].author, Author::Agent(agents[0].0));
    assert!(matches!(
        store.create_agent(&spec("ADA")),
        Err(StoreError::DuplicateAgentName(_))
    ));
    store.delete_agent(agents[0].0).unwrap();
    store.create_agent(&spec("Ada")).unwrap();
    drop(store);

    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let broken: Vec<String> = migrated
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(broken.is_empty(), "foreign keys broken: {broken:?}");
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V3: &str = include_str!("../src/store/schema_v3.sql");

#[test]
fn migrates_v3_db_to_v4_runs_were_claude_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let (p, c, t, a, r) = (
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
        "00000000-0000-4000-8000-000000000004",
        "00000000-0000-4000-8000-000000000005",
    );
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V3).unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
        let spec = serde_json::to_string(&spec("Ada")).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO projects (id, name, root, main_branch, created_at) VALUES ('{p}', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at) VALUES ('{c}', '{p}', 'general', 2);
             INSERT INTO agents (id, name, spec, created_at) VALUES ('{a}', 'Ada', '{spec}', 3);
             INSERT INTO threads (id, channel_id, title, created_at) VALUES ('{t}', '{c}', 'first', 4);
             INSERT INTO runs VALUES ('{r}', '{t}', '{a}', 'sess', 'done', 6, 7, 0);"
        ))
        .unwrap();
    }

    let store = Store::open(&path).unwrap();
    let runs = store.runs(RunFilter::default()).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].session_id, "sess");
    assert_eq!(runs[0].runtime, Runtime::ClaudeCode);
    drop(store);

    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V4: &str = include_str!("../src/store/schema_v4.sql");

fn index_names(conn: &rusqlite::Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn migrates_v4_db_to_v5_with_runs_by_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V4).unwrap();
        conn.pragma_update(None, "user_version", 4).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    assert!(index_names(&migrated).contains(&"runs_by_session".to_string()));
    let mut stmt = migrated
        .prepare("EXPLAIN QUERY PLAN SELECT EXISTS(SELECT 1 FROM runs WHERE session_id = 'x')")
        .unwrap();
    let plan: Vec<String> = stmt
        .query_map([], |r| r.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let plan = plan.join(" / ");
    assert!(plan.contains("runs_by_session"), "{plan}");

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V5: &str = include_str!("../src/store/schema_v5.sql");

#[test]
fn migrates_v5_db_to_v6_dropping_the_old_run_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let spec = |name: &str, minutes: Option<u32>| {
        let mut v = serde_json::json!({
            "name": name, "role": "dev", "runtime": "claude_code", "model": "m",
            "instructions": "", "permission_mode": "edit_files", "allowed_tools": []
        });
        if let Some(m) = minutes {
            v["max_run_minutes"] = m.into();
        }
        v.to_string()
    };
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V5).unwrap();
        conn.pragma_update(None, "user_version", 5).unwrap();
        for (i, (name, minutes)) in [("Ada", Some(20)), ("Bo", Some(45)), ("Cy", None)]
            .into_iter()
            .enumerate()
        {
            conn.execute(
                "INSERT INTO agents (id, name, spec, created_at) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    format!("00000000-0000-4000-8000-00000000000{}", i + 1),
                    name,
                    spec(name, minutes),
                    i as i64
                ],
            )
            .unwrap();
        }
    }
    let store = Store::open(&path).unwrap();
    let minutes: Vec<(String, u32)> = store
        .agents()
        .unwrap()
        .into_iter()
        .map(|(_, s)| (s.name, s.max_run_minutes))
        .collect();
    assert_eq!(
        minutes,
        [("Ada".into(), 0), ("Bo".into(), 45), ("Cy".into(), 0)]
    );
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V6: &str = include_str!("../src/store/schema_v6.sql");

#[test]
fn migrates_v6_db_to_v7_keeping_data_and_adding_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V6).unwrap();
        conn.pragma_update(None, "user_version", 6).unwrap();
        conn.execute(
            "INSERT INTO projects (id, name, root, main_branch, created_at) VALUES ('00000000-0000-4000-8000-000000000001', 'demo', '/work/demo', 'main', 1)",
            [],
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.projects().unwrap().len(), 1);
    assert_eq!(store.limits().unwrap(), Limits::default());
    store
        .set_limits(&Limits {
            max_runs: 2,
            ..Limits::default()
        })
        .unwrap();
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn limits_round_trip() {
    let store = Store::open_in_memory().unwrap();
    let limits = Limits {
        max_runs: 6,
        paused: true,
        handoff_policy: HandoffPolicy::Budget,
        handoff_budget: 7,
    };
    store.set_limits(&limits).unwrap();
    assert_eq!(store.limits().unwrap(), limits);
}

#[test]
fn garbage_limits_fall_back_or_clamp() {
    let store = Store::open_in_memory().unwrap();
    store.set_setting("max_runs", "abc").unwrap();
    store.set_setting("paused", "maybe").unwrap();
    store.set_setting("handoff_policy", "per_agent").unwrap();
    store.set_setting("handoff_budget", "-4").unwrap();
    assert_eq!(store.limits().unwrap(), Limits::default());

    store.set_setting("max_runs", "0").unwrap();
    store.set_setting("handoff_budget", "99").unwrap();
    let l = store.limits().unwrap();
    assert_eq!((l.max_runs, l.handoff_budget), (1, 10));
    store.set_setting("max_runs", "99").unwrap();
    assert_eq!(store.limits().unwrap().max_runs, 8);
}

#[test]
fn max_runs_seed_only_fills_a_missing_row() {
    let store = Store::open_in_memory().unwrap();
    store.seed_max_runs(2).unwrap();
    assert_eq!(store.limits().unwrap().max_runs, 2);
    store.seed_max_runs(7).unwrap();
    assert_eq!(store.limits().unwrap().max_runs, 2);
}

/// Waits a little first so end times differ.
fn finish_run(
    store: &Store,
    t: crew_core::ids::ThreadId,
    a: crew_core::ids::AgentId,
    runtime: &Runtime,
    status: RunStatus,
) -> crew_core::ids::RunId {
    let r = store.create_run(t, a).unwrap();
    store.start_run(r, runtime, "s").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.set_run_status(r, status).unwrap();
    r
}

#[test]
fn run_history_pages_newest_first_by_end_time() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let ids: Vec<_> = [
        RunStatus::Done,
        RunStatus::Failed,
        RunStatus::Stopped,
        RunStatus::Interrupted,
        RunStatus::Done,
    ]
    .into_iter()
    .map(|s| finish_run(&store, t, a, &Runtime::ClaudeCode, s))
    .collect();
    let live = store.create_run(t, a).unwrap();
    store.start_run(live, &Runtime::ClaudeCode, "s").unwrap();
    store.create_run(t, a).unwrap();

    let page = store.run_history(None, 3).unwrap();
    let got: Vec<_> = page.iter().map(|r| r.id).collect();
    assert_eq!(got, vec![ids[4], ids[3], ids[2]]);
    assert_eq!(page[1].status, RunStatus::Interrupted);

    // The bound is inclusive: the page's last run comes again first.
    let before = page.last().unwrap().ended_at;
    let rest = store.run_history(before, 3).unwrap();
    let got: Vec<_> = rest.iter().map(|r| r.id).collect();
    assert_eq!(got, vec![ids[2], ids[1], ids[0]]);
    let last = store.run_history(rest.last().unwrap().ended_at, 3).unwrap();
    let got: Vec<_> = last.iter().map(|r| r.id).collect();
    assert_eq!(got, vec![ids[0]]);
}

#[test]
fn run_history_clamps_the_page_size() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    for _ in 0..3 {
        finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    }
    assert_eq!(store.run_history(None, 0).unwrap().len(), 1);
    assert_eq!(store.run_history(None, 5000).unwrap().len(), 3);
}

#[test]
fn usage_sums_runs_per_runtime_and_counts_live_ones() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let mut codex = spec("Cody");
    codex.runtime = Runtime::Codex;
    let c = store.create_agent(&codex).unwrap();

    finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Failed);
    let live = store.create_run(t, c).unwrap();
    store.start_run(live, &Runtime::Codex, "s").unwrap();
    store.create_run(t, c).unwrap();

    let started = store.run(live).unwrap().started_at;
    let now = started + 60_000;
    let usage = store.usage_since(0, now).unwrap();
    assert_eq!(usage.len(), 2);
    assert_eq!(usage[0].runtime, Runtime::ClaudeCode);
    assert_eq!(usage[0].runs, 2);
    assert!(usage[0].total_ms >= 10);
    assert_eq!(usage[1].runtime, Runtime::Codex);
    assert_eq!(usage[1].runs, 1);
    assert_eq!(usage[1].total_ms, 60_000);
}

#[test]
fn usage_sums_what_runs_spent_per_runtime() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let mut codex = spec("Cody");
    codex.runtime = Runtime::Codex;
    let c = store.create_agent(&codex).unwrap();
    let spend = |input, cost| Spend {
        input_tokens: input,
        output_tokens: 10,
        cache_read_tokens: 1000,
        cache_write_tokens: 200,
        cost_micros: cost,
    };

    let first = finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    store.set_run_spend(first, &spend(5, Some(1500))).unwrap();
    store.set_run_spend(first, &spend(7, Some(2000))).unwrap();
    let second = finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    store.set_run_spend(second, &spend(3, Some(500))).unwrap();
    let third = finish_run(&store, t, c, &Runtime::Codex, RunStatus::Done);
    store.set_run_spend(third, &spend(40, None)).unwrap();
    finish_run(&store, t, c, &Runtime::Codex, RunStatus::Done);

    let usage = store.usage_since(0, i64::MAX / 2).unwrap();
    assert_eq!(usage[0].runtime, Runtime::ClaudeCode);
    assert_eq!(
        usage[0].spend,
        Spend {
            input_tokens: 10,
            output_tokens: 20,
            cache_read_tokens: 2000,
            cache_write_tokens: 400,
            cost_micros: Some(2500),
        }
    );
    assert_eq!(usage[0].spend.input_total(), 2410);
    assert_eq!(usage[1].runtime, Runtime::Codex);
    assert_eq!(usage[1].runs, 2);
    assert_eq!(usage[1].spend, spend(40, None));

    let missing = crew_core::ids::RunId::new();
    assert!(matches!(
        store.set_run_spend(missing, &spend(1, None)),
        Err(StoreError::NotFound("run"))
    ));
}

/// `n` requests of one size, in every count.
fn total(n: u64) -> Spend {
    Spend {
        input_tokens: 2 * n,
        output_tokens: 10 * n,
        cache_read_tokens: 1000 * n,
        cache_write_tokens: 200 * n,
        cost_micros: Some(1500 * n),
    }
}

/// Each run's session, the totals its `result` lines report, and what it spent itself.
fn resumed_sessions() -> Vec<(&'static str, Vec<Spend>, Spend)> {
    let none = Spend::default();
    vec![
        ("a", vec![total(3)], total(3)),
        ("other", vec![total(2)], total(2)),
        ("a", vec![total(5)], total(2)),
        // Stopped before a result: the next run's total holds what it spent.
        ("a", vec![], none),
        // The first line repeats the session so far; the last one wins.
        ("a", vec![total(5), total(7), total(9)], total(4)),
        // The CLI started counting again, below what it said last.
        ("other", vec![total(1)], total(1)),
        // More than the last total, but less than the session's runs added up.
        ("other", vec![total(2)], total(1)),
    ]
}

#[test]
fn a_resumed_claude_run_saves_only_what_it_spent() {
    let mut sessions = resumed_sessions();
    // Started again, then passed the last total within the same run.
    sessions.push(("other", vec![total(1), total(3)], total(3)));
    sessions.push(("other", vec![total(4)], total(1)));
    for event_first in [false, true] {
        let store = Store::open_in_memory().unwrap();
        let (t, a) = setup_run(&store);
        let mut saved = Vec::new();
        let mut expected = Vec::new();
        for (session, reports, own) in sessions.clone() {
            let r = store.create_run(t, a).unwrap();
            store.start_run(r, &Runtime::ClaudeCode, session).unwrap();
            for spend in reports {
                let event = Event::Spend { spend };
                if event_first {
                    store.append_event(r, &event).unwrap();
                }
                store.save_reported_spend(r, &spend).unwrap();
                if !event_first {
                    store.append_event(r, &event).unwrap();
                }
            }
            saved.push(store.run(r).unwrap().spend);
            expected.push(own);
        }
        assert_eq!(saved, expected, "event saved first: {event_first}");
    }
}

#[test]
fn other_runtimes_save_the_spend_they_report() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    for spend in [total(3), total(5)] {
        let r = store.create_run(t, a).unwrap();
        store.start_run(r, &Runtime::Codex, "s").unwrap();
        store.save_reported_spend(r, &spend).unwrap();
        store.append_event(r, &Event::Spend { spend }).unwrap();
        assert_eq!(store.run(r).unwrap().spend, spend);
    }
}

#[test]
fn usage_spend_only_counts_the_runs_usage_counts() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let spend = |cost| Spend {
        input_tokens: 5,
        output_tokens: 1,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cost_micros: cost,
    };
    let costed = finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    store.set_run_spend(costed, &spend(Some(900))).unwrap();
    let free = finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    store.set_run_spend(free, &spend(None)).unwrap();
    finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    let usage = store.usage_since(0, i64::MAX / 2).unwrap();
    assert_eq!(usage[0].runs, 3);
    assert_eq!(usage[0].spend.input_tokens, 10);
    assert_eq!(usage[0].spend.cost_micros, Some(900));

    let usage = store.usage_since(i64::MAX / 2, i64::MAX / 2).unwrap();
    assert!(usage.is_empty());
}

#[test]
fn usage_counts_by_end_time_and_omits_empty_runtimes() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    let run = store.run(r).unwrap();
    let ended = run.ended_at.unwrap();

    // Ended before the cut: nothing. Ended at it: the time it ran counts,
    // awake time when known.
    assert!(store.usage_since(ended + 1, ended + 1).unwrap().is_empty());
    let usage = store.usage_since(ended, ended + 1).unwrap();
    assert_eq!(usage.len(), 1);
    assert!(run.awake_ms.is_some());
    assert_eq!(Some(usage[0].total_ms), run.took_ms());
}

#[test]
fn usage_still_counts_runs_of_a_deleted_agent() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    store.delete_agent(a).unwrap();
    assert_eq!(store.usage_since(0, i64::MAX / 2).unwrap().len(), 1);
}

#[test]
fn set_limits_refuses_a_per_agent_policy() {
    let store = Store::open_in_memory().unwrap();
    let err = store
        .set_limits(&Limits {
            handoff_policy: HandoffPolicy::PerAgent,
            ..Limits::default()
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)));
    assert_eq!(store.limits().unwrap(), Limits::default());
}

#[test]
fn runs_that_never_started_are_not_history_or_usage() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let queued = store.create_run(t, a).unwrap();
    store.set_run_status(queued, RunStatus::Stopped).unwrap();
    assert!(store.run_history(None, 10).unwrap().is_empty());
    assert!(store.usage_since(0, i64::MAX / 2).unwrap().is_empty());
}

#[test]
fn usage_follows_the_runtime_the_run_used() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    finish_run(&store, t, a, &Runtime::ClaudeCode, RunStatus::Done);
    let mut changed = spec("Ada");
    changed.runtime = Runtime::Codex;
    store.update_agent(a, &changed).unwrap();
    let usage = store.usage_since(0, i64::MAX / 2).unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].runtime, Runtime::ClaudeCode);
}

const SCHEMA_V7: &str = include_str!("../src/store/schema_v7.sql");

#[test]
fn migrates_v7_db_to_v8_keeping_threads_and_channels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V7).unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
                VALUES ('00000000-0000-4000-8000-000000000001', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at)
                VALUES ('00000000-0000-4000-8000-000000000002',
                        '00000000-0000-4000-8000-000000000001', 'general', 2);
             INSERT INTO threads (id, channel_id, title, created_at)
                VALUES ('00000000-0000-4000-8000-000000000003',
                        '00000000-0000-4000-8000-000000000002', 'Fix login', 3);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let project = store.projects().unwrap()[0].id;
    let channel = &store.channels(project).unwrap()[0];
    assert_eq!(channel.name, "general");
    assert_eq!(channel.description, "");
    let thread = &store.threads(channel.id).unwrap()[0];
    assert_eq!(thread.title, "Fix login");
    assert_eq!(thread.archived_at, None);
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn archiving_a_thread_round_trips() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "first").unwrap();
    assert_eq!(store.thread(t).unwrap().archived_at, None);
    store.set_thread_archived(t, true).unwrap();
    assert!(store.thread(t).unwrap().archived_at.is_some());
    store.set_thread_archived(t, false).unwrap();
    assert_eq!(store.thread(t).unwrap().archived_at, None);
    let missing = crew_core::ids::ThreadId::new();
    assert!(matches!(
        store.set_thread_archived(missing, true),
        Err(StoreError::NotFound("thread"))
    ));
}

#[test]
fn archiving_a_channel_round_trips_and_counts_open_ones() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let d = store.create_channel(p, "ops").unwrap();
    assert_eq!(store.channel(c).unwrap().archived_at, None);
    assert_eq!(store.open_channel_count(p).unwrap(), 2);

    store.set_channel_archived(c, true).unwrap();
    assert!(store.channel(c).unwrap().archived_at.is_some());
    assert_eq!(store.open_channel_count(p).unwrap(), 1);
    // Still listed, so the project page can offer it back.
    assert_eq!(store.channels(p).unwrap().len(), 2);

    store.set_channel_archived(c, false).unwrap();
    assert_eq!(store.channel(c).unwrap().archived_at, None);
    assert_eq!(store.open_channel_count(p).unwrap(), 2);
    let _ = d;
    assert!(matches!(
        store.set_channel_archived(crew_core::ids::ChannelId::new(), true),
        Err(StoreError::NotFound("channel"))
    ));
}

#[test]
fn the_last_open_channel_is_kept_in_one_step() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let d = store.create_channel(p, "ops").unwrap();
    assert!(store.archive_channel_unless_last(c).unwrap());
    assert!(!store.archive_channel_unless_last(d).unwrap());
    assert_eq!(store.channel(d).unwrap().archived_at, None);
    // Already archived: nothing changes.
    assert!(!store.archive_channel_unless_last(c).unwrap());
    assert_eq!(
        store.ensure_channel_open(c).unwrap_err().to_string(),
        "That channel is archived."
    );
    assert!(store.ensure_channel_open(d).is_ok());
}

#[test]
fn a_channel_takes_a_new_name_and_description() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    store
        .update_channel(c, "bugs", "Things that broke")
        .unwrap();
    let channel = store.channel(c).unwrap();
    assert_eq!(
        (channel.name.as_str(), channel.description.as_str()),
        ("bugs", "Things that broke")
    );
}

#[test]
fn thread_activity_counts_messages_and_finds_excerpts() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let quiet = store.create_thread(c, "quiet").unwrap();
    let busy = store.create_thread(c, "busy").unwrap();
    let a = store.create_agent(&spec("Ada")).unwrap();
    store
        .add_message(busy, Author::You, "first ask", None)
        .unwrap();
    store
        .add_message(busy, Author::Agent(a), "one", None)
        .unwrap();
    store
        .add_message(busy, Author::You, "second ask", None)
        .unwrap();
    store
        .add_message(busy, Author::Agent(a), "two", None)
        .unwrap();
    store
        .add_message(busy, Author::System, "note", None)
        .unwrap();

    let activity = store.thread_activity(c).unwrap();
    assert_eq!(activity.len(), 2);
    let q = activity.iter().find(|x| x.thread == quiet).unwrap();
    assert_eq!(q.messages, 0);
    assert_eq!(q.last_message_at, None);
    assert_eq!(
        (q.latest_agent.as_deref(), q.first_you.as_deref()),
        (None, None)
    );
    let b = activity.iter().find(|x| x.thread == busy).unwrap();
    assert_eq!(b.messages, 4);
    assert!(b.last_message_at.is_some());
    assert_eq!(b.latest_agent.as_deref(), Some("two"));
    assert_eq!(b.first_you.as_deref(), Some("first ask"));
    assert_eq!(b.pending_ask, None);

    let r = store.create_run(busy, a).unwrap();
    let kind = ApprovalKind::Permission {
        tool: "Bash".into(),
        input: serde_json::json!({ "command": "ls" }),
        tool_use_id: None,
    };
    let ask = store.create_approval(busy, r, &kind).unwrap();
    store
        .add_approval_message(busy, "Ada wants to run Bash: ls", r, ask)
        .unwrap();
    let activity = store.thread_activity(c).unwrap();
    let b = activity.iter().find(|x| x.thread == busy).unwrap();
    assert_eq!(b.pending_ask.as_deref(), Some("Ada wants to run Bash: ls"));
    assert!(b.needs_you);
    store
        .decide_approval(ask, ApprovalStatus::Approved, None)
        .unwrap();
    let activity = store.thread_activity(c).unwrap();
    let b = activity.iter().find(|x| x.thread == busy).unwrap();
    assert_eq!(b.pending_ask, None);
    assert!(!b.needs_you);
    assert_eq!(store.channel_runs(c).unwrap().len(), 1);
}

const SCHEMA_V8: &str = include_str!("../src/store/schema_v8.sql");

#[test]
fn migrates_v8_db_to_v9_keeping_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V8).unwrap();
        conn.pragma_update(None, "user_version", 8).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
                VALUES ('00000000-0000-4000-8000-000000000001', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at)
                VALUES ('00000000-0000-4000-8000-000000000002',
                        '00000000-0000-4000-8000-000000000001', 'general', 2);
             INSERT INTO threads (id, channel_id, title, created_at)
                VALUES ('00000000-0000-4000-8000-000000000003',
                        '00000000-0000-4000-8000-000000000002', 'Fix login', 3);
             INSERT INTO agents (id, name, spec, created_at)
                VALUES ('00000000-0000-4000-8000-000000000004', 'Ada',
                        '{\"name\":\"Ada\",\"role\":\"\",\"runtime\":\"claude_code\",\"model\":\"m\",\"instructions\":\"\",\"permission_mode\":\"read_only\",\"allowed_tools\":[]}', 4);
             INSERT INTO runs (id, thread_id, agent_id, session_id, status, started_at, ended_at, ord)
                VALUES ('00000000-0000-4000-8000-000000000005',
                        '00000000-0000-4000-8000-000000000003',
                        '00000000-0000-4000-8000-000000000004', 's', 'done', 5, 6, 0);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.runs(RunFilter::default()).unwrap().len(), 1);
    assert!(store.handoffs_since(0).unwrap().is_empty());
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn handoff_runs_remember_who_brought_them_in() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "first").unwrap();
    let (ada, bob) = (
        store.create_agent(&spec("Ada")).unwrap(),
        store.create_agent(&spec("Bob")).unwrap(),
    );
    let from = store.create_run(t, ada).unwrap();
    let to = store.create_handoff_run(t, bob, from).unwrap();
    assert_eq!(store.run(to).unwrap().agent, bob);
    assert_eq!(store.run(to).unwrap().after, Some(from));
    assert_eq!(store.handoffs_since(0).unwrap(), [(ada, bob)]);
    assert!(store.handoffs_since(i64::MAX).unwrap().is_empty());
}

#[test]
fn runs_keep_the_order_they_were_made_in_and_what_they_follow() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "first").unwrap();
    let (ada, bob) = (
        store.create_agent(&spec("Ada")).unwrap(),
        store.create_agent(&spec("Bob")).unwrap(),
    );
    let made: Vec<RunId> = (0..20)
        .map(|ix| {
            store
                .create_run(t, if ix % 2 == 0 { ada } else { bob })
                .unwrap()
        })
        .collect();
    let ords: Vec<i64> = made.iter().map(|r| store.run(*r).unwrap().ord).collect();
    assert!(ords.windows(2).all(|w| w[0] < w[1]), "{ords:?}");
    assert_eq!(store.run(made[0]).unwrap().after, None);

    // A retry follows the run it retries, and isn't a handoff.
    let retry = store.create_retry_run(t, ada, made[0]).unwrap();
    assert_eq!(store.run(retry).unwrap().after, Some(made[0]));
    assert!(store.handoffs_since(0).unwrap().is_empty());
}

#[test]
fn a_removed_project_leaves_the_lists_but_keeps_its_history() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let other = store
        .create_project("other", Path::new("/work/other"), "main")
        .unwrap();
    store.rename_project(p, "Demo app").unwrap();
    assert_eq!(store.project(p).unwrap().name, "Demo app");
    let a = store.create_agent(&spec("Ada")).unwrap();
    let kept = store
        .create_thread(store.create_channel(other, "general").unwrap(), "kept")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "gone").unwrap();
    let r = store.create_run(t, a).unwrap();
    store
        .add_message(t, Author::You, "gone for good", None)
        .unwrap();

    store.remove_project(p).unwrap();
    assert!(matches!(
        store.project(p),
        Err(StoreError::NotFound("project"))
    ));
    let ids = |v: Vec<crew_core::store::StoredProject>| v.iter().map(|p| p.id).collect::<Vec<_>>();
    assert_eq!(ids(store.projects().unwrap()), [other]);
    assert_eq!(ids(store.all_projects().unwrap()), [p, other]);
    assert_eq!(ids(store.removed_projects().unwrap()), [p]);
    let open: Vec<_> = store
        .open_threads(None)
        .unwrap()
        .iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(open, [kept]);
    assert!(store.open_threads(Some(p)).unwrap().is_empty());
    assert!(
        store
            .threads_mentioning("gone", None, 100)
            .unwrap()
            .is_empty()
    );
    assert!(store.recent_runs(0).unwrap().is_empty());
    assert_eq!(store.thread(t).unwrap().channel, c);
    assert_eq!(store.run(r).unwrap().thread, t);
    assert_eq!(store.project_of_thread(t).unwrap().id, p);
    assert!(matches!(
        store.remove_project(p),
        Err(StoreError::NotFound("project"))
    ));
    assert!(matches!(
        store.rename_project(p, "x"),
        Err(StoreError::NotFound("project"))
    ));

    store.restore_project(p, "demo").unwrap();
    assert_eq!(store.project(p).unwrap().name, "demo");
    assert_eq!(store.open_threads(Some(p)).unwrap()[0].id, t);
    assert!(store.removed_projects().unwrap().is_empty());
    assert!(store.restore_project(p, "demo").is_err());
}

#[test]
fn a_transaction_keeps_all_or_nothing() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let failed = store.in_transaction(|s| {
        s.rename_project(p, "renamed")?;
        s.remove_project(ProjectId::new())
    });
    assert!(failed.is_err());
    assert_eq!(store.project(p).unwrap().name, "demo");
    store
        .in_transaction(|s| s.rename_project(p, "renamed"))
        .unwrap();
    assert_eq!(store.project(p).unwrap().name, "renamed");
}

#[test]
fn message_search_reads_only_the_newest_messages_and_folds_any_case() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let old = store.create_thread(c, "old").unwrap();
    let new = store.create_thread(c, "new").unwrap();
    store
        .add_message(old, Author::You, "the needle", None)
        .unwrap();
    store
        .add_message(new, Author::You, "École rules", None)
        .unwrap();
    store.add_message(new, Author::You, "filler", None).unwrap();
    assert_eq!(store.threads_mentioning("needle", None, 3).unwrap(), [old]);
    assert!(
        store
            .threads_mentioning("needle", None, 2)
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.threads_mentioning("école", None, 2).unwrap(), [new]);
}

#[test]
fn a_reader_sees_what_the_store_saved() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("crew.db")).unwrap();
    let reader = store.open_reader().unwrap().expect("a file database");
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    assert_eq!(reader.project(p).unwrap().name, "demo");
    assert!(reader.rename_project(p, "x").is_err(), "read only");
    assert!(
        Store::open_in_memory()
            .unwrap()
            .open_reader()
            .unwrap()
            .is_none()
    );
}

#[test]
fn open_threads_and_message_matches_leave_archived_ones_out() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let q = store
        .create_project("other", Path::new("/work/other"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let d = store.create_channel(q, "general").unwrap();
    let open = store.create_thread(c, "open").unwrap();
    let archived = store.create_thread(c, "archived").unwrap();
    let elsewhere = store.create_thread(d, "elsewhere").unwrap();
    store.set_thread_archived(archived, true).unwrap();
    for t in [open, archived, elsewhere] {
        store
            .add_message(t, Author::You, "Fix the Parser please", None)
            .unwrap();
    }
    store
        .add_message(open, Author::System, "system parser note", None)
        .unwrap();

    let ids = |v: Vec<crew_core::store::StoredThread>| v.iter().map(|t| t.id).collect::<Vec<_>>();
    assert_eq!(ids(store.open_threads(Some(p)).unwrap()), [open]);
    assert_eq!(ids(store.open_threads(None).unwrap()), [open, elsewhere]);
    assert_eq!(ids(store.project_threads(p).unwrap()), [open, archived]);

    assert_eq!(
        store.threads_mentioning("parser", Some(p), 100).unwrap(),
        [open]
    );
    let mut all = store.threads_mentioning("parser", None, 100).unwrap();
    all.sort_by_key(|t| t.to_string());
    let mut want = vec![open, elsewhere];
    want.sort_by_key(|t| t.to_string());
    assert_eq!(all, want);
    assert!(
        store
            .threads_mentioning("note", None, 100)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn runs_of_a_project_and_of_an_agent() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let q = store
        .create_project("other", Path::new("/work/other"), "main")
        .unwrap();
    let t = store
        .create_thread(store.create_channel(p, "general").unwrap(), "a")
        .unwrap();
    let u = store
        .create_thread(store.create_channel(q, "general").unwrap(), "b")
        .unwrap();
    let (ada, bob) = (
        store.create_agent(&spec("Ada")).unwrap(),
        store.create_agent(&spec("Bob")).unwrap(),
    );
    let r1 = store.create_run(t, ada).unwrap();
    let r2 = store.create_run(u, ada).unwrap();
    let r3 = store.create_run(t, bob).unwrap();
    let ids = |v: Vec<crew_core::store::StoredRun>| v.iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(ids(store.project_runs(p).unwrap()), [r1, r3]);
    assert_eq!(ids(store.agent_runs(ada).unwrap()), [r1, r2]);
}

const SCHEMA_V9: &str = include_str!("../src/store/schema_v9.sql");

#[test]
fn migrates_v9_db_to_v10_as_a_repo_with_its_own_copies() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V9).unwrap();
        conn.pragma_update(None, "user_version", 9).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
                VALUES ('00000000-0000-4000-8000-000000000001', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at)
                VALUES ('00000000-0000-4000-8000-000000000002',
                        '00000000-0000-4000-8000-000000000001', 'general', 2);
             INSERT INTO threads (id, channel_id, title, created_at, worktree_path,
                                  worktree_branch, worktree_base, worktree_ready)
                VALUES ('00000000-0000-4000-8000-000000000003',
                        '00000000-0000-4000-8000-000000000002', 'Fix login', 3,
                        '/work/crew/demo/fix-login', 'crew/fix-login', 'abc', 1);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let project = &store.projects().unwrap()[0];
    assert_eq!(project.kind, ProjectKind::Repo);
    assert_eq!(project.work_mode, WorkMode::OwnCopy);
    let thread = &store.project_threads(project.id).unwrap()[0];
    let wt = thread.worktree.as_ref().unwrap();
    assert!(wt.ready && wt.repos.is_empty());
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn projects_keep_their_kind_mode_and_repo_worktrees() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("platform", Path::new("/work/platform"), "")
        .unwrap();
    let kind = ProjectKind::MultiRepo {
        repos: vec!["api".into(), "web".into()],
    };
    store.set_project_kind(p, &kind).unwrap();
    store.set_project_mode(p, WorkMode::InPlace).unwrap();
    let got = store.project(p).unwrap();
    assert_eq!(got.kind, kind);
    assert_eq!(got.work_mode, WorkMode::InPlace);

    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "first").unwrap();
    let wt = ThreadWorktree {
        path: PathBuf::from("/work/crew/worktrees/platform/first"),
        branch: "crew/first".into(),
        base: String::new(),
        ready: true,
        repos: vec![RepoWorktree {
            repo: "api".into(),
            base: "abc".into(),
        }],
    };
    store.set_thread_worktree(t, Some(&wt)).unwrap();
    assert_eq!(store.thread(t).unwrap().worktree, Some(wt));

    let a = store.create_agent(&spec("Ada")).unwrap();
    let first = store.create_run(t, a).unwrap();
    let second = store.create_run(t, a).unwrap();
    store.set_run_waiting(second, Some(first)).unwrap();
    assert_eq!(store.run(second).unwrap().waiting_for, Some(first));
    store.begin_run(second).unwrap();
    assert_eq!(store.run(second).unwrap().waiting_for, None);
    store.set_run_waiting(second, Some(first)).unwrap();
    store.set_run_status(second, RunStatus::Stopped).unwrap();
    assert_eq!(store.run(second).unwrap().waiting_for, None);
}

const SCHEMA_V10: &str = include_str!("../src/store/schema_v10.sql");

#[test]
fn migrates_v10_db_to_v11_with_no_pins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V10).unwrap();
        conn.pragma_update(None, "user_version", 10).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
                VALUES ('00000000-0000-4000-8000-000000000001', 'demo', '/work/demo', 'main', 1);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.projects().unwrap()[0].pinned_at, None);
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn pins_and_unpins_a_project() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    assert_eq!(store.project(p).unwrap().pinned_at, None);
    store.pin_project(p, true).unwrap();
    let pinned = store.project(p).unwrap().pinned_at.unwrap();
    assert!(pinned > 0);
    store.pin_project(p, true).unwrap();
    assert_eq!(store.project(p).unwrap().pinned_at, Some(pinned));
    store.pin_project(p, false).unwrap();
    assert_eq!(store.project(p).unwrap().pinned_at, None);
    store.pin_project(p, true).unwrap();
    store.remove_project(p).unwrap();
    assert!(store.pin_project(p, true).is_err());
    store.restore_project(p, "demo").unwrap();
    assert_eq!(store.project(p).unwrap().pinned_at, None);
}

const SCHEMA_V11: &str = include_str!("../src/store/schema_v11.sql");

#[test]
fn migrates_v11_db_to_v12_with_runs_of_no_skill() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V11).unwrap();
        conn.pragma_update(None, "user_version", 11).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "work").unwrap();
    let a = store.create_agent(&spec("Ada")).unwrap();
    let run = store.create_run(t, a).unwrap();
    assert_eq!(store.run(run).unwrap().skill, None);
    store.set_run_skill(run, "lint").unwrap();
    assert_eq!(store.run(run).unwrap().skill.as_deref(), Some("lint"));
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn skills_are_shown_until_hidden() {
    let store = Store::open_in_memory().unwrap();
    let key = "claude_code:global:unslop";
    assert!(store.skill_shown(key).unwrap());
    store.set_skill_shown(key, false).unwrap();
    assert!(!store.skill_shown(key).unwrap());
    assert!(store.skill_shown("codex:global:unslop").unwrap());
    store.set_skill_shown(key, true).unwrap();
    assert!(store.skill_shown(key).unwrap());
}

const SCHEMA_V12: &str = include_str!("../src/store/schema_v12.sql");

#[test]
fn migrates_v12_db_to_v13_with_runs_asked_by_no_message() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V12).unwrap();
        conn.pragma_update(None, "user_version", 12).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "work").unwrap();
    let a = store.create_agent(&spec("Ada")).unwrap();
    let run = store.create_run(t, a).unwrap();
    let before = store.run(run).unwrap();
    assert_eq!((before.message, before.model_override), (None, None));
    let m = store.add_message(t, Author::You, "@Ada go", None).unwrap();
    store.set_run_request(run, m, Some("opus")).unwrap();
    let after = store.run(run).unwrap();
    assert_eq!(after.message, Some(m));
    assert_eq!(after.model_override.as_deref(), Some("opus"));
    store.set_run_request(run, m, None).unwrap();
    assert_eq!(store.run(run).unwrap().model_override, None);
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V13: &str = include_str!("../src/store/schema_v13.sql");

#[test]
fn migrates_v13_db_to_v14_with_titles_from_the_first_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let t = "00000000-0000-7000-8000-0000000000c1";
    {
        // A thread made by a v13 crewd.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V13).unwrap();
        conn.pragma_update(None, "user_version", 13).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000a1', 'demo', '/work/demo', 'main', 1);
             INSERT INTO projects (id, name, root, main_branch, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000a2', 'api', '/work/api', 'main', 2);
             INSERT INTO settings (key, value) VALUES ('skill_shown:claude_code:project:bench', '0');
             INSERT INTO settings (key, value) VALUES ('skill_shown:claude_code:global:tdd', '0');
             INSERT INTO channels (id, project_id, name, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000b1', '00000000-0000-7000-8000-0000000000a1', 'general', 1);
             INSERT INTO threads (id, channel_id, title, created_at)
             VALUES ('{t}', '00000000-0000-7000-8000-0000000000b1', 'old one', 1);"
        ))
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let thread = store.open_threads(None).unwrap().remove(0);
    assert_eq!(thread.id.to_string(), t);
    assert_eq!(thread.title, "old one");
    assert_eq!(thread.title_source, TitleSource::FirstLine);
    let t = thread.id;
    for project in store.projects().unwrap() {
        let key = format!("claude_code:project:{}:bench", project.id);
        assert!(!store.skill_shown(&key).unwrap(), "{key}");
    }
    assert!(!store.skill_shown("claude_code:global:tdd").unwrap());
    assert!(
        store.skill_shown("claude_code:project:bench").unwrap(),
        "the old row is gone"
    );
    let fresh_project = store
        .create_project("web", Path::new("/work/web"), "main")
        .unwrap();
    assert!(
        store
            .skill_shown(&format!("claude_code:project:{fresh_project}:bench"))
            .unwrap()
    );
    let store = Store::open(&path).unwrap();
    assert_eq!(store.branch_title(t).unwrap(), "old one");
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);

    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn a_generated_title_replaces_only_a_first_line() {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();

    let t = store
        .create_thread(c, "can you look at the runner")
        .unwrap();
    assert!(store.start_title(t).unwrap());
    assert_eq!(
        store.thread(t).unwrap().title_source,
        TitleSource::Generating
    );
    assert!(!store.start_title(t).unwrap(), "one title run at a time");
    assert!(store.set_generated_title(t, "Flaky runner").unwrap());
    let thread = store.thread(t).unwrap();
    assert_eq!(thread.title, "Flaky runner");
    assert_eq!(thread.title_source, TitleSource::Generated);
    assert_eq!(store.branch_title(t).unwrap(), "can you look at the runner");
    assert!(!store.start_title(t).unwrap(), "a generated title stays");

    let t = store.create_thread(c, "first line").unwrap();
    assert!(store.start_title(t).unwrap());
    store.rename_thread(t, "Mine").unwrap();
    assert!(!store.set_generated_title(t, "Theirs").unwrap());
    assert!(!store.keep_first_line(t).unwrap());
    let thread = store.thread(t).unwrap();
    assert_eq!(
        (thread.title.as_str(), thread.title_source),
        ("Mine", TitleSource::User)
    );
    assert!(!store.start_title(t).unwrap());

    let t = store.create_thread(c, "keep me").unwrap();
    assert!(store.start_title(t).unwrap());
    assert!(store.keep_first_line(t).unwrap());
    let thread = store.thread(t).unwrap();
    assert_eq!(
        (thread.title.as_str(), thread.title_source),
        ("keep me", TitleSource::FirstLine)
    );

    let t = store.create_thread(c, "stale").unwrap();
    assert!(store.start_title(t).unwrap());
    store.end_stale_titles().unwrap();
    assert_eq!(
        store.thread(t).unwrap().title_source,
        TitleSource::FirstLine
    );
}

#[test]
fn title_settings_default_to_generated_on_haiku_and_round_trip() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(
        store.title_settings().unwrap(),
        TitleSettings {
            mode: TitleMode::Generated,
            model: TitleModel::Haiku,
        }
    );
    let set = TitleSettings {
        mode: TitleMode::FirstLine,
        model: TitleModel::CodexCheapest,
    };
    store.set_title_settings(&set).unwrap();
    assert_eq!(store.title_settings().unwrap(), set);
    store.set_setting("title_model", "bogus").unwrap();
    assert_eq!(store.title_settings().unwrap().model, TitleModel::Haiku);
}

#[test]
fn agent_priority_defaults_to_lower_and_round_trips() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.agent_priority().unwrap(), AgentPriority::Lower);
    for p in [
        AgentPriority::Normal,
        AgentPriority::Background,
        AgentPriority::Lower,
    ] {
        store.set_agent_priority(p).unwrap();
        assert_eq!(store.agent_priority().unwrap(), p);
    }
    store.set_setting("agent_priority", "bogus").unwrap();
    assert_eq!(store.agent_priority().unwrap(), AgentPriority::Lower);
}

const SCHEMA_V14: &str = include_str!("../src/store/schema_v14.sql");

fn daily() -> Repeat {
    Repeat::Daily {
        at: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
    }
}

fn new_job(
    agent: crew_core::ids::AgentId,
    channel: crew_core::ids::ChannelId,
    name: &str,
) -> NewJob {
    NewJob {
        name: name.into(),
        body: "Check the build.".into(),
        skill: None,
        model_override: None,
        agent,
        channel,
        repeat: daily(),
        tell: Tell::Changes,
        on_ask: OnAsk::Wait,
        missed: Missed::OnceOnWake,
        enabled: true,
    }
}

fn job_setup() -> (Store, crew_core::ids::AgentId, crew_core::ids::ChannelId) {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let a = store.create_agent(&spec("Ada")).unwrap();
    (store, a, c)
}

#[test]
fn a_job_creates_its_thread_and_first_message() {
    let (store, a, c) = job_setup();
    let id = store.create_job(&new_job(a, c, "Nightly check")).unwrap();
    let job = store.job(id).unwrap();
    assert_eq!(job.name, "Nightly check");
    assert_eq!(job.body, "Check the build.");
    assert_eq!(job.agent, a);
    assert_eq!(job.channel, c);
    assert_eq!(job.repeat, daily());
    assert!(job.enabled);
    assert_eq!(job.next_due, None);
    assert_eq!(job.skipped, 0);
    assert_eq!(job.paused_reason, None);
    let thread = store.thread(job.thread).unwrap();
    assert_eq!(thread.title, "Nightly check");
    assert_eq!(thread.channel, c);
    let messages = store.messages(job.thread).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].author, Author::You);
    assert_eq!(messages[0].body, "Check the build.");
    assert!(messages[0].job_message);
    assert!(!messages[0].quiet);
    assert_eq!(
        store.job_for_thread(job.thread).unwrap().map(|j| j.id),
        Some(id)
    );
    assert_eq!(store.jobs_for_agent(a).unwrap().len(), 1);
    assert_eq!(store.jobs().unwrap(), vec![job.clone()]);

    store.set_job_next_due(id, Some(1234)).unwrap();
    store.set_job_skipped(id, 3).unwrap();
    store.set_job_paused(id, Some("Ada was deleted")).unwrap();
    let job = store.job(id).unwrap();
    assert_eq!(job.next_due, Some(1234));
    assert_eq!(job.skipped, 3);
    assert_eq!(job.paused_reason.as_deref(), Some("Ada was deleted"));
    store.set_job_enabled(id, false).unwrap();
    assert!(!store.job(id).unwrap().enabled);
    store.set_job_enabled(id, true).unwrap();
    assert!(store.job(id).unwrap().enabled);
    assert!(matches!(
        store.set_job_enabled(crew_core::ids::JobId::new(), true),
        Err(StoreError::NotFound("job"))
    ));
    store.set_job_paused(id, None).unwrap();
    assert_eq!(store.job(id).unwrap().paused_reason, None);

    store
        .update_job(
            id,
            &JobPatch {
                name: Some("Morning check".into()),
                body: Some("Check the deploy.".into()),
                skill: Some(Some("tdd".into())),
                model_override: Some(Some("claude-opus".into())),
                repeat: Some(Repeat::Daily {
                    at: NaiveTime::from_hms_opt(7, 30, 0).unwrap(),
                }),
                tell: Some(Tell::EveryRun),
                on_ask: Some(OnAsk::Deny),
                missed: Some(Missed::Skip),
                ..JobPatch::default()
            },
        )
        .unwrap();
    let job = store.job(id).unwrap();
    assert_eq!(job.name, "Morning check");
    assert_eq!(job.body, "Check the deploy.");
    assert_eq!(job.skill.as_deref(), Some("tdd"));
    assert_eq!(job.model_override.as_deref(), Some("claude-opus"));
    assert_eq!(job.tell, Tell::EveryRun);
    assert_eq!(job.on_ask, OnAsk::Deny);
    assert_eq!(job.missed, Missed::Skip);
    assert_eq!(job.agent, a);
    store
        .update_job(
            id,
            &JobPatch {
                skill: Some(None),
                ..JobPatch::default()
            },
        )
        .unwrap();
    assert_eq!(store.job(id).unwrap().skill, None);
    assert_eq!(store.job(id).unwrap().name, "Morning check");

    let edit = store
        .add_job_message(job.thread, "Check the deploy.")
        .unwrap();
    assert!(
        store
            .messages(job.thread)
            .unwrap()
            .iter()
            .any(|m| m.id == edit && m.job_message)
    );
    assert!(matches!(
        store.job(crew_core::ids::JobId::new()),
        Err(StoreError::NotFound("job"))
    ));
}

#[test]
fn job_runs_and_reports_round_trip() {
    let (store, a, c) = job_setup();
    let id = store.create_job(&new_job(a, c, "Nightly")).unwrap();
    let job = store.job(id).unwrap();
    let first = store.create_job_run(job.thread, a, id, 2).unwrap();
    let second = store.create_job_run(job.thread, a, id, 0).unwrap();
    let plain = store.create_run(job.thread, a).unwrap();
    let stored = store.run(first).unwrap();
    assert_eq!(stored.job, Some(id));
    assert_eq!(stored.missed, 2);
    assert_eq!(stored.found, None);
    assert_eq!(stored.summary, None);
    assert_eq!(store.run(plain).unwrap().job, None);

    store
        .set_run_report(first, true, Some("Two tests fail."))
        .unwrap();
    store.set_run_report(second, false, None).unwrap();
    let first = store.run(first).unwrap();
    assert_eq!(first.found, Some(true));
    assert_eq!(first.summary.as_deref(), Some("Two tests fail."));
    assert_eq!(store.run(second).unwrap().found, Some(false));

    let runs = store.job_runs(id, 10).unwrap();
    assert_eq!(
        runs.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![second, first.id]
    );
    assert_eq!(store.job_runs(id, 1).unwrap().len(), 1);
}

#[test]
fn quiet_messages_prune_after_cutoff_but_runs_stay() {
    let (store, a, c) = job_setup();
    let id = store.create_job(&new_job(a, c, "Nightly")).unwrap();
    let thread = store.job(id).unwrap().thread;
    let run = store.create_job_run(thread, a, id, 0).unwrap();
    let quiet = store
        .add_message(thread, Author::Agent(a), "All clear.", Some(run))
        .unwrap();
    let loud = store
        .add_message(thread, Author::Agent(a), "Found a bug.", Some(run))
        .unwrap();
    store.set_message_quiet(quiet).unwrap();
    assert!(
        store
            .messages(thread)
            .unwrap()
            .iter()
            .any(|m| m.id == quiet && m.quiet)
    );

    assert_eq!(store.delete_quiet_messages_before(0).unwrap(), 0);
    assert_eq!(store.delete_quiet_messages_before(i64::MAX).unwrap(), 1);
    let left: Vec<_> = store
        .messages(thread)
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert!(!left.contains(&quiet));
    assert!(left.contains(&loud));
    assert_eq!(store.job_runs(id, 10).unwrap().len(), 1);
}

#[test]
fn recent_found_returns_summary_or_reply_start() {
    let (store, a, c) = job_setup();
    let id = store.create_job(&new_job(a, c, "Nightly")).unwrap();
    let thread = store.job(id).unwrap().thread;

    let with_summary = store.create_job_run(thread, a, id, 0).unwrap();
    store
        .set_run_report(with_summary, true, Some("Short summary"))
        .unwrap();

    let long_reply = store.create_job_run(thread, a, id, 0).unwrap();
    let long = "é".repeat(400);
    store
        .add_message(thread, Author::Agent(a), &long, Some(long_reply))
        .unwrap();
    store.set_run_report(long_reply, true, None).unwrap();

    let nothing = store.create_job_run(thread, a, id, 0).unwrap();
    store
        .set_run_report(nothing, false, Some("ignored"))
        .unwrap();

    let found = store.recent_found(id, 5).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].1, "é".repeat(300));
    assert_eq!(found[1].1, "Short summary");
    assert!(found[0].0 >= found[1].0);
    assert_eq!(store.recent_found(id, 1).unwrap().len(), 1);
}

#[test]
fn recent_found_counts_done_runs_of_an_every_run_job() {
    let (store, a, c) = job_setup();
    let mut every = new_job(a, c, "Every run");
    every.tell = Tell::EveryRun;
    let id = store.create_job(&every).unwrap();
    let thread = store.job(id).unwrap().thread;

    let done = store.create_job_run(thread, a, id, 0).unwrap();
    store
        .add_message(thread, Author::Agent(a), "All clear.", Some(done))
        .unwrap();
    store.set_run_status(done, RunStatus::Done).unwrap();
    let failed = store.create_job_run(thread, a, id, 0).unwrap();
    store.set_run_status(failed, RunStatus::Failed).unwrap();

    let found = store.recent_found(id, 5).unwrap();
    assert_eq!(
        found.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(),
        ["All clear."]
    );

    let changes = store.create_job(&new_job(a, c, "Changes")).unwrap();
    let thread = store.job(changes).unwrap().thread;
    let run = store.create_job_run(thread, a, changes, 0).unwrap();
    store.set_run_status(run, RunStatus::Done).unwrap();
    assert!(store.recent_found(changes, 5).unwrap().is_empty());
}

#[test]
fn turning_off_an_off_job_keeps_when_it_went_off() {
    let (store, a, c) = job_setup();
    let id = store.create_job(&new_job(a, c, "Nightly")).unwrap();
    store.set_job_enabled(id, false).unwrap();
    let first = store.job(id).unwrap().paused_at;
    assert!(first.is_some());
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.set_job_enabled(id, false).unwrap();
    assert_eq!(store.job(id).unwrap().paused_at, first);
    store.set_job_enabled(id, true).unwrap();
    assert_eq!(store.job(id).unwrap().paused_at, None);
}

#[test]
fn deleting_a_job_keeps_its_thread() {
    let (store, a, c) = job_setup();
    let id = store.create_job(&new_job(a, c, "Nightly")).unwrap();
    let thread = store.job(id).unwrap().thread;
    let run = store.create_job_run(thread, a, id, 0).unwrap();
    store.delete_job(id).unwrap();
    assert!(matches!(store.job(id), Err(StoreError::NotFound("job"))));
    assert!(store.jobs().unwrap().is_empty());
    assert_eq!(store.job_for_thread(thread).unwrap(), None);
    assert_eq!(store.thread(thread).unwrap().title, "Nightly");
    assert_eq!(store.messages(thread).unwrap().len(), 1);
    assert_eq!(store.run(run).unwrap().job, None);
}

#[test]
fn v14_database_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V14).unwrap();
        conn.pragma_update(None, "user_version", 14).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000a1', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000b1', '00000000-0000-7000-8000-0000000000a1', 'general', 1);
             INSERT INTO threads (id, channel_id, title, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000c1', '00000000-0000-7000-8000-0000000000b1', 'old', 1);
             INSERT INTO messages (id, thread_id, author_kind, body, created_at, ord)
             VALUES ('00000000-0000-7000-8000-0000000000d1', '00000000-0000-7000-8000-0000000000c1', 'you', 'hi', 1, 0);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let thread = store.open_threads(None).unwrap().remove(0);
    let messages = store.messages(thread.id).unwrap();
    assert!(!messages[0].quiet);
    assert!(!messages[0].job_message);
    assert!(store.jobs().unwrap().is_empty());
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V15: &str = include_str!("../src/store/schema_v15.sql");

#[test]
fn v15_database_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V15).unwrap();
        conn.pragma_update(None, "user_version", 15).unwrap();
    }
    {
        // Filled by the store as it was then, but for the new columns.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000a1', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000b1', '00000000-0000-7000-8000-0000000000a1', 'general', 1);
             INSERT INTO threads (id, channel_id, title, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000c1', '00000000-0000-7000-8000-0000000000b1', 'old', 1);
             INSERT INTO agents (id, name, spec, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000e1', 'Ada', '{}', 1);
             INSERT INTO runs (id, thread_id, agent_id, session_id, status, started_at, ended_at, ord)
             VALUES ('00000000-0000-7000-8000-0000000000f1', '00000000-0000-7000-8000-0000000000c1',
                     '00000000-0000-7000-8000-0000000000e1', 's-1', 'done', 1, 2, 0);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let usage = store.usage_since(0, 10).unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].runs, 1);
    assert!(usage[0].spend.is_empty());
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn a_run_keeps_how_long_the_mac_was_awake_for_it() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = store.create_run(t, a).unwrap();
    store.start_run(r, &Runtime::ClaudeCode, "s").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    store.set_run_status(r, RunStatus::Done).unwrap();
    let done = store.run(r).unwrap();
    let wall = done.ended_at.unwrap() - done.started_at;
    let awake = done.awake_ms.expect("measured while crewd ran it");
    assert!((15..=wall + 5).contains(&awake), "{awake} of {wall}");
    assert_eq!(done.took_ms(), Some(awake));
}

#[test]
fn a_run_started_before_a_restart_has_only_its_clock_times() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let r = {
        let store = Store::open(&path).unwrap();
        let (t, a) = setup_run(&store);
        let r = store.create_run(t, a).unwrap();
        store.begin_run(r).unwrap();
        r
    };
    let store = Store::open(&path).unwrap();
    store.set_run_status(r, RunStatus::Failed).unwrap();
    let failed = store.run(r).unwrap();
    assert_eq!(failed.awake_ms, None);
    assert_eq!(
        failed.took_ms(),
        Some(failed.ended_at.unwrap() - failed.started_at)
    );
}

#[test]
fn a_run_that_slept_reads_its_awake_time() {
    let store = Store::open_in_memory().unwrap();
    let (t, a) = setup_run(&store);
    let r = store.create_run(t, a).unwrap();
    let mut run = store.run(r).unwrap();
    // 09:08:36 to 09:55:33, two minutes of it awake.
    run.started_at = 0;
    run.ended_at = Some(2_817_000);
    run.awake_ms = Some(125_000);
    assert_eq!(run.took_ms(), Some(125_000));
    run.ended_at = None;
    assert_eq!(run.took_ms(), None, "still going");
}

const SCHEMA_V16: &str = include_str!("../src/store/schema_v16.sql");

#[test]
fn v16_database_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V16).unwrap();
        conn.pragma_update(None, "user_version", 16).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000a1', 'demo', '/work/demo', 'main', 1);
             INSERT INTO channels (id, project_id, name, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000b1', '00000000-0000-7000-8000-0000000000a1', 'general', 1);
             INSERT INTO threads (id, channel_id, title, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000c1', '00000000-0000-7000-8000-0000000000b1', 'old', 1);
             INSERT INTO agents (id, name, spec, created_at)
             VALUES ('00000000-0000-7000-8000-0000000000e1', 'Ada', '{}', 1);
             INSERT INTO runs (id, thread_id, agent_id, session_id, status, started_at, ended_at, ord)
             VALUES ('00000000-0000-7000-8000-0000000000f1', '00000000-0000-7000-8000-0000000000c1',
                     '00000000-0000-7000-8000-0000000000e1', 's-1', 'done', 1, 2, 0);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let old = store
        .run(crew_core::ids::RunId(
            uuid::Uuid::parse_str("00000000-0000-7000-8000-0000000000f1").unwrap(),
        ))
        .unwrap();
    assert_eq!(old.awake_ms, None);
    assert_eq!(old.took_ms(), Some(1));
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V17: &str = include_str!("../src/store/schema_v17.sql");

#[test]
fn v17_database_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V17).unwrap();
        conn.pragma_update(None, "user_version", 17).unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.thread_prs().unwrap(), vec![]);
    assert!(store.auto_cleanup().unwrap());
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

fn pr_setup() -> (Store, crew_core::ids::ThreadId) {
    let store = Store::open_in_memory().unwrap();
    let p = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let c = store.create_channel(p, "general").unwrap();
    let t = store.create_thread(c, "fix it").unwrap();
    (store, t)
}

fn pr(thread: crew_core::ids::ThreadId, number: u64) -> crew_core::store::ThreadPr {
    crew_core::store::ThreadPr {
        thread,
        repo: String::new(),
        branch: "crew/fix-it".into(),
        number,
        url: format!("https://github.com/a/b/pull/{number}"),
        state: crew_core::store::PrState::Open,
        base: "development".into(),
        title: "Fix it".into(),
        head_sha: "abc123".into(),
        seen_open: true,
        cleanup: None,
        checked_at: 10,
        watch: crew_core::store::PrWatch::default(),
    }
}

#[test]
fn a_prs_watch_round_trips() {
    let (store, t) = pr_setup();
    let mut saved = pr(t, 7);
    saved.watch = crew_core::store::PrWatch {
        auto_fix: true,
        seeded: true,
        checks_sha: "abc123".into(),
        comment_at: 42,
        conflict: true,
        gave_up: true,
        woken: 2,
        removing: Some("abc123".into()),
    };
    store.upsert_thread_pr(&saved).unwrap();
    assert_eq!(store.thread_prs().unwrap(), vec![saved]);
}

#[test]
fn a_pr_round_trips() {
    let (store, t) = pr_setup();
    let saved = pr(t, 7);
    store.upsert_thread_pr(&saved).unwrap();
    assert_eq!(store.thread_prs_of(t).unwrap(), vec![saved.clone()]);
    assert_eq!(store.thread_prs().unwrap(), vec![saved]);
}

#[test]
fn a_newer_pr_replaces_the_row() {
    let (store, t) = pr_setup();
    store.upsert_thread_pr(&pr(t, 1)).unwrap();
    store.upsert_thread_pr(&pr(t, 2)).unwrap();
    let rows = store.thread_prs_of(t).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].number, 2);
    // Another repo of the same thread is its own row.
    let mut other = pr(t, 3);
    other.repo = "api".into();
    store.upsert_thread_pr(&other).unwrap();
    assert_eq!(store.thread_prs_of(t).unwrap().len(), 2);
}

#[test]
fn cleanup_round_trips_both_kinds() {
    use crew_core::store::{Cleanup, PrState};
    let (store, t) = pr_setup();
    for cleanup in [
        Cleanup::Done { at: 5 },
        Cleanup::Skipped {
            reason: "2 uncommitted files".into(),
        },
    ] {
        let mut saved = pr(t, 7);
        saved.state = PrState::Merged;
        saved.cleanup = Some(cleanup);
        store.upsert_thread_pr(&saved).unwrap();
        assert_eq!(store.thread_prs_of(t).unwrap(), vec![saved]);
    }
}

#[test]
fn auto_cleanup_defaults_on_and_saves() {
    let (store, _) = pr_setup();
    assert!(store.auto_cleanup().unwrap());
    store.set_auto_cleanup(false).unwrap();
    assert!(!store.auto_cleanup().unwrap());
}

const SCHEMA_V18: &str = include_str!("../src/store/schema_v18.sql");

#[test]
fn v18_database_migrates_to_v19() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V18).unwrap();
        conn.pragma_update(None, "user_version", 18).unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.thread_reviews().unwrap(), vec![]);
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

fn review(thread: crew_core::ids::ThreadId) -> crew_core::store::ThreadReview {
    crew_core::store::ThreadReview {
        thread,
        repo: String::new(),
        number: 1766,
        url: "https://github.com/a/b/pull/1766".into(),
        title: "Fix flaky sync".into(),
        author: "nick".into(),
        base: "main".into(),
        head_ref: "nick/fix-sync".into(),
        head_sha: "4f2c9a1".into(),
        latest_sha: None,
        new_commits: 0,
        state: crew_core::store::PrState::Open,
        path: "/work/.crew/worktrees/demo/review-1766".into(),
        checked_out: true,
        checked_at: 10,
    }
}

#[test]
fn a_thread_review_round_trips() {
    let (store, t) = pr_setup();
    assert_eq!(store.thread_review(t).unwrap(), None);
    let mut r = review(t);
    store.upsert_thread_review(&r).unwrap();
    assert_eq!(store.thread_review(t).unwrap(), Some(r.clone()));
    assert_eq!(store.thread_reviews().unwrap(), vec![r.clone()]);
    r.head_sha = "9b1e0c2".into();
    r.latest_sha = Some("aaa".into());
    r.checked_out = false;
    r.state = crew_core::store::PrState::Merged;
    store.upsert_thread_review(&r).unwrap();
    assert_eq!(store.thread_review(t).unwrap(), Some(r));
    assert_eq!(store.thread_reviews().unwrap().len(), 1);
}

#[test]
fn a_review_thread_runs_in_its_checkout() {
    let (store, t) = pr_setup();
    assert_eq!(store.thread_cwd(t).unwrap(), Path::new("/work/demo"));
    store.upsert_thread_review(&review(t)).unwrap();
    assert_eq!(
        store.thread_cwd(t).unwrap(),
        Path::new("/work/.crew/worktrees/demo/review-1766")
    );
}

const SCHEMA_V19: &str = include_str!("../src/store/schema_v19.sql");
const SCHEMA_V20: &str = include_str!("../src/store/schema_v20.sql");

#[test]
fn v20_database_migrates_to_v21() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V20).unwrap();
        conn.pragma_update(None, "user_version", 20).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn v19_database_migrates_to_v20() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V19).unwrap();
        conn.pragma_update(None, "user_version", 19).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn review_drafts_round_trip() {
    use crew_core::store::{ReviewDraft, ReviewVerdict, ReviewVerdictDraft, Side};
    let store = Store::open_in_memory().unwrap();
    let (thread, _) = setup_run(&store);
    let draft = ReviewDraft {
        id: crew_core::ids::DraftId::new(),
        thread,
        repo: String::new(),
        path: "src/a.rs".into(),
        line: 12,
        side: Side::Left,
        reply_to: Some("T1".into()),
        body: "Why this?".into(),
        agent: Some("Sentinel".into()),
        approved: true,
        changed_by_agent: true,
        head_sha: "abc".into(),
        outdated: false,
        created_at: 1,
        updated_at: 2,
    };
    store.upsert_draft(&draft).unwrap();
    assert_eq!(store.drafts(thread).unwrap(), vec![draft.clone()]);
    assert_eq!(store.draft(draft.id).unwrap(), Some(draft.clone()));
    let verdict = ReviewVerdictDraft {
        thread,
        verdict: ReviewVerdict::RequestChanges,
        summary: "Two things".into(),
        approved: false,
        auto_send: true,
        updated_at: 3,
    };
    store.set_verdict_draft(&verdict).unwrap();
    assert_eq!(store.verdict_draft(thread).unwrap(), Some(verdict.clone()));
    assert_eq!(store.all_drafts().unwrap(), vec![draft.clone()]);
    assert_eq!(store.all_verdict_drafts().unwrap(), vec![verdict]);
    assert!(!store.ai_approval().unwrap(), "off unless turned on");
    store.set_ai_approval(true).unwrap();
    assert!(store.ai_approval().unwrap());
    store.delete_draft(draft.id).unwrap();
    assert_eq!(store.drafts(thread).unwrap(), vec![]);
    store.clear_review_drafts(thread).unwrap();
    assert_eq!(store.verdict_draft(thread).unwrap(), None);
}

const SCHEMA_V21: &str = include_str!("../src/store/schema_v21.sql");

#[test]
fn v21_database_migrates_to_v22() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V21).unwrap();
        conn.pragma_update(None, "user_version", 21).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V22: &str = include_str!("../src/store/schema_v22.sql");

#[test]
fn v22_database_migrates_to_v23() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V22).unwrap();
        conn.pragma_update(None, "user_version", 22).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn a_queued_message_can_be_edited_or_taken_back_with_its_run() {
    let (store, thread) = pr_setup();
    let agent = store.create_agent(&spec("Ada")).unwrap();
    let message = store
        .add_message(thread, Author::You, "@Forge one", None)
        .unwrap();
    let run = store.create_run(thread, agent).unwrap();
    store.set_run_request(run, message, None).unwrap();

    store.edit_message(message, "@Forge two").unwrap();
    let edited = store.message(message).unwrap();
    assert_eq!(edited.body, "@Forge two");
    assert!(edited.edited);
    assert_eq!(store.messages(thread).unwrap(), vec![edited]);

    store.delete_queued_run(run).unwrap();
    store.delete_message(message).unwrap();
    assert!(store.messages(thread).unwrap().is_empty());
    assert!(store.run(run).is_err());
}

const SCHEMA_V23: &str = include_str!("../src/store/schema_v23.sql");

#[test]
fn v23_database_migrates_to_v24() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V23).unwrap();
        conn.pragma_update(None, "user_version", 23).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const HOUR_MS: i64 = 3_600_000;
const H: i64 = 490_000 * HOUR_MS;

fn ev(tool: Tool, key: &str, session: &str, model: &str, at_ms: i64, input: u64) -> UsageEvent {
    UsageEvent {
        tool,
        model: model.into(),
        session: session.into(),
        key: key.into(),
        at_ms,
        tokens: TokenCounts {
            input,
            ..TokenCounts::default()
        },
    }
}

fn file_stat(tool: Tool, path: &str, inode: u64, size: u64) -> FileStat {
    FileStat {
        tool,
        path: path.into(),
        inode,
        size,
        mtime_ms: 0,
    }
}

fn usage_store() -> (tempfile::TempDir, Store, rusqlite::Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let store = Store::open(&path).unwrap();
    let raw = rusqlite::Connection::open(&path).unwrap();
    (dir, store, raw)
}

fn chunk(file_id: i64, offset: u64, events: Vec<UsageEvent>) -> UsageChunk {
    UsageChunk {
        file_id,
        offset,
        context: String::new(),
        events,
    }
}

fn input_sum(raw: &rusqlite::Connection) -> i64 {
    raw.query_row(
        "SELECT COALESCE(SUM(input), 0) FROM usage_buckets",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn a_message_seen_twice_counts_once() {
    let (_dir, mut store, raw) = usage_store();
    let f = store
        .usage_sync_file(&file_stat(Tool::Claude, "/a.jsonl", 1, 100))
        .unwrap();
    let g = store
        .usage_sync_file(&file_stat(Tool::Claude, "/b.jsonl", 2, 100))
        .unwrap();
    let c = chunk(f.id, 100, vec![ev(Tool::Claude, "m1", "s", "opus", H, 10)]);
    assert_eq!(store.usage_apply(&c).unwrap(), 1);
    assert_eq!(store.usage_apply(&c).unwrap(), 0);
    let copy = chunk(g.id, 100, vec![ev(Tool::Claude, "m1", "s", "opus", H, 10)]);
    assert_eq!(store.usage_apply(&copy).unwrap(), 0);
    assert_eq!(input_sum(&raw), 10);
}

#[test]
fn events_in_one_quarter_hour_share_a_bucket() {
    let (_dir, mut store, raw) = usage_store();
    let f = store
        .usage_sync_file(&file_stat(Tool::Claude, "/a.jsonl", 1, 100))
        .unwrap();
    let c = chunk(
        f.id,
        100,
        vec![
            ev(Tool::Claude, "m1", "s", "opus", H, 1),
            ev(Tool::Claude, "m2", "s", "opus", H + 14 * 60_000, 2),
            ev(Tool::Claude, "m3", "s", "opus", H + 15 * 60_000, 4),
        ],
    );
    assert_eq!(store.usage_apply(&c).unwrap(), 3);
    let buckets: i64 = raw
        .query_row("SELECT COUNT(*) FROM usage_buckets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(buckets, 2);
    let first: i64 = raw
        .query_row(
            "SELECT input FROM usage_buckets WHERE slot = ?1",
            [H / (15 * 60_000)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first, 3);
}

#[test]
fn a_rewritten_file_forgets_its_old_counts() {
    let (_dir, mut store, raw) = usage_store();
    let f = store
        .usage_sync_file(&file_stat(Tool::Claude, "/a.jsonl", 1, 100))
        .unwrap();
    let c = chunk(f.id, 100, vec![ev(Tool::Claude, "m1", "s", "opus", H, 10)]);
    store.usage_apply(&c).unwrap();
    assert_eq!(input_sum(&raw), 10);
    let again = store
        .usage_sync_file(&file_stat(Tool::Claude, "/a.jsonl", 9, 5))
        .unwrap();
    assert_eq!(again.id, f.id);
    assert_eq!(again.offset, 0);
    assert_eq!(input_sum(&raw), 0);
    assert_eq!(
        store
            .usage_apply(&chunk(f.id, 5, c.events.clone()))
            .unwrap(),
        1
    );
    assert_eq!(input_sum(&raw), 10);
}

#[test]
fn a_deleted_log_keeps_its_history() {
    let (_dir, mut store, raw) = usage_store();
    let f = store
        .usage_sync_file(&file_stat(Tool::Codex, "/r.jsonl", 1, 100))
        .unwrap();
    store
        .usage_apply(&chunk(
            f.id,
            100,
            vec![ev(Tool::Codex, "r1", "s", "gpt", H, 7)],
        ))
        .unwrap();
    store
        .usage_sync_file(&file_stat(Tool::Claude, "/other.jsonl", 2, 10))
        .unwrap();
    assert_eq!(store.usage_first_ms().unwrap(), Some(H));
    assert_eq!(input_sum(&raw), 7);
    assert!(store.usage_pending().unwrap().iter().all(|p| p.id != f.id));
}

#[test]
fn pending_lists_unread_files_newest_first_and_progress_adds_up() {
    let (_dir, mut store, _raw) = usage_store();
    let a = store
        .usage_sync_file(&file_stat(Tool::Claude, "/a.jsonl", 1, 100))
        .unwrap();
    let b = store
        .usage_sync_file(&file_stat(Tool::Claude, "/b.jsonl", 2, 300))
        .unwrap();
    store.usage_apply(&chunk(a.id, 100, vec![])).unwrap();
    store.usage_apply(&chunk(b.id, 50, vec![])).unwrap();
    let pending = store.usage_pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].path, "/b.jsonl");
    assert_eq!(pending[0].offset, 50);
    let progress = store.usage_progress().unwrap();
    assert_eq!(
        progress,
        vec![ScanProgress {
            tool: Tool::Claude,
            done_bytes: 150,
            total_bytes: 400,
        }]
    );
    assert_eq!(store.usage_first_ms().unwrap(), None);
}

const SCHEMA_V24: &str = include_str!("../src/store/schema_v24.sql");
const SCHEMA_V25: &str = include_str!("../src/store/schema_v25.sql");
const SCHEMA_V26: &str = include_str!("../src/store/schema_v26.sql");
const SCHEMA_V28: &str = include_str!("../src/store/schema_v28.sql");
const SCHEMA_V29: &str = include_str!("../src/store/schema_v29.sql");

#[test]
fn v29_channels_with_a_list_keep_it_and_empty_ones_mean_everyone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V29).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root, main_branch, created_at)
                 VALUES ('00000000-0000-0000-0000-000000000001', 'demo', '/tmp/demo', 'main', 1);
             INSERT INTO agents (id, name, spec, created_at)
                 VALUES ('00000000-0000-0000-0000-00000000000a', 'Forge', '{}', 1);
             INSERT INTO channels (id, project_id, name, created_at, archived_at)
                 VALUES ('00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000001', 'general', 1, NULL),
                        ('00000000-0000-0000-0000-000000000003', '00000000-0000-0000-0000-000000000001', 'ship', 2, 77);
             INSERT INTO channel_agents (channel_id, agent_id, position)
                 VALUES ('00000000-0000-0000-0000-000000000003', '00000000-0000-0000-0000-00000000000a', 0);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 29).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let channels = store
        .channels(crew_core::ids::ProjectId(
            "00000000-0000-0000-0000-000000000001".parse().unwrap(),
        ))
        .unwrap();
    let got: Vec<(&str, bool, Option<i64>)> = channels
        .iter()
        .map(|c| (c.name.as_str(), c.own_agents, c.archived_at))
        .collect();
    assert_eq!(got, [("general", false, None), ("ship", true, Some(77))]);
    drop(store);
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn v29_database_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V29).unwrap();
        conn.pragma_update(None, "user_version", 29).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn v27_database_corrects_saved_claude_runs_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let mut runs = Vec::new();
    let mut expected = Vec::new();
    {
        let store = Store::open(&path).unwrap();
        let (t, a) = setup_run(&store);
        for runtime in [Runtime::ClaudeCode, Runtime::Codex, Runtime::Grok] {
            for (session, reports, own) in resumed_sessions() {
                let r = store.create_run(t, a).unwrap();
                store.start_run(r, &runtime, session).unwrap();
                let last = reports.last().copied().unwrap_or_default();
                store.set_run_spend(r, &last).unwrap();
                for spend in reports {
                    store.append_event(r, &Event::Spend { spend }).unwrap();
                }
                runs.push(r);
                expected.push(if runtime == Runtime::ClaudeCode {
                    own
                } else {
                    last
                });
            }
        }
    }
    let conn = rusqlite::Connection::open(&path).unwrap();
    // v28 changes no table, so a new store without what v29 to v34 added is a v27 one.
    conn.execute_batch(
        "ALTER TABLE runs DROP COLUMN compact; ALTER TABLE threads DROP COLUMN fresh_starts;
         ALTER TABLE channels DROP COLUMN own_agents; DROP TABLE attachments; DROP TABLE packed_events;
         ALTER TABLE threads DROP COLUMN origin; ALTER TABLE runs DROP COLUMN wrote;
         DROP INDEX runs_by_ask;
         ALTER TABLE runs DROP COLUMN ask; ALTER TABLE threads DROP COLUMN ask;
         ALTER TABLE messages DROP COLUMN ask; DROP TABLE asks;",
    )
    .unwrap();
    conn.pragma_update(None, "user_version", 27).unwrap();
    drop(conn);
    for open in 1..=2 {
        let store = Store::open(&path).unwrap();
        let saved: Vec<Spend> = runs.iter().map(|r| store.run(*r).unwrap().spend).collect();
        assert_eq!(saved, expected, "open {open}");
    }

    // A session from before the migration goes on from its last reported total.
    let store = Store::open(&path).unwrap();
    let old = store.run(runs[0]).unwrap();
    let next = store.create_run(old.thread, old.agent).unwrap();
    store
        .start_run(next, &Runtime::ClaudeCode, &old.session_id)
        .unwrap();
    store.save_reported_spend(next, &total(12)).unwrap();
    assert_eq!(store.run(next).unwrap().spend, total(3));
}

#[test]
fn v28_database_migrates_to_v29() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V28).unwrap();
        conn.pragma_update(None, "user_version", 28).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn v26_database_migrates_to_v27() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V26).unwrap();
        conn.pragma_update(None, "user_version", 26).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn v25_database_migrates_to_v26() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V25).unwrap();
        conn.pragma_update(None, "user_version", 25).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

#[test]
fn v24_database_migrates_to_v25() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V24).unwrap();
        conn.pragma_update(None, "user_version", 24).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

fn library_item(slug: &str, hash: &str) -> LibraryItem {
    LibraryItem {
        slug: slug.into(),
        hash: hash.into(),
        text: format!("{slug} text"),
        added_at_ms: 1_000,
        dismissed_hash: None,
    }
}

#[test]
fn library_provenance_round_trips_and_upserts() {
    let store = Store::open_in_memory().unwrap();
    let forge = store.create_agent(&spec("Forge")).unwrap();
    assert_eq!(store.library_item(forge).unwrap(), None);
    store
        .library_item_set(forge, &library_item("forge", "h1"))
        .unwrap();
    assert_eq!(
        store.library_item(forge).unwrap(),
        Some(library_item("forge", "h1"))
    );
    store
        .library_item_set(forge, &library_item("forge", "h2"))
        .unwrap();
    assert_eq!(
        store.library_items().unwrap(),
        vec![(forge, library_item("forge", "h2"))]
    );
}

#[test]
fn library_deleting_an_agent_removes_its_provenance_and_channel_membership() {
    let store = Store::open_in_memory().unwrap();
    let project = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let channel = store.create_channel(project, "general").unwrap();
    let forge = store.create_agent(&spec("Forge")).unwrap();
    let scout = store.create_agent(&spec("Scout")).unwrap();
    store
        .library_item_set(forge, &library_item("forge", "h"))
        .unwrap();
    store
        .library_item_set(scout, &library_item("scout", "h"))
        .unwrap();
    store.set_channel_agents(channel, &[forge, scout]).unwrap();

    store.delete_agent(forge).unwrap();

    assert_eq!(store.library_item(forge).unwrap(), None);
    assert_eq!(
        store.library_items().unwrap(),
        vec![(scout, library_item("scout", "h"))]
    );
    assert_eq!(store.channel_agents(channel).unwrap(), vec![scout]);
}

#[test]
fn library_dismissing_keeps_the_hash_it_hid() {
    let store = Store::open_in_memory().unwrap();
    let forge = store.create_agent(&spec("Forge")).unwrap();
    store
        .library_item_set(forge, &library_item("forge", "h1"))
        .unwrap();
    store.library_dismiss(forge, "h2").unwrap();
    let item = store.library_item(forge).unwrap().unwrap();
    assert_eq!(item.dismissed_hash.as_deref(), Some("h2"));
    assert_eq!(item.hash, "h1");
}

#[test]
fn library_team_templates_round_trip_in_order() {
    let store = Store::open_in_memory().unwrap();
    let team = |slug: &str, agents: &[&str]| StoredTeam {
        slug: slug.into(),
        name: format!("{slug} name"),
        description: "one line".into(),
        agents: agents.iter().map(|a| a.to_string()).collect(),
    };
    store
        .team_template_put(&team("web-team", &["frontend-developer", "sentinel"]))
        .unwrap();
    store
        .team_template_put(&team("api-team", &["forge"]))
        .unwrap();
    store
        .team_template_put(&team("web-team", &["sentinel", "frontend-developer"]))
        .unwrap();
    assert_eq!(
        store.team_templates().unwrap(),
        vec![
            team("web-team", &["sentinel", "frontend-developer"]),
            team("api-team", &["forge"]),
        ]
    );
}

#[test]
fn library_channel_agents_keep_their_order_and_replace_on_set() {
    let store = Store::open_in_memory().unwrap();
    let project = store
        .create_project("demo", Path::new("/work/demo"), "main")
        .unwrap();
    let channel = store.create_channel(project, "general").unwrap();
    let a = store.create_agent(&spec("A")).unwrap();
    let b = store.create_agent(&spec("B")).unwrap();
    let c = store.create_agent(&spec("C")).unwrap();
    assert!(store.channel_agents(channel).unwrap().is_empty());
    store.set_channel_agents(channel, &[c, a]).unwrap();
    assert_eq!(store.channel_agents(channel).unwrap(), vec![c, a]);
    store.set_channel_agents(channel, &[b, c]).unwrap();
    assert_eq!(store.channel_agents(channel).unwrap(), vec![b, c]);
}

#[test]
fn library_a_failed_inner_transaction_undoes_only_its_own_writes() {
    let store = Store::open_in_memory().unwrap();
    store
        .in_transaction(|s| {
            s.create_agent(&spec("Outer"))?;
            let inner = s.in_transaction(|s| {
                s.create_agent(&spec("Inner"))?;
                Err::<(), _>(StoreError::Invalid("no".into()))
            });
            assert!(inner.is_err());
            s.create_agent(&spec("After"))?;
            Ok(())
        })
        .unwrap();
    let names: Vec<String> = store
        .agents()
        .unwrap()
        .into_iter()
        .map(|(_, s)| s.name)
        .collect();
    assert_eq!(names, ["Outer", "After"]);
}

#[test]
fn old_agent_loads_with_empty_tools() {
    let store = Store::open_in_memory().unwrap();
    let a = store.create_agent(&spec("old")).unwrap();
    assert_eq!(
        store.agent_tools(a).unwrap(),
        crew_core::agent::AgentTools::default()
    );
}

#[test]
fn tools_round_trip() {
    let store = Store::open_in_memory().unwrap();
    let a = store.create_agent(&spec("forge")).unwrap();
    let tools = crew_core::agent::AgentTools {
        mcp_servers: vec!["claude_ai_Linear".into()],
        user_plugins: false,
        migrated: true,
    };
    store.set_agent_tools(a, &tools).unwrap();
    assert_eq!(store.agent_tools(a).unwrap(), tools);
}

#[test]
fn grok_and_gemini_runtime_round_trip() {
    for (rt, key) in [(Runtime::Grok, "\"grok\""), (Runtime::Gemini, "\"gemini\"")] {
        assert_eq!(serde_json::to_string(&rt).unwrap(), key);
        assert_eq!(serde_json::from_str::<Runtime>(key).unwrap(), rt);
    }
}

#[test]
fn a_queued_run_has_its_agents_runtime() {
    let (store, _, c) = job_setup();
    let gemini = AgentSpec {
        runtime: Runtime::Gemini,
        ..spec("Nova")
    };
    let a = store.create_agent(&gemini).unwrap();
    let id = store.create_job(&new_job(a, c, "Nightly")).unwrap();
    let job = store.job(id).unwrap();
    let plain = store.create_run(job.thread, a).unwrap();
    let scheduled = store.create_job_run(job.thread, a, id, 0).unwrap();
    for run in [plain, scheduled] {
        assert_eq!(store.run(run).unwrap().runtime, Runtime::Gemini);
    }
}

fn session(store: &Store, run: RunId, id: &str, first: u64) {
    store.start_run(run, &Runtime::ClaudeCode, id).unwrap();
    for event in [
        Event::SessionStarted {
            session_id: id.into(),
            model: "m".into(),
            cwd: "/w".into(),
        },
        usage(first),
        usage(first + 1000),
    ] {
        store.append_event(run, &event).unwrap();
    }
}

fn usage(context_tokens: u64) -> Event {
    Event::Usage {
        context_tokens,
        context_window: None,
        cache_ttl: None,
        at: None,
    }
}

#[test]
fn a_fresh_start_hides_earlier_sessions_until_taken_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let mut store = Store::open(&path).unwrap();
    let (t, a) = setup_run(&store);
    let resumed = |store: &Store| {
        let run = store.resumable_run(t, a, &Runtime::ClaudeCode).unwrap();
        run.map(|r| r.id)
    };
    assert_eq!(resumed(&store), None);
    let first = store.create_run(t, a).unwrap();
    session(&store, first, "s1", 10);
    let compact = store.create_compact_run(t, a).unwrap();
    session(&store, compact, "s1", 10);
    // The session goes on from the run that read messages, not from a compact.
    assert_eq!(resumed(&store), Some(first));
    assert_eq!(store.resumable_run(t, a, &Runtime::Codex).unwrap(), None);

    let after = store.run(compact).unwrap().ord;
    store.set_fresh_start(t, a, Some(after)).unwrap();
    drop(store);
    store = Store::open(&path).unwrap();
    assert_eq!(resumed(&store), None);
    store.set_fresh_start(t, a, None).unwrap();
    assert_eq!(resumed(&store), Some(first));

    store.set_fresh_start(t, a, Some(after)).unwrap();
    let next = store.create_run(t, a).unwrap();
    session(&store, next, "s2", 10);
    assert_eq!(resumed(&store), Some(next));
}

#[test]
fn a_job_run_does_not_use_up_a_fresh_start() {
    let (store, a, c) = job_setup();
    let job = store.create_job(&new_job(a, c, "Nightly")).unwrap();
    let t = store.job(job).unwrap().thread;
    let resumed = || {
        let run = store.resumable_run(t, a, &Runtime::ClaudeCode).unwrap();
        run.map(|r| r.id)
    };
    let first = store.create_run(t, a).unwrap();
    session(&store, first, "s1", 10);
    let after = store.run(first).unwrap().ord;
    store.set_fresh_start(t, a, Some(after)).unwrap();
    let nightly = store.create_job_run(t, a, job, 0).unwrap();
    session(&store, nightly, "s2", 10);
    assert_eq!(resumed(), None);
    let next = store.create_run(t, a).unwrap();
    assert_eq!(resumed(), None, "it hasn't started");
    session(&store, next, "s3", 10);
    assert_eq!(resumed(), Some(next));
    let nightly = store.create_job_run(t, a, job, 0).unwrap();
    session(&store, nightly, "s4", 10);
    assert_eq!(resumed(), Some(nightly), "as without a fresh start");
}

#[test]
fn starting_contexts_are_the_last_new_session_of_three_days() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    let store = Store::open(&path).unwrap();
    let (t, a) = setup_run(&store);
    assert_eq!(store.starting_contexts(a).unwrap(), []);
    let day = 24 * 60 * 60 * 1000;
    let start = 1_800_000_000_000;
    let raw = rusqlite::Connection::open(&path).unwrap();
    for (at, id, first, compact) in [
        (start - 4 * day, "s0", 1_000, false),
        (start - 3 * day, "s1", 2_000, false),
        (start - day, "s2", 3_000, false),
        (start, "s3", 4_000, false),
        (start + 1000, "s4", 5_000, false),
        // The same session again isn't a new one.
        (start + 2000, "s4", 60_000, false),
        (start + 3000, "s5", 70_000, true),
    ] {
        let run = if compact {
            store.create_compact_run(t, a).unwrap()
        } else {
            store.create_run(t, a).unwrap()
        };
        session(&store, run, id, first);
        raw.execute(
            "UPDATE runs SET started_at = ?2 WHERE id = ?1",
            rusqlite::params![run.to_string(), at],
        )
        .unwrap();
    }
    let found: Vec<(i64, u64)> = store
        .starting_contexts(a)
        .unwrap()
        .into_iter()
        .map(|s| (s.started_at, s.tokens))
        .collect();
    assert_eq!(
        found,
        [
            (start + 1000, 5_000),
            (start - day, 3_000),
            (start - 3 * day, 2_000)
        ]
    );
}

const SCHEMA_V30: &str = include_str!("../src/store/schema_v30.sql");

#[test]
fn v30_database_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V30).unwrap();
        conn.pragma_update(None, "user_version", 30).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

fn attachment(name: &str, kind: AttachmentKind) -> Attachment {
    Attachment {
        id: AttachmentId::new(),
        name: name.into(),
        size: 7,
        kind,
        path: Path::new("/att").join(name),
    }
}

#[test]
fn attachments_stay_with_their_message_in_order() {
    let store = Store::open_in_memory().unwrap();
    let (t, _) = setup_run(&store);
    let first = store.add_message(t, Author::You, "look", None).unwrap();
    let plain = store.add_message(t, Author::You, "plain", None).unwrap();
    let second = store.add_message(t, Author::You, "", None).unwrap();
    let files = [
        attachment("z.png", AttachmentKind::Image),
        attachment("a.docx", AttachmentKind::Document),
    ];
    store.add_attachments(first, &files).unwrap();
    let more = [attachment("m.txt", AttachmentKind::Text)];
    store.add_attachments(second, &more).unwrap();

    let of = |id| {
        let all = store.messages(t).unwrap();
        all.into_iter().find(|m| m.id == id).unwrap().attachments
    };
    assert_eq!(of(first), files);
    assert_eq!(of(plain), []);
    assert_eq!(of(second), more);
    assert_eq!(store.message(first).unwrap().attachments, files);

    store.delete_message(first).unwrap();
    assert_eq!(of(second), more);
}

const SCHEMA_V31: &str = include_str!("../src/store/schema_v31.sql");

#[test]
fn v31_database_migrates_to_v32() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V31).unwrap();
        conn.pragma_update(None, "user_version", 31).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V32: &str = include_str!("../src/store/schema_v32.sql");

#[test]
fn v32_database_migrates_to_v33() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V32).unwrap();
        conn.pragma_update(None, "user_version", 32).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
}

const SCHEMA_V33: &str = include_str!("../src/store/schema_v33.sql");

#[test]
fn v33_database_migrates_to_v34() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crew.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V33).unwrap();
        conn.pragma_update(None, "user_version", 33).unwrap();
    }
    drop(Store::open(&path).unwrap());
    let migrated = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = migrated
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 34);
    let fresh_path = dir.path().join("fresh.db");
    drop(Store::open(&fresh_path).unwrap());
    let fresh = rusqlite::Connection::open(&fresh_path).unwrap();
    assert_eq!(index_names(&migrated), index_names(&fresh));
    assert_eq!(table_shapes(&migrated), table_shapes(&fresh));
    let plan: Vec<String> = migrated
        .prepare("EXPLAIN QUERY PLAN SELECT * FROM asks WHERE from_thread = 'x' OR to_thread = 'x'")
        .unwrap()
        .query_map([], |r| r.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!plan.iter().any(|p| p.starts_with("SCAN")), "{plan:?}");
    let plan: String = migrated
        .prepare("EXPLAIN QUERY PLAN SELECT SUM(r.cost_micros) FROM runs r WHERE r.ask = ?1")
        .unwrap()
        .query_row(["x"], |r| r.get(3))
        .unwrap();
    assert!(plan.contains("runs_by_ask"), "{plan}");
}

fn origin(store: &Store, reply: crew_core::ids::MessageId) -> ThreadOrigin {
    let m = store.message(reply).unwrap();
    let Author::Agent(agent) = m.author else {
        panic!("not a reply")
    };
    ThreadOrigin {
        message: reply,
        thread: m.thread,
        agent,
        at: m.created_at,
        files: OriginFiles::Then {
            changed: 2,
            gone: vec![],
        },
        pins: vec![],
    }
}

fn bodies(messages: &[StoredMessage]) -> Vec<&str> {
    messages.iter().map(|m| m.body.as_str()).collect()
}

#[test]
fn a_thread_started_from_a_reply_reads_what_came_before_all_the_way_back() {
    let store = Store::open_in_memory().unwrap();
    let (first, agent) = setup_run(&store);
    let run = store.create_run(first, agent).unwrap();
    let channel = store.thread(first).unwrap().channel;
    store.add_message(first, Author::You, "one", None).unwrap();
    let reply = store
        .add_message(first, Author::Agent(agent), "two", Some(run))
        .unwrap();
    store
        .add_message(first, Author::You, "after", None)
        .unwrap();
    assert_eq!(store.earlier_messages(first).unwrap(), []);

    let from = origin(&store, reply);
    let second = ThreadId::new();
    store
        .create_thread_from(second, channel, "Second", &from)
        .unwrap();
    assert_eq!(store.thread(second).unwrap().origin.as_deref(), Some(&from));
    assert_eq!(store.thread(first).unwrap().origin, None);
    store
        .add_message(second, Author::You, "three", None)
        .unwrap();
    let reply = store
        .add_message(second, Author::Agent(agent), "four", None)
        .unwrap();
    let third = ThreadId::new();
    store
        .create_thread_from(third, channel, "Third", &origin(&store, reply))
        .unwrap();

    let earlier = store.earlier_messages(second).unwrap();
    assert_eq!(bodies(&earlier), ["one", "two"]);
    let earlier = store.earlier_messages(third).unwrap();
    assert_eq!(bodies(&earlier), ["one", "two", "three", "four"]);
    assert_eq!(
        bodies(&store.messages_until(reply).unwrap()),
        ["one", "two", "three", "four"]
    );
}

#[test]
fn a_message_still_queued_at_the_reply_is_not_before_it() {
    let store = Store::open_in_memory().unwrap();
    let (t, agent) = setup_run(&store);
    let run = store.create_run(t, agent).unwrap();
    let asked = store.add_message(t, Author::You, "asked", None).unwrap();
    store.set_run_request(run, asked, None).unwrap();
    store.begin_run(run).unwrap();
    let queued = store.add_message(t, Author::You, "queued", None).unwrap();
    let next = store.create_run(t, agent).unwrap();
    store.set_run_request(next, queued, None).unwrap();
    let reply = store
        .add_message(t, Author::Agent(agent), "done", Some(run))
        .unwrap();
    assert_eq!(
        bodies(&store.messages_until(reply).unwrap()),
        ["asked", "done"]
    );

    // It runs later: what came before the reply stays the same.
    std::thread::sleep(std::time::Duration::from_millis(3));
    store.begin_run(next).unwrap();
    assert_eq!(
        bodies(&store.messages_until(reply).unwrap()),
        ["asked", "done"]
    );
}

#[test]
fn a_queued_message_whose_run_never_started_is_not_before_the_reply() {
    let pause = || std::thread::sleep(std::time::Duration::from_millis(3));
    let store = Store::open_in_memory().unwrap();
    let (t, agent) = setup_run(&store);
    let ask = |body: &str| {
        let message = store.add_message(t, Author::You, body, None).unwrap();
        let run = store.create_run(t, agent).unwrap();
        store.set_run_request(run, message, None).unwrap();
        run
    };
    let failed = ask("setup failed");
    store.begin_run(failed).unwrap();
    store.set_run_status(failed, RunStatus::Failed).unwrap();
    pause();
    let run = ask("asked");
    store.begin_run(run).unwrap();
    let stopped = ask("stopped later");
    ask("cut off later");
    pause();
    let reply = store
        .add_message(t, Author::Agent(agent), "done", Some(run))
        .unwrap();
    store.set_run_status(run, RunStatus::Done).unwrap();
    pause();
    store.set_run_status(stopped, RunStatus::Stopped).unwrap();
    store.mark_unfinished_runs_interrupted().unwrap();

    let before = store.messages_until(reply).unwrap();
    assert_eq!(bodies(&before), ["setup failed", "asked", "done"]);

    // One cut off before a later reply was there when that came.
    let next = ask("again");
    store.begin_run(next).unwrap();
    pause();
    let reply = store
        .add_message(t, Author::Agent(agent), "done again", Some(next))
        .unwrap();
    let before = store.messages_until(reply).unwrap();
    assert_eq!(bodies(&before).len(), 7);
}

#[test]
fn notes_stay_in_the_thread_a_reply_came_from() {
    let store = Store::open_in_memory().unwrap();
    let (t, agent) = setup_run(&store);
    store.add_message(t, Author::You, "one", None).unwrap();
    store
        .add_message(t, Author::System, "Forge stopped.", None)
        .unwrap();
    let reply = store
        .add_message(t, Author::Agent(agent), "two", None)
        .unwrap();
    assert_eq!(
        bodies(&store.messages_until(reply).unwrap()),
        ["one", "two"]
    );
}
