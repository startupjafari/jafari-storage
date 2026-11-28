-- S3 RestoreObject: the restore state of archived object versions
-- (GLACIER, DEEP_ARCHIVE). One row per version, going with it. A row is
-- either running (`ongoing` = 1, worked on by the restore worker in
-- `priority` order: 0 Expedited, 1 Standard, 2 Bulk) or completed with an
-- expiry, after which a maintenance pass removes it (and the temporary
-- copy of data kept on a backend).

CREATE TABLE object_restores (
    version_seq   INTEGER PRIMARY KEY REFERENCES object_versions (seq) ON DELETE CASCADE,
    days          INTEGER NOT NULL CHECK (days > 0),
    priority      INTEGER NOT NULL CHECK (priority IN (0, 1, 2)),
    requested_at  INTEGER NOT NULL,
    ongoing       INTEGER NOT NULL CHECK (ongoing IN (0, 1)),
    completed_at  INTEGER,
    expires_at    INTEGER,
    attempts      INTEGER NOT NULL DEFAULT 0,
    not_before    INTEGER NOT NULL,
    last_error    TEXT,
    CHECK (ongoing = 1 OR expires_at IS NOT NULL)
) STRICT;
CREATE INDEX idx_restores_due ON object_restores (priority, not_before, version_seq)
    WHERE ongoing = 1;
CREATE INDEX idx_restores_expiry ON object_restores (expires_at, version_seq)
    WHERE ongoing = 0;

-- Like the key role `read-write`, its built-in RBAC role may restore.
INSERT INTO rbac_permissions (role, position, action)
SELECT 'read-write', COALESCE(MAX(position), -1) + 1, 's3:RestoreObject'
FROM rbac_permissions WHERE role = 'read-write';
