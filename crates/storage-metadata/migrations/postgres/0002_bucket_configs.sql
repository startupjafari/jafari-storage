-- Per-bucket configuration documents (CORS, policies, lifecycle).
--
-- One opaque JSON document per (bucket, kind), written and validated by the
-- core. `kind` is deliberately not CHECK-constrained (kept identical to the
-- SQLite schema, where CHECK constraints cannot be altered).

CREATE TABLE bucket_configs (
    bucket_id   TEXT COLLATE "C" NOT NULL REFERENCES buckets (id),
    kind        TEXT COLLATE "C" NOT NULL,
    document    TEXT    NOT NULL,
    updated_at  BIGINT  NOT NULL,
    PRIMARY KEY (bucket_id, kind)
);
