-- Approximate nearest-neighbour index (search.ann): every upsert of a
-- search document takes a new, store-wide increasing `vector_seq`, so the
-- in-memory graphs catch up by reading the changes after the last
-- sequence they have seen. Sequences come from a one-row clock that only
-- grows (deleting the newest document never lets its sequence be reused);
-- the single SQLite writer assigns them in commit order.

CREATE TABLE search_vector_clock (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    seq  INTEGER NOT NULL
) STRICT;

ALTER TABLE search_documents ADD COLUMN vector_seq INTEGER NOT NULL DEFAULT 0;
UPDATE search_documents SET vector_seq = id;
INSERT INTO search_vector_clock (id, seq)
    SELECT 1, COALESCE(MAX(id), 0) FROM search_documents;
CREATE INDEX idx_search_vectors ON search_documents (tenant_id, model, vector_seq);
