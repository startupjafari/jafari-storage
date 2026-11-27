-- Stage 5: placement registry — cluster nodes, the copies of every blob
-- (on nodes and external backends), external backends, migrations between
-- them, and leases for work only one node may do at a time.

CREATE TABLE nodes (
    id                  TEXT    PRIMARY KEY,
    url                 TEXT    NOT NULL,
    zone                TEXT    NOT NULL,
    jurisdiction        TEXT    NOT NULL,
    weight              INTEGER NOT NULL CHECK (weight > 0),
    state               TEXT    NOT NULL CHECK (state IN ('active', 'draining', 'removed')),
    capacity_total      INTEGER,
    capacity_available  INTEGER,
    version             TEXT    NOT NULL,
    started_at          INTEGER NOT NULL,
    heartbeat_at        INTEGER NOT NULL
) STRICT;

-- One row per copy: location is `node:<id>` or `backend:<id>`. Rows go
-- with their blob.
CREATE TABLE blob_locations (
    blob_id      TEXT    NOT NULL REFERENCES blobs (id) ON DELETE CASCADE,
    location     TEXT    NOT NULL,
    state        TEXT    NOT NULL CHECK (state IN ('ok', 'damaged')),
    verified_at  INTEGER,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (blob_id, location)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_locations_verify ON blob_locations (location, verified_at);

CREATE TABLE leases (
    name        TEXT    PRIMARY KEY,
    holder      TEXT    NOT NULL,
    expires_at  INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE backends (
    id             TEXT    PRIMARY KEY,
    name           TEXT    NOT NULL UNIQUE,
    kind           TEXT    NOT NULL,
    endpoint       TEXT    NOT NULL,
    region         TEXT    NOT NULL,
    bucket         TEXT    NOT NULL,
    prefix         TEXT    NOT NULL,
    path_style     INTEGER NOT NULL CHECK (path_style IN (0, 1)),
    access_key     TEXT    NOT NULL,
    sealed_secret  BLOB    NOT NULL,
    jurisdiction   TEXT    NOT NULL,
    enabled        INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    created_at     INTEGER NOT NULL
) STRICT;

CREATE TABLE migrations (
    id          TEXT    PRIMARY KEY,
    tenant_id   TEXT    NOT NULL,
    bucket_id   TEXT    NOT NULL,
    bucket      TEXT    NOT NULL,
    prefix      TEXT    NOT NULL,
    backend_id  TEXT    NOT NULL REFERENCES backends (id),
    mode        TEXT    NOT NULL CHECK (mode IN ('copy', 'move', 'recall')),
    state       TEXT    NOT NULL CHECK (state IN ('running', 'paused', 'completed', 'failed',
                                                  'rolling-back', 'rolled-back', 'cancelled')),
    cursor      INTEGER NOT NULL DEFAULT 0,
    objects     INTEGER NOT NULL DEFAULT 0,
    blobs       INTEGER NOT NULL DEFAULT 0,
    bytes       INTEGER NOT NULL DEFAULT 0,
    skipped     INTEGER NOT NULL DEFAULT 0,
    error       TEXT,
    created_by  TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_migrations_state ON migrations (state, updated_at);
