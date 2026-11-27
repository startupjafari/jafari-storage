-- Security audit log (append-only apart from retention pruning).
--
-- Administrative actions are written one by one; authentication failures
-- and denials arrive aggregated (detail.count) so that anonymous traffic
-- cannot flood this table. Entries never contain secrets.

CREATE TABLE audit_events (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    occurred_at  INTEGER NOT NULL,
    actor_kind   TEXT    NOT NULL
                 CHECK (actor_kind IN ('access-key', 'admin-token', 'cli', 'system', 'anonymous')),
    actor_id     TEXT,
    source_ip    TEXT,
    tenant_id    TEXT,
    action       TEXT    NOT NULL,
    resource     TEXT,
    outcome      TEXT    NOT NULL CHECK (outcome IN ('success', 'failure', 'denied')),
    detail       TEXT,
    request_id   TEXT
) STRICT;
CREATE INDEX idx_audit_time ON audit_events (occurred_at);
CREATE INDEX idx_audit_actor ON audit_events (actor_id, id);
CREATE INDEX idx_audit_action ON audit_events (action, id);
