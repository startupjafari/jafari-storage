-- Erasure coding: blobs stored as Reed–Solomon shards instead of full
-- copies. `blob_erasure` records how a blob was cut (the stored bytes in
-- stripes of data_shards × cell_size, plus parity_shards parity cells per
-- stripe); `blob_shards` records where every shard lives. A shard can
-- briefly have two rows while it moves between nodes. Rows go with their
-- blob.

CREATE TABLE blob_erasure (
    blob_id        TEXT COLLATE "C" PRIMARY KEY REFERENCES blobs (id) ON DELETE CASCADE,
    data_shards    INTEGER NOT NULL CHECK (data_shards BETWEEN 1 AND 255),
    parity_shards  INTEGER NOT NULL CHECK (parity_shards BETWEEN 1 AND 255),
    cell_size      BIGINT  NOT NULL CHECK (cell_size > 0 AND cell_size % 2 = 0),
    stored_size    BIGINT  NOT NULL CHECK (stored_size >= 0),
    created_at     BIGINT  NOT NULL
);

CREATE TABLE blob_shards (
    blob_id      TEXT COLLATE "C" NOT NULL REFERENCES blob_erasure (blob_id) ON DELETE CASCADE,
    shard        INTEGER NOT NULL CHECK (shard >= 0),
    location     TEXT COLLATE "C" NOT NULL,
    state        TEXT    NOT NULL CHECK (state IN ('ok', 'damaged')),
    verified_at  BIGINT,
    created_at   BIGINT  NOT NULL,
    PRIMARY KEY (blob_id, shard, location)
);
-- Verification order: never verified first, then oldest.
CREATE INDEX idx_shards_verify ON blob_shards (location, verified_at NULLS FIRST);
