-- Object graph: typed, directed relations between objects (by key).
--
-- Edges are owned by their source object. Both ends are addressed by
-- (bucket, key) inside one tenant; the objects are checked to exist when the
-- edge is created, and edges whose source disappears are pruned by
-- maintenance.

CREATE TABLE object_relations (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id          TEXT    NOT NULL,
    source_bucket_id   TEXT    NOT NULL,
    source_key         TEXT    NOT NULL,
    relation           TEXT    NOT NULL,
    target_bucket_id   TEXT    NOT NULL,
    target_key         TEXT    NOT NULL,
    metadata           TEXT,
    created_at         INTEGER NOT NULL,
    created_by         TEXT,
    UNIQUE (source_bucket_id, source_key, relation, target_bucket_id, target_key)
) STRICT;
CREATE INDEX idx_relations_target ON object_relations (target_bucket_id, target_key, relation);

-- A bucket can only be deleted when empty; its edges go with it.
CREATE TRIGGER relations_bucket_delete AFTER DELETE ON buckets
BEGIN
    DELETE FROM object_relations
    WHERE source_bucket_id = OLD.id OR target_bucket_id = OLD.id;
END;
