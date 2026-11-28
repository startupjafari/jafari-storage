-- S3 RestoreObject: the restore state of archived object versions
-- (GLACIER, DEEP_ARCHIVE). One row per version, going with it. A row is
-- either running (`ongoing`, worked on by the restore worker in
-- `priority` order: 0 Expedited, 1 Standard, 2 Bulk) or completed with an
-- expiry, after which a maintenance pass removes it (and the temporary
-- copy of data kept on a backend).

CREATE TABLE object_restores (
    version_seq   BIGINT  PRIMARY KEY REFERENCES object_versions (seq) ON DELETE CASCADE,
    days          BIGINT  NOT NULL CHECK (days > 0),
    priority      BIGINT  NOT NULL CHECK (priority IN (0, 1, 2)),
    requested_at  BIGINT  NOT NULL,
    ongoing       BOOLEAN NOT NULL,
    completed_at  BIGINT,
    expires_at    BIGINT,
    attempts      BIGINT  NOT NULL DEFAULT 0,
    not_before    BIGINT  NOT NULL,
    last_error    TEXT,
    CHECK (ongoing OR expires_at IS NOT NULL)
);
CREATE INDEX idx_restores_due ON object_restores (priority, not_before, version_seq)
    WHERE ongoing;
CREATE INDEX idx_restores_expiry ON object_restores (expires_at, version_seq)
    WHERE NOT ongoing;

-- Like the key role `read-write`, its built-in RBAC role may restore.
INSERT INTO rbac_permissions (role, position, action)
SELECT 'read-write', COALESCE(MAX(position), -1) + 1, 's3:RestoreObject'
FROM rbac_permissions WHERE role = 'read-write';
