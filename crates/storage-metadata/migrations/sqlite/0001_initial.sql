-- Jafari Storage — initial metadata schema (SQLite, standalone mode).
--
-- Conventions
--   * timestamps are INTEGER milliseconds since the Unix epoch (UTC)
--   * identifiers are TEXT (prefixed, time-ordered ids; blob ids are random hex)
--   * every table is STRICT so type errors fail loudly
--   * physical bytes never live here — only references to blobs

CREATE TABLE tenants (
    id          TEXT    PRIMARY KEY,
    name        TEXT    NOT NULL UNIQUE,
    created_at  INTEGER NOT NULL
) STRICT;

CREATE TABLE users (
    id          TEXT    PRIMARY KEY,
    tenant_id   TEXT    NOT NULL REFERENCES tenants (id),
    name        TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    UNIQUE (tenant_id, name)
) STRICT;

CREATE TABLE access_keys (
    access_key_id  TEXT    PRIMARY KEY,
    tenant_id      TEXT    NOT NULL REFERENCES tenants (id),
    user_id        TEXT    NOT NULL REFERENCES users (id),
    sealed_secret  BLOB    NOT NULL,
    role           TEXT    NOT NULL CHECK (role IN ('owner', 'read-write', 'read-only')),
    status         TEXT    NOT NULL CHECK (status IN ('active', 'disabled')),
    bucket_scope   TEXT,
    description    TEXT,
    created_at     INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_access_keys_tenant ON access_keys (tenant_id);

CREATE TABLE buckets (
    id          TEXT    PRIMARY KEY,
    tenant_id   TEXT    NOT NULL REFERENCES tenants (id),
    owner_id    TEXT    NOT NULL,
    name        TEXT    NOT NULL UNIQUE,
    region      TEXT    NOT NULL,
    versioning  TEXT    NOT NULL DEFAULT 'unversioned'
                        CHECK (versioning IN ('unversioned', 'enabled', 'suspended')),
    created_at  INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_buckets_tenant ON buckets (tenant_id, name);

-- Stable logical identity of a key inside a bucket.
CREATE TABLE objects (
    id          TEXT    PRIMARY KEY,
    tenant_id   TEXT    NOT NULL,
    bucket_id   TEXT    NOT NULL REFERENCES buckets (id),
    object_key  TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    UNIQUE (bucket_id, object_key)
) STRICT;

-- Immutable physical blobs and their reference counts.
CREATE TABLE blobs (
    id          TEXT    PRIMARY KEY,
    tenant_id   TEXT    NOT NULL,
    size        INTEGER NOT NULL CHECK (size >= 0),
    blake3      TEXT    NOT NULL,
    state       TEXT    NOT NULL CHECK (state IN ('pending', 'active', 'deleting')),
    ref_count   INTEGER NOT NULL DEFAULT 0 CHECK (ref_count >= 0),
    backend     TEXT    NOT NULL DEFAULT 'local-fs',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_blobs_gc ON blobs (state, ref_count, updated_at);

-- Every version (including delete markers). `seq` orders versions globally.
CREATE TABLE object_versions (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT,
    object_id           TEXT    NOT NULL REFERENCES objects (id),
    tenant_id           TEXT    NOT NULL,
    bucket_id           TEXT    NOT NULL,
    object_key          TEXT    NOT NULL,
    version_id          TEXT    NOT NULL,
    is_latest           INTEGER NOT NULL CHECK (is_latest IN (0, 1)),
    is_delete_marker    INTEGER NOT NULL CHECK (is_delete_marker IN (0, 1)),
    size                INTEGER NOT NULL,
    etag                TEXT    NOT NULL,
    content_hash        TEXT,
    checksum_algorithm  TEXT,
    checksum_value      TEXT,
    attributes          TEXT    NOT NULL,
    tags                TEXT,
    parts_count         INTEGER,
    storage_class       TEXT    NOT NULL,
    intent              TEXT,
    policy_version      INTEGER,
    last_modified       INTEGER NOT NULL,
    UNIQUE (bucket_id, object_key, version_id)
) STRICT;
CREATE INDEX idx_versions_by_key ON object_versions (bucket_id, object_key, seq DESC);
CREATE INDEX idx_versions_latest ON object_versions (bucket_id, object_key)
    WHERE is_latest = 1 AND is_delete_marker = 0;
CREATE UNIQUE INDEX idx_versions_one_latest ON object_versions (bucket_id, object_key)
    WHERE is_latest = 1;
CREATE INDEX idx_versions_object ON object_versions (object_id);

-- Ordered physical segments of a version. The foreign key to `blobs` is a
-- safety net: a referenced blob row can never be purged.
CREATE TABLE version_segments (
    version_seq INTEGER NOT NULL REFERENCES object_versions (seq),
    ordinal     INTEGER NOT NULL,
    blob_id     TEXT    NOT NULL REFERENCES blobs (id),
    PRIMARY KEY (version_seq, ordinal)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_segments_blob ON version_segments (blob_id);

CREATE TABLE multipart_uploads (
    upload_id           TEXT    PRIMARY KEY,
    tenant_id           TEXT    NOT NULL,
    bucket_id           TEXT    NOT NULL REFERENCES buckets (id),
    owner_id            TEXT    NOT NULL,
    object_key          TEXT    NOT NULL,
    attributes          TEXT    NOT NULL,
    tags                TEXT,
    checksum_algorithm  TEXT,
    initiated           INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_uploads_by_key ON multipart_uploads (bucket_id, object_key, upload_id);
CREATE INDEX idx_uploads_initiated ON multipart_uploads (initiated);

CREATE TABLE multipart_parts (
    upload_id           TEXT    NOT NULL REFERENCES multipart_uploads (upload_id),
    part_number         INTEGER NOT NULL,
    blob_id             TEXT    REFERENCES blobs (id),
    size                INTEGER NOT NULL,
    etag                TEXT    NOT NULL,
    blake3              TEXT    NOT NULL,
    checksum_algorithm  TEXT,
    checksum_value      TEXT,
    last_modified       INTEGER NOT NULL,
    PRIMARY KEY (upload_id, part_number)
) STRICT, WITHOUT ROWID;

-- Transactional outbox: events are written in the same transaction as the
-- change that caused them and delivered asynchronously (at-least-once).
CREATE TABLE outbox_events (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type    TEXT    NOT NULL,
    payload       TEXT    NOT NULL,
    created_at    INTEGER NOT NULL,
    processed_at  INTEGER,
    attempts      INTEGER NOT NULL DEFAULT 0,
    last_error    TEXT
) STRICT;
CREATE INDEX idx_outbox_pending ON outbox_events (id) WHERE processed_at IS NULL;
CREATE INDEX idx_outbox_processed ON outbox_events (processed_at) WHERE processed_at IS NOT NULL;
