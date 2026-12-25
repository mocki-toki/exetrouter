-- Keep working-key operations on their own schedule across worker restarts.
CREATE TABLE IF NOT EXISTS platform_maintenance (
    account_id INTEGER PRIMARY KEY REFERENCES account_platform_credentials(account_id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    started_at INTEGER NOT NULL
);
INSERT OR IGNORE INTO platform_maintenance SELECT account_id,generation,started_at FROM platform_refresh;

-- Keep frozen request prices for Usage. Retire only manual reconciliation.
DROP INDEX IF EXISTS usage_platform_balance;
DROP TABLE IF EXISTS platform_balance_anchors;
