-- v27 to v28: an empty agent list meant every agent. Channels given a list keep it as their own.
ALTER TABLE channels ADD COLUMN own_agents INTEGER NOT NULL DEFAULT 0;
UPDATE channels SET own_agents = 1 WHERE id IN (SELECT channel_id FROM channel_agents);
