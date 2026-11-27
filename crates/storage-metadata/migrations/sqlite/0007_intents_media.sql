-- Jafari Intent: versioned policies, idempotent jobs, media facts and
-- variants (renditions) of object versions.

-- Policy versions per tenant and intent (1, 2, …). Built-in defaults are
-- compiled into the server as version 0 and are not stored.
CREATE TABLE intent_policies (
    tenant_id   TEXT    NOT NULL,
    intent      TEXT    NOT NULL,
    version     INTEGER NOT NULL CHECK (version > 0),
    document    TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    created_by  TEXT,
    PRIMARY KEY (tenant_id, intent, version)
) STRICT, WITHOUT ROWID;

-- Work derived from an object version by its intent policy. The unique key
-- makes scheduling idempotent (outbox delivery is at-least-once).
CREATE TABLE jobs (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id       TEXT    NOT NULL,
    bucket_id       TEXT    NOT NULL,
    object_key      TEXT    NOT NULL,
    version_id      TEXT    NOT NULL,
    version_seq     INTEGER NOT NULL,
    intent          TEXT    NOT NULL,
    policy_version  INTEGER NOT NULL,
    action          TEXT    NOT NULL,
    spec            TEXT    NOT NULL,
    state           TEXT    NOT NULL CHECK (state IN ('pending', 'running', 'done', 'failed', 'skipped')),
    attempts        INTEGER NOT NULL DEFAULT 0,
    not_before      INTEGER NOT NULL,
    lease_until     INTEGER,
    last_error      TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    UNIQUE (version_seq, action, policy_version)
) STRICT;
CREATE INDEX idx_jobs_due ON jobs (state, not_before);
CREATE INDEX idx_jobs_version ON jobs (version_seq);

-- What the media engine found out about a version.
CREATE TABLE object_media (
    version_seq  INTEGER PRIMARY KEY,
    kind         TEXT    NOT NULL CHECK (kind IN ('image', 'video', 'audio')),
    width        INTEGER,
    height       INTEGER,
    duration_ms  INTEGER,
    pages        INTEGER,
    format       TEXT,
    blurhash     TEXT,
    thumbhash    TEXT,
    probed_at    INTEGER NOT NULL
) STRICT;

-- Renditions of a version. Each holds a reference on its blob, released in
-- the transaction that removes the version.
CREATE TABLE object_variants (
    version_seq     INTEGER NOT NULL,
    name            TEXT    NOT NULL,
    blob_id         TEXT    NOT NULL REFERENCES blobs (id),
    content_type    TEXT    NOT NULL,
    format          TEXT    NOT NULL,
    width           INTEGER,
    height          INTEGER,
    size            INTEGER NOT NULL,
    etag            TEXT    NOT NULL,
    policy_version  INTEGER NOT NULL,
    created_at      INTEGER NOT NULL,
    PRIMARY KEY (version_seq, name)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_variants_blob ON object_variants (blob_id);
