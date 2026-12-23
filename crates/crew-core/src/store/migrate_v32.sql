-- v31 to v32: threads started from an agent's reply.
ALTER TABLE threads ADD COLUMN origin TEXT;
