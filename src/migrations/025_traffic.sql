CREATE TABLE IF NOT EXISTS inference_traffic (
    usage_id INTEGER PRIMARY KEY REFERENCES usage_events(id) ON DELETE CASCADE,
    application TEXT NOT NULL,
    session_group TEXT,
    mode TEXT NOT NULL,
    reason TEXT NOT NULL,
    retry INTEGER NOT NULL,
    reused INTEGER,
    compression TEXT NOT NULL,
    client_in INTEGER NOT NULL,
    client_encoded INTEGER NOT NULL,
    client_out INTEGER NOT NULL,
    upstream_out INTEGER NOT NULL,
    upstream_in INTEGER NOT NULL,
    http_encoded INTEGER,
    ws_tcp_out INTEGER,
    ws_tcp_in INTEGER
);
