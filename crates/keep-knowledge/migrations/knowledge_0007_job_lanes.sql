-- Bulk jobs wait for interactive ones. Existing jobs, and jobs written by an
-- older server that shares this database, are interactive.
ALTER TABLE knowledge_jobs ADD COLUMN lane text NOT NULL DEFAULT 'interactive'
    CHECK (lane IN ('interactive', 'bulk'));
-- Finding the next corpus with work and claiming its oldest jobs both walk
-- this index in order, so neither reads a large backlog. It replaces
-- `knowledge_jobs_open_due`, which made every claim sort the whole backlog.
CREATE INDEX knowledge_jobs_lane ON knowledge_jobs (lane, corpus, id) INCLUDE (next_attempt_at)
    WHERE state IN ('pending', 'retry_scheduled', 'running');
DROP INDEX IF EXISTS knowledge_jobs_open_due;
