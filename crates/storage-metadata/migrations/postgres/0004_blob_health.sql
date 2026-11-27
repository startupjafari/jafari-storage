-- Health passports: the scrubber's last verdict per blob.
--
--   health       unverified | healthy | corrupted | missing
--   verified_at  last end-to-end verification (NULL = never)
--
-- Kept apart from `state`/`updated_at`, which drive garbage collection.

ALTER TABLE blobs ADD COLUMN health TEXT NOT NULL DEFAULT 'unverified'
    CHECK (health IN ('unverified', 'healthy', 'corrupted', 'missing'));
ALTER TABLE blobs ADD COLUMN verified_at BIGINT;

-- Scrub order: never verified first (NULLS FIRST, as SQLite sorts NULL),
-- then oldest.
CREATE INDEX idx_blobs_scrub ON blobs (state, verified_at NULLS FIRST);
CREATE INDEX idx_blobs_damaged ON blobs (health) WHERE health IN ('corrupted', 'missing');
