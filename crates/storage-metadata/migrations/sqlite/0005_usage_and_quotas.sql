-- Incremental usage counters and quotas.
--
-- Counters are maintained by triggers inside the same transaction as the
-- change, so they can never drift from the rows they count, and reading them
-- is O(1) instead of an aggregate over every version or blob.
--
--   objects         versions that are not delete markers (all versions count:
--                   noncurrent versions occupy storage too)
--   bytes           logical bytes of those versions
--   delete_markers  delete markers

CREATE TABLE bucket_usage (
    bucket_id       TEXT    PRIMARY KEY,
    tenant_id       TEXT    NOT NULL,
    objects         INTEGER NOT NULL DEFAULT 0,
    bytes           INTEGER NOT NULL DEFAULT 0,
    delete_markers  INTEGER NOT NULL DEFAULT 0
) STRICT, WITHOUT ROWID;

CREATE TABLE tenant_usage (
    tenant_id       TEXT    PRIMARY KEY,
    objects         INTEGER NOT NULL DEFAULT 0,
    bytes           INTEGER NOT NULL DEFAULT 0,
    delete_markers  INTEGER NOT NULL DEFAULT 0
) STRICT, WITHOUT ROWID;

-- Physical store counters (blobs in any state).
CREATE TABLE store_counters (
    name   TEXT    PRIMARY KEY,
    value  INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Limits per tenant or bucket (by id, so a re-created bucket starts fresh).
-- NULL = unlimited in that dimension.
CREATE TABLE quotas (
    scope        TEXT    NOT NULL CHECK (scope IN ('tenant', 'bucket')),
    scope_id     TEXT    NOT NULL,
    max_bytes    INTEGER CHECK (max_bytes IS NULL OR max_bytes >= 0),
    max_objects  INTEGER CHECK (max_objects IS NULL OR max_objects >= 0),
    updated_at   INTEGER NOT NULL,
    PRIMARY KEY (scope, scope_id)
) STRICT, WITHOUT ROWID;

-- ---- backfill ----------------------------------------------------------------

INSERT INTO bucket_usage (bucket_id, tenant_id, objects, bytes, delete_markers)
SELECT b.id, b.tenant_id,
       COALESCE(SUM(1 - v.is_delete_marker), 0),
       COALESCE(SUM(CASE WHEN v.is_delete_marker = 0 THEN v.size ELSE 0 END), 0),
       COALESCE(SUM(v.is_delete_marker), 0)
FROM buckets b LEFT JOIN object_versions v ON v.bucket_id = b.id
GROUP BY b.id;

INSERT INTO tenant_usage (tenant_id, objects, bytes, delete_markers)
SELECT t.id,
       COALESCE(SUM(1 - v.is_delete_marker), 0),
       COALESCE(SUM(CASE WHEN v.is_delete_marker = 0 THEN v.size ELSE 0 END), 0),
       COALESCE(SUM(v.is_delete_marker), 0)
FROM tenants t LEFT JOIN object_versions v ON v.tenant_id = t.id
GROUP BY t.id;

INSERT INTO store_counters (name, value) VALUES
    ('blobs', (SELECT COUNT(*) FROM blobs)),
    ('blob_bytes', (SELECT COALESCE(SUM(size), 0) FROM blobs));

-- ---- triggers ----------------------------------------------------------------

CREATE TRIGGER usage_version_insert AFTER INSERT ON object_versions
BEGIN
    INSERT INTO bucket_usage (bucket_id, tenant_id, objects, bytes, delete_markers)
    VALUES (NEW.bucket_id, NEW.tenant_id, 1 - NEW.is_delete_marker,
            CASE WHEN NEW.is_delete_marker = 0 THEN NEW.size ELSE 0 END, NEW.is_delete_marker)
    ON CONFLICT (bucket_id) DO UPDATE SET
        objects = objects + excluded.objects,
        bytes = bytes + excluded.bytes,
        delete_markers = delete_markers + excluded.delete_markers;
    INSERT INTO tenant_usage (tenant_id, objects, bytes, delete_markers)
    VALUES (NEW.tenant_id, 1 - NEW.is_delete_marker,
            CASE WHEN NEW.is_delete_marker = 0 THEN NEW.size ELSE 0 END, NEW.is_delete_marker)
    ON CONFLICT (tenant_id) DO UPDATE SET
        objects = objects + excluded.objects,
        bytes = bytes + excluded.bytes,
        delete_markers = delete_markers + excluded.delete_markers;
END;

CREATE TRIGGER usage_version_delete AFTER DELETE ON object_versions
BEGIN
    UPDATE bucket_usage SET
        objects = objects - (1 - OLD.is_delete_marker),
        bytes = bytes - CASE WHEN OLD.is_delete_marker = 0 THEN OLD.size ELSE 0 END,
        delete_markers = delete_markers - OLD.is_delete_marker
    WHERE bucket_id = OLD.bucket_id;
    UPDATE tenant_usage SET
        objects = objects - (1 - OLD.is_delete_marker),
        bytes = bytes - CASE WHEN OLD.is_delete_marker = 0 THEN OLD.size ELSE 0 END,
        delete_markers = delete_markers - OLD.is_delete_marker
    WHERE tenant_id = OLD.tenant_id;
END;

CREATE TRIGGER usage_bucket_insert AFTER INSERT ON buckets
BEGIN
    INSERT OR IGNORE INTO bucket_usage (bucket_id, tenant_id) VALUES (NEW.id, NEW.tenant_id);
END;

CREATE TRIGGER usage_bucket_delete AFTER DELETE ON buckets
BEGIN
    DELETE FROM bucket_usage WHERE bucket_id = OLD.id;
    DELETE FROM quotas WHERE scope = 'bucket' AND scope_id = OLD.id;
END;

CREATE TRIGGER counters_blob_insert AFTER INSERT ON blobs
BEGIN
    UPDATE store_counters SET value = value + 1 WHERE name = 'blobs';
    UPDATE store_counters SET value = value + NEW.size WHERE name = 'blob_bytes';
END;

CREATE TRIGGER counters_blob_delete AFTER DELETE ON blobs
BEGIN
    UPDATE store_counters SET value = value - 1 WHERE name = 'blobs';
    UPDATE store_counters SET value = value - OLD.size WHERE name = 'blob_bytes';
END;
