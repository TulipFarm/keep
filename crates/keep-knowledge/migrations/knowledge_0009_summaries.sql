-- The latest model-written summary of a source. `content_digest` names the
-- turns it was written from, so a summary of older content is never reused.
CREATE TABLE knowledge_summaries (
    corpus text NOT NULL,
    source_id text NOT NULL,
    body text NOT NULL,
    model text NOT NULL,
    prompt_version text NOT NULL,
    content_digest text NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (corpus, source_id),
    FOREIGN KEY (corpus, source_id) REFERENCES knowledge_sources (corpus, id) ON DELETE CASCADE
);

-- Conversations waiting for an automatic summary. A server claims a row by
-- moving `due_at` past the time its model call can take.
CREATE TABLE knowledge_summary_queue (
    corpus text NOT NULL,
    source_id text NOT NULL,
    due_at timestamptz NOT NULL,
    attempts integer NOT NULL DEFAULT 0,
    PRIMARY KEY (corpus, source_id),
    FOREIGN KEY (corpus, source_id) REFERENCES knowledge_sources (corpus, id) ON DELETE CASCADE
);
CREATE INDEX knowledge_summary_queue_due ON knowledge_summary_queue (due_at);
