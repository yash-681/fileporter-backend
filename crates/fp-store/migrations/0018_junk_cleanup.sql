-- Junk and app-cache cleanup: previewed plans, operations and a per-item
-- journal. Items are written as 'pending' before anything is touched, so a
-- crash leaves a record that startup recovery can resolve.
CREATE TABLE junk_plans (
    id         TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    status     TEXT NOT NULL,          -- open | applied
    payload    TEXT NOT NULL
);

CREATE TABLE junk_ops (
    id          TEXT PRIMARY KEY,
    plan_id     TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    finished_at TEXT
);

CREATE TABLE junk_items (
    op_id                 TEXT NOT NULL REFERENCES junk_ops(id) ON DELETE CASCADE,
    seq                   INTEGER NOT NULL,
    rule_id               TEXT NOT NULL,
    root                  TEXT NOT NULL,
    src                   TEXT NOT NULL,
    mode                  TEXT NOT NULL, -- quarantine | trash | tool
    bytes                 INTEGER NOT NULL,
    -- pending | quarantined | trashed | tool_done | skipped | failed | restored | purged
    state                 TEXT NOT NULL,
    dest                  TEXT,
    quarantine_expires_at TEXT,
    note                  TEXT,
    PRIMARY KEY (op_id, seq)
);

CREATE INDEX junk_items_due ON junk_items(quarantine_expires_at) WHERE state = 'quarantined';
CREATE INDEX junk_items_pending ON junk_items(state) WHERE state = 'pending';
