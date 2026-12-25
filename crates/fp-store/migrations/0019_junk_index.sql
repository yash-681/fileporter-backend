-- Computer-wide junk index: the last measurement of every junk rule, so the
-- app can answer instantly and re-measure only what changed.
CREATE TABLE junk_index (
    rule_id          TEXT PRIMARY KEY,
    root             TEXT NOT NULL,
    status           TEXT NOT NULL,       -- measured | partial | unavailable
    total_bytes      INTEGER NOT NULL,
    reclaimable_bytes INTEGER NOT NULL,
    file_count       INTEGER NOT NULL,
    candidate_count  INTEGER NOT NULL,
    access_denied    INTEGER NOT NULL,
    notes            TEXT NOT NULL,       -- JSON array of strings
    fingerprint      TEXT NOT NULL,       -- cheap summary of the root when measured
    measured_at      TEXT NOT NULL,
    stale            INTEGER NOT NULL DEFAULT 0,   -- set by the watcher
    schema_version   INTEGER NOT NULL
);
