-- v31 to v32: threads started from an agent's reply.
ALTER TABLE threads ADD COLUMN origin TEXT;
-- Whether the run could write files. NULL for runs from before this: nobody knows.
ALTER TABLE runs ADD COLUMN wrote INTEGER;
