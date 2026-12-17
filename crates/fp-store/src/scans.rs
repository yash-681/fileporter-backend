//! Scan records. Only the latest completed scan of each folder is visible;
//! the one it replaced is marked `replaced` and its rows are deleted in
//! batches afterwards (see `scans_purge`).

use fp_core::dto::{PageRequest, ScanSummary, SkippedProtectedPath};
use fp_core::AppError;
use rusqlite::{params, types::Type, OptionalExtension};

use crate::folders::FolderRecord;
use crate::{Store, StoreResult};

pub type ScanPage = (Vec<ScanSummary>, Option<String>);

const SCAN_SUMMARY_COLS: &str =
    "s.id, s.folder_id, f.display_name, s.files_scanned, s.folders_scanned,
            s.total_bytes, s.finished_at, s.stale_at IS NOT NULL,
            s.changed_since_scan, s.skipped_protected_json,
            s.skipped_protected_count, s.allocated_bytes, s.private_bytes";

fn scan_summary_from_row(r: &rusqlite::Row) -> rusqlite::Result<ScanSummary> {
    let skipped_protected_json: String = r.get(9)?;
    let skipped_protected = serde_json::from_str(&skipped_protected_json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(9, Type::Text, Box::new(e)))?;
    Ok(ScanSummary {
        scan_id: r.get(0)?,
        folder_id: r.get(1)?,
        folder_name: r.get(2)?,
        files_scanned: r.get(3)?,
        folders_scanned: r.get(4)?,
        total_bytes: r.get::<_, i64>(5)? as u64,
        allocated_bytes: r
            .get::<_, Option<i64>>(11)?
            .map(|bytes| bytes.max(0) as u64),
        private_bytes: r
            .get::<_, Option<i64>>(12)?
            .map(|bytes| bytes.max(0) as u64),
        finished_at: r.get(6)?,
        stale: r.get(7)?,
        changed_since_scan: r.get::<_, i64>(8)?.clamp(0, u32::MAX as i64) as u32,
        skipped_protected,
        skipped_protected_count: r.get::<_, i64>(10)?.clamp(0, u32::MAX as i64) as u32,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStatus {
    Running,
    Completed,
    Cancelled,
    Failed,
}

impl ScanStatus {
    fn as_str(self) -> &'static str {
        match self {
            ScanStatus::Running => "running",
            ScanStatus::Completed => "completed",
            ScanStatus::Cancelled => "cancelled",
            ScanStatus::Failed => "failed",
        }
    }
}

/// File rows deleted per transaction when a scan is replaced or aborted.
/// Deleting a row touches every files index at a random place, so a batch
/// costs ~0.1 ms a row: 2,500 rows hold the writer ~200 ms at worst (scan
/// bench, 200K files), where the whole scan in one transaction held it for
/// 3-5 s. Smaller batches cost more in all (5,000: 8 s; 2,500: 12 s, in the
/// background) for a shorter wait.
pub const PURGE_BATCH: usize = 2500;

/// Hashes copied to a rescan per transaction (see `scan_finish`); cheaper
/// per row than a delete.
const CARRY_BATCH: usize = 5000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanCounts {
    pub files: u32,
    pub folders: u32,
    pub bytes: u64,
    pub skipped: u32,
    pub skipped_protected: Vec<SkippedProtectedPath>,
    pub skipped_protected_count: u32,
}

/// A scan joined with its folder, for commands that need the root path.
#[derive(Debug, Clone)]
pub struct ScanRecord {
    pub id: String,
    pub status: String,
    pub folder: FolderRecord,
}

impl Store {
    pub fn scan_create(
        &self,
        scan_id: &str,
        operation_id: &str,
        folder_id: &str,
        include_hidden: bool,
    ) -> StoreResult<()> {
        self.conn().execute(
            "INSERT INTO scans(id, folder_id, operation_id, include_hidden, started_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5, 'running')",
            params![
                scan_id,
                folder_id,
                operation_id,
                include_hidden,
                fp_core::time::now()
            ],
        )?;
        Ok(())
    }

    /// Mark a scan completed, replacing the folder's previous one, and
    /// delete the previous scan's rows. Same as [`Store::scan_finish`]
    /// followed by [`Store::scans_purge`].
    pub fn scan_complete(&self, scan_id: &str, counts: ScanCounts) -> StoreResult<()> {
        self.scan_finish(scan_id, counts)?;
        self.scans_purge()?;
        Ok(())
    }

    /// Mark a scan completed. The folder's previous completed scan becomes
    /// `replaced` in the same short transaction, so exactly one scan of the
    /// folder is visible at any time; its rows are deleted later, a batch at
    /// a time, by [`Store::scans_purge`] (also run at startup, which finishes
    /// a delete cut short by a crash or quit).
    ///
    /// First, a file at the same path with the same size and modified time
    /// as in the previous scan keeps its hashes (incremental hashing: the
    /// next duplicate check doesn't read it again; it still confirms size
    /// and modified time on disk before trusting them). Copied in batches,
    /// between which other writes get in.
    pub fn scan_finish(&self, scan_id: &str, counts: ScanCounts) -> StoreResult<()> {
        let previous: Vec<String> = {
            let conn = self.read();
            let mut stmt = conn.prepare(
                "SELECT id FROM scans WHERE status = 'completed' AND id <> ?1
                   AND folder_id = (SELECT folder_id FROM scans WHERE id = ?1)",
            )?;
            let rows = stmt
                .query_map(params![scan_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        for old in &previous {
            self.carry_hashes(old, scan_id)?;
        }
        let skipped_protected_json = serde_json::to_string(&counts.skipped_protected)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // Clone IDs identify data streams, not all independently allocated
        // metadata or xattrs. Only hard-link deduplication preserves an upper bound.
        let (allocated_bytes, private_bytes) = tx.query_row(
            "SELECT CASE
                WHEN COUNT(*) = COUNT(allocated_bytes)
                 AND COUNT(*) = COUNT(hard_link_count)
                 AND NOT EXISTS (
                    SELECT 1 FROM files
                    WHERE scan_id = ?1 AND hard_link_count > 1 AND file_identity IS NULL
                 )
                THEN (
                     COALESCE((
                         SELECT SUM(allocated_bytes) FROM (
                             SELECT MAX(allocated_bytes) AS allocated_bytes
                             FROM files WHERE scan_id = ?1
                             GROUP BY COALESCE('h:' || file_identity, 'f:' || id)
                         )
                     ), 0)
                )
                ELSE NULL
             END,
             CASE
                WHEN COUNT(*) = COUNT(private_bytes)
                 AND COUNT(*) = COUNT(hard_link_count)
                 AND NOT EXISTS (
                    SELECT 1 FROM files f
                    WHERE f.scan_id = ?1 AND f.hard_link_count > 1
                      AND (f.file_identity IS NULL OR f.hard_link_count > (
                          SELECT COUNT(*) FROM files linked
                          WHERE linked.scan_id = f.scan_id
                            AND linked.file_identity = f.file_identity
                      ))
                 )
                THEN (
                    SELECT COALESCE(SUM(private_bytes), 0) FROM (
                        SELECT MAX(private_bytes) AS private_bytes
                        FROM files WHERE scan_id = ?1
                        GROUP BY COALESCE('h:' || file_identity, 'f:' || id)
                    )
                )
                ELSE NULL
             END
             FROM files WHERE scan_id = ?1",
            params![scan_id],
            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?)),
        )?;
        tx.execute(
            "UPDATE scans SET status = 'completed', finished_at = ?2, files_scanned = ?3,
                    folders_scanned = ?4, total_bytes = ?5, skipped_entries = ?6,
                    skipped_protected_json = ?7, skipped_protected_count = ?8,
                    allocated_bytes = ?9, private_bytes = ?10
             WHERE id = ?1",
            params![
                scan_id,
                fp_core::time::now(),
                counts.files,
                counts.folders,
                counts.bytes as i64,
                counts.skipped,
                skipped_protected_json,
                counts.skipped_protected_count,
                allocated_bytes,
                private_bytes
            ],
        )?;
        tx.execute(
            "UPDATE scans SET status = 'replaced'
             WHERE folder_id = (SELECT folder_id FROM scans WHERE id = ?1) AND id <> ?1
               AND status = 'completed'",
            params![scan_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Copy hashes from scan `old` to the matching files of `new` (see
    /// [`Store::scan_finish`]): read a batch from a reader, write it in one
    /// short transaction.
    fn carry_hashes(&self, old: &str, new: &str) -> StoreResult<()> {
        type Hashed = (
            String,
            i64,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let mut after = String::new();
        loop {
            let batch: Vec<Hashed> = {
                let conn = self.read();
                let mut stmt = conn.prepare_cached(
                    "SELECT rel_path, size_bytes, modified_at, content_hash, hashed_at, partial_hash
                     FROM files
                     WHERE scan_id = ?1 AND rel_path > ?2 AND removed_at IS NULL
                       AND modified_at IS NOT NULL
                       AND (content_hash IS NOT NULL OR partial_hash IS NOT NULL)
                     ORDER BY rel_path LIMIT ?3",
                )?;
                let rows = stmt
                    .query_map(params![old, after, CARRY_BATCH as i64], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            };
            let Some(last) = batch.last() else {
                return Ok(());
            };
            after = last.0.clone();
            {
                let mut conn = self.conn();
                let tx = conn.transaction()?;
                {
                    let mut stmt = tx.prepare_cached(
                        "UPDATE files SET content_hash = ?5, hashed_at = ?6, partial_hash = ?7
                         WHERE scan_id = ?1 AND rel_path = ?2 AND size_bytes = ?3
                           AND modified_at = ?4 AND removed_at IS NULL",
                    )?;
                    for (rel, size, modified, full, at, partial) in &batch {
                        stmt.execute(params![new, rel, size, modified, full, at, partial])?;
                    }
                }
                tx.commit()?;
            }
            if batch.len() < CARRY_BATCH {
                return Ok(());
            }
            crate::pause_for_writers();
        }
    }

    /// Mark a scan cancelled or failed, then delete its partial file rows.
    pub fn scan_abort(&self, scan_id: &str, status: ScanStatus) -> StoreResult<()> {
        self.scan_mark_aborted(scan_id, status)?;
        self.scans_purge()?;
        Ok(())
    }

    /// Mark a scan cancelled or failed. Its rows are no longer visible and
    /// are deleted by the next [`Store::scans_purge`].
    pub fn scan_mark_aborted(&self, scan_id: &str, status: ScanStatus) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE scans SET status = ?2, finished_at = ?3 WHERE id = ?1",
            params![scan_id, status.as_str(), fp_core::time::now()],
        )?;
        Ok(())
    }

    /// Delete the rows of replaced, cancelled and failed scans, at most
    /// [`PURGE_BATCH`] files per transaction, so other writes (hash results,
    /// the watcher, transfers) wait for one batch at most instead of the
    /// whole delete. A replaced scan's own row goes last, with its derived
    /// duplicate rows; cancelled and failed scans keep theirs (history).
    /// Returns how many rows were deleted. If another call is already
    /// purging, returns 0 at once: that call picks up new work as it goes.
    pub fn scans_purge(&self) -> StoreResult<usize> {
        let Ok(_guard) = self.purging.try_lock() else {
            return Ok(0);
        };
        let mut deleted = 0;
        let mut done = std::collections::HashSet::new();
        loop {
            // Next scan with something left to delete.
            let next: Option<(String, String)> = self
                .read()
                .query_row(
                    "SELECT s.id, s.status FROM scans s
                     WHERE s.status = 'replaced'
                        OR (s.status IN ('cancelled', 'failed')
                            AND EXISTS (SELECT 1 FROM files f WHERE f.scan_id = s.id))
                     ORDER BY s.rowid LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((id, status)) = next else { break };
            if !done.insert(id.clone()) {
                // Rows came back while deleting (shouldn't happen): leave
                // them to the next purge rather than loop.
                tracing::warn!("old scan rows not all deleted");
                break;
            }
            deleted += self.purge_scan(&id, status == "replaced")?;
        }
        drop(_guard);
        if deleted > 0 {
            self.compact();
        }
        Ok(deleted)
    }

    /// Delete one scan's files (and, with `whole`, its derived duplicate
    /// rows and the scan itself), a batch per transaction.
    fn purge_scan(&self, scan_id: &str, whole: bool) -> StoreResult<usize> {
        let mut deleted = 0;
        let batch = |sql: &str| -> StoreResult<usize> {
            let n = self
                .conn()
                .execute(sql, params![scan_id, PURGE_BATCH as i64])?;
            crate::pause_for_writers();
            Ok(n)
        };
        loop {
            let n = batch(
                "DELETE FROM files WHERE rowid IN
                   (SELECT rowid FROM files WHERE scan_id = ?1 LIMIT ?2)",
            )?;
            deleted += n;
            if n < PURGE_BATCH {
                break;
            }
        }
        if !whole {
            return Ok(deleted);
        }
        // Derived duplicate rows of the scan (`dupes`), also batched: a big
        // scan has a member row per duplicate file.
        let folders = crate::dupes::folder_set_key(scan_id);
        loop {
            let n = batch(
                "DELETE FROM dup_members WHERE (set_key, group_id, file_id) IN
                   (SELECT set_key, group_id, file_id FROM dup_members
                    WHERE set_key = ?1 LIMIT ?2)",
            )?;
            deleted += n;
            if n < PURGE_BATCH {
                break;
            }
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for sql in [
            "DELETE FROM dup_groups WHERE set_key = ?1",
            "DELETE FROM dup_sets WHERE set_key IN (?1, ?2)",
            "DELETE FROM dup_folder_members WHERE set_key = ?2",
            "DELETE FROM dup_folder_sets WHERE set_key = ?2",
        ] {
            let p: &[&dyn rusqlite::ToSql] = if sql.contains("?2") {
                &[&scan_id, &folders]
            } else {
                &[&scan_id]
            };
            deleted += tx.execute(sql, p)?;
        }
        tx.execute("DELETE FROM scans WHERE id = ?1", params![scan_id])?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Operation ID of a scan of this folder that is still running, if any.
    pub fn scan_running_for(&self, folder_id: &str) -> StoreResult<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT operation_id FROM scans WHERE folder_id = ?1 AND status = 'running' LIMIT 1",
                params![folder_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// At startup: scans left `running` by a crash become `failed`. Their
    /// rows are deleted by the next [`Store::scans_purge`] (the app's
    /// background maintenance), not here, so startup stays quick.
    pub fn scans_reconcile_interrupted(&self) -> StoreResult<usize> {
        Ok(self.conn().execute(
            "UPDATE scans SET status = 'failed', finished_at = ?1 WHERE status = 'running'",
            params![fp_core::time::now()],
        )?)
    }

    /// Whether the folder's latest completed scan included hidden files
    /// (`None` if it has none), so a rescan the user didn't start (watcher,
    /// triggered rules) scans the way the user last did.
    pub fn scan_include_hidden_for(&self, folder_id: &str) -> StoreResult<Option<bool>> {
        Ok(self
            .read()
            .query_row(
                "SELECT include_hidden FROM scans WHERE folder_id = ?1 AND status = 'completed'
                 ORDER BY finished_at DESC, rowid DESC LIMIT 1",
                params![folder_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Scans may have missed filesystem changes while the application was
    /// closed, so completed results must not be presented as current at startup.
    pub fn scans_mark_stale_after_restart(&self) -> StoreResult<usize> {
        Ok(self.conn().execute(
            "UPDATE scans SET stale_at = COALESCE(stale_at, ?1)
             WHERE status = 'completed' AND stale_at IS NULL",
            params![fp_core::time::now()],
        )?)
    }

    /// A scan with its (active) folder, excluding replaced scans and revoked folders.
    pub fn scan_get(&self, scan_id: &str) -> StoreResult<Option<ScanRecord>> {
        Ok(self
            .read()
            .query_row(
                "SELECT s.id, s.status, f.id, f.path, f.display_name, f.granted_at
                 FROM scans s JOIN granted_folders f ON f.id = s.folder_id
                 WHERE s.id = ?1 AND s.status <> 'replaced' AND f.revoked_at IS NULL",
                params![scan_id],
                |r| {
                    Ok(ScanRecord {
                        id: r.get(0)?,
                        status: r.get(1)?,
                        folder: FolderRecord {
                            id: r.get(2)?,
                            path: r.get::<_, String>(3)?.into(),
                            display_name: r.get(4)?,
                            granted_at: r.get(5)?,
                        },
                    })
                },
            )
            .optional()?)
    }

    pub fn scan_summary(&self, scan_id: &str) -> StoreResult<Option<ScanSummary>> {
        self.summary_where("s.id = ?1", params![scan_id])
    }

    /// Most recent completed scan of any active folder (Overview screen).
    pub fn scan_latest(&self) -> StoreResult<Option<ScanSummary>> {
        self.summary_where("1 = 1", params![])
    }

    /// Most recent completed scan of one folder.
    pub fn scan_latest_for(&self, folder_id: &str) -> StoreResult<Option<ScanSummary>> {
        self.summary_where("s.folder_id = ?1", params![folder_id])
    }

    /// The watcher saw `count` changed paths in this folder: mark its
    /// completed and running scans stale. A scan that is still running
    /// may have walked past the change, so it is marked too.
    pub fn scans_mark_changed(&self, folder_id: &str, count: u32) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE scans SET stale_at = COALESCE(stale_at, ?2),
                    changed_since_scan = changed_since_scan + ?3
             WHERE folder_id = ?1 AND status IN ('completed', 'running')",
            params![folder_id, fp_core::time::now(), count],
        )?;
        Ok(())
    }

    /// Monitoring was interrupted or unavailable; no change count is known.
    pub fn scans_mark_unverified(&self, folder_id: &str) -> StoreResult<()> {
        self.scans_mark_changed(folder_id, 0)
    }

    fn summary_where(
        &self,
        cond: &str,
        p: impl rusqlite::Params,
    ) -> StoreResult<Option<ScanSummary>> {
        Ok(self
            .read()
            .query_row(
                &format!(
                    "SELECT {SCAN_SUMMARY_COLS}
                     FROM scans s JOIN granted_folders f ON f.id = s.folder_id
                     WHERE s.status = 'completed' AND f.revoked_at IS NULL AND {cond}
                     ORDER BY s.finished_at DESC, s.rowid DESC LIMIT 1"
                ),
                p,
                scan_summary_from_row,
            )
            .optional()?)
    }

    /// The latest completed scan of every granted (non-revoked) folder,
    /// newest first; a folder never scanned is left out. For Overview's
    /// Recent scans.
    pub fn scans_list(&self, page: &PageRequest) -> StoreResult<Result<ScanPage, AppError>> {
        let offset = match crate::files::parse_cursor(page.cursor.as_deref()) {
            Ok(o) => o,
            Err(e) => return Ok(Err(e)),
        };
        let limit = page.limit.unwrap_or(50).clamp(1, 500);
        let conn = self.read();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SCAN_SUMMARY_COLS}
             FROM scans s JOIN granted_folders f ON f.id = s.folder_id
             WHERE s.status = 'completed' AND f.revoked_at IS NULL
               AND s.id = (
                 SELECT s2.id FROM scans s2
                 WHERE s2.folder_id = s.folder_id AND s2.status = 'completed'
                 ORDER BY s2.finished_at DESC, s2.rowid DESC LIMIT 1
               )
             ORDER BY s.finished_at DESC, s.rowid DESC
             LIMIT ?1 OFFSET ?2"
        ))?;
        let mut items = stmt
            .query_map(
                params![limit as i64 + 1, offset as i64],
                scan_summary_from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let next_cursor = (items.len() > limit as usize).then(|| {
            items.truncate(limit as usize);
            format!("o{}", offset + limit)
        });
        Ok(Ok((items, next_cursor)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_core::dto::{ProtectedFolderSkipReason, SkippedProtectedPath};

    #[test]
    fn protected_path_details_survive_scan_completion() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Home").unwrap();
        s.scan_create("scan-protected", "op", &folder.id, false)
            .unwrap();
        s.scan_complete(
            "scan-protected",
            ScanCounts {
                skipped_protected: vec![SkippedProtectedPath {
                    path: "Documents".into(),
                    reason: ProtectedFolderSkipReason::Tcc,
                }],
                skipped_protected_count: 2,
                ..Default::default()
            },
        )
        .unwrap();

        let summary = s.scan_latest().unwrap().unwrap();
        assert_eq!(
            summary.skipped_protected,
            vec![SkippedProtectedPath {
                path: "Documents".into(),
                reason: ProtectedFolderSkipReason::Tcc,
            }]
        );
        assert_eq!(summary.skipped_protected_count, 2);
    }

    #[test]
    fn changes_mark_the_latest_scan_stale() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Docs").unwrap();
        s.scan_create("scan-1", "op-1", &folder.id, false).unwrap();
        s.scan_complete("scan-1", ScanCounts::default()).unwrap();
        let first = s.scan_latest_for(&folder.id).unwrap().unwrap();
        assert!(!first.stale);
        assert_eq!(first.changed_since_scan, 0);
        s.scans_mark_changed(&folder.id, 3).unwrap();
        s.scans_mark_changed(&folder.id, 2).unwrap();
        let stale = s.scan_latest().unwrap().unwrap();
        assert!(stale.stale);
        assert_eq!(stale.changed_since_scan, 5);
        // A new scan starts fresh.
        s.scan_create("scan-2", "op-2", &folder.id, false).unwrap();
        s.scan_complete("scan-2", ScanCounts::default()).unwrap();
        let fresh = s.scan_latest_for(&folder.id).unwrap().unwrap();
        assert_eq!(fresh.scan_id, "scan-2");
        assert!(!fresh.stale);
        assert!(s.scan_latest_for("folder-x").unwrap().is_none());
    }

    #[test]
    fn scans_list_is_one_newest_row_per_granted_folder() {
        let s = Store::open_in_memory().unwrap();
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let dir_c = tempfile::tempdir().unwrap();
        let a = s.folder_grant(dir_a.path(), "A").unwrap();
        let b = s.folder_grant(dir_b.path(), "B").unwrap();
        let c = s.folder_grant(dir_c.path(), "C (revoked)").unwrap();

        // A has two scans; only the latest should appear.
        s.scan_create("a1", "op-a1", &a.id, false).unwrap();
        s.scan_complete(
            "a1",
            ScanCounts {
                files: 1,
                bytes: 10,
                ..Default::default()
            },
        )
        .unwrap();
        s.scan_create("a2", "op-a2", &a.id, false).unwrap();
        s.scan_complete(
            "a2",
            ScanCounts {
                files: 2,
                bytes: 20,
                ..Default::default()
            },
        )
        .unwrap();

        s.scan_create("b1", "op-b1", &b.id, false).unwrap();
        s.scan_complete(
            "b1",
            ScanCounts {
                files: 3,
                bytes: 30,
                ..Default::default()
            },
        )
        .unwrap();

        // C has a completed scan but is then revoked: it must not appear.
        s.scan_create("c1", "op-c1", &c.id, false).unwrap();
        s.scan_complete(
            "c1",
            ScanCounts {
                files: 4,
                bytes: 40,
                ..Default::default()
            },
        )
        .unwrap();
        s.folder_revoke(&c.id).unwrap();

        let (items, next_cursor) = s.scans_list(&PageRequest::default()).unwrap().unwrap();
        assert!(next_cursor.is_none());
        let ids: Vec<&str> = items.iter().map(|i| i.scan_id.as_str()).collect();
        assert_eq!(ids, vec!["b1", "a2"]);
        assert_eq!(items[1].files_scanned, 2);
        assert_eq!(items[1].total_bytes, 20);

        let (page1, next_cursor) = s
            .scans_list(&PageRequest {
                cursor: None,
                limit: Some(1),
            })
            .unwrap()
            .unwrap();
        assert_eq!(page1.len(), 1);
        assert_eq!(page1[0].scan_id, "b1");
        let cursor = next_cursor.unwrap();
        let (page2, next_cursor) = s
            .scans_list(&PageRequest {
                cursor: Some(cursor),
                limit: Some(1),
            })
            .unwrap()
            .unwrap();
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].scan_id, "a2");
        assert!(next_cursor.is_none());

        assert!(s
            .scans_list(&PageRequest {
                cursor: Some("not-a-cursor".into()),
                limit: None,
            })
            .unwrap()
            .is_err());
    }

    fn rows(prefix: &str, n: usize) -> Vec<fp_fs::scan::ScannedFile> {
        (0..n)
            .map(|i| fp_fs::scan::ScannedFile {
                rel_path: format!("{prefix}/f{i:05}.txt"),
                name: format!("f{i:05}.txt"),
                extension: Some("txt".into()),
                size_bytes: i as u64,
                allocated_bytes: None,
                private_bytes: None,
                clone_identity: None,
                file_identity: None,
                hard_link_count: None,
                created: None,
                modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000)),
                kind: fp_core::dto::FileKind::Document,
                is_hidden: false,
                is_symlink: false,
                is_placeholder: false,
            })
            .collect()
    }

    fn raw_count(path: &std::path::Path, scan: &str) -> i64 {
        rusqlite::Connection::open(path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM files WHERE scan_id = ?1",
                [scan],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The app stops after a new scan replaced the old one but before (or
    /// while) the old rows were deleted: the old scan is never visible
    /// again, and the next start's maintenance deletes what's left. A scan
    /// left running is marked failed at start and its rows go too.
    #[test]
    fn crash_mid_delete_is_cleaned_up_on_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fileporter.db");
        let n = PURGE_BATCH * 2 + 10;
        let old_file;
        {
            let s = Store::open(&path).unwrap();
            let folder = s.folder_grant(dir.path(), "Docs").unwrap();
            s.scan_create("scan-1", "op-1", &folder.id, false).unwrap();
            s.files_insert("scan-1", &rows("a", n)).unwrap();
            s.scan_complete("scan-1", ScanCounts::default()).unwrap();
            old_file = s
                .conn()
                .query_row(
                    "SELECT id FROM files WHERE scan_id = 'scan-1' LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap();
            s.scan_create("scan-2", "op-2", &folder.id, false).unwrap();
            s.files_insert("scan-2", &rows("a", n)).unwrap();
            s.scan_finish("scan-2", ScanCounts::default()).unwrap();
            // One batch deleted, then the app is gone.
            s.conn()
                .execute(
                    "DELETE FROM files WHERE rowid IN
                       (SELECT rowid FROM files WHERE scan_id = 'scan-1' LIMIT ?1)",
                    [PURGE_BATCH as i64],
                )
                .unwrap();
            // Only the new scan is visible, even half-deleted.
            assert_eq!(s.scan_latest().unwrap().unwrap().scan_id, "scan-2");
            assert!(s.scan_get("scan-1").unwrap().is_none());
            assert!(s.file_get(&old_file).unwrap().is_none());
            assert_eq!(s.scans_completed_ids().unwrap(), vec!["scan-2".to_string()]);
            // And a scan that never finished.
            s.scan_create("scan-3", "op-3", &folder.id, false).unwrap();
            s.files_insert("scan-3", &rows("b", 10)).unwrap();
        }
        assert_eq!(raw_count(&path, "scan-1"), (n - PURGE_BATCH) as i64);

        let s = Store::open(&path).unwrap();
        assert_eq!(s.scans_reconcile_interrupted().unwrap(), 1);
        assert_eq!(s.scan_latest().unwrap().unwrap().scan_id, "scan-2");
        s.maintenance();
        assert_eq!(raw_count(&path, "scan-1"), 0);
        assert_eq!(raw_count(&path, "scan-3"), 0);
        assert_eq!(raw_count(&path, "scan-2"), n as i64);
        let left: Vec<String> = {
            let conn = s.conn();
            let mut st = conn
                .prepare("SELECT id || ':' || status FROM scans ORDER BY id")
                .unwrap();
            let v = st
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            v
        };
        assert_eq!(left, vec!["scan-2:completed", "scan-3:failed"]);
        assert_eq!(s.scans_purge().unwrap(), 0, "nothing left to do");
    }

    /// Unchanged files keep their hashes across a rescan, whatever batch
    /// they fall in.
    #[test]
    fn rescan_carries_hashes_of_unchanged_files() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Docs").unwrap();
        let n = CARRY_BATCH + 7;
        s.scan_create("scan-1", "op-1", &folder.id, false).unwrap();
        s.files_insert("scan-1", &rows("a", n)).unwrap();
        s.scan_complete("scan-1", ScanCounts::default()).unwrap();
        s.conn()
            .execute(
                "UPDATE files SET content_hash = 'h' || size_bytes, partial_hash = 'p',
                        hashed_at = 'now'",
                [],
            )
            .unwrap();
        let mut changed = rows("a", n);
        changed[3].size_bytes = 99_999; // edited: no hash carried
        s.scan_create("scan-2", "op-2", &folder.id, false).unwrap();
        s.files_insert("scan-2", &changed).unwrap();
        s.scan_complete("scan-2", ScanCounts::default()).unwrap();
        let (hashed, last): (i64, Option<String>) = s
            .conn()
            .query_row(
                "SELECT COUNT(content_hash),
                        (SELECT content_hash FROM files WHERE scan_id = 'scan-2'
                         ORDER BY rel_path DESC LIMIT 1)
                 FROM files WHERE scan_id = 'scan-2'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(hashed, n as i64 - 1);
        assert_eq!(last, Some(format!("h{}", n - 1)));
        assert_eq!(raw_files(&s, "scan-1"), 0);
    }

    fn raw_files(s: &Store, scan: &str) -> i64 {
        s.conn()
            .query_row(
                "SELECT COUNT(*) FROM files WHERE scan_id = ?1",
                [scan],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn include_hidden_of_the_latest_scan() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Docs").unwrap();
        assert_eq!(s.scan_include_hidden_for(&folder.id).unwrap(), None);
        s.scan_create("scan-1", "op-1", &folder.id, true).unwrap();
        s.scan_complete("scan-1", ScanCounts::default()).unwrap();
        assert_eq!(s.scan_include_hidden_for(&folder.id).unwrap(), Some(true));
        // A running or cancelled scan doesn't count.
        s.scan_create("scan-2", "op-2", &folder.id, false).unwrap();
        assert_eq!(s.scan_include_hidden_for(&folder.id).unwrap(), Some(true));
        s.scan_abort("scan-2", ScanStatus::Cancelled).unwrap();
        assert_eq!(s.scan_include_hidden_for(&folder.id).unwrap(), Some(true));
    }

    /// Timing of a rescan replacing a big scan: `scan_finish` (what the
    /// scan job waits for before reporting completion) and the batched
    /// purge, and the longest single hold of the writer by either. Run:
    /// `FP_BENCH_ROWS=200000 cargo test -p fp-store --release --lib
    /// scan_complete_bench -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn scan_complete_bench() {
        let n: usize = std::env::var("FP_BENCH_ROWS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(200_000);
        // FP_BENCH_OLD=1: the indexes and the single-transaction replace of
        // migration 0011 (before batching), for comparison.
        let old = std::env::var("FP_BENCH_OLD").is_ok_and(|v| v == "1");
        let dir = tempfile::tempdir().unwrap();
        let s = std::sync::Arc::new(Store::open(&dir.path().join("bench.db")).unwrap());
        if old {
            s.conn()
                .execute_batch(
                    "DROP INDEX files_live_name; DROP INDEX files_live_size;
                     DROP INDEX files_live_modified; DROP INDEX files_live_kind;
                     CREATE INDEX files_scan_name_key ON files(scan_id, name_key);
                     CREATE INDEX files_scan_hash ON files(scan_id, size_bytes, content_hash);
                     CREATE INDEX files_scan_modified ON files(scan_id, modified_at)
                         WHERE removed_at IS NULL;
                     CREATE INDEX files_scan_kind ON files(scan_id, file_kind, size_bytes)
                         WHERE removed_at IS NULL;
                     DELETE FROM sqlite_stat1; ANALYZE sqlite_schema;",
                )
                .unwrap();
        }
        let folder = s.folder_grant(dir.path(), "Bench").unwrap();
        // Names, sizes and dates in no particular order (as on a real disk),
        // so deletes hit index pages all over, as they do for real.
        let mut data = rows("deep/folder/name", n);
        for (i, f) in data.iter_mut().enumerate() {
            let x = (i as u64).wrapping_mul(2_654_435_761) % 1_000_003;
            f.name = format!("n{x:07}-{i}.txt");
            f.rel_path = format!("d{}/{}", i % 997, f.name);
            f.size_bytes = x % 50_000;
            f.modified = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(x));
        }
        let mut insert = std::time::Duration::ZERO;
        for (i, id) in ["scan-1", "scan-2"].iter().enumerate() {
            s.scan_create(id, &format!("op-{i}"), &folder.id, false)
                .unwrap();
            let t = std::time::Instant::now();
            for chunk in data.chunks(5000) {
                s.files_insert(id, chunk).unwrap();
            }
            insert = t.elapsed();
            if i == 0 {
                s.scan_complete(id, ScanCounts::default()).unwrap();
                // Half the files hashed, as after a duplicate check.
                s.conn()
                    .execute(
                        "UPDATE files SET content_hash = hex(randomblob(16)), hashed_at = 'x'
                         WHERE size_bytes % 2 = 0",
                        [],
                    )
                    .unwrap();
            }
        }
        // Another writer, as the hash results or the watcher would be:
        // how long does it wait for the writer at worst?
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = {
            let (s, stop) = (s.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut worst = std::time::Duration::ZERO;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let t = std::time::Instant::now();
                    s.conn()
                        .execute("UPDATE settings SET value = value WHERE key = 'none'", [])
                        .unwrap();
                    worst = worst.max(t.elapsed());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                worst
            })
        };
        let t = std::time::Instant::now();
        let (finish, purge, purged) = if old {
            {
                let mut conn = s.conn();
                let tx = conn.transaction().unwrap();
                tx.execute(
                    "UPDATE scans SET status = 'completed', finished_at = 'x' WHERE id = 'scan-2'",
                    [],
                )
                .unwrap();
                tx.execute(
                    "UPDATE files AS n SET content_hash = o.content_hash, hashed_at = o.hashed_at,
                            partial_hash = o.partial_hash
                     FROM (SELECT f.rel_path, f.size_bytes, f.modified_at, f.content_hash,
                                  f.hashed_at, f.partial_hash
                           FROM files f JOIN scans s ON s.id = f.scan_id
                           WHERE s.folder_id = (SELECT folder_id FROM scans WHERE id = ?1)
                             AND s.id <> ?1
                             AND (f.content_hash IS NOT NULL OR f.partial_hash IS NOT NULL)
                             AND f.removed_at IS NULL) AS o
                     WHERE n.scan_id = ?1 AND n.rel_path = o.rel_path
                       AND n.size_bytes = o.size_bytes AND n.modified_at = o.modified_at
                       AND n.removed_at IS NULL",
                    ["scan-2"],
                )
                .unwrap();
                tx.execute("DELETE FROM scans WHERE id = 'scan-1'", [])
                    .unwrap();
                tx.commit().unwrap();
                // The old compact: vacuum to the end, then truncate the WAL.
                conn.execute_batch("PRAGMA incremental_vacuum;").unwrap();
                let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            }
            (t.elapsed(), std::time::Duration::ZERO, n)
        } else {
            s.scan_finish("scan-2", ScanCounts::default()).unwrap();
            let finish = t.elapsed();
            let t = std::time::Instant::now();
            let purged = s.scans_purge().unwrap();
            (finish, t.elapsed(), purged)
        };
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let worst = probe.join().unwrap();
        println!(
            "{n} files: insert (rescan) {insert:?}, scan_finish {finish:?}, \
             purge {purge:?} ({purged} rows), longest wait of another write {worst:?}"
        );
    }

    #[test]
    fn completed_scans_are_stale_after_restart_without_fabricating_changes() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Docs").unwrap();
        s.scan_create("scan-1", "op-1", &folder.id, false).unwrap();
        s.scan_complete("scan-1", ScanCounts::default()).unwrap();

        assert_eq!(s.scans_mark_stale_after_restart().unwrap(), 1);
        let stale = s.scan_latest_for(&folder.id).unwrap().unwrap();
        assert!(stale.stale);
        assert_eq!(stale.changed_since_scan, 0);

        // Reopening repeatedly preserves the first invalidation and does not
        // claim that unknown downtime changes were observed by the watcher.
        assert_eq!(s.scans_mark_stale_after_restart().unwrap(), 0);
        assert_eq!(
            s.scan_latest_for(&folder.id)
                .unwrap()
                .unwrap()
                .changed_since_scan,
            0
        );
    }
}
