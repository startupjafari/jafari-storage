-- Lifecycle transitions: storage classes whose data lives on an external
-- backend. A version written in (or transitioned to) such a class gets a
-- queued tier move in the same transaction; the tiering worker copies its
-- blobs to the backend, drops node copies nothing else needs, and removes
-- the row. One row per version (a later transition replaces it); rows go
-- with their version.

CREATE TABLE tier_moves (
    version_seq    INTEGER PRIMARY KEY REFERENCES object_versions (seq) ON DELETE CASCADE,
    storage_class  TEXT    NOT NULL,
    attempts       INTEGER NOT NULL DEFAULT 0,
    not_before     INTEGER NOT NULL,
    last_error     TEXT,
    created_at     INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_tier_moves_due ON tier_moves (not_before, version_seq);
