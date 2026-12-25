//! Junk-cleanup plans, operations and the per-item journal.

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Row};

use crate::{Store, StoreResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JunkPlanRow {
    pub id: String,
    pub created_at: String,
    pub expires_at: String,
    /// open | applied
    pub status: String,
    pub payload: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JunkItemRow {
    pub op_id: String,
    pub seq: u32,
    pub rule_id: String,
    pub root: String,
    pub src: String,
    /// quarantine | trash | tool
    pub mode: String,
    pub bytes: u64,
    /// pending | quarantined | trashed | tool_done | skipped | failed | restored | purged
    pub state: String,
    pub dest: Option<String>,
    pub quarantine_expires_at: Option<String>,
    pub note: Option<String>,
}

/// The last measured size of an app or of something that belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSizeRow {
    pub bytes: u64,
    /// What the app looked like when it was measured; empty when only the age counts.
    pub fingerprint: String,
    /// Unix seconds.
    pub measured_at: i64,
}

const ITEM_COLS: &str =
    "op_id, seq, rule_id, root, src, mode, bytes, state, dest, quarantine_expires_at, note";

fn item(r: &Row<'_>) -> rusqlite::Result<JunkItemRow> {
    Ok(JunkItemRow {
        op_id: r.get(0)?,
        seq: r.get(1)?,
        rule_id: r.get(2)?,
        root: r.get(3)?,
        src: r.get(4)?,
        mode: r.get(5)?,
        bytes: u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
        state: r.get(7)?,
        dest: r.get(8)?,
        quarantine_expires_at: r.get(9)?,
        note: r.get(10)?,
    })
}

impl Store {
    pub fn junk_plan_insert(&self, p: &JunkPlanRow) -> StoreResult<()> {
        self.conn().execute(
            "INSERT INTO junk_plans(id, created_at, expires_at, status, payload) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![p.id, p.created_at, p.expires_at, p.status, p.payload],
        )?;
        Ok(())
    }

    pub fn junk_plan_get(&self, id: &str) -> StoreResult<Option<JunkPlanRow>> {
        Ok(self
            .read()
            .query_row(
                "SELECT id, created_at, expires_at, status, payload FROM junk_plans WHERE id = ?1",
                params![id],
                |r| {
                    Ok(JunkPlanRow {
                        id: r.get(0)?,
                        created_at: r.get(1)?,
                        expires_at: r.get(2)?,
                        status: r.get(3)?,
                        payload: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Mark an open plan applied. False if it was not open (already applied).
    pub fn junk_plan_mark_applied(&self, id: &str) -> StoreResult<bool> {
        let n = self.conn().execute(
            "UPDATE junk_plans SET status = 'applied' WHERE id = ?1 AND status = 'open'",
            params![id],
        )?;
        Ok(n == 1)
    }

    /// Drop open plans that expired before `now`.
    pub fn junk_plans_prune(&self, now: &str) -> StoreResult<usize> {
        Ok(self.conn().execute(
            "DELETE FROM junk_plans WHERE status = 'open' AND expires_at < ?1",
            params![now],
        )?)
    }

    pub fn junk_op_create(&self, op_id: &str, plan_id: &str, now: &str) -> StoreResult<()> {
        self.conn().execute(
            "INSERT INTO junk_ops(id, plan_id, created_at) VALUES (?1, ?2, ?3)",
            params![op_id, plan_id, now],
        )?;
        Ok(())
    }

    pub fn junk_op_finish(&self, op_id: &str, now: &str) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE junk_ops SET finished_at = ?2 WHERE id = ?1",
            params![op_id, now],
        )?;
        Ok(())
    }

    pub fn junk_op_exists(&self, op_id: &str) -> StoreResult<bool> {
        Ok(self
            .read()
            .query_row(
                "SELECT 1 FROM junk_ops WHERE id = ?1",
                params![op_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Journal an item before acting on it.
    pub fn junk_item_insert(&self, i: &JunkItemRow) -> StoreResult<()> {
        self.conn().execute(
            &format!(
                "INSERT INTO junk_items({ITEM_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)"
            ),
            params![
                i.op_id,
                i.seq,
                i.rule_id,
                i.root,
                i.src,
                i.mode,
                i64::try_from(i.bytes).unwrap_or(i64::MAX),
                i.state,
                i.dest,
                i.quarantine_expires_at,
                i.note
            ],
        )?;
        Ok(())
    }

    pub fn junk_item_set(
        &self,
        op_id: &str,
        seq: u32,
        state: &str,
        dest: Option<&str>,
        expires_at: Option<&str>,
        note: Option<&str>,
    ) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE junk_items SET state = ?3, dest = COALESCE(?4, dest),
                    quarantine_expires_at = ?5, note = ?6
             WHERE op_id = ?1 AND seq = ?2",
            params![op_id, seq, state, dest, expires_at, note],
        )?;
        Ok(())
    }

    pub fn junk_items_for_op(&self, op_id: &str) -> StoreResult<Vec<JunkItemRow>> {
        let conn = self.read();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM junk_items WHERE op_id = ?1 ORDER BY seq"
        ))?;
        let rows = stmt
            .query_map(params![op_id], item)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Quarantined items whose undo window has ended.
    pub fn junk_items_due(&self, now: &str) -> StoreResult<Vec<JunkItemRow>> {
        let conn = self.read();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM junk_items
             WHERE state = 'quarantined' AND quarantine_expires_at <= ?1
             ORDER BY quarantine_expires_at, op_id, seq"
        ))?;
        let rows = stmt
            .query_map(params![now], item)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Items left `pending` (a crash between journal and action).
    pub fn junk_items_pending(&self) -> StoreResult<Vec<JunkItemRow>> {
        let conn = self.read();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM junk_items WHERE state = 'pending' ORDER BY op_id, seq"
        ))?;
        let rows = stmt.query_map([], item)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Quarantined bytes still within their undo window.
    pub fn junk_quarantined_bytes(&self) -> StoreResult<u64> {
        let n: i64 = self.read().query_row(
            "SELECT COALESCE(SUM(bytes), 0) FROM junk_items WHERE state = 'quarantined'",
            [],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

// ---- computer-wide junk index ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JunkIndexRow {
    pub rule_id: String,
    pub root: String,
    pub status: String,
    pub total_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u32,
    pub candidate_count: u32,
    pub access_denied: bool,
    /// JSON array of strings.
    pub notes: String,
    pub fingerprint: String,
    pub measured_at: String,
    pub stale: bool,
    pub schema_version: u32,
}

const PREFS_KEY: &str = "junk_prefs";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct JunkPrefs {
    /// Tell the person when junk has piled up. Off by default.
    #[serde(default)]
    pub nudge_enabled: bool,
}

impl Store {
    pub fn junk_index_put(&self, r: &JunkIndexRow) -> StoreResult<()> {
        self.conn().execute(
            "INSERT INTO junk_index(rule_id, root, status, total_bytes, reclaimable_bytes, file_count,
                 candidate_count, access_denied, notes, fingerprint, measured_at, stale, schema_version)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
             ON CONFLICT(rule_id) DO UPDATE SET
                 root=?2, status=?3, total_bytes=?4, reclaimable_bytes=?5, file_count=?6,
                 candidate_count=?7, access_denied=?8, notes=?9, fingerprint=?10,
                 measured_at=?11, stale=?12, schema_version=?13",
            params![
                r.rule_id, r.root, r.status,
                i64::try_from(r.total_bytes).unwrap_or(i64::MAX),
                i64::try_from(r.reclaimable_bytes).unwrap_or(i64::MAX),
                r.file_count, r.candidate_count, r.access_denied, r.notes, r.fingerprint,
                r.measured_at, r.stale, r.schema_version
            ],
        )?;
        Ok(())
    }

    /// Every remembered app size, by path.
    pub fn app_sizes_all(&self) -> StoreResult<HashMap<String, AppSizeRow>> {
        let conn = self.read();
        let mut stmt =
            conn.prepare("SELECT path, bytes, fingerprint, measured_at FROM app_sizes")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    AppSizeRow {
                        bytes: u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                        fingerprint: r.get(2)?,
                        measured_at: r.get(3)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Remember exactly these sizes: what is no longer installed is forgotten.
    pub fn app_sizes_replace(&self, rows: &[(String, AppSizeRow)]) -> StoreResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM app_sizes", [])?;
        {
            let mut put = tx.prepare(
                "INSERT OR REPLACE INTO app_sizes(path, bytes, fingerprint, measured_at) VALUES (?1,?2,?3,?4)",
            )?;
            for (path, r) in rows {
                put.execute(params![
                    path,
                    i64::try_from(r.bytes).unwrap_or(i64::MAX),
                    r.fingerprint,
                    r.measured_at
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn junk_index_all(&self) -> StoreResult<Vec<JunkIndexRow>> {
        let conn = self.read();
        let mut stmt = conn.prepare(
            "SELECT rule_id, root, status, total_bytes, reclaimable_bytes, file_count, candidate_count,
                    access_denied, notes, fingerprint, measured_at, stale, schema_version
             FROM junk_index ORDER BY rule_id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(JunkIndexRow {
                    rule_id: r.get(0)?,
                    root: r.get(1)?,
                    status: r.get(2)?,
                    total_bytes: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                    reclaimable_bytes: u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                    file_count: r.get(5)?,
                    candidate_count: r.get(6)?,
                    access_denied: r.get(7)?,
                    notes: r.get(8)?,
                    fingerprint: r.get(9)?,
                    measured_at: r.get(10)?,
                    stale: r.get(11)?,
                    schema_version: r.get(12)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Mark these rules' rows stale (the watcher saw a change under them).
    pub fn junk_index_mark_stale(&self, rule_ids: &[String]) -> StoreResult<usize> {
        let conn = self.conn();
        let mut n = 0;
        for id in rule_ids {
            n += conn.execute(
                "UPDATE junk_index SET stale = 1 WHERE rule_id = ?1",
                params![id],
            )?;
        }
        Ok(n)
    }

    pub fn junk_index_mark_all_stale(&self) -> StoreResult<usize> {
        Ok(self.conn().execute("UPDATE junk_index SET stale = 1", [])?)
    }

    /// Forget rows for rules that no longer exist.
    pub fn junk_index_retain(&self, keep: &[String]) -> StoreResult<usize> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT rule_id FROM junk_index")?;
        let all: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut n = 0;
        for id in all.iter().filter(|id| !keep.contains(id)) {
            n += conn.execute("DELETE FROM junk_index WHERE rule_id = ?1", params![id])?;
        }
        Ok(n)
    }

    /// Paths the user protected, oldest first.
    pub fn protected_paths_list(&self) -> StoreResult<Vec<(String, String)>> {
        let conn = self.read();
        let mut stmt =
            conn.prepare("SELECT path, added_at FROM protected_paths ORDER BY added_at, path")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Add a protected path. False when it was already there.
    pub fn protected_path_add(&self, path: &str, added_at: &str) -> StoreResult<bool> {
        Ok(self.conn().execute(
            "INSERT OR IGNORE INTO protected_paths(path, added_at) VALUES (?1, ?2)",
            params![path, added_at],
        )? > 0)
    }

    /// Remove a protected path. False when it was not there.
    pub fn protected_path_remove(&self, path: &str) -> StoreResult<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM protected_paths WHERE path = ?1", params![path])?
            > 0)
    }

    pub fn junk_prefs_get(&self) -> StoreResult<JunkPrefs> {
        let raw: Option<String> = self
            .read()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![PREFS_KEY],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    pub fn junk_prefs_set(&self, p: &JunkPrefs) -> StoreResult<()> {
        let json = serde_json::to_string(p).unwrap_or_else(|_| "{}".into());
        self.conn().execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![PREFS_KEY, json],
        )?;
        Ok(())
    }

    /// When the most recent cleanup finished (any kind).
    pub fn junk_last_cleaned_at(&self) -> StoreResult<Option<String>> {
        Ok(self
            .read()
            .query_row("SELECT MAX(finished_at) FROM junk_ops", [], |r| {
                r.get::<_, Option<String>>(0)
            })?)
    }
}

// ---- history and the Optimize record ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JunkOpRow {
    pub id: String,
    pub plan_id: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

/// Items of one operation, grouped by rule, mode and state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JunkOpGroup {
    pub rule_id: String,
    pub mode: String,
    pub state: String,
    /// Items with a recorded destination (a quarantine or Trash location).
    pub with_dest: u32,
    pub count: u32,
    pub bytes: u64,
    /// Earliest end of the undo window among these items.
    pub min_expires: Option<String>,
}

const OPTIMIZE_KEY: &str = "junk_optimize_last";

impl Store {
    /// Newest operations first, and how many exist in all.
    pub fn junk_ops_recent(&self, limit: u32) -> StoreResult<(Vec<JunkOpRow>, u32)> {
        let conn = self.read();
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM junk_ops", [], |r| r.get(0))?;
        let mut stmt = conn.prepare(
            "SELECT id, plan_id, created_at, finished_at FROM junk_ops \
             ORDER BY created_at DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], |r| {
                Ok(JunkOpRow {
                    id: r.get(0)?,
                    plan_id: r.get(1)?,
                    created_at: r.get(2)?,
                    finished_at: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((rows, u32::try_from(total).unwrap_or(u32::MAX)))
    }

    pub fn junk_op_groups(&self, op_id: &str) -> StoreResult<Vec<JunkOpGroup>> {
        let conn = self.read();
        let mut stmt = conn.prepare(
            "SELECT rule_id, mode, state, SUM(dest IS NOT NULL), COUNT(*), SUM(bytes), \
                    MIN(quarantine_expires_at) \
             FROM junk_items WHERE op_id = ?1 GROUP BY rule_id, mode, state \
             ORDER BY SUM(bytes) DESC, rule_id",
        )?;
        let rows = stmt
            .query_map(params![op_id], |r| {
                Ok(JunkOpGroup {
                    rule_id: r.get(0)?,
                    mode: r.get(1)?,
                    state: r.get(2)?,
                    with_dest: u32::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                    count: u32::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                    bytes: u64::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
                    min_expires: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Items still set aside, and when the first one's undo window ends.
    pub fn junk_waiting(&self) -> StoreResult<(u32, Option<String>)> {
        let (n, next): (i64, Option<String>) = self.read().query_row(
            "SELECT COUNT(*), MIN(quarantine_expires_at) FROM junk_items WHERE state = 'quarantined'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((u32::try_from(n).unwrap_or(u32::MAX), next))
    }

    /// The last Optimize result, as the JSON it was stored with.
    pub fn junk_optimize_last_get(&self) -> StoreResult<Option<String>> {
        Ok(self
            .read()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![OPTIMIZE_KEY],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn junk_optimize_last_set(&self, json: &str) -> StoreResult<()> {
        self.conn().execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![OPTIMIZE_KEY, json],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod protected_tests {
    use crate::Store;

    #[test]
    fn protected_paths_add_list_remove() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.protected_paths_list().unwrap().is_empty());
        assert!(s
            .protected_path_add("/a/b", "2026-01-01T00:00:00Z")
            .unwrap());
        assert!(!s
            .protected_path_add("/a/b", "2026-01-02T00:00:00Z")
            .unwrap());
        assert!(s
            .protected_path_add("/a/a", "2026-01-03T00:00:00Z")
            .unwrap());
        let l = s.protected_paths_list().unwrap();
        assert_eq!(
            l.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(),
            ["/a/b", "/a/a"]
        );
        assert_eq!(
            l[0].1, "2026-01-01T00:00:00Z",
            "re-adding keeps the first date"
        );
        assert!(s.protected_path_remove("/a/b").unwrap());
        assert!(!s.protected_path_remove("/a/b").unwrap());
    }
}
