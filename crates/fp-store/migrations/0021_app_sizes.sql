-- The last measured size of each installed app and of the files that belong to
-- it, so the Apps list doesn't count every file again each time it is opened.
CREATE TABLE app_sizes (
    path        TEXT PRIMARY KEY,
    bytes       INTEGER NOT NULL,
    fingerprint TEXT NOT NULL,       -- empty: only its age says when to measure again
    measured_at INTEGER NOT NULL     -- Unix seconds
);
