-- v28 to v29: runs that only compact, and agents told to start fresh in a thread.
ALTER TABLE runs ADD COLUMN compact INTEGER NOT NULL DEFAULT 0;
ALTER TABLE threads ADD COLUMN fresh_starts TEXT NOT NULL DEFAULT '[]';
