-- Per-bucket configuration documents (CORS today; lifecycle and policies next).
--
-- One opaque JSON document per (bucket, kind), written and validated by the
-- core. `kind` is deliberately not CHECK-constrained: adding a kind must not
-- require rebuilding the table (SQLite cannot alter CHECK constraints).

CREATE TABLE bucket_configs (
    bucket_id   TEXT    NOT NULL REFERENCES buckets (id),
    kind        TEXT    NOT NULL,
    document    TEXT    NOT NULL,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (bucket_id, kind)
) STRICT, WITHOUT ROWID;
