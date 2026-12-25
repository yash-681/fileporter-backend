//! Local SQLite database for FilePorter.
//!
//! One file in the app data directory. Migrations are embedded SQL scripts
//! applied in order and tracked with `PRAGMA user_version`. Access is
//! synchronous; callers in async code should use `spawn_blocking`.

pub mod devices;
pub mod dupes;
pub mod files;
pub mod folders;
pub mod junk;
mod migrations;
pub mod ops;
pub mod resume;
pub mod rules;
pub mod scans;
pub mod settings;
pub mod suggestions;
pub mod transfers;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use fp_core::AppError;
use rusqlite::{Connection, OpenFlags};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("stored JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("database schema version {found} is newer than this app supports ({supported})")]
    TooNew { found: i64, supported: i64 },
}

impl From<StoreError> for AppError {
    fn from(e: StoreError) -> Self {
        tracing::error!(error = %e, "store error");
        AppError::internal("FilePorter couldn't read or update its local database.")
    }
}

pub type StoreResult<T> = Result<T, StoreError>;

/// Largest WAL file kept between checkpoints.
const JOURNAL_LIMIT: i64 = 8 * 1024 * 1024;

/// Read-only connections next to the writer (on-disk databases only).
const READERS: usize = 3;

/// Page cache of the writer, in KiB (negative = KiB for `cache_size`).
/// Deleting a replaced scan touches every files index; with SQLite's 2 MB
/// default most of those pages were read again for each batch.
const WRITER_CACHE_KIB: i64 = 32 * 1024;
/// Page cache of each reader, in KiB.
const READER_CACHE_KIB: i64 = 8 * 1024;
/// Bytes of the database file read through a memory map instead of
/// `read()` calls: whole-scan reads (duplicate checks, totals) got ~1.5-2x
/// faster on a 200 MB database. File-backed, so the OS can drop it.
///
/// Not on Windows: there a file can't be made shorter while any handle
/// maps it, and SQLite ignores that failure (`ERROR_USER_MAPPED_FILE`). With
/// the readers' maps open, the checkpoint after `incremental_vacuum` never
/// truncated the database, so it kept its largest size forever.
const MMAP_BYTES: i64 = if cfg!(windows) { 0 } else { 256 * 1024 * 1024 };

/// Handle to the database. Cheap to share behind an `Arc`.
///
/// One connection writes; reads go to a few read-only connections, so a
/// page or list isn't stuck behind a long write (a scan inserting files, a
/// duplicate rebuild). With WAL a reader sees every committed write.
pub struct Store {
    conn: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
    path: Option<PathBuf>,
    /// Bumped (after the commit) by every write that can change the
    /// lifetime totals: journal rows and history pruning (see `ops`).
    pub(crate) journal_gen: std::sync::atomic::AtomicU64,
    /// Lifetime totals with the `journal_gen` they were computed at.
    pub(crate) lifetime_cache: Mutex<Option<(u64, fp_core::dto::LifetimeTotals)>>,
    /// Held while rows of replaced or aborted scans are deleted (see
    /// `scans_purge`), so two callers don't delete the same rows.
    pub(crate) purging: Mutex<()>,
    /// Duplicate groups changed since each set was built (see `dupes`).
    pub(crate) dup_dirty: Mutex<HashMap<String, dupes::Dirty>>,
}

impl Store {
    /// Open (creating if needed) the database at `path` and migrate it.
    pub fn open(path: &Path) -> StoreResult<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn, Some(path.to_path_buf()))
    }

    /// In-memory database, for tests.
    pub fn open_in_memory() -> StoreResult<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    /// Benchmarks only: read a database file without writing to it (opened
    /// with `immutable=1`), as if it were migrated to the current schema.
    /// Each of its tables is shown through a temporary view over an empty,
    /// migrated in-memory database; columns it lacks read as their default.
    /// `plans` stays a real (empty) table so previews can be saved.
    #[doc(hidden)]
    pub fn open_snapshot(path: &Path) -> StoreResult<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self::init(conn, None)?;
        {
            let conn = store.conn();
            let uri = format!("file:{}?immutable=1", path.display());
            conn.execute("ATTACH DATABASE ?1 AS snap", rusqlite::params![uri])?;
            let tables: Vec<String> = {
                let mut st = conn.prepare(
                    "SELECT name FROM snap.sqlite_master WHERE type = 'table'
                       AND name NOT LIKE 'sqlite_%' AND name <> 'plans'",
                )?;
                let rows = st
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            };
            let cols = |schema: &str, t: &str| -> StoreResult<Vec<(String, Option<String>)>> {
                let mut st = conn.prepare(&format!("PRAGMA {schema}.table_info(\"{t}\")"))?;
                let rows = st
                    .query_map([], |r| {
                        Ok((r.get::<_, String>(1)?, r.get::<_, Option<String>>(4)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            };
            for t in tables {
                let have: Vec<String> = cols("snap", &t)?.into_iter().map(|c| c.0).collect();
                let want = cols("main", &t)?;
                if want.is_empty() {
                    continue;
                }
                let select: Vec<String> = want
                    .iter()
                    .map(|(c, dflt)| {
                        if have.contains(c) {
                            format!("\"{c}\"")
                        } else {
                            format!("{} AS \"{c}\"", dflt.as_deref().unwrap_or("NULL"))
                        }
                    })
                    .collect();
                // Queries order by `rowid`: keep it (every table has one).
                conn.execute_batch(&format!(
                    "CREATE TEMP VIEW \"{t}\" AS SELECT rowid AS rowid, {} FROM snap.\"{t}\"",
                    select.join(", ")
                ))?;
            }
        }
        Ok(store)
    }

    /// Wrap a connection as is: no pragmas, no migration. For read-only
    /// benches against a copy-free real database.
    #[cfg(test)]
    pub(crate) fn from_connection_unmigrated(conn: Connection) -> Self {
        Self::wrap(conn, Vec::new(), None)
    }

    fn wrap(conn: Connection, readers: Vec<Connection>, path: Option<PathBuf>) -> Self {
        Self {
            conn: Mutex::new(conn),
            readers: readers.into_iter().map(Mutex::new).collect(),
            next_reader: AtomicUsize::new(0),
            path,
            journal_gen: std::sync::atomic::AtomicU64::new(0),
            lifetime_cache: Mutex::new(None),
            purging: Mutex::new(()),
            dup_dirty: Mutex::new(HashMap::new()),
        }
    }

    /// A read-only connection to the (migrated) database at `path`.
    fn open_reader(path: &Path) -> StoreResult<Connection> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "query_only", true)?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "cache_size", -READER_CACHE_KIB)?;
        conn.pragma_update(None, "mmap_size", MMAP_BYTES)?;
        suggestions::register(&conn)?;
        Ok(conn)
    }

    fn init(mut conn: Connection, path: Option<PathBuf>) -> StoreResult<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut convert = false;
        if path.is_some() {
            // Give space back as scans are replaced (a new database picks this
            // up before its first table; an older one is converted below).
            let auto_vacuum: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
            if auto_vacuum != 2 {
                conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
                let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
                convert = version > 0;
            }
            // WAL keeps readers unblocked while the executor writes journal rows.
            conn.pragma_update(None, "journal_mode", "WAL")?;
            conn.pragma_update(None, "synchronous", "NORMAL")?;
            // Truncate the WAL file after checkpoints instead of keeping its
            // largest size forever.
            conn.pragma_update(None, "journal_size_limit", JOURNAL_LIMIT)?;
            conn.pragma_update(None, "temp_store", "MEMORY")?;
            conn.pragma_update(None, "cache_size", -WRITER_CACHE_KIB)?;
            conn.pragma_update(None, "mmap_size", MMAP_BYTES)?;
        }
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        suggestions::register(&conn)?;
        if let Some(p) = &path {
            backup_before_migrating(&conn, p)?;
        }
        migrations::run(&mut conn)?;
        if convert {
            // One-off rewrite of a database created before auto-vacuum.
            // The rebuilt copy goes to a temporary file, not memory: with
            // temp_store=MEMORY a 200 MB database peaked the app at ~230 MB.
            conn.execute_batch("PRAGMA temp_store = FILE; VACUUM; PRAGMA temp_store = MEMORY;")?;
            tracing::info!("database compacted and switched to incremental auto-vacuum");
        }
        let readers = match &path {
            Some(p) => (0..READERS)
                .map(|_| Self::open_reader(p))
                .collect::<StoreResult<Vec<_>>>()?,
            None => Vec::new(),
        };
        // Opening does only what correctness needs (migrations). Clean-up
        // (rows of replaced scans, free pages) is `maintenance`, which the app
        // runs in the background once its window is up.
        Ok(Self::wrap(conn, readers, path))
    }

    /// Background clean-up, safe to run at any time and from any thread:
    /// finish deleting rows of replaced, cancelled or failed scans (left by
    /// a crash or quit mid-delete), then return free pages to the OS. Each
    /// step holds the writer only briefly.
    pub fn maintenance(&self) {
        let started = std::time::Instant::now();
        match self.scans_purge() {
            Ok(0) => {}
            Ok(rows) => tracing::info!(rows, "rows of old scans deleted"),
            Err(e) => tracing::warn!(error = %e, "old scans not cleaned up"),
        }
        self.compact();
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            "database maintenance done"
        );
    }

    /// Return free pages to the OS and shrink the WAL, if enough is free to
    /// be worth it (a quarter of the file, or 64 MB); otherwise the pages are
    /// simply reused by the next writes. Called after large deletes (a scan
    /// replaced or aborted, history pruned) and by `maintenance`. Frees
    /// pages 16 MB at a time, letting other writes in between.
    pub fn compact(&self) {
        /// Pages freed per step (16 MB with 4 KB pages).
        const STEP: i64 = 4096;
        if self.path.is_none() {
            return;
        }
        let free_pages = |conn: &Connection| -> rusqlite::Result<(i64, i64, i64)> {
            let free: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
            let total: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
            let page: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
            Ok((free, total, page))
        };
        let worth = |(free, total, page): (i64, i64, i64)| {
            free > 0 && (free * 4 >= total || free * page >= 64 * 1024 * 1024)
        };
        let Ok(first) = free_pages(&self.conn()) else {
            return;
        };
        if !worth(first) {
            return;
        }
        let mut freed = false;
        let mut left = first.0;
        loop {
            let conn = self.conn();
            // incremental_vacuum(N) frees pages as it is stepped: run it to
            // the end of this step.
            let res = conn
                .prepare(&format!("PRAGMA incremental_vacuum({STEP})"))
                .and_then(|mut st| {
                    let mut rows = st.query([])?;
                    while rows.next()?.is_some() {}
                    Ok(())
                })
                .and_then(|()| free_pages(&conn));
            drop(conn);
            match res {
                Ok((free, _, _)) => {
                    freed = true;
                    // Done, or other writes free pages as fast as this
                    // returns them: stop, the next compact goes on.
                    if free == 0 || free >= left {
                        break;
                    }
                    left = free;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "compact stopped");
                    break;
                }
            }
            pause_for_writers();
        }
        if freed {
            let conn = self.conn();
            // A reader mid-query holds the checkpoint back: don't keep the
            // writer (and every write) waiting long for it; the next compact
            // catches up.
            let _ = conn.busy_timeout(std::time::Duration::from_millis(200));
            if let Err(e) = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())) {
                tracing::debug!(error = %e, "WAL not truncated");
            }
            let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn schema_version(&self) -> StoreResult<i64> {
        Ok(self
            .read()
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Lock the connection. Keep the guard short-lived.
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        // A poisoned lock means a panic mid-query; the connection itself is
        // still valid (SQLite rolls back the open transaction).
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A connection for queries that only read: a free reader if there is
    /// one, else the next in turn. The writer when there are no readers (an
    /// in-memory database). Keep the guard short-lived, and never take a
    /// second connection while holding one.
    pub(crate) fn read(&self) -> MutexGuard<'_, Connection> {
        if self.readers.is_empty() {
            return self.conn();
        }
        for r in &self.readers {
            match r.try_lock() {
                Ok(g) => return g,
                Err(std::sync::TryLockError::Poisoned(p)) => return p.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
        }
        let i = self.next_reader.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        self.readers[i].lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Between the batches of a long clean-up: give writers waiting for the
/// connection a chance at it. (Releasing the lock isn't enough: the mutex
/// isn't fair, so the batch loop took it straight back and a waiting write
/// sat out the whole delete, 6 s in the scan bench.)
pub(crate) fn pause_for_writers() {
    std::thread::sleep(std::time::Duration::from_millis(3));
}

/// Backups of the database taken before a schema upgrade that are kept.
const BACKUPS_KEPT: usize = 2;

/// Before upgrading an existing database, copy it to
/// `<file>.pre-<new version>.bak` next to it (keeping the newest
/// [`BACKUPS_KEPT`]). Each migration also runs in its own transaction, so a
/// failed one leaves the database at the previous version; the copy is for
/// a migration that succeeds but turns out wrong. Restore by quitting the
/// app and copying the backup over the database file.
fn backup_before_migrating(conn: &Connection, path: &Path) -> StoreResult<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 || version >= migrations::LATEST {
        return Ok(());
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "fileporter.db".into());
    let backup = path.with_file_name(format!("{name}.pre-{}.bak", migrations::LATEST));
    // SAFE: replaces FilePorter's own database backup file
    let _ = std::fs::remove_file(&backup);
    // VACUUM INTO writes a consistent, compact copy (WAL contents included).
    match conn.execute("VACUUM INTO ?1", [backup.to_string_lossy()]) {
        Ok(_) => tracing::info!(
            from = version,
            to = migrations::LATEST,
            "database backed up before upgrade"
        ),
        Err(e) => {
            tracing::warn!(error = %e, "database backup before upgrade failed; upgrading anyway");
            return Ok(());
        }
    }
    prune_backups(path, &name);
    Ok(())
}

/// Keep only the newest [`BACKUPS_KEPT`] `<name>.pre-*.bak` files.
fn prune_backups(path: &Path, name: &str) {
    let Some(dir) = path.parent() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{name}.pre-");
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(&prefix) && n.ends_with(".bak")
        })
        .map(|e| {
            let at = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (at, e.path())
        })
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    for (_, old) in found.into_iter().skip(BACKUPS_KEPT) {
        // SAFE: prunes old backups of FilePorter's own database
        let _ = std::fs::remove_file(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An older database is copied before it's upgraded, and only the newest
    /// two copies are kept.
    #[test]
    fn upgrade_backs_up_the_old_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fileporter.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrations::run_with(&mut conn, &migrations::MIGRATIONS[..3]).unwrap();
            conn.execute("INSERT INTO settings(key, value) VALUES ('k', '1')", [])
                .unwrap();
        }
        for (i, stale) in ["fileporter.db.pre-1.bak", "fileporter.db.pre-2.bak"]
            .iter()
            .enumerate()
        {
            let p = dir.path().join(stale);
            std::fs::write(&p, b"old").unwrap();
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 + i as u64);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), migrations::LATEST);
        let backup = dir
            .path()
            .join(format!("fileporter.db.pre-{}.bak", migrations::LATEST));
        let copy = Connection::open(&backup).unwrap();
        let v: i64 = copy
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 3, "the copy is the database before the upgrade");
        let kept: String = copy
            .query_row("SELECT value FROM settings WHERE key = 'k'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(kept, "1");
        assert!(!dir.path().join("fileporter.db.pre-1.bak").exists());
        assert!(dir.path().join("fileporter.db.pre-2.bak").exists());
        // Opening an up-to-date database takes no copy. (Close both
        // connections first: Windows won't delete an open file.)
        drop(copy);
        drop(store);
        std::fs::remove_file(&backup).unwrap();
        Store::open(&path).unwrap();
        assert!(!backup.exists());
    }

    /// A migration that fails part-way is rolled back whole: the database
    /// stays at the previous version, usable, and opens again later.
    #[test]
    fn failed_migration_leaves_the_database_usable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fileporter.db");
        let mut conn = Connection::open(&path).unwrap();
        migrations::run_with(&mut conn, &migrations::MIGRATIONS[..2]).unwrap();
        conn.execute("INSERT INTO settings(key, value) VALUES ('k', '1')", [])
            .unwrap();
        let broken = [
            migrations::MIGRATIONS[0],
            migrations::MIGRATIONS[1],
            "CREATE TABLE half_done(x); ALTER TABLE files ADD COLUMN y TEXT; SELEC oops;",
        ];
        assert!(migrations::run_with(&mut conn, &broken).is_err());
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
        let half: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'half_done'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(half, 0, "nothing from the failed migration remains");
        drop(conn);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), migrations::LATEST);
        let kept: String = store
            .conn()
            .query_row("SELECT value FROM settings WHERE key = 'k'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(kept, "1");
    }

    /// Migration 0012 on a database with scans in it: the old files indexes
    /// are replaced, the fixed planner statistics are in place (also for the
    /// read-only connections), and the data reads as before.
    #[test]
    fn live_indexes_migration_applies_to_an_existing_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fileporter.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrations::run_with(&mut conn, &migrations::MIGRATIONS[..11]).unwrap();
            conn.execute_batch(
                "INSERT INTO granted_folders(id, path, display_name, granted_at)
                     VALUES ('fld-1', '/x', 'x', '2026-01-01T00:00:00Z');
                 INSERT INTO scans(id, folder_id, operation_id, started_at, status)
                     VALUES ('scan-1', 'fld-1', 'op-1', '2026-01-01T00:00:00Z', 'completed');
                 INSERT INTO files(id, scan_id, rel_path, name, name_key, size_bytes, file_kind,
                                   modified_at)
                     VALUES ('f-1', 'scan-1', 'a/b.txt', 'b.txt', 'b.txt', 5, 'document',
                             '2026-01-01T00:00:00Z'),
                            ('f-2', 'scan-1', 'c.png', 'c.png', 'c.png', 9, 'image', NULL);",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), migrations::LATEST);
        let column = |sql: &str, i: usize| -> Vec<String> {
            let conn = store.read();
            let mut st = conn.prepare(sql).unwrap();
            let v = st
                .query_map([], |r| r.get(i))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            v
        };
        let names = |sql: &str| column(sql, 0);
        let indexes = names(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'files'
               AND name NOT LIKE 'sqlite_%' ORDER BY name",
        );
        assert_eq!(
            indexes,
            [
                "files_live_kind",
                "files_live_modified",
                "files_live_name",
                "files_live_size",
                "files_scan_clone_identity",
                "files_scan_dupes",
                "files_scan_identity",
                "files_scan_path",
                "files_scan_temp"
            ]
        );
        // Every index of these tables has its statistics row.
        let missing = names(
            "SELECT name FROM sqlite_master WHERE type = 'index'
               AND tbl_name IN ('files', 'dup_groups', 'dup_members')
               AND name NOT IN (SELECT idx FROM sqlite_stat1)
               AND name NOT LIKE 'sqlite_autoindex_dup%'",
        );
        assert!(missing.is_empty(), "no statistics for {missing:?}");
        // A reader plans with them: the size page reads the size index.
        let plan = column(
            "EXPLAIN QUERY PLAN SELECT id FROM files fl
             WHERE fl.scan_id = 'scan-1' AND fl.removed_at IS NULL AND fl.size_bytes >= 0
             ORDER BY fl.size_bytes DESC, fl.name_key, fl.id LIMIT 5",
            3,
        );
        assert!(
            plan.iter().any(|l| l.contains("files_live_size")),
            "{plan:?}"
        );
        let page = store
            .files_list(&fp_core::dto::FileListRequest {
                scan_id: "scan-1".into(),
                sort: Some(fp_core::dto::FileSortKey::Modified),
                ..Default::default()
            })
            .unwrap()
            .unwrap();
        let got: Vec<&str> = page.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(got, ["b.txt", "c.png"]);
        assert_eq!(page.total, Some(2));
    }

    #[test]
    fn opens_and_migrates_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("fileporter.db");
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), migrations::LATEST);

        // Reopening is a no-op migration.
        drop(store);
        let again = Store::open(&path).unwrap();
        assert_eq!(again.schema_version().unwrap(), migrations::LATEST);
    }

    #[test]
    fn creates_all_tables() {
        let store = Store::open_in_memory().unwrap();
        let conn = store.conn();
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
        let names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for t in [
            "devices",
            "files",
            "granted_folders",
            "journal",
            "operations",
            "plans",
            "rules",
            "scans",
            "settings",
            "transfer_items",
            "transfer_resume",
            "transfer_resume_done",
            "transfers",
        ] {
            assert!(names.iter().any(|n| n == t), "missing table {t}");
        }
    }
}
