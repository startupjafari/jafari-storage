-- Temporary credentials issued by the data-plane STS endpoint
-- (AssumeRoleWithWebIdentity).
--
-- The secret is sealed with the master key (access key id as associated
-- data), exactly like access-key secrets; of the session token only its
-- SHA-256 hash is kept, since the server only ever compares it. `role`
-- names an RBAC role without a foreign key: deleting the role leaves its
-- sessions without permissions rather than failing. `groups` is a JSON
-- array: the token's groups when the session was issued.
--
-- Expired sessions are deleted by maintenance; revoked ones stay listed
-- until they would have expired.

CREATE TABLE sts_sessions (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    access_key_id  TEXT    NOT NULL UNIQUE,
    sealed_secret  BLOB    NOT NULL,
    token_hash     BLOB    NOT NULL CHECK (length(token_hash) = 32),
    tenant_id      TEXT    NOT NULL REFERENCES tenants (id),
    user_id        TEXT    NOT NULL REFERENCES users (id),
    role           TEXT    NOT NULL,
    issuer         TEXT    NOT NULL,
    subject        TEXT    NOT NULL,
    user_name      TEXT    NOT NULL,
    groups         TEXT    NOT NULL,
    session_name   TEXT    NOT NULL,
    created_at     INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL,
    revoked_at     INTEGER
) STRICT;
CREATE INDEX idx_sts_sessions_subject ON sts_sessions (subject, expires_at);
CREATE INDEX idx_sts_sessions_expiry ON sts_sessions (expires_at);
CREATE INDEX idx_sts_sessions_role ON sts_sessions (role, id);
