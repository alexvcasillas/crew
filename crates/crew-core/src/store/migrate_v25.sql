-- v24 to v25: where library agents came from, team templates, channel agents.
CREATE TABLE library_items (
    agent_id TEXT PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    hash TEXT NOT NULL,
    text TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    dismissed_hash TEXT
);
CREATE TABLE team_templates (
    slug TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    agents TEXT NOT NULL
);
CREATE TABLE channel_agents (
    channel_id TEXT NOT NULL REFERENCES channels(id),
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (channel_id, agent_id)
);
