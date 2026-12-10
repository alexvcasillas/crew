-- v19 to v20: review drafts, and the verdict and summary of a review.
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
