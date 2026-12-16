-- v22 to v23: a message edited while its run was queued.
ALTER TABLE messages ADD COLUMN edited INTEGER NOT NULL DEFAULT 0;
