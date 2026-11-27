-- Stage 4: blob layout, envelope encryption and content-addressed lookups.
--
--   format       raw (content as is) | framed (JSB1 blocks: zstd and/or AES-GCM)
--   key_id       KEK that wraps the blob's data key (NULL: not encrypted)
--   wrapped_key  the wrapped data key; rotating KEKs rewrites only this
--   stored_size  bytes on disk (NULL: same as size)

ALTER TABLE blobs ADD COLUMN format TEXT NOT NULL DEFAULT 'raw' CHECK (format IN ('raw', 'framed'));
ALTER TABLE blobs ADD COLUMN key_id TEXT;
ALTER TABLE blobs ADD COLUMN wrapped_key BLOB;
ALTER TABLE blobs ADD COLUMN stored_size INTEGER;

-- Deduplication and the chunk registry: content lookups per tenant.
CREATE INDEX idx_blobs_content ON blobs (tenant_id, blake3, size) WHERE state = 'active';
-- Key rotation: blobs still wrapped by an older KEK.
CREATE INDEX idx_blobs_key ON blobs (key_id) WHERE key_id IS NOT NULL;

INSERT INTO store_counters (name, value)
VALUES ('stored_bytes', (SELECT COALESCE(SUM(COALESCE(stored_size, size)), 0) FROM blobs));

CREATE TRIGGER counters_stored_insert AFTER INSERT ON blobs
BEGIN
    UPDATE store_counters SET value = value + COALESCE(NEW.stored_size, NEW.size)
    WHERE name = 'stored_bytes';
END;

CREATE TRIGGER counters_stored_delete AFTER DELETE ON blobs
BEGIN
    UPDATE store_counters SET value = value - COALESCE(OLD.stored_size, OLD.size)
    WHERE name = 'stored_bytes';
END;
