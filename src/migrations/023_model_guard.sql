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
CREATE TABLE IF NOT EXISTS model_guard_observations (
    account_id INTEGER NOT NULL REFERENCES oauth_accounts(id) ON DELETE CASCADE,
    resource_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    model TEXT NOT NULL,
    profile BLOB NOT NULL CHECK(length(profile)=32),
    verdict TEXT NOT NULL CHECK(verdict IN ('verified','downgrade','unknown')),
    observed_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    checking_until INTEGER NOT NULL DEFAULT 0,
    incident INTEGER,
    request_order INTEGER NOT NULL UNIQUE,
    PRIMARY KEY(profile, resource_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS model_guard_expiry ON model_guard_observations(expires_at);

-- Only conversations exposed to a confirmed account incident are recorded.
CREATE TABLE IF NOT EXISTS model_guard_sessions (
    digest BLOB NOT NULL CHECK(length(digest)=32),
    profile BLOB NOT NULL,
    resource_id INTEGER NOT NULL,
    observation_order INTEGER NOT NULL,
    verdict TEXT NOT NULL CHECK(verdict IN ('pending','verified','unknown')),
    observed_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    request_order INTEGER,
    PRIMARY KEY(profile, resource_id, digest),
    FOREIGN KEY(profile, resource_id) REFERENCES model_guard_observations(profile, resource_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS model_guard_usage ON usage_events(account_id,at_utc) WHERE api_surface='model_guard';
