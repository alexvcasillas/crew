-- v33 to v34: what agents ask other projects, and the threads, runs and lines that belong to an ask.
ALTER TABLE threads ADD COLUMN ask TEXT;
ALTER TABLE messages ADD COLUMN ask TEXT;
ALTER TABLE runs ADD COLUMN ask TEXT;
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
