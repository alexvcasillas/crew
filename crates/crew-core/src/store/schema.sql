CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    root TEXT NOT NULL,
    main_branch TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    setup_command TEXT,
    copy_files TEXT NOT NULL DEFAULT '[]',
    removed_at INTEGER,
    kind TEXT NOT NULL DEFAULT '{"kind":"repo"}',
    work_mode TEXT NOT NULL DEFAULT 'own_copy',
    pinned_at INTEGER
);

CREATE TABLE channels (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    handoff_policy TEXT,
    handoff_budget INTEGER,
    description TEXT NOT NULL DEFAULT '',
    archived_at INTEGER,
    -- 1: channel_agents is the whole list, even empty. 0: an empty list means every agent.
    own_agents INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE agents (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL COLLATE NOCASE,
    spec TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    deleted_at INTEGER
);
CREATE UNIQUE INDEX agents_by_live_name ON agents(name) WHERE deleted_at IS NULL;

CREATE TABLE threads (
    id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES channels(id),
    title TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    worktree_path TEXT,
    worktree_branch TEXT,
    worktree_base TEXT,
    worktree_ready INTEGER NOT NULL DEFAULT 0,
    handoff_policy TEXT,
    handoff_budget INTEGER,
    handoffs_used INTEGER NOT NULL DEFAULT 0,
    archived_at INTEGER,
    worktree_repos TEXT NOT NULL DEFAULT '[]',
    title_source TEXT NOT NULL DEFAULT 'first_line',
    first_title TEXT,
    fresh_starts TEXT NOT NULL DEFAULT '[]',
    origin TEXT,
    ask TEXT
);

CREATE TABLE messages (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    author_kind TEXT NOT NULL,
    author_agent TEXT REFERENCES agents(id),
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    ord INTEGER NOT NULL,
    run_id TEXT REFERENCES runs(id),
    approval_id TEXT REFERENCES approvals(id),
    quiet INTEGER NOT NULL DEFAULT 0,
    job_message INTEGER NOT NULL DEFAULT 0,
    edited INTEGER NOT NULL DEFAULT 0,
    ask TEXT
);
CREATE INDEX messages_by_thread ON messages(thread_id, ord);

CREATE TABLE attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    kind TEXT NOT NULL,
    ord INTEGER NOT NULL
);
CREATE INDEX attachments_by_message ON attachments(message_id, ord);

CREATE TABLE jobs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    body TEXT NOT NULL,
    skill TEXT,
    model_override TEXT,
    agent_id TEXT NOT NULL REFERENCES agents(id),
    channel_id TEXT NOT NULL REFERENCES channels(id),
    thread_id TEXT NOT NULL REFERENCES threads(id),
    repeat_json TEXT NOT NULL,
    tell TEXT NOT NULL,
    on_ask TEXT NOT NULL,
    missed TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    paused_reason TEXT,
    paused_at INTEGER,
    next_due INTEGER,
    skipped INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX jobs_by_agent ON jobs(agent_id);
CREATE INDEX jobs_by_thread ON jobs(thread_id);

CREATE TABLE runs (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    agent_id TEXT NOT NULL REFERENCES agents(id),
    session_id TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    ord INTEGER NOT NULL,
    runtime TEXT NOT NULL DEFAULT 'claude_code',
    handed_from TEXT REFERENCES runs(id),
    waiting_for TEXT REFERENCES runs(id),
    skill TEXT,
    model_override TEXT,
    message_id TEXT,
    job_id TEXT REFERENCES jobs(id),
    found INTEGER,
    summary TEXT,
    missed INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    cost_micros INTEGER,
    awake_ms INTEGER,
    retry_of TEXT REFERENCES runs(id),
    compact INTEGER NOT NULL DEFAULT 0,
    wrote INTEGER,
    ask TEXT
);
CREATE INDEX runs_by_thread ON runs(thread_id);
CREATE INDEX runs_by_status ON runs(status);
CREATE INDEX runs_by_session ON runs(session_id);

CREATE TABLE events (
    run_id TEXT NOT NULL REFERENCES runs(id),
    seq INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY (run_id, seq)
);

CREATE TABLE approvals (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    run_id TEXT NOT NULL REFERENCES runs(id),
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    decided_at INTEGER
);
CREATE INDEX approvals_by_status ON approvals(status, thread_id);

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE INDEX runs_ended ON runs(ended_at);
CREATE INDEX runs_by_job ON runs(job_id);
CREATE TABLE thread_prs (
    thread_id TEXT NOT NULL REFERENCES threads(id),
    repo TEXT NOT NULL DEFAULT '',
    branch TEXT NOT NULL,
    number INTEGER NOT NULL,
    url TEXT NOT NULL,
    state TEXT NOT NULL,
    base TEXT NOT NULL,
    title TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    seen_open INTEGER NOT NULL DEFAULT 0,
    cleanup TEXT,
    checked_at INTEGER NOT NULL,
    watch TEXT,
    PRIMARY KEY (thread_id, repo)
);

CREATE TABLE thread_reviews (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id),
    repo TEXT NOT NULL DEFAULT '',
    number INTEGER NOT NULL,
    url TEXT NOT NULL,
    title TEXT NOT NULL,
    author TEXT NOT NULL,
    base TEXT NOT NULL,
    head_ref TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    latest_sha TEXT,
    new_commits INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    path TEXT NOT NULL,
    checked_out INTEGER NOT NULL DEFAULT 1,
    checked_at INTEGER NOT NULL
);

-- A review's drafts: comments and replies waiting to go to GitHub, and
-- the review's verdict and summary.
CREATE TABLE review_drafts (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    repo TEXT NOT NULL DEFAULT '',
    path TEXT NOT NULL,
    line INTEGER NOT NULL,
    side TEXT NOT NULL,
    reply_to TEXT,
    body TEXT NOT NULL,
    agent TEXT,
    approved INTEGER NOT NULL DEFAULT 0,
    changed_by_agent INTEGER NOT NULL DEFAULT 0,
    head_sha TEXT NOT NULL,
    outdated INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX review_drafts_thread ON review_drafts(thread_id);
CREATE TABLE review_verdicts (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id),
    verdict TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    approved INTEGER NOT NULL DEFAULT 0,
    auto_send INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE usage_files (
    id INTEGER PRIMARY KEY,
    tool TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    inode INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_ms INTEGER NOT NULL DEFAULT 0,
    read_offset INTEGER NOT NULL DEFAULT 0,
    context TEXT NOT NULL DEFAULT '',
    partial_size INTEGER NOT NULL DEFAULT -1
);
CREATE TABLE usage_buckets (
    file_id INTEGER NOT NULL REFERENCES usage_files(id) ON DELETE CASCADE,
    session TEXT NOT NULL,
    model TEXT NOT NULL,
    slot INTEGER NOT NULL,
    input INTEGER NOT NULL, cache_read INTEGER NOT NULL, cache_write_5m INTEGER NOT NULL,
    cache_write_1h INTEGER NOT NULL, output INTEGER NOT NULL, reasoning INTEGER NOT NULL,
    PRIMARY KEY (file_id, session, model, slot)
) WITHOUT ROWID;
CREATE INDEX usage_buckets_by_slot ON usage_buckets(slot);
CREATE TABLE usage_seen (
    hash INTEGER PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES usage_files(id) ON DELETE CASCADE
);
CREATE INDEX usage_seen_by_file ON usage_seen(file_id);

CREATE TABLE library_items (
    agent_id TEXT PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    hash TEXT NOT NULL,
    text TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    dismissed_hash TEXT
);
CREATE TABLE team_templates (
    slug TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    agents TEXT NOT NULL
);
CREATE TABLE channel_agents (
    channel_id TEXT NOT NULL REFERENCES channels(id),
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (channel_id, agent_id)
);

CREATE TABLE check_runs (
    id INTEGER PRIMARY KEY,
    run TEXT NOT NULL,
    thread TEXT NOT NULL,
    project TEXT NOT NULL,
    check_id TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'check',
    started_at INTEGER NOT NULL,
    secs INTEGER NOT NULL,
    passed INTEGER NOT NULL,
    cached INTEGER NOT NULL,
    timed_out INTEGER NOT NULL,
    reading TEXT NOT NULL,
    tokens_full INTEGER NOT NULL,
    tokens_summary INTEGER NOT NULL,
    log TEXT,
    failures INTEGER NOT NULL DEFAULT 0,
    total INTEGER NOT NULL DEFAULT 0,
    cant_start TEXT
);
CREATE INDEX check_runs_by_project ON check_runs(project, started_at);
CREATE INDEX check_runs_by_thread ON check_runs(thread);
CREATE TABLE packed_events (
    run_id TEXT PRIMARY KEY REFERENCES runs(id),
    last_seq INTEGER NOT NULL,
    events BLOB NOT NULL
);
CREATE TABLE asks (
    id TEXT PRIMARY KEY,
    from_thread TEXT NOT NULL REFERENCES threads(id),
    from_run TEXT NOT NULL REFERENCES runs(id),
    from_agent TEXT NOT NULL REFERENCES agents(id),
    to_project TEXT NOT NULL REFERENCES projects(id),
    to_agent TEXT NOT NULL REFERENCES agents(id),
    work INTEGER NOT NULL,
    body TEXT NOT NULL,
    state TEXT NOT NULL,
    approval_id TEXT REFERENCES approvals(id),
    to_thread TEXT REFERENCES threads(id),
    to_run TEXT,
    reason TEXT,
    reply_run TEXT,
    outcome TEXT,
    retry_of TEXT REFERENCES asks(id),
    created_at INTEGER NOT NULL,
    sent_at INTEGER,
    ended_at INTEGER
);
CREATE INDEX asks_by_thread ON asks(from_thread, created_at);
CREATE INDEX asks_by_answering_thread ON asks(to_thread);
CREATE INDEX runs_by_ask ON runs(ask) WHERE ask IS NOT NULL;
