-- Erasure coding: blobs stored as Reed–Solomon shards instead of full
-- copies. `blob_erasure` records how a blob was cut (the stored bytes in
-- stripes of data_shards × cell_size, plus parity_shards parity cells per
-- stripe); `blob_shards` records where every shard lives. A shard can
-- briefly have two rows while it moves between nodes. Rows go with their
-- blob.

CREATE TABLE blob_erasure (
    blob_id        TEXT    PRIMARY KEY REFERENCES blobs (id) ON DELETE CASCADE,
    data_shards    INTEGER NOT NULL CHECK (data_shards BETWEEN 1 AND 255),
    parity_shards  INTEGER NOT NULL CHECK (parity_shards BETWEEN 1 AND 255),
    cell_size      INTEGER NOT NULL CHECK (cell_size > 0 AND cell_size % 2 = 0),
    stored_size    INTEGER NOT NULL CHECK (stored_size >= 0),
    created_at     INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE blob_shards (
    blob_id      TEXT    NOT NULL REFERENCES blob_erasure (blob_id) ON DELETE CASCADE,
    shard        INTEGER NOT NULL CHECK (shard >= 0),
    location     TEXT    NOT NULL,
    state        TEXT    NOT NULL CHECK (state IN ('ok', 'damaged')),
    verified_at  INTEGER,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (blob_id, shard, location)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_shards_verify ON blob_shards (location, verified_at);
