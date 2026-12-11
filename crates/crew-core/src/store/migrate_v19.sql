-- v18 to v19: the pull request a review thread reviews, and its checkout.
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
