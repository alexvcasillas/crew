-- v23 to v24: the usage index.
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
