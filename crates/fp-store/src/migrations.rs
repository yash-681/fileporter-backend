use rusqlite::{params, Connection, Transaction};

use crate::{StoreError, StoreResult};

/// Ordered migrations. Never edit a released script; append a new one.
pub(crate) const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_file_name_key.sql"),
    include_str!("../migrations/0003_transfer_error_message.sql"),
    include_str!("../migrations/0004_organise_extras.sql"),
    include_str!("../migrations/0005_slim_indexes.sql"),
    include_str!("../migrations/0006_query_indexes.sql"),
    include_str!("../migrations/0007_duplicate_groups.sql"),
    include_str!("../migrations/0008_transfer_resume.sql"),
    include_str!("../migrations/0009_project_aware_duplicates.sql"),
    include_str!("../migrations/0010_tabs.sql"),
    include_str!("../migrations/0011_frontend_requests.sql"),
    include_str!("../migrations/0012_live_indexes.sql"),
    include_str!("../migrations/0013_plain_windows_paths.sql"),
    // The handoff scripts retain their original names, but follow production
    // 12/13 as merged versions 14/15/16; see reconciliation below.
    include_str!("../migrations/0012_scan_protected_paths.sql"),
    include_str!("../migrations/0013_file_allocations.sql"),
    include_str!("../migrations/0014_apfs_clone_accounting.sql"),
    include_str!("../migrations/0017_storage_index_stats.sql"),
    include_str!("../migrations/0018_junk_cleanup.sql"),
    include_str!("../migrations/0019_junk_index.sql"),
    include_str!("../migrations/0020_protected_paths.sql"),
    include_str!("../migrations/0021_app_sizes.sql"),
];

pub const LATEST: i64 = MIGRATIONS.len() as i64;

pub fn run(conn: &mut Connection) -> StoreResult<()> {
    reconcile_colliding_versions(conn)?;
    run_with(conn, MIGRATIONS)
}

/// Handoff builds used versions 12–14 for a different migration sequence.
/// Recognize complete schema signatures before trusting those version numbers.
fn reconcile_colliding_versions(conn: &mut Connection) -> StoreResult<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !(12..=14).contains(&version) {
        return Ok(());
    }

    let mut markers = Vec::new();
    for (table, column) in [
        ("scans", "skipped_protected_json"),
        ("scans", "skipped_protected_count"),
        ("scans", "allocated_bytes"),
        ("files", "allocated_bytes"),
        ("files", "file_identity"),
        ("files", "hard_link_count"),
        ("files", "private_bytes"),
        ("files", "clone_identity"),
        ("scans", "private_bytes"),
    ] {
        markers.push(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            params![table, column],
            |r| r.get::<_, bool>(0),
        )?);
    }
    let mut indexes = Vec::new();
    for name in [
        "files_live_name",
        "files_live_size",
        "files_live_modified",
        "files_live_kind",
        "dup_groups_rank",
        "dup_groups_totals",
        "files_scan_identity",
        "files_scan_clone_identity",
    ] {
        indexes.push(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = ?1)",
            [name],
            |r| r.get::<_, bool>(0),
        )?);
    }
    let production = indexes[..6].iter().all(|v| *v);
    let no_production = indexes[..6].iter().all(|v| !*v);
    let handoff_level = |level: usize| {
        markers.iter().enumerate().all(|(i, v)| {
            *v == (i < match level {
                0 => 0,
                1 => 2,
                2 => 6,
                _ => 9,
            })
        }) && indexes[6] == (level >= 2)
            && indexes[7] == (level >= 3)
    };

    if production && ((version <= 13 && handoff_level(0)) || (version == 14 && handoff_level(1))) {
        return Ok(());
    }
    let level = (version - 11) as usize;
    if !no_production || !handoff_level(level) {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "ambiguous database schema at version {version}; refusing colliding migrations"
        ))
        .into());
    }

    // Apply the original production migrations, including the Rust data
    // rewrite, and remaining handoff migrations atomically.
    let tx = conn.transaction()?;
    tx.execute_batch(MIGRATIONS[11])?;
    tx.execute_batch(MIGRATIONS[12])?;
    rust_step(13, &tx)?;
    for sql in &MIGRATIONS[(13 + level)..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", LATEST)?;
    tx.commit()?;
    Ok(())
}

/// Apply `migrations` past the current version, each in its own
/// transaction: a failing script is rolled back whole and leaves the
/// database at the previous version.
pub(crate) fn run_with(conn: &mut Connection, migrations: &[&str]) -> StoreResult<()> {
    let latest = migrations.len() as i64;
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current > latest {
        return Err(StoreError::TooNew {
            found: current,
            supported: latest,
        });
    }
    for (i, sql) in migrations.iter().enumerate().skip(current as usize) {
        let version = i as i64 + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        rust_step(version, &tx)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(version, "applied database migration");
    }
    Ok(())
}

/// Data rewrites that SQL can't express, run right after the script of
/// the same version, in its transaction.
fn rust_step(version: i64, tx: &Transaction<'_>) -> StoreResult<()> {
    match version {
        13 => plain_windows_paths(tx),
        _ => Ok(()),
    }
}

/// 0013: rewrite stored absolute paths from the Windows verbatim form
/// (`\\?\C:\x`, `\\?\UNC\srv\share`) to the plain one wherever that
/// means the same path ([`fp_fs::paths::simplify_verbatim_str`]): granted
/// folders, journal and transfer item paths, and path strings inside the
/// JSON columns (settings, rules, transfers' sources, plans). A no-op on
/// databases that never held such paths (every Mac and Linux one).
pub(crate) fn plain_windows_paths(tx: &Transaction<'_>) -> StoreResult<()> {
    use fp_fs::paths::simplify_verbatim_str;
    const PREFIX: &str = r"\\?\";

    // Granted folders. A plain twin that is already granted wins; the
    // verbatim duplicate is revoked (the unique index covers active rows).
    let rows: Vec<(String, String, bool)> = {
        let mut st = tx.prepare(
            "SELECT id, path, revoked_at IS NULL FROM granted_folders WHERE substr(path, 1, 4) = ?1",
        )?;
        let rows = st
            .query_map([PREFIX], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        rows
    };
    for (id, old, active) in rows {
        let new = simplify_verbatim_str(&old);
        if new == old {
            continue;
        }
        let twin = active
            && tx
                .query_row(
                    "SELECT 1 FROM granted_folders WHERE path = ?1 AND revoked_at IS NULL AND id <> ?2",
                    params![new.as_ref(), id],
                    |_| Ok(()),
                )
                .is_ok();
        if twin {
            tx.execute(
                "UPDATE granted_folders SET revoked_at = ?2 WHERE id = ?1",
                params![id, fp_core::time::now()],
            )?;
        } else {
            tx.execute(
                "UPDATE granted_folders SET path = ?2 WHERE id = ?1",
                params![id, new.as_ref()],
            )?;
        }
    }

    // Plain path columns.
    for (table, key, col) in [
        ("journal", "id", "src_path"),
        ("journal", "id", "dst_path"),
        ("transfer_items", "id", "local_path"),
        ("transfer_items", "id", "base_dir"),
    ] {
        let rows: Vec<(rusqlite::types::Value, String)> = {
            let mut st = tx.prepare(&format!(
                "SELECT {key}, {col} FROM {table} WHERE substr({col}, 1, 4) = ?1"
            ))?;
            let rows = st
                .query_map([PREFIX], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            rows
        };
        let mut up = tx.prepare(&format!("UPDATE {table} SET {col} = ?2 WHERE {key} = ?1"))?;
        for (k, old) in rows {
            let new = simplify_verbatim_str(&old);
            if new != old {
                up.execute(params![k, new.as_ref()])?;
            }
        }
    }

    // JSON columns: any string value that is a verbatim path. In JSON text
    // the prefix appears with its backslashes escaped.
    let json_prefix = serde_json::to_string(PREFIX).unwrap_or_default();
    let json_prefix = json_prefix.trim_matches('"');
    for (table, key, col) in [
        ("settings", "key", "value"),
        ("rules", "id", "conditions"),
        ("rules", "id", "action"),
        ("transfers", "id", "source_paths"),
        ("plans", "id", "payload"),
    ] {
        let rows: Vec<(String, String)> = {
            let mut st = tx.prepare(&format!(
                "SELECT {key}, {col} FROM {table} WHERE instr({col}, ?1) > 0"
            ))?;
            let rows = st
                .query_map([json_prefix], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            rows
        };
        let mut up = tx.prepare(&format!("UPDATE {table} SET {col} = ?2 WHERE {key} = ?1"))?;
        for (k, old) in rows {
            let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&old) else {
                continue;
            };
            if simplify_json(&mut v) {
                up.execute(params![k, v.to_string()])?;
            }
        }
    }
    Ok(())
}

/// Simplify every verbatim path string in `v`. `true` if anything changed.
fn simplify_json(v: &mut serde_json::Value) -> bool {
    use serde_json::Value;
    match v {
        Value::String(s) => match fp_fs::paths::simplify_verbatim_str(s) {
            std::borrow::Cow::Owned(new) => {
                *s = new;
                true
            }
            std::borrow::Cow::Borrowed(new) if new.len() != s.len() => {
                *s = new.to_string();
                true
            }
            std::borrow::Cow::Borrowed(_) => false,
        },
        Value::Array(a) => a.iter_mut().fold(false, |acc, x| simplify_json(x) | acc),
        Value::Object(o) => o.values_mut().fold(false, |acc, x| simplify_json(x) | acc),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    fn seed_path(conn: &Connection) {
        conn.execute(
            r"INSERT INTO granted_folders(id, path, display_name, granted_at)
              VALUES ('f', '\\?\C:\Users\Name', 'Name', 't')",
            [],
        )
        .unwrap();
    }

    fn assert_upgraded(conn: &Connection) {
        assert_eq!(version(conn), LATEST);
        let path: String = conn
            .query_row("SELECT path FROM granted_folders WHERE id = 'f'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(path, r"C:\Users\Name");
        conn.prepare("SELECT skipped_protected_json, skipped_protected_count, allocated_bytes, private_bytes FROM scans").unwrap();
        conn.prepare("SELECT allocated_bytes, file_identity, hard_link_count, private_bytes, clone_identity FROM files").unwrap();
        for index in [
            "files_live_name",
            "dup_groups_rank",
            "files_scan_identity",
            "files_scan_clone_identity",
        ] {
            let present: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = ?1)",
                    [index],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(present, "missing {index}");
        }
    }

    #[test]
    fn production_13_upgrades_without_rewriting_its_paths_again() {
        let mut conn = Connection::open_in_memory().unwrap();
        run_with(&mut conn, &MIGRATIONS[..13]).unwrap();
        seed_path(&conn);
        run(&mut conn).unwrap();
        assert_eq!(version(&conn), LATEST);
        // Production 13 already ran its rewrite; upgrading must not repeat it.
        let path: String = conn
            .query_row("SELECT path FROM granted_folders WHERE id = 'f'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(path, r"\\?\C:\Users\Name");
        conn.prepare("SELECT skipped_protected_json, allocated_bytes, private_bytes FROM scans")
            .unwrap();
    }

    #[test]
    fn handoff_versions_upgrade_both_lineages() {
        for level in 1..=3 {
            let mut conn = Connection::open_in_memory().unwrap();
            run_with(&mut conn, &MIGRATIONS[..11]).unwrap();
            seed_path(&conn);
            for sql in &MIGRATIONS[13..13 + level] {
                conn.execute_batch(sql).unwrap();
            }
            conn.execute_batch(
                "INSERT INTO scans(id, folder_id, operation_id, started_at, status, skipped_protected_json, skipped_protected_count)
                 VALUES ('s', 'f', 'op', 't', 'completed', '[\"kept\"]', 1);
                 INSERT INTO files(id, scan_id, rel_path, name, name_key, size_bytes, file_kind)
                 VALUES ('file', 's', 'a', 'a', 'a', 5, 'other');",
            ).unwrap();
            if level >= 2 {
                conn.execute_batch("UPDATE files SET allocated_bytes = 12, file_identity = 'identity', hard_link_count = 1").unwrap();
            }
            if level >= 3 {
                conn.execute_batch("UPDATE files SET private_bytes = 7, clone_identity = 'clone'")
                    .unwrap();
            }
            conn.pragma_update(None, "user_version", 11 + level as i64)
                .unwrap();
            run(&mut conn).unwrap();
            assert_upgraded(&conn);
            let protected: (String, i64) = conn.query_row(
                "SELECT skipped_protected_json, skipped_protected_count FROM scans WHERE id = 's'",
                [], |r| Ok((r.get(0)?, r.get(1)?)),
            ).unwrap();
            assert_eq!(protected, ("[\"kept\"]".into(), 1));
            let file: (Option<i64>, Option<i64>) = conn
                .query_row(
                    "SELECT allocated_bytes, private_bytes FROM files WHERE id = 'file'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                file,
                (
                    if level >= 2 { Some(12) } else { None },
                    if level >= 3 { Some(7) } else { None }
                )
            );
            run(&mut conn).unwrap();
        }
    }

    #[test]
    fn interrupted_merged_upgrades_resume() {
        for count in 14..=16 {
            let mut conn = Connection::open_in_memory().unwrap();
            run_with(&mut conn, &MIGRATIONS[..count]).unwrap();
            run(&mut conn).unwrap();
            assert_eq!(version(&conn), LATEST);
        }
    }

    #[test]
    fn ambiguous_colliding_schema_is_rejected_without_changes() {
        let mut conn = Connection::open_in_memory().unwrap();
        run_with(&mut conn, &MIGRATIONS[..12]).unwrap();
        conn.execute_batch("ALTER TABLE scans ADD COLUMN skipped_protected_json TEXT")
            .unwrap();
        let err = run(&mut conn).unwrap_err();
        assert!(err.to_string().contains("ambiguous database schema"));
        assert_eq!(version(&conn), 12);
    }

    #[test]
    fn failed_handoff_reconciliation_rolls_back() {
        let mut conn = Connection::open_in_memory().unwrap();
        run_with(&mut conn, &MIGRATIONS[..11]).unwrap();
        conn.execute_batch(MIGRATIONS[13]).unwrap();
        conn.pragma_update(None, "user_version", 12).unwrap();
        // A damaged base schema makes production 12 fail after creating indexes.
        conn.execute_batch("DROP TABLE dup_groups").unwrap();
        assert!(run(&mut conn).is_err());
        assert_eq!(version(&conn), 12);
        let present: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'files_live_name')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!present);
    }

    #[test]
    fn refuses_newer_schema() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", LATEST + 1)
            .unwrap();
        assert!(matches!(run(&mut conn), Err(StoreError::TooNew { .. })));
    }
}

#[cfg(test)]
mod windows_paths_tests {
    use super::*;

    /// A database at version 12 holding paths the way older Windows builds
    /// stored them, migrated to 13.
    #[test]
    fn verbatim_windows_paths_become_plain() {
        let mut conn = Connection::open_in_memory().unwrap();
        run_with(&mut conn, &MIGRATIONS[..12]).unwrap();
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        conn.execute_batch(&format!(
            r#"
            INSERT INTO granted_folders(id, path, display_name, granted_at) VALUES
                ('fld-1', '\\?\C:\Users\Your Name\Downloads', 'Downloads', 't'),
                ('fld-2', '\\?\UNC\nas\share\Photos', 'Photos', 't'),
                ('fld-3', '\\?\D:\Work', 'Work', 't'),
                ('fld-4', 'D:\Work', 'Work', 't'),
                ('fld-5', '{long}', 'Long', 't'),
                ('fld-6', '/Users/you/Documents', 'Documents', 't');
            INSERT INTO operations(id, kind, title, status, started_at) VALUES ('op-1', 'categorize', 'x', 'completed', 't');
            INSERT INTO journal(operation_id, seq, action, src_path, dst_path, size_bytes, status) VALUES
                ('op-1', 0, 'move', '\\?\C:\Users\Your Name\Downloads\a.pdf', '\\?\C:\Users\Your Name\Downloads\Documents\a.pdf', 1, 'done'),
                ('op-1', 1, 'trash', '\\?\C:\Users\Your Name\Downloads\con\b.txt', NULL, 1, 'done');
            INSERT INTO settings(key, value) VALUES
                ('duplicateExclusions', '{{"folders":["\\\\?\\C:\\Users\\Your Name\\Downloads\\old","code/old"],"patterns":["*.tf"]}}'),
                ('pathDisplayMode', '"full"');
            "#
        ))
        .unwrap();
        // Applying 0013 runs the rewrite.
        run(&mut conn).unwrap();

        let path = |id: &str| -> (String, bool) {
            conn.query_row(
                "SELECT path, revoked_at IS NULL FROM granted_folders WHERE id = ?1",
                [id],
                |r| Ok((r.get(0).unwrap(), r.get(1).unwrap())),
            )
            .unwrap()
        };
        assert_eq!(
            path("fld-1"),
            (r"C:\Users\Your Name\Downloads".into(), true)
        );
        assert_eq!(path("fld-2"), (r"\\nas\share\Photos".into(), true));
        // Same folder granted twice (verbatim and plain): one grant stays.
        assert!(!path("fld-3").1, "the verbatim duplicate is revoked");
        assert_eq!(path("fld-4"), (r"D:\Work".into(), true));
        // Too long for the plain form: kept.
        assert_eq!(path("fld-5"), (long.clone(), true));
        assert_eq!(path("fld-6"), ("/Users/you/Documents".into(), true));

        let journal: Vec<(String, Option<String>)> = conn
            .prepare("SELECT src_path, dst_path FROM journal ORDER BY seq")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            journal[0],
            (
                r"C:\Users\Your Name\Downloads\a.pdf".into(),
                Some(r"C:\Users\Your Name\Downloads\Documents\a.pdf".into())
            )
        );
        // A reserved name (`con`) means something else without the prefix.
        assert_eq!(journal[1].0, r"\\?\C:\Users\Your Name\Downloads\con\b.txt");

        let ex: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'duplicateExclusions'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ex: serde_json::Value = serde_json::from_str(&ex).unwrap();
        assert_eq!(
            ex["folders"],
            serde_json::json!([r"C:\Users\Your Name\Downloads\old", "code/old"])
        );
        let mode: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'pathDisplayMode'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mode, r#""full""#);
    }

    #[test]
    fn json_strings_are_simplified_recursively() {
        let mut v = serde_json::json!({
            "a": [r"\\?\C:\x", {"b": r"\\?\UNC\s\h\y"}],
            "c": "plain",
            "d": 3
        });
        assert!(simplify_json(&mut v));
        assert_eq!(
            v,
            serde_json::json!({"a": [r"C:\x", {"b": r"\\s\h\y"}], "c": "plain", "d": 3})
        );
        assert!(!simplify_json(&mut v));
    }
}
