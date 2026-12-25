-- Files and folders the user chose to protect from every cleanup and
-- optimization. Paths are canonical and absolute.
CREATE TABLE protected_paths (
    path     TEXT PRIMARY KEY,
    added_at TEXT NOT NULL
);
