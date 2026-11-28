-- Approximate nearest-neighbour index (search.ann): every upsert of a
-- search document takes a new, store-wide increasing `vector_seq`, so the
-- in-memory graphs catch up by reading the changes after the last
-- sequence they have seen.
--
-- PostgreSQL differences: sequences come from `search_vector_seq`, and an
-- upsert takes a transaction-scoped advisory lock before `nextval`, so
-- sequences commit in order (a reader that has seen sequence n never later
-- finds a smaller one appear). SQLite gets this from its single writer.

CREATE SEQUENCE search_vector_seq;
ALTER TABLE search_documents ADD COLUMN vector_seq BIGINT NOT NULL DEFAULT 0;
UPDATE search_documents SET vector_seq = id;
SELECT setval('search_vector_seq', GREATEST((SELECT MAX(id) FROM search_documents), 1));
CREATE INDEX idx_search_vectors ON search_documents (tenant_id, model, vector_seq);
