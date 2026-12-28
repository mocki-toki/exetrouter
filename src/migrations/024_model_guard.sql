-- NULL inherits the server default. Reviewed rollback retains terminations.
ALTER TABLE access_tokens ADD COLUMN model_guard INTEGER CHECK(model_guard IN (0,1));
-- Passive per-request diagnostics, never inputs to model guard policy.
ALTER TABLE usage_events ADD COLUMN safety_buffering_enabled INTEGER CHECK(safety_buffering_enabled IN (0,1));
ALTER TABLE usage_events ADD COLUMN safety_buffering_faster_model TEXT;
CREATE TABLE IF NOT EXISTS terminated_sessions (
    digest BLOB PRIMARY KEY CHECK(length(digest)=32),
    reason TEXT NOT NULL,
    terminated_at INTEGER NOT NULL
) WITHOUT ROWID;

-- Positive resources are Codex account IDs; negative ones are Platform routes.
-- Historical checks outlive the mutable route cache. Reserve once, finalize once.
CREATE TABLE IF NOT EXISTS model_guard_checks (
    id INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL,
    resource_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    model TEXT NOT NULL,
    session_digest BLOB CHECK(length(session_digest)=32),
    parent_check_id INTEGER REFERENCES model_guard_checks(id),
    trigger TEXT NOT NULL CHECK(trigger IN ('initial','periodic','investigation','recovery')),
    predicted_model TEXT,
    confidence REAL CHECK(confidence BETWEEN 0 AND 1),
    verdict TEXT CHECK(verdict IN ('verified','downgrade','unknown')),
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    applied INTEGER NOT NULL DEFAULT 0 CHECK(applied IN (0,1)),
    CHECK((trigger='investigation')=(session_digest IS NOT NULL)),
    CHECK((trigger IN ('investigation','recovery'))=(parent_check_id IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS guard_check_route ON model_guard_checks(resource_id,generation,model,started_at);
CREATE INDEX IF NOT EXISTS guard_check_parent ON model_guard_checks(parent_check_id) WHERE parent_check_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS guard_check_session ON model_guard_checks(session_digest) WHERE session_digest IS NOT NULL;
ALTER TABLE usage_events ADD COLUMN session_digest BLOB CHECK(length(session_digest)=32);
ALTER TABLE usage_events ADD COLUMN model_guard_check_id INTEGER REFERENCES model_guard_checks(id);
CREATE INDEX IF NOT EXISTS usage_guard_check ON usage_events(model_guard_check_id) WHERE model_guard_check_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS usage_guard_session ON usage_events(session_digest,at_utc) WHERE session_digest IS NOT NULL;

CREATE TABLE IF NOT EXISTS model_guard_observations (
    account_id INTEGER NOT NULL REFERENCES oauth_accounts(id) ON DELETE CASCADE,
    resource_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    model TEXT NOT NULL,
    verdict TEXT NOT NULL CHECK(verdict IN ('verified','downgrade','unknown')),
    expires_at INTEGER NOT NULL,
    checking_until INTEGER NOT NULL DEFAULT 0,
    incident_id INTEGER UNIQUE REFERENCES model_guard_checks(id),
    check_id INTEGER NOT NULL UNIQUE REFERENCES model_guard_checks(id),
    PRIMARY KEY(model, resource_id),
    CHECK((verdict='downgrade')=(incident_id IS NOT NULL))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS model_guard_expiry ON model_guard_observations(expires_at);

-- Only conversations exposed to a confirmed account incident are recorded.
CREATE TABLE IF NOT EXISTS model_guard_sessions (
    incident_id INTEGER NOT NULL REFERENCES model_guard_observations(incident_id) ON DELETE CASCADE,
    digest BLOB NOT NULL CHECK(length(digest)=32),
    verdict TEXT NOT NULL CHECK(verdict IN ('pending','verified','unknown')),
    expires_at INTEGER NOT NULL,
    check_id INTEGER UNIQUE REFERENCES model_guard_checks(id),
    PRIMARY KEY(incident_id, digest)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS model_guard_usage ON usage_events(account_id,at_utc) WHERE api_surface='model_guard';
