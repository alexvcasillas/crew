-- v16 to v17: how long the Mac was awake for each run.
ALTER TABLE runs ADD COLUMN awake_ms INTEGER;
