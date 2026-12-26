-- Missing policy means off. Retain the lineage across rotation and policy changes.
CREATE TABLE IF NOT EXISTS token_model_guard (
    token_id TEXT PRIMARY KEY REFERENCES access_tokens(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0 CHECK(enabled IN (0,1)),
    lineage TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS terminated_sessions (
    digest BLOB PRIMARY KEY CHECK(length(digest)=32),
    terminated_at INTEGER NOT NULL
) WITHOUT ROWID;
