-- v32 to v33: events of ended runs, one compressed value per run.
CREATE TABLE packed_events (
    run_id TEXT PRIMARY KEY REFERENCES runs(id),
    last_seq INTEGER NOT NULL,
    events BLOB NOT NULL
);
