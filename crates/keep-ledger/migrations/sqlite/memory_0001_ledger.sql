CREATE TABLE memory_trees (
    tree_id     TEXT PRIMARY KEY,
    record      TEXT NOT NULL
) STRICT;

CREATE TABLE memory_files (
    memory_id   TEXT PRIMARY KEY,
    tree_id     TEXT NOT NULL REFERENCES memory_trees (tree_id),
    path        TEXT NOT NULL,
    deleted_at  INTEGER,
    record      TEXT NOT NULL
) STRICT;
CREATE INDEX memory_files_tree_path ON memory_files (tree_id, path, memory_id);

CREATE TABLE memory_revisions (
    revision_id TEXT PRIMARY KEY,
    memory_id   TEXT NOT NULL,
    tree_id     TEXT NOT NULL,
    seq         INTEGER NOT NULL,
    parents     TEXT NOT NULL,
    change      TEXT NOT NULL,
    actor       TEXT NOT NULL,
    harness     TEXT,
    created_at  INTEGER NOT NULL,
    version     TEXT NOT NULL,
    meta        TEXT NOT NULL,
    UNIQUE (memory_id, seq)
) STRICT;

CREATE TABLE memory_entries (
    revision_id TEXT NOT NULL REFERENCES memory_revisions (revision_id) ON DELETE CASCADE,
    ord         INTEGER NOT NULL,
    entry_id    TEXT NOT NULL,
    kind        TEXT NOT NULL,
    body        TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    lineage     TEXT NOT NULL,
    annotation  TEXT NOT NULL,
    PRIMARY KEY (revision_id, ord)
) STRICT;

CREATE TABLE memory_receipts (
    tree_id     TEXT NOT NULL,
    principal   TEXT NOT NULL,
    key         TEXT NOT NULL,
    memory_id   TEXT,
    record      TEXT NOT NULL,
    PRIMARY KEY (tree_id, principal, key)
) STRICT;
CREATE INDEX memory_receipts_memory ON memory_receipts (memory_id);

CREATE TABLE memory_erasure_journal (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    tree_id     TEXT NOT NULL,
    record      TEXT NOT NULL
) STRICT;
CREATE INDEX memory_erasure_journal_tree ON memory_erasure_journal (tree_id, seq);
