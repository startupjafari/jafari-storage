-- Role-based access control: roles, their permissions, and bindings of
-- roles to principals (access keys, OpenID Connect users and groups).
--
-- Built-in roles are seeded here and are immutable (the store refuses to
-- change or delete them). `owner`, `read-write` and `read-only` are the
-- roles access keys carry in `access_keys.role`; that column stays the
-- key's primary role and bindings add further roles.

CREATE TABLE rbac_roles (
    name         TEXT    PRIMARY KEY,
    description  TEXT,
    builtin      INTEGER NOT NULL DEFAULT 0 CHECK (builtin IN (0, 1)),
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
) STRICT;

CREATE TABLE rbac_permissions (
    role      TEXT    NOT NULL REFERENCES rbac_roles (name) ON DELETE CASCADE,
    position  INTEGER NOT NULL,
    action    TEXT    NOT NULL,
    bucket    TEXT,
    prefix    TEXT,
    PRIMARY KEY (role, position)
) STRICT;

CREATE TABLE rbac_bindings (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- No cascade: a bound role cannot be deleted.
    role            TEXT    NOT NULL REFERENCES rbac_roles (name),
    principal_kind  TEXT    NOT NULL
                    CHECK (principal_kind IN ('access-key', 'oidc-user', 'oidc-group')),
    principal_id    TEXT    NOT NULL,
    created_at      INTEGER NOT NULL,
    created_by      TEXT,
    UNIQUE (principal_kind, principal_id, role)
) STRICT;
CREATE INDEX idx_rbac_bindings_role ON rbac_bindings (role, id);

INSERT INTO rbac_roles (name, description, builtin, created_at, updated_at)
SELECT column1, column2, 1, CAST(strftime('%s', 'now') AS INTEGER) * 1000,
       CAST(strftime('%s', 'now') AS INTEGER) * 1000
FROM (VALUES
    ('owner', 'Data plane: full control of the tenant''s buckets and objects'),
    ('read-write', 'Data plane: read and write objects; no bucket administration'),
    ('read-only', 'Data plane: read and list only'),
    ('admin', 'Everything, on both planes'),
    ('operator', 'Admin plane: read everything but the audit log; quotas, intents, cluster and maintenance'),
    ('viewer', 'Admin plane: read everything but the audit log'),
    ('auditor', 'Admin plane: read everything, including the audit log')
);

INSERT INTO rbac_permissions (role, position, action) VALUES
    ('owner', 0, 's3:*'),
    ('read-write', 0, 's3:Get*'),
    ('read-write', 1, 's3:List*'),
    ('read-write', 2, 's3:PutObject'),
    ('read-write', 3, 's3:PutObjectTagging'),
    ('read-write', 4, 's3:DeleteObject'),
    ('read-write', 5, 's3:DeleteObjectVersion'),
    ('read-write', 6, 's3:DeleteObjectTagging'),
    ('read-write', 7, 's3:AbortMultipartUpload'),
    ('read-only', 0, 's3:Get*'),
    ('read-only', 1, 's3:List*'),
    ('admin', 0, '*'),
    ('operator', 0, 'admin:Read'),
    ('operator', 1, 'admin:ManageQuotas'),
    ('operator', 2, 'admin:ManageIntents'),
    ('operator', 3, 'admin:ManageCluster'),
    ('operator', 4, 'admin:RunMaintenance'),
    ('viewer', 0, 'admin:Read'),
    ('auditor', 0, 'admin:Read'),
    ('auditor', 1, 'admin:ReadAudit');

-- People signed in through OpenID Connect appear in the audit log as
-- `oidc-user`. SQLite cannot alter a CHECK constraint: rebuild the table
-- (ids are kept, so pagination cursors stay valid).
CREATE TABLE audit_events_new (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    occurred_at  INTEGER NOT NULL,
    actor_kind   TEXT    NOT NULL
                 CHECK (actor_kind IN ('access-key', 'admin-token', 'oidc-user', 'cli', 'system', 'anonymous')),
    actor_id     TEXT,
    source_ip    TEXT,
    tenant_id    TEXT,
    action       TEXT    NOT NULL,
    resource     TEXT,
    outcome      TEXT    NOT NULL CHECK (outcome IN ('success', 'failure', 'denied')),
    detail       TEXT,
    request_id   TEXT
) STRICT;
INSERT INTO audit_events_new
    SELECT id, occurred_at, actor_kind, actor_id, source_ip, tenant_id, action, resource,
           outcome, detail, request_id
    FROM audit_events;
DROP TABLE audit_events;
ALTER TABLE audit_events_new RENAME TO audit_events;
CREATE INDEX idx_audit_time ON audit_events (occurred_at);
CREATE INDEX idx_audit_actor ON audit_events (actor_id, id);
CREATE INDEX idx_audit_action ON audit_events (action, id);
