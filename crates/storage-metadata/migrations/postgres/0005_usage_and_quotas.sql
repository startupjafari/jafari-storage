-- Incremental usage counters and quotas.
--
-- Counters are maintained by triggers inside the same transaction as the
-- change, so they can never drift from the rows they count, and reading them
-- is cheap instead of an aggregate over every version or blob.
--
--   objects         versions that are not delete markers (all versions count:
--                   noncurrent versions occupy storage too)
--   bytes           logical bytes of those versions
--   delete_markers  delete markers
--
-- PostgreSQL difference: counters are sharded. Writers run SERIALIZABLE and
-- would otherwise all update the same row (one per bucket, tenant or store)
-- and conflict constantly. Each trigger adds its delta to a random one of
-- 16 shard rows; readers sum the shards (`SUM(..)::BIGINT .. GROUP BY`).

-- Shard for the next counter delta.
CREATE FUNCTION counter_shard() RETURNS SMALLINT
LANGUAGE sql VOLATILE AS $$ SELECT floor(random() * 16)::SMALLINT $$;

CREATE TABLE bucket_usage (
    bucket_id       TEXT COLLATE "C" NOT NULL,
    shard           SMALLINT NOT NULL,
    tenant_id       TEXT COLLATE "C" NOT NULL,
    objects         BIGINT  NOT NULL DEFAULT 0,
    bytes           BIGINT  NOT NULL DEFAULT 0,
    delete_markers  BIGINT  NOT NULL DEFAULT 0,
    PRIMARY KEY (bucket_id, shard)
);

CREATE TABLE tenant_usage (
    tenant_id       TEXT COLLATE "C" NOT NULL,
    shard           SMALLINT NOT NULL,
    objects         BIGINT  NOT NULL DEFAULT 0,
    bytes           BIGINT  NOT NULL DEFAULT 0,
    delete_markers  BIGINT  NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant_id, shard)
);

-- Physical store counters (blobs in any state).
CREATE TABLE store_counters (
    name   TEXT COLLATE "C" NOT NULL,
    shard  SMALLINT NOT NULL,
    value  BIGINT  NOT NULL,
    PRIMARY KEY (name, shard)
);

-- Limits per tenant or bucket (by id, so a re-created bucket starts fresh).
-- NULL = unlimited in that dimension.
CREATE TABLE quotas (
    scope        TEXT COLLATE "C" NOT NULL CHECK (scope IN ('tenant', 'bucket')),
    scope_id     TEXT COLLATE "C" NOT NULL,
    max_bytes    BIGINT CHECK (max_bytes IS NULL OR max_bytes >= 0),
    max_objects  BIGINT CHECK (max_objects IS NULL OR max_objects >= 0),
    updated_at   BIGINT NOT NULL,
    PRIMARY KEY (scope, scope_id)
);

-- ---- backfill (into shard 0) --------------------------------------------------

INSERT INTO bucket_usage (bucket_id, shard, tenant_id, objects, bytes, delete_markers)
SELECT b.id, 0, b.tenant_id,
       COALESCE(SUM(1 - v.is_delete_marker), 0),
       COALESCE(SUM(CASE WHEN v.is_delete_marker = 0 THEN v.size ELSE 0 END), 0),
       COALESCE(SUM(v.is_delete_marker), 0)
FROM buckets b LEFT JOIN object_versions v ON v.bucket_id = b.id
GROUP BY b.id;

INSERT INTO tenant_usage (tenant_id, shard, objects, bytes, delete_markers)
SELECT t.id, 0,
       COALESCE(SUM(1 - v.is_delete_marker), 0),
       COALESCE(SUM(CASE WHEN v.is_delete_marker = 0 THEN v.size ELSE 0 END), 0),
       COALESCE(SUM(v.is_delete_marker), 0)
FROM tenants t LEFT JOIN object_versions v ON v.tenant_id = t.id
GROUP BY t.id;

INSERT INTO store_counters (name, shard, value) VALUES
    ('blobs', 0, (SELECT COUNT(*) FROM blobs)),
    ('blob_bytes', 0, (SELECT COALESCE(SUM(size), 0) FROM blobs));

-- ---- triggers ----------------------------------------------------------------

-- Add a delta to one shard of a bucket's and its tenant's usage.
CREATE FUNCTION add_usage(p_bucket TEXT, p_tenant TEXT, p_objects BIGINT, p_bytes BIGINT,
                          p_markers BIGINT) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO bucket_usage AS u (bucket_id, shard, tenant_id, objects, bytes, delete_markers)
    VALUES (p_bucket, counter_shard(), p_tenant, p_objects, p_bytes, p_markers)
    ON CONFLICT (bucket_id, shard) DO UPDATE SET
        objects = u.objects + EXCLUDED.objects,
        bytes = u.bytes + EXCLUDED.bytes,
        delete_markers = u.delete_markers + EXCLUDED.delete_markers;
    INSERT INTO tenant_usage AS u (tenant_id, shard, objects, bytes, delete_markers)
    VALUES (p_tenant, counter_shard(), p_objects, p_bytes, p_markers)
    ON CONFLICT (tenant_id, shard) DO UPDATE SET
        objects = u.objects + EXCLUDED.objects,
        bytes = u.bytes + EXCLUDED.bytes,
        delete_markers = u.delete_markers + EXCLUDED.delete_markers;
END $$;

-- Add a delta to one shard of a store counter.
CREATE FUNCTION add_counter(p_name TEXT, p_delta BIGINT) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO store_counters AS c (name, shard, value)
    VALUES (p_name, counter_shard(), p_delta)
    ON CONFLICT (name, shard) DO UPDATE SET value = c.value + EXCLUDED.value;
END $$;

CREATE FUNCTION usage_version_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM add_usage(NEW.bucket_id, NEW.tenant_id, 1 - NEW.is_delete_marker,
                      CASE WHEN NEW.is_delete_marker = 0 THEN NEW.size ELSE 0 END,
                      NEW.is_delete_marker);
    RETURN NULL;
END $$;
CREATE TRIGGER usage_version_insert AFTER INSERT ON object_versions
    FOR EACH ROW EXECUTE FUNCTION usage_version_insert();

CREATE FUNCTION usage_version_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM add_usage(OLD.bucket_id, OLD.tenant_id, -(1 - OLD.is_delete_marker),
                      -(CASE WHEN OLD.is_delete_marker = 0 THEN OLD.size ELSE 0 END),
                      -OLD.is_delete_marker);
    RETURN NULL;
END $$;
CREATE TRIGGER usage_version_delete AFTER DELETE ON object_versions
    FOR EACH ROW EXECUTE FUNCTION usage_version_delete();

CREATE FUNCTION usage_bucket_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO bucket_usage (bucket_id, shard, tenant_id) VALUES (NEW.id, 0, NEW.tenant_id)
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;
CREATE TRIGGER usage_bucket_insert AFTER INSERT ON buckets
    FOR EACH ROW EXECUTE FUNCTION usage_bucket_insert();

CREATE FUNCTION usage_bucket_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM bucket_usage WHERE bucket_id = OLD.id;
    DELETE FROM quotas WHERE scope = 'bucket' AND scope_id = OLD.id;
    RETURN NULL;
END $$;
CREATE TRIGGER usage_bucket_delete AFTER DELETE ON buckets
    FOR EACH ROW EXECUTE FUNCTION usage_bucket_delete();

CREATE FUNCTION counters_blob_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM add_counter('blobs', 1);
    PERFORM add_counter('blob_bytes', NEW.size);
    RETURN NULL;
END $$;
CREATE TRIGGER counters_blob_insert AFTER INSERT ON blobs
    FOR EACH ROW EXECUTE FUNCTION counters_blob_insert();

CREATE FUNCTION counters_blob_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM add_counter('blobs', -1);
    PERFORM add_counter('blob_bytes', -OLD.size);
    RETURN NULL;
END $$;
CREATE TRIGGER counters_blob_delete AFTER DELETE ON blobs
    FOR EACH ROW EXECUTE FUNCTION counters_blob_delete();
