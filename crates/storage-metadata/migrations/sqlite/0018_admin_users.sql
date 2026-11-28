-- Admin accounts: people who sign in to the admin plane with a username
-- and a password. Only the password's PHC string (argon2id) is stored.
-- Usernames are case-insensitive: the server lowercases them, and the
-- CHECK keeps the stored form canonical so UNIQUE covers every spelling.
--
-- Accounts get their permissions from RBAC bindings of the new principal
-- kind `admin-user` (principal id: the username); deleting an account
-- deletes its bindings in the same transaction.

CREATE TABLE admin_users (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    username             TEXT    NOT NULL UNIQUE
                         CHECK (username = lower(username)
                                AND length(username) BETWEEN 3 AND 64),
    display_name         TEXT    NOT NULL CHECK (length(display_name) <= 128),
    password_hash        TEXT    NOT NULL,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL,
    password_changed_at  INTEGER NOT NULL,
    last_login_at        INTEGER,
    disabled             INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1))
) STRICT;

-- Bindings may name admin accounts. SQLite cannot alter a CHECK
-- constraint: rebuild the table (ids are kept, so cursors stay valid).
CREATE TABLE rbac_bindings_new (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- No cascade: a bound role cannot be deleted.
    role            TEXT    NOT NULL REFERENCES rbac_roles (name),
    principal_kind  TEXT    NOT NULL
                    CHECK (principal_kind IN ('access-key', 'oidc-user', 'oidc-group', 'admin-user')),
    principal_id    TEXT    NOT NULL,
    created_at      INTEGER NOT NULL,
    created_by      TEXT,
    UNIQUE (principal_kind, principal_id, role)
) STRICT;
INSERT INTO rbac_bindings_new
    SELECT id, role, principal_kind, principal_id, created_at, created_by FROM rbac_bindings;
DROP TABLE rbac_bindings;
ALTER TABLE rbac_bindings_new RENAME TO rbac_bindings;
CREATE INDEX idx_rbac_bindings_role ON rbac_bindings (role, id);

-- Admin accounts appear in the audit log as `admin-user`.
CREATE TABLE audit_events_new (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    occurred_at  INTEGER NOT NULL,
    actor_kind   TEXT    NOT NULL
                 CHECK (actor_kind IN ('access-key', 'admin-token', 'oidc-user', 'admin-user',
                                       'cli', 'system', 'anonymous')),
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
