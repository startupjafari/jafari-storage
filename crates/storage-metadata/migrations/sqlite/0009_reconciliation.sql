-- Reference reconciliation needs to count part references per blob.
CREATE INDEX idx_parts_blob ON multipart_parts (blob_id) WHERE blob_id IS NOT NULL;
