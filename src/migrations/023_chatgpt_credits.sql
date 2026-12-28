-- One general-meter observation per OAuth account. Null flags fence a newer
-- unknown observation against older in-flight results. No upstream payloads.
CREATE TABLE IF NOT EXISTS oauth_chatgpt_credits (
    account_id INTEGER PRIMARY KEY REFERENCES oauth_accounts(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    request_order INTEGER NOT NULL,
    observed_at INTEGER NOT NULL,
    has_credits INTEGER CHECK (has_credits IN (0, 1)),
    unlimited INTEGER CHECK (unlimited IN (0, 1)),
    balance REAL,
    spend_blocked INTEGER NOT NULL CHECK (spend_blocked IN (0, 1))
);
