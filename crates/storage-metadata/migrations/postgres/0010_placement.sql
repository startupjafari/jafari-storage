-- Stage 5: placement registry — cluster nodes, the copies of every blob
-- (on nodes and external backends), external backends, migrations between
-- them, and leases for work only one node may do at a time.

CREATE TABLE nodes (
    id                  TEXT COLLATE "C" PRIMARY KEY,
    url                 TEXT    NOT NULL,
    zone                TEXT COLLATE "C" NOT NULL,
    jurisdiction        TEXT COLLATE "C" NOT NULL,
    weight              BIGINT  NOT NULL CHECK (weight > 0),
    state               TEXT    NOT NULL CHECK (state IN ('active', 'draining', 'removed')),
    capacity_total      BIGINT,
    capacity_available  BIGINT,
    version             TEXT    NOT NULL,
    started_at          BIGINT  NOT NULL,
    heartbeat_at        BIGINT  NOT NULL
);

-- One row per copy: location is `node:<id>` or `backend:<id>`. Rows go
-- with their blob.
CREATE TABLE blob_locations (
    blob_id      TEXT COLLATE "C" NOT NULL REFERENCES blobs (id) ON DELETE CASCADE,
    location     TEXT COLLATE "C" NOT NULL,
    state        TEXT    NOT NULL CHECK (state IN ('ok', 'damaged')),
    verified_at  BIGINT,
    created_at   BIGINT  NOT NULL,
    PRIMARY KEY (blob_id, location)
);
-- Verification order: never verified first (NULLS FIRST, as SQLite sorts
-- NULL), then oldest.
CREATE INDEX idx_locations_verify ON blob_locations (location, verified_at NULLS FIRST);

CREATE TABLE leases (
    name        TEXT COLLATE "C" PRIMARY KEY,
    holder      TEXT COLLATE "C" NOT NULL,
    expires_at  BIGINT  NOT NULL
);

CREATE TABLE backends (
    id             TEXT COLLATE "C" PRIMARY KEY,
    name           TEXT COLLATE "C" NOT NULL UNIQUE,
    kind           TEXT    NOT NULL,
    endpoint       TEXT    NOT NULL,
    region         TEXT    NOT NULL,
    bucket         TEXT    NOT NULL,
    prefix         TEXT    NOT NULL,
    path_style     BIGINT  NOT NULL CHECK (path_style IN (0, 1)),
    access_key     TEXT    NOT NULL,
    sealed_secret  BYTEA   NOT NULL,
    jurisdiction   TEXT COLLATE "C" NOT NULL,
    enabled        BIGINT  NOT NULL CHECK (enabled IN (0, 1)),
    created_at     BIGINT  NOT NULL
);

CREATE TABLE migrations (
    id          TEXT COLLATE "C" PRIMARY KEY,
    tenant_id   TEXT COLLATE "C" NOT NULL,
    bucket_id   TEXT COLLATE "C" NOT NULL,
    bucket      TEXT COLLATE "C" NOT NULL,
    prefix      TEXT COLLATE "C" NOT NULL,
    backend_id  TEXT COLLATE "C" NOT NULL REFERENCES backends (id),
    mode        TEXT    NOT NULL CHECK (mode IN ('copy', 'move', 'recall')),
    state       TEXT    NOT NULL CHECK (state IN ('running', 'paused', 'completed', 'failed',
                                                  'rolling-back', 'rolled-back', 'cancelled')),
    cursor      BIGINT  NOT NULL DEFAULT 0,
    objects     BIGINT  NOT NULL DEFAULT 0,
    blobs       BIGINT  NOT NULL DEFAULT 0,
    bytes       BIGINT  NOT NULL DEFAULT 0,
    skipped     BIGINT  NOT NULL DEFAULT 0,
    error       TEXT,
    created_by  TEXT,
    created_at  BIGINT  NOT NULL,
    updated_at  BIGINT  NOT NULL
);
CREATE INDEX idx_migrations_state ON migrations (state, updated_at);
