-- Lifecycle transitions: storage classes whose data lives on an external
-- backend. A version written in (or transitioned to) such a class gets a
-- queued tier move in the same transaction; the tiering worker copies its
-- blobs to the backend, drops node copies nothing else needs, and removes
-- the row. One row per version (a later transition replaces it); rows go
-- with their version.

CREATE TABLE tier_moves (
    version_seq    BIGINT  PRIMARY KEY REFERENCES object_versions (seq) ON DELETE CASCADE,
    storage_class  TEXT COLLATE "C" NOT NULL,
    attempts       BIGINT  NOT NULL DEFAULT 0,
    not_before     BIGINT  NOT NULL,
    last_error     TEXT,
    created_at     BIGINT  NOT NULL
);
CREATE INDEX idx_tier_moves_due ON tier_moves (not_before, version_seq);
