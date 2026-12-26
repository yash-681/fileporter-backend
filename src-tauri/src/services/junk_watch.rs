//! Keeps the junk index honest: a change below a rule's location marks that
//! rule's index row stale, so the next `junk_scan` re-measures it.
//!
//! Only the index is touched, never files. Changes made while the app is
//! closed are caught at startup by the top-level fingerprint and the 7-day
//! TTL (see `fp_organize::junk_index`); there is no FSEvents/USN replay.
//! Watching follows the Settings `watchFolders` switch.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use fp_fs::junk_rules::{self, RuleEnv};
use fp_store::Store;
use notify_debouncer_mini::notify::{self, RecommendedWatcher, RecursiveMode, Watcher};

/// Changes closer together than this arrive as one batch.
const DEBOUNCE: Duration = Duration::from_secs(2);

/// Rule roots to watch: `(rule id, root)`, only for roots that exist.
pub fn watch_roots(env: &RuleEnv) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for rule in junk_rules::current() {
        let Some(root) = junk_rules::expand_root(rule, env) else {
            continue;
        };
        if let Ok(real) = fp_fs::paths::canonicalize(&root) {
            out.push((rule.id.clone(), real));
        }
    }
    out
}

/// Rule ids whose root contains any of `paths`, sorted and unique.
pub fn rules_for_paths(roots: &[(String, PathBuf)], paths: &[PathBuf]) -> Vec<String> {
    let mut ids: Vec<String> = roots
        .iter()
        .filter(|(_, root)| paths.iter().any(|p| p.starts_with(root)))
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Mark rows stale for one batch of events. `lost` means the OS dropped
/// events (or the watcher failed): everything is stale then.
pub fn apply_batch(store: &Store, roots: &[(String, PathBuf)], paths: &[PathBuf], lost: bool) {
    let result = if lost {
        store.junk_index_mark_all_stale()
    } else {
        store.junk_index_mark_stale(&rules_for_paths(roots, paths))
    };
    if let Err(error) = result {
        tracing::warn!(%error, "couldn't mark junk locations stale");
    }
}

/// The app's one watcher. It starts with the first measurement, not with the
/// app: there is nothing to keep honest before that, and nothing here may
/// make macOS ask about other apps' data before the user was told why.
#[derive(Default)]
pub struct AppJunkWatch {
    /// Off in tests, which must not watch the real home folder.
    on: bool,
    running: std::sync::OnceLock<JunkWatch>,
}

impl AppJunkWatch {
    pub fn on() -> Self {
        Self {
            on: true,
            ..Self::default()
        }
    }

    /// Does nothing if it is already running.
    pub fn start(&self, store: &Arc<Store>) {
        if self.on {
            self.running.get_or_init(|| JunkWatch::start(store.clone()));
        }
    }
}

/// Owns the watcher; dropping it stops watching.
pub struct JunkWatch {
    _watcher: Option<RecommendedWatcher>,
}

impl JunkWatch {
    /// Start watching. Without a supported platform, a home folder, or while
    /// `watchFolders` is off, this does nothing and the TTL/fingerprint apply.
    pub fn start(store: Arc<Store>) -> Self {
        let on = store
            .settings_get(&fp_core::dto::Settings::defaults(""))
            .map(|s| s.watch_folders)
            .unwrap_or(true);
        let Some(env) = RuleEnv::current().filter(|_| on) else {
            return Self { _watcher: None };
        };
        let roots = watch_roots(&env);
        let (tx, rx) = mpsc::channel();
        let mut watcher = match RecommendedWatcher::new(tx, notify::Config::default()) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(error = %e, "junk watching unavailable");
                return Self { _watcher: None };
            }
        };
        let mut watched = Vec::new();
        for (id, root) in &roots {
            if watcher.watch(root, RecursiveMode::Recursive).is_ok() {
                watched.push((id.clone(), root.clone()));
            } else {
                // Unwatchable: never trust the cache for this rule.
                let _ = store.junk_index_mark_stale(std::slice::from_ref(id));
            }
        }
        let spawned = std::thread::Builder::new()
            .name("junk-watch".into())
            .spawn(move || batch_events(&store, &watched, &rx));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "junk watching unavailable");
            return Self { _watcher: None };
        }
        Self {
            _watcher: Some(watcher),
        }
    }
}

fn batch_events(
    store: &Store,
    roots: &[(String, PathBuf)],
    rx: &mpsc::Receiver<notify::Result<notify::Event>>,
) {
    loop {
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut lost = false;
        let mut take = |ev: notify::Result<notify::Event>| match ev {
            Ok(e) => {
                lost |= e.need_rescan();
                paths.extend(e.paths);
            }
            Err(_) => lost = true,
        };
        match rx.recv() {
            Ok(ev) => take(ev),
            Err(_) => return, // watcher dropped
        }
        loop {
            match rx.recv_timeout(DEBOUNCE) {
                Ok(ev) => take(ev),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        apply_batch(store, roots, &paths, lost);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_store::junk::JunkIndexRow;

    fn row(id: &str) -> JunkIndexRow {
        JunkIndexRow {
            rule_id: id.into(),
            root: "/x".into(),
            status: "measured".into(),
            total_bytes: 1,
            reclaimable_bytes: 1,
            file_count: 1,
            candidate_count: 1,
            access_denied: false,
            notes: "[]".into(),
            fingerprint: "f".into(),
            measured_at: "2026-01-01T00:00:00Z".into(),
            stale: false,
            schema_version: 1,
        }
    }

    fn roots() -> Vec<(String, PathBuf)> {
        vec![
            ("caches".into(), PathBuf::from("/h/Library/Caches")),
            ("logs".into(), PathBuf::from("/h/Library/Logs")),
        ]
    }

    #[test]
    fn events_map_to_the_rules_that_contain_them() {
        let paths = vec![
            PathBuf::from("/h/Library/Caches/com.a/x"),
            PathBuf::from("/h/Library/Caches/com.b"),
            PathBuf::from("/h/Documents/unrelated"),
        ];
        assert_eq!(rules_for_paths(&roots(), &paths), vec!["caches"]);
        // A sibling that only shares a name prefix is not inside the root.
        assert!(rules_for_paths(&roots(), &[PathBuf::from("/h/Library/CachesOther/x")]).is_empty());
        assert!(rules_for_paths(&roots(), &[]).is_empty());
    }

    #[test]
    fn batches_mark_only_touched_rows_stale_and_lost_events_mark_all() {
        let store = Store::open_in_memory().unwrap();
        store.junk_index_put(&row("caches")).unwrap();
        store.junk_index_put(&row("logs")).unwrap();
        apply_batch(
            &store,
            &roots(),
            &[PathBuf::from("/h/Library/Logs/a.log")],
            false,
        );
        let stale = |id: &str| {
            store
                .junk_index_all()
                .unwrap()
                .into_iter()
                .find(|r| r.rule_id == id)
                .unwrap()
                .stale
        };
        assert!(stale("logs") && !stale("caches"));
        apply_batch(&store, &roots(), &[], true);
        assert!(stale("caches"));
    }

    #[test]
    fn a_real_change_on_disk_marks_the_row_stale() {
        let t = tempfile::tempdir().unwrap();
        let root = fp_fs::paths::canonicalize(t.path()).unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.junk_index_put(&row("r")).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut w = RecommendedWatcher::new(tx, notify::Config::default()).unwrap();
        w.watch(&root, RecursiveMode::Recursive).unwrap();
        let s2 = store.clone();
        let roots = vec![("r".to_string(), root.clone())];
        std::thread::spawn(move || batch_events(&s2, &roots, &rx));
        std::fs::write(root.join("new.bin"), b"x").unwrap();
        let mut stale = false;
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(250));
            stale = store.junk_index_all().unwrap()[0].stale;
            if stale {
                break;
            }
        }
        assert!(
            stale,
            "the watcher should mark the row stale within the debounce window"
        );
    }
}
