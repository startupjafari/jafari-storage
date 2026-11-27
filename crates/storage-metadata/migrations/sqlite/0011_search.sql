-- Stage 5: search index. One document per key (its latest version), with
-- an FTS5 index over the key words (title) and metadata, tags and text
-- content (body), and an optional embedding (little-endian f32).

CREATE TABLE search_documents (
    id             INTEGER PRIMARY KEY,
    tenant_id      TEXT    NOT NULL,
    bucket_id      TEXT    NOT NULL,
    object_key     TEXT    NOT NULL,
    version_id     TEXT    NOT NULL,
    version_seq    INTEGER NOT NULL,
    content_type   TEXT,
    intent         TEXT,
    size           INTEGER NOT NULL,
    last_modified  INTEGER NOT NULL,
    title          TEXT    NOT NULL,
    body           TEXT    NOT NULL,
    model          TEXT,
    embedding      BLOB,
    indexed_at     INTEGER NOT NULL,
    UNIQUE (bucket_id, object_key)
) STRICT;
CREATE INDEX idx_search_tenant ON search_documents (tenant_id, last_modified);

CREATE VIRTUAL TABLE search_fts USING fts5 (
    title, body,
    content = 'search_documents', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER search_fts_insert AFTER INSERT ON search_documents BEGIN
    INSERT INTO search_fts (rowid, title, body) VALUES (NEW.id, NEW.title, NEW.body);
END;
CREATE TRIGGER search_fts_delete AFTER DELETE ON search_documents BEGIN
    INSERT INTO search_fts (search_fts, rowid, title, body)
    VALUES ('delete', OLD.id, OLD.title, OLD.body);
END;
CREATE TRIGGER search_fts_update AFTER UPDATE ON search_documents BEGIN
    INSERT INTO search_fts (search_fts, rowid, title, body)
    VALUES ('delete', OLD.id, OLD.title, OLD.body);
    INSERT INTO search_fts (rowid, title, body) VALUES (NEW.id, NEW.title, NEW.body);
END;

CREATE TRIGGER search_bucket_delete AFTER DELETE ON buckets BEGIN
    DELETE FROM search_documents WHERE bucket_id = OLD.id;
END;
