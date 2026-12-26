-- NULL inherits the server default. Reviewed rollback retains terminations.
ALTER TABLE access_tokens ADD COLUMN model_guard INTEGER CHECK(model_guard IN (0,1));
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
    uses INTEGER NOT NULL CHECK(uses BETWEEN 0 AND 25),
    buffering_seen INTEGER NOT NULL CHECK(buffering_seen IN (0,1)),
    request_order INTEGER NOT NULL UNIQUE,
    PRIMARY KEY(profile, resource_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS model_guard_expiry ON model_guard_observations(expires_at);
