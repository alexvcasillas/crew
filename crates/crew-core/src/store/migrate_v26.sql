-- v25 to v26: checks Crew ran for agents, and test runs agents did in their shell.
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
