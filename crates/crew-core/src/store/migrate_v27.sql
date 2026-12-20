-- v26 to v27: channels can be archived.
ALTER TABLE channels ADD COLUMN archived_at INTEGER;
