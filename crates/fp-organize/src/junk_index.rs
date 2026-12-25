//! The computer-wide junk index: answers "how much junk is there?" from the
//! last measurement and re-measures only what may have changed.
//!
//! A row is reused while it is fresh: not marked stale by the folder watcher,
//! written by this version of the index, younger than [`TTL`], and the rule
//! root's top-level fingerprint is unchanged. Everything else is measured
//! again. Missed changes (the app was closed, or something changed deep
//! below the top level while nothing was watching) are bounded by the TTL.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use fp_core::time;
use fp_core::AppError;
use fp_fs::junk_rules::{self, Rule, RuleEnv};
use fp_fs::junk_scan::{self, ScanConfig, Status};
use fp_store::junk::JunkIndexRow;
use fp_store::Store;

/// Rows older than this are measured again whatever the fingerprint says.
pub const TTL: Duration = Duration::from_secs(7 * 86_400);
/// Bump when the meaning of a row changes; older rows are ignored.
pub const SCHEMA_VERSION: u32 = 1;
/// "Junk has piled up" threshold for the nudge (2 GiB).
pub const NUDGE_BYTES: u64 = 2 << 30;
/// Minimum gap between a cleanup and the next nudge.
pub const NUDGE_GAP: Duration = Duration::from_secs(14 * 86_400);

#[derive(Debug, Clone)]
pub struct Summary {
    pub rule_id: String,
    pub status: Status,
    pub total_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u32,
    pub candidate_count: u32,
    pub access_denied: bool,
    pub notes: Vec<String>,
    pub measured_at: String,
    pub from_cache: bool,
}

fn status_str(s: Status) -> &'static str {
    match s {
        Status::Measured => "measured",
        Status::Partial => "partial",
        Status::Unavailable => "unavailable",
        Status::Cancelled => "cancelled",
    }
}

fn status_parse(s: &str) -> Status {
    match s {
        "measured" => Status::Measured,
        "partial" => Status::Partial,
        _ => Status::Unavailable,
    }
}

fn is_fresh(row: &JunkIndexRow, fp: Option<&str>, now: SystemTime) -> bool {
    !row.stale
        && row.schema_version == SCHEMA_VERSION
        && fp.is_some_and(|f| f == row.fingerprint)
        && time::parse(&row.measured_at)
            .is_some_and(|t| now.duration_since(t).is_ok_and(|age| age < TTL))
}

fn from_row(row: &JunkIndexRow) -> Summary {
    Summary {
        rule_id: row.rule_id.clone(),
        status: status_parse(&row.status),
        total_bytes: row.total_bytes,
        reclaimable_bytes: row.reclaimable_bytes,
        file_count: row.file_count,
        candidate_count: row.candidate_count,
        access_denied: row.access_denied,
        notes: serde_json::from_str(&row.notes).unwrap_or_default(),
        measured_at: row.measured_at.clone(),
        from_cache: true,
    }
}

/// Summaries for `rules`, in order. `force` re-measures everything.
pub fn summaries(
    store: &Store,
    rules: &[Rule],
    env: &RuleEnv,
    now: SystemTime,
    force: bool,
    cancel: &AtomicBool,
) -> Result<Vec<Summary>, AppError> {
    let rows: HashMap<String, JunkIndexRow> = store
        .junk_index_all()?
        .into_iter()
        .map(|r| (r.rule_id.clone(), r))
        .collect();
    let ids: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
    store.junk_index_retain(&ids)?;

    // Fingerprint before measuring: a change during the scan shows up as a
    // mismatch next time rather than being hidden.
    let mut fps: HashMap<&str, Option<String>> = HashMap::new();
    let mut stale: Vec<Rule> = Vec::new();
    for rule in rules {
        let fp = junk_rules::expand_root(rule, env).and_then(|root| junk_scan::fingerprint(&root));
        let fresh = !force
            && rows
                .get(&rule.id)
                .is_some_and(|row| is_fresh(row, fp.as_deref(), now));
        fps.insert(rule.id.as_str(), fp);
        if !fresh {
            stale.push(rule.clone());
        }
    }

    let mut measured: HashMap<String, Summary> = HashMap::new();
    if !stale.is_empty() {
        let report = junk_scan::scan(&ScanConfig {
            rules: &stale,
            env,
            now,
            cancel,
            workers: std::thread::available_parallelism().map_or(4, |n| n.get().min(8)),
        });
        let at = time::to_rfc3339(now);
        for r in report.reports {
            if r.status == Status::Cancelled {
                continue; // never publish a half-finished measurement
            }
            let fingerprint = fps
                .get(r.rule_id.as_str())
                .cloned()
                .flatten()
                .unwrap_or_default();
            let row = JunkIndexRow {
                rule_id: r.rule_id.clone(),
                root: r.root.to_string_lossy().into_owned(),
                status: status_str(r.status).into(),
                total_bytes: r.total_bytes,
                reclaimable_bytes: r.reclaimable_bytes,
                file_count: r.file_count,
                candidate_count: u32::try_from(r.candidates.len()).unwrap_or(u32::MAX),
                access_denied: r.access_denied,
                notes: serde_json::to_string(&r.notes).unwrap_or_else(|_| "[]".into()),
                fingerprint,
                measured_at: at.clone(),
                stale: false,
                schema_version: SCHEMA_VERSION,
            };
            store.junk_index_put(&row)?;
            let mut s = from_row(&row);
            s.from_cache = false;
            measured.insert(r.rule_id, s);
        }
    }

    let rows: HashMap<String, JunkIndexRow> = store
        .junk_index_all()?
        .into_iter()
        .map(|r| (r.rule_id.clone(), r))
        .collect();
    Ok(rules
        .iter()
        .filter_map(|rule| {
            measured
                .remove(&rule.id)
                .or_else(|| rows.get(&rule.id).map(from_row))
        })
        .collect())
}

#[derive(Debug, Clone)]
pub struct IndexStatus {
    pub entries: u32,
    pub stale_count: u32,
    pub oldest_measured_at: Option<String>,
    pub newest_measured_at: Option<String>,
    /// Reclaimable bytes of `safe` rules (what a nudge talks about).
    pub safe_reclaimable_bytes: u64,
    pub last_cleaned_at: Option<String>,
    pub nudge_enabled: bool,
    pub nudge_suggested: bool,
}

pub fn status(store: &Store, rules: &[Rule], now: SystemTime) -> Result<IndexStatus, AppError> {
    let rows = store.junk_index_all()?;
    let safe: std::collections::HashSet<&str> = rules
        .iter()
        .filter(|r| r.risk == junk_rules::Risk::Safe)
        .map(|r| r.id.as_str())
        .collect();
    let safe_bytes = rows
        .iter()
        .filter(|r| safe.contains(r.rule_id.as_str()))
        .map(|r| r.reclaimable_bytes)
        .fold(0u64, u64::saturating_add);
    let stale_count = rows
        .iter()
        .filter(|r| {
            r.stale
                || r.schema_version != SCHEMA_VERSION
                || !time::parse(&r.measured_at)
                    .is_some_and(|t| now.duration_since(t).is_ok_and(|a| a < TTL))
        })
        .count();
    let last_cleaned = store.junk_last_cleaned_at()?;
    let enabled = store.junk_prefs_get()?.nudge_enabled;
    let gap_ok = last_cleaned
        .as_deref()
        .and_then(time::parse)
        .is_none_or(|t| now.duration_since(t).is_ok_and(|d| d >= NUDGE_GAP));
    Ok(IndexStatus {
        entries: u32::try_from(rows.len()).unwrap_or(u32::MAX),
        stale_count: u32::try_from(stale_count).unwrap_or(u32::MAX),
        oldest_measured_at: rows.iter().map(|r| r.measured_at.clone()).min(),
        newest_measured_at: rows.iter().map(|r| r.measured_at.clone()).max(),
        safe_reclaimable_bytes: safe_bytes,
        last_cleaned_at: last_cleaned,
        nudge_enabled: enabled,
        nudge_suggested: enabled && safe_bytes >= NUDGE_BYTES && gap_ok,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_fs::junk_rules::{parse, Platform};
    use std::fs;
    use std::path::{Path, PathBuf};

    struct Fx {
        _t: tempfile::TempDir,
        home: PathBuf,
        env: RuleEnv,
        store: Store,
        rules: Vec<Rule>,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let home = fp_fs::paths::canonicalize(t.path()).unwrap();
        fs::create_dir_all(home.join("Library/Caches/com.a")).unwrap();
        fs::write(home.join("Library/Caches/com.a/f"), vec![1u8; 8000]).unwrap();
        fs::create_dir_all(home.join("Library/Logs")).unwrap();
        fs::write(home.join("Library/Logs/l"), vec![1u8; 3000]).unwrap();
        let rules = parse(
            r#"
[[rule]]
id="caches"
label="C"
root="~/Library/Caches"
risk="safe"
mode="quarantine"
rebuild_note="n"

[[rule]]
id="logs"
label="L"
root="~/Library/Logs"
risk="review"
mode="trash"
rebuild_note="n"
"#,
            Platform::Macos,
        )
        .unwrap();
        let env = RuleEnv {
            home: home.clone(),
            local_appdata: None,
            appdata: None,
            temp: None,
        };
        Fx {
            _t: t,
            home,
            env,
            store: Store::open_in_memory().unwrap(),
            rules,
        }
    }

    fn run(f: &Fx, now: SystemTime, force: bool) -> Vec<Summary> {
        summaries(
            &f.store,
            &f.rules,
            &f.env,
            now,
            force,
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    #[test]
    fn first_run_measures_second_run_uses_the_cache() {
        let f = fx();
        let now = SystemTime::now();
        let a = run(&f, now, false);
        assert!(a.iter().all(|s| !s.from_cache));
        assert_eq!(a.len(), 2);
        let b = run(&f, now + Duration::from_secs(60), false);
        assert!(
            b.iter().all(|s| s.from_cache),
            "unchanged roots come from the index"
        );
        assert_eq!(a[0].total_bytes, b[0].total_bytes);
        assert_eq!(f.store.junk_index_all().unwrap().len(), 2);
    }

    #[test]
    fn top_level_change_remeasures_only_that_rule() {
        let f = fx();
        let now = SystemTime::now();
        run(&f, now, false);
        fs::create_dir_all(f.home.join("Library/Caches/com.new")).unwrap();
        fs::write(f.home.join("Library/Caches/com.new/g"), vec![1u8; 4000]).unwrap();
        let b = run(&f, now + Duration::from_secs(60), false);
        let caches = b.iter().find(|s| s.rule_id == "caches").unwrap();
        let logs = b.iter().find(|s| s.rule_id == "logs").unwrap();
        assert!(!caches.from_cache && logs.from_cache);
        assert!(caches.total_bytes >= 12_000 - 8192);
    }

    #[test]
    fn watcher_staleness_ttl_schema_and_force_all_trigger_remeasure() {
        let f = fx();
        let now = SystemTime::now();
        run(&f, now, false);
        // Watcher marks one rule stale.
        f.store.junk_index_mark_stale(&["logs".into()]).unwrap();
        let b = run(&f, now + Duration::from_secs(5), false);
        assert!(!b.iter().find(|s| s.rule_id == "logs").unwrap().from_cache);
        assert!(b.iter().find(|s| s.rule_id == "caches").unwrap().from_cache);
        // Older than the TTL.
        let c = run(&f, now + TTL + Duration::from_secs(10), false);
        assert!(c.iter().all(|s| !s.from_cache));
        // Old schema version.
        let mut rows = f.store.junk_index_all().unwrap();
        rows[0].schema_version = 0;
        f.store.junk_index_put(&rows[0]).unwrap();
        let d = run(&f, now + TTL + Duration::from_secs(20), false);
        assert!(d.iter().any(|s| !s.from_cache));
        // Force.
        assert!(run(&f, now + TTL + Duration::from_secs(30), true)
            .iter()
            .all(|s| !s.from_cache));
    }

    #[test]
    fn deep_changes_are_caught_by_the_ttl_not_the_fingerprint() {
        let f = fx();
        let now = SystemTime::now();
        fs::create_dir_all(f.home.join("Library/Caches/com.a/sub")).unwrap();
        run(&f, now, false);
        fs::write(
            f.home.join("Library/Caches/com.a/sub/deeper"),
            vec![1u8; 100_000],
        )
        .unwrap();
        let b = run(&f, now + Duration::from_secs(5), false);
        assert!(
            b.iter().all(|s| s.from_cache),
            "no watcher: the top-level fingerprint is unchanged"
        );
        f.store.junk_index_mark_stale(&["caches".into()]).unwrap();
        let c = run(&f, now + Duration::from_secs(10), false);
        let caches = c.iter().find(|s| s.rule_id == "caches").unwrap();
        assert!(!caches.from_cache && caches.total_bytes >= 100_000);
    }

    #[test]
    fn cancelled_scans_publish_nothing_and_removed_rules_are_forgotten() {
        let f = fx();
        let cancel = AtomicBool::new(true);
        let out = summaries(&f.store, &f.rules, &f.env, SystemTime::now(), true, &cancel).unwrap();
        assert!(out.is_empty());
        assert!(f.store.junk_index_all().unwrap().is_empty());
        run(&f, SystemTime::now(), false);
        let only_logs: Vec<Rule> = f.rules.iter().filter(|r| r.id == "logs").cloned().collect();
        summaries(
            &f.store,
            &only_logs,
            &f.env,
            SystemTime::now(),
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(f.store.junk_index_all().unwrap().len(), 1);
    }

    #[test]
    fn missing_roots_are_indexed_as_unavailable() {
        let f = fx();
        fs::remove_dir_all(f.home.join("Library/Logs")).unwrap();
        let a = run(&f, SystemTime::now(), false);
        let logs = a.iter().find(|s| s.rule_id == "logs").unwrap();
        assert_eq!(logs.status, Status::Unavailable);
        // Unavailable rows have no fingerprint, so they are checked again next time.
        assert!(
            !run(&f, SystemTime::now(), false)
                .iter()
                .find(|s| s.rule_id == "logs")
                .unwrap()
                .from_cache
        );
    }

    #[test]
    fn nudge_is_off_by_default_and_needs_enough_junk_and_a_gap() {
        let f = fx();
        let now = SystemTime::now();
        run(&f, now, false);
        let s = status(&f.store, &f.rules, now).unwrap();
        assert!(!s.nudge_enabled && !s.nudge_suggested);
        assert_eq!(s.entries, 2);
        // Enabled but only a few KB of junk: no nudge.
        f.store
            .junk_prefs_set(&fp_store::junk::JunkPrefs {
                nudge_enabled: true,
            })
            .unwrap();
        assert!(!status(&f.store, &f.rules, now).unwrap().nudge_suggested);
        // Pretend a lot of safe junk piled up.
        let mut rows = f.store.junk_index_all().unwrap();
        for r in rows.iter_mut().filter(|r| r.rule_id == "caches") {
            r.reclaimable_bytes = NUDGE_BYTES + 1;
            f.store.junk_index_put(r).unwrap();
        }
        assert!(status(&f.store, &f.rules, now).unwrap().nudge_suggested);
        // A cleanup just finished: wait out the gap.
        f.store
            .junk_op_create("o", "p", &time::to_rfc3339(now))
            .unwrap();
        f.store.junk_op_finish("o", &time::to_rfc3339(now)).unwrap();
        assert!(
            !status(&f.store, &f.rules, now + Duration::from_secs(3600))
                .unwrap()
                .nudge_suggested
        );
        assert!(
            status(&f.store, &f.rules, now + NUDGE_GAP + Duration::from_secs(1))
                .unwrap()
                .nudge_suggested
        );
        // Review-risk junk never counts toward the nudge.
        for r in rows.iter_mut().filter(|r| r.rule_id == "logs") {
            r.reclaimable_bytes = 10 * NUDGE_BYTES;
            f.store.junk_index_put(r).unwrap();
        }
        let s = status(&f.store, &f.rules, now).unwrap();
        assert_eq!(s.safe_reclaimable_bytes, NUDGE_BYTES + 1);
    }

    #[test]
    fn fingerprint_changes_with_top_level_edits_only() {
        let f = fx();
        let root = f.home.join("Library/Caches");
        let a = junk_scan::fingerprint(&root).unwrap();
        assert_eq!(a, junk_scan::fingerprint(&root).unwrap());
        fs::write(root.join("com.a/f"), vec![2u8; 8000]).unwrap(); // content, same size, one level down
        fs::create_dir(root.join("extra")).unwrap();
        assert_ne!(a, junk_scan::fingerprint(&root).unwrap());
        assert!(junk_scan::fingerprint(Path::new("/definitely/not/here")).is_none());
    }
}
