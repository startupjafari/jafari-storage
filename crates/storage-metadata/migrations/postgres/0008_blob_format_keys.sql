-- Stage 4: blob layout, envelope encryption and content-addressed lookups.
--
--   format       raw (content as is) | framed (JSB1 blocks: zstd and/or AES-GCM)
--   key_id       KEK that wraps the blob's data key (NULL: not encrypted)
--   wrapped_key  the wrapped data key; rotating KEKs rewrites only this
--   stored_size  bytes on disk (NULL: same as size)

ALTER TABLE blobs ADD COLUMN format TEXT NOT NULL DEFAULT 'raw' CHECK (format IN ('raw', 'framed'));
ALTER TABLE blobs ADD COLUMN key_id TEXT COLLATE "C";
ALTER TABLE blobs ADD COLUMN wrapped_key BYTEA;
ALTER TABLE blobs ADD COLUMN stored_size BIGINT;

-- Deduplication and the chunk registry: content lookups per tenant.
CREATE INDEX idx_blobs_content ON blobs (tenant_id, blake3, size) WHERE state = 'active';
-- Key rotation: blobs still wrapped by an older KEK.
CREATE INDEX idx_blobs_key ON blobs (key_id) WHERE key_id IS NOT NULL;

INSERT INTO store_counters (name, shard, value)
VALUES ('stored_bytes', 0, (SELECT COALESCE(SUM(COALESCE(stored_size, size)), 0) FROM blobs));

CREATE FUNCTION counters_stored_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM add_counter('stored_bytes', COALESCE(NEW.stored_size, NEW.size));
    RETURN NULL;
END $$;
CREATE TRIGGER counters_stored_insert AFTER INSERT ON blobs
    FOR EACH ROW EXECUTE FUNCTION counters_stored_insert();

CREATE FUNCTION counters_stored_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM add_counter('stored_bytes', -COALESCE(OLD.stored_size, OLD.size));
    RETURN NULL;
END $$;
CREATE TRIGGER counters_stored_delete AFTER DELETE ON blobs
    FOR EACH ROW EXECUTE FUNCTION counters_stored_delete();
