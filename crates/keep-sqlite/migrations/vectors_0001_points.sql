CREATE TABLE keep_vector_collections (
    name        TEXT PRIMARY KEY,
    dimensions  INTEGER NOT NULL
) STRICT;

CREATE TABLE keep_vector_spaces (
    id          INTEGER PRIMARY KEY,
    collection  TEXT NOT NULL REFERENCES keep_vector_collections (name),
    namespace   TEXT NOT NULL,
    UNIQUE (collection, namespace)
) STRICT;

CREATE TABLE keep_vector_points (
    rid         INTEGER PRIMARY KEY,
    space       INTEGER NOT NULL REFERENCES keep_vector_spaces (id) ON DELETE CASCADE,
    id          TEXT NOT NULL,
    vector      BLOB NOT NULL,
    UNIQUE (space, id)
) STRICT;
CREATE INDEX keep_vector_points_space ON keep_vector_points (space);

CREATE TABLE keep_vector_tags (
    tag         TEXT NOT NULL,
    rid         INTEGER NOT NULL REFERENCES keep_vector_points (rid) ON DELETE CASCADE,
    PRIMARY KEY (tag, rid)
) STRICT, WITHOUT ROWID;
CREATE INDEX keep_vector_tags_point ON keep_vector_tags (rid);
