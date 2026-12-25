-- A bulk import is one operation: a group of ingested documents with a stored
-- result for each, so an interrupted import can continue where it stopped.
CREATE TABLE knowledge_operations (
    corpus text NOT NULL,
    id text NOT NULL,
    partition_label text NOT NULL,
    closed boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (corpus, id)
);
CREATE INDEX knowledge_operations_updated ON knowledge_operations (updated_at);

-- Holds no document text: `digest` tells a repeated document from a changed
-- one. `source_id` has no foreign key because a failed document has no source.
CREATE TABLE knowledge_operation_documents (
    id bigint GENERATED ALWAYS AS IDENTITY,
    corpus text NOT NULL,
    operation_id text NOT NULL,
    source_id text NOT NULL,
    digest text NOT NULL,
    state text NOT NULL CHECK (state IN ('stored', 'indexed', 'unchanged', 'failed')),
    error jsonb,
    PRIMARY KEY (corpus, operation_id, source_id),
    FOREIGN KEY (corpus, operation_id) REFERENCES knowledge_operations (corpus, id) ON DELETE CASCADE
);
CREATE INDEX knowledge_operation_documents_order
    ON knowledge_operation_documents (corpus, operation_id, id);
CREATE INDEX knowledge_operation_documents_source
    ON knowledge_operation_documents (corpus, source_id);
