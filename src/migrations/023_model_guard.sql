-- NULL inherits the server default. Reviewed rollback retains terminations.
ALTER TABLE access_tokens ADD COLUMN model_guard INTEGER CHECK(model_guard IN (0,1));
CREATE TABLE IF NOT EXISTS terminated_sessions (
    digest BLOB PRIMARY KEY CHECK(length(digest)=32),
    reason TEXT NOT NULL,
    terminated_at INTEGER NOT NULL
) WITHOUT ROWID;
