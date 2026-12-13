-- v20 to v21: the run a retry retries.
ALTER TABLE runs ADD COLUMN retry_of TEXT REFERENCES runs(id);
