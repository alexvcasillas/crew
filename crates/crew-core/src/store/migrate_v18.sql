-- v17 to v18: the pull request of each thread's branch.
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
    PRIMARY KEY (thread_id, repo)
);
