-- v30 to v31: files sent with a message.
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
