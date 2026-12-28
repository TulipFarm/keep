CREATE TABLE knowledge_sources (
    corpus          TEXT NOT NULL,
    id              TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    collection      TEXT NOT NULL,
    title           TEXT NOT NULL,
    kind            TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    metadata        TEXT NOT NULL,
    PRIMARY KEY (corpus, id)
) STRICT;

CREATE TABLE knowledge_episodes (
    corpus          TEXT NOT NULL,
    id              TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    ordinal         INTEGER NOT NULL,
    speaker         TEXT NOT NULL,
    occurred_at     INTEGER,
    recorded_at     INTEGER NOT NULL,
    text            TEXT NOT NULL,
    content_hash    TEXT NOT NULL,
    PRIMARY KEY (corpus, id),
    FOREIGN KEY (corpus, source_id) REFERENCES knowledge_sources (corpus, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX knowledge_episodes_source ON knowledge_episodes (corpus, source_id);

CREATE TABLE knowledge_chunks (
    rid             INTEGER PRIMARY KEY,
    corpus          TEXT NOT NULL,
    id              TEXT NOT NULL,
    episode_id      TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    ordinal         INTEGER NOT NULL,
    char_start      INTEGER NOT NULL,
    char_end        INTEGER NOT NULL,
    speaker         TEXT NOT NULL,
    text            TEXT NOT NULL,
    occurred_at     INTEGER,
    recorded_at     INTEGER NOT NULL,
    UNIQUE (corpus, id),
    FOREIGN KEY (corpus, episode_id) REFERENCES knowledge_episodes (corpus, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX knowledge_chunks_episode ON knowledge_chunks (corpus, episode_id);
CREATE INDEX knowledge_chunks_source ON knowledge_chunks (corpus, source_id);

CREATE TABLE knowledge_entities (
    corpus          TEXT NOT NULL,
    id              TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    name            TEXT NOT NULL,
    norm_name       TEXT NOT NULL,
    kind            TEXT NOT NULL,
    PRIMARY KEY (corpus, id)
) STRICT;
CREATE INDEX knowledge_entities_name ON knowledge_entities (corpus, partition_label, norm_name);

CREATE TABLE knowledge_entity_aliases (
    corpus          TEXT NOT NULL,
    entity_id       TEXT NOT NULL,
    alias           TEXT NOT NULL,
    norm_alias      TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    PRIMARY KEY (corpus, entity_id, alias, source_id),
    FOREIGN KEY (corpus, entity_id) REFERENCES knowledge_entities (corpus, id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE INDEX knowledge_aliases_norm ON knowledge_entity_aliases (corpus, norm_alias);
CREATE INDEX knowledge_aliases_source ON knowledge_entity_aliases (corpus, source_id);

CREATE TABLE knowledge_facts (
    rid             INTEGER PRIMARY KEY,
    corpus          TEXT NOT NULL,
    id              TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    subject         TEXT NOT NULL,
    predicate       TEXT NOT NULL,
    object          TEXT NOT NULL,
    object_entity   TEXT,
    text            TEXT NOT NULL,
    UNIQUE (corpus, id)
) STRICT;
CREATE INDEX knowledge_facts_subject
    ON knowledge_facts (corpus, subject, predicate, partition_label);
CREATE INDEX knowledge_facts_object ON knowledge_facts (corpus, object_entity);

CREATE TABLE knowledge_fact_versions (
    corpus           TEXT NOT NULL,
    fact_id          TEXT NOT NULL,
    version          INTEGER NOT NULL,
    valid_from       INTEGER,
    valid_to         INTEGER,
    valid_from_basis TEXT NOT NULL,
    status           TEXT NOT NULL,
    recorded_at      INTEGER NOT NULL,
    invalidated_at   INTEGER,
    cause            TEXT,
    PRIMARY KEY (corpus, fact_id, version),
    FOREIGN KEY (corpus, fact_id) REFERENCES knowledge_facts (corpus, id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX knowledge_fact_versions_current
    ON knowledge_fact_versions (corpus, fact_id) WHERE invalidated_at IS NULL;
CREATE INDEX knowledge_fact_versions_cause ON knowledge_fact_versions (corpus, cause)
    WHERE cause IS NOT NULL;

CREATE TABLE knowledge_evidence (
    corpus          TEXT NOT NULL,
    id              TEXT NOT NULL,
    fact_id         TEXT NOT NULL,
    episode_id      TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    char_start      INTEGER NOT NULL,
    char_end        INTEGER NOT NULL,
    quote           TEXT NOT NULL,
    extractor       TEXT NOT NULL,
    recorded_at     INTEGER NOT NULL,
    PRIMARY KEY (corpus, id),
    FOREIGN KEY (corpus, fact_id) REFERENCES knowledge_facts (corpus, id) ON DELETE CASCADE,
    FOREIGN KEY (corpus, episode_id) REFERENCES knowledge_episodes (corpus, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX knowledge_evidence_fact ON knowledge_evidence (corpus, fact_id, source_id);
CREATE INDEX knowledge_evidence_source ON knowledge_evidence (corpus, source_id, fact_id);
CREATE INDEX knowledge_evidence_episode ON knowledge_evidence (corpus, episode_id);

CREATE VIRTUAL TABLE knowledge_words USING fts5 (
    text, content = '', tokenize = 'porter unicode61'
);
INSERT INTO knowledge_words (knowledge_words, rank) VALUES ('secure-delete', 1);

CREATE TRIGGER knowledge_chunks_words_add AFTER INSERT ON knowledge_chunks BEGIN
    INSERT INTO knowledge_words (rowid, text) VALUES (new.rid * 2, new.text);
END;
CREATE TRIGGER knowledge_chunks_words_remove AFTER DELETE ON knowledge_chunks BEGIN
    INSERT INTO knowledge_words (knowledge_words, rowid, text)
    VALUES ('delete', old.rid * 2, old.text);
END;
CREATE TRIGGER knowledge_facts_words_add AFTER INSERT ON knowledge_facts BEGIN
    INSERT INTO knowledge_words (rowid, text) VALUES (new.rid * 2 + 1, new.text);
END;
CREATE TRIGGER knowledge_facts_words_remove AFTER DELETE ON knowledge_facts BEGIN
    INSERT INTO knowledge_words (knowledge_words, rowid, text)
    VALUES ('delete', old.rid * 2 + 1, old.text);
END;

CREATE TABLE knowledge_jobs (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    corpus          TEXT NOT NULL,
    kind            TEXT NOT NULL,
    target          TEXT NOT NULL,
    state           TEXT NOT NULL,
    attempts        INTEGER NOT NULL,
    max_attempts    INTEGER NOT NULL,
    next_attempt_at INTEGER NOT NULL,
    lease           INTEGER,
    last_error      TEXT,
    lane            TEXT NOT NULL CHECK (lane IN ('interactive', 'bulk'))
) STRICT;
CREATE INDEX knowledge_jobs_lane ON knowledge_jobs (lane, corpus, id, next_attempt_at, state)
    WHERE state IN ('pending', 'retry_scheduled', 'running');
CREATE INDEX knowledge_jobs_open_target ON knowledge_jobs (corpus, target)
    WHERE state IN ('pending', 'retry_scheduled', 'running');
CREATE INDEX knowledge_jobs_succeeded ON knowledge_jobs (next_attempt_at)
    WHERE state = 'succeeded';
CREATE INDEX knowledge_jobs_failed ON knowledge_jobs (next_attempt_at, lane)
    WHERE state = 'failed';
CREATE INDEX knowledge_jobs_corpus ON knowledge_jobs (corpus, state);

CREATE TABLE knowledge_job_lease (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    last            INTEGER NOT NULL
) STRICT;
INSERT INTO knowledge_job_lease (id, last) VALUES (1, 0);

CREATE TABLE knowledge_partitions (
    corpus          TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    generation      INTEGER NOT NULL,
    PRIMARY KEY (corpus, partition_label)
) STRICT, WITHOUT ROWID;

CREATE TABLE knowledge_index_cache (
    corpus          TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    generation      INTEGER NOT NULL,
    body            TEXT NOT NULL,
    PRIMARY KEY (corpus, partition_label)
) STRICT;

CREATE TABLE knowledge_erasure_journal (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    corpus_digest   TEXT NOT NULL,
    target_kind     TEXT NOT NULL,
    target_digest   TEXT NOT NULL,
    erased_at       INTEGER NOT NULL,
    episodes        INTEGER NOT NULL,
    chunks          INTEGER NOT NULL,
    facts           INTEGER NOT NULL
) STRICT;

CREATE TABLE knowledge_vectors (
    corpus          TEXT NOT NULL,
    point_id        TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    digest          TEXT NOT NULL,
    stored_at       INTEGER NOT NULL,
    removed_at      INTEGER,
    vector          BLOB NOT NULL,
    PRIMARY KEY (corpus, point_id)
) STRICT;
CREATE INDEX knowledge_vectors_source ON knowledge_vectors (corpus, source_id);
CREATE INDEX knowledge_vectors_removed ON knowledge_vectors (removed_at)
    WHERE removed_at IS NOT NULL;

CREATE TABLE knowledge_operations (
    corpus          TEXT NOT NULL,
    id              TEXT NOT NULL,
    partition_label TEXT NOT NULL,
    closed          INTEGER NOT NULL DEFAULT 0,
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (corpus, id)
) STRICT;
CREATE INDEX knowledge_operations_updated ON knowledge_operations (updated_at);

CREATE TABLE knowledge_operation_documents (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    corpus          TEXT NOT NULL,
    operation_id    TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    digest          TEXT NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('stored', 'indexed', 'unchanged', 'failed')),
    error           TEXT,
    UNIQUE (corpus, operation_id, source_id),
    FOREIGN KEY (corpus, operation_id) REFERENCES knowledge_operations (corpus, id)
        ON DELETE CASCADE
) STRICT;
CREATE INDEX knowledge_operation_documents_order
    ON knowledge_operation_documents (corpus, operation_id, id);
CREATE INDEX knowledge_operation_documents_source
    ON knowledge_operation_documents (corpus, source_id);

CREATE TABLE knowledge_summaries (
    corpus          TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    body            TEXT NOT NULL,
    model           TEXT NOT NULL,
    prompt_version  TEXT NOT NULL,
    content_digest  TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    PRIMARY KEY (corpus, source_id),
    FOREIGN KEY (corpus, source_id) REFERENCES knowledge_sources (corpus, id) ON DELETE CASCADE
) STRICT;

CREATE TABLE knowledge_summary_queue (
    corpus          TEXT NOT NULL,
    source_id       TEXT NOT NULL,
    due_at          INTEGER NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (corpus, source_id),
    FOREIGN KEY (corpus, source_id) REFERENCES knowledge_sources (corpus, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX knowledge_summary_queue_due ON knowledge_summary_queue (due_at);
