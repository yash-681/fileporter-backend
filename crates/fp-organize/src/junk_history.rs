//! Past junk cleanups for the History screen, and the visible Optimize run.
//!
//! History is read from the journal (`junk_ops` / `junk_items`), so it shows
//! every cleanup, including ones made by an older build, and survives
//! reinstalls of the interface. Optimize does only things that are already
//! safe on their own: finish interrupted cleanups, remove set-aside items
//! whose undo window ended, and measure again what may have changed. It
//! never removes anything new and always reports what it did.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use fp_core::dto::{
    JunkHistory, JunkOperation, JunkOperationKind, JunkOperationLocation, JunkOperationStatus,
    JunkOptimizeResult, JunkOptimizeStep, JunkOptimizeStepStatus,
};
use fp_core::{time, AppError};
use fp_fs::junk_rules::{Risk, Rule, RuleEnv};
use fp_fs::sink::Sink;
use fp_store::junk::{JunkOpGroup, JunkOpRow};
use fp_store::Store;

use crate::{junk, junk_index};

/// Most operations returned.
pub const HISTORY_LIMIT: u32 = 50;

const CLEANED: [&str; 7] = [
    "quarantined",
    "trashed",
    "reviewed",
    "tool_done",
    "purged",
    "restored",
    "uninstalled",
];

fn kind_of(op: &JunkOpRow, groups: &[JunkOpGroup]) -> JunkOperationKind {
    if op.plan_id.starts_with("system:") {
        JunkOperationKind::System
    } else if groups.iter().any(|g| g.rule_id.starts_with("orphan:")) {
        JunkOperationKind::Leftovers
    } else {
        JunkOperationKind::Cleanup
    }
}

fn summarize(
    op: &JunkOpRow,
    groups: &[JunkOpGroup],
    label_of: &dyn Fn(&str) -> String,
) -> JunkOperation {
    let sum = |f: &dyn Fn(&JunkOpGroup) -> bool, v: &dyn Fn(&JunkOpGroup) -> u64| {
        groups
            .iter()
            .filter(|g| f(g))
            .map(v)
            .fold(0u64, u64::saturating_add)
    };
    let count = |state: &str| sum(&|g| g.state == state, &|g| u64::from(g.count));
    let to_u32 = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);

    let items = to_u32(sum(&|g| CLEANED.contains(&g.state.as_str()), &|g| {
        u64::from(g.count)
    }));
    let restored = to_u32(count("restored"));
    let undoable = to_u32(
        sum(&|g| g.state == "quarantined", &|g| u64::from(g.count))
            + sum(&|g| g.state == "trashed" || g.state == "reviewed", &|g| {
                u64::from(g.with_dest)
            }),
    );
    let pending = count("pending");
    let status = if op.finished_at.is_none() || pending > 0 {
        JunkOperationStatus::InProgress
    } else if items == 0 {
        JunkOperationStatus::NothingChanged
    } else if restored == items {
        JunkOperationStatus::Undone
    } else if restored > 0 {
        JunkOperationStatus::PartlyUndone
    } else {
        JunkOperationStatus::Done
    };

    let mut per_rule: BTreeMap<&str, (u32, u64)> = BTreeMap::new();
    for g in groups
        .iter()
        .filter(|g| CLEANED.contains(&g.state.as_str()))
    {
        let e = per_rule.entry(g.rule_id.as_str()).or_default();
        e.0 = e.0.saturating_add(g.count);
        e.1 = e.1.saturating_add(g.bytes);
    }
    let mut locations: Vec<JunkOperationLocation> = per_rule
        .into_iter()
        .map(|(id, (items, bytes))| JunkOperationLocation {
            id: id.to_string(),
            label: label_of(id),
            items,
            bytes,
        })
        .collect();
    locations.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(&b.id)));
    locations.truncate(5);

    JunkOperation {
        op_id: op.id.clone(),
        kind: kind_of(op, groups),
        started_at: op.created_at.clone(),
        finished_at: op.finished_at.clone(),
        status,
        items,
        skipped: to_u32(count("skipped")),
        failed: to_u32(count("failed")),
        set_aside_bytes: sum(&|g| g.state == "quarantined", &|g| g.bytes),
        trashed_bytes: sum(&|g| g.state == "trashed", &|g| g.bytes),
        reviewed_bytes: sum(&|g| g.state == "reviewed", &|g| g.bytes),
        removed_bytes: sum(&|g| g.state == "purged", &|g| g.bytes),
        undoable_items: undoable,
        restored_items: restored,
        expired_items: to_u32(sum(&|g| g.state == "purged" && g.mode != "purge", &|g| {
            u64::from(g.count)
        })),
        tool_items: to_u32(count("tool_done")),
        uninstalled_items: to_u32(count("uninstalled")),
        uninstalled_bytes: sum(&|g| g.state == "uninstalled", &|g| g.bytes),
        undo_until: groups
            .iter()
            .filter(|g| g.state == "quarantined")
            .filter_map(|g| g.min_expires.clone())
            .min(),
        // An app's own uninstaller can't be reversed, and its files without the
        // app would be no real undo: they stay in the Recycle Bin instead.
        can_undo: undoable > 0 && count("uninstalled") == 0,
        locations,
    }
}

/// Newest cleanups first, with the last Optimize run.
pub fn history(
    store: &Store,
    label_of: &dyn Fn(&str) -> String,
    limit: u32,
) -> Result<JunkHistory, AppError> {
    let (ops, total) = store.junk_ops_recent(limit.min(HISTORY_LIMIT))?;
    let mut operations = Vec::with_capacity(ops.len());
    for op in &ops {
        let groups = store.junk_op_groups(&op.id)?;
        operations.push(summarize(op, &groups, label_of));
    }
    let last_optimize = store
        .junk_optimize_last_get()?
        .and_then(|j| serde_json::from_str::<JunkOptimizeResult>(&j).ok());
    Ok(JunkHistory {
        operations,
        total,
        last_optimize,
    })
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn mb(bytes: u64) -> String {
    const MIB: f64 = 1_048_576.0;
    let b = bytes as f64;
    if b >= 1024.0 * MIB {
        format!("{:.1} GB", b / (1024.0 * MIB))
    } else if b >= MIB {
        format!("{:.0} MB", b / MIB)
    } else {
        format!("{:.0} KB", (b / 1024.0).max(1.0))
    }
}

/// Run the tidy-up and remember the result. Each step reports for itself; one
/// failing step does not stop the others.
pub fn optimize(
    store: &Store,
    sink: &Sink,
    quarantine_dir: &Path,
    rules: &[Rule],
    env: &RuleEnv,
    now: SystemTime,
    cancel: &AtomicBool,
) -> Result<JunkOptimizeResult, AppError> {
    let mut steps = Vec::new();

    // 1. Finish what a crash left half done.
    match junk::recover(store, quarantine_dir, now) {
        Ok(0) => steps.push(JunkOptimizeStep {
            id: "resolve-interrupted".into(),
            label: "Check for interrupted cleanups".into(),
            status: JunkOptimizeStepStatus::NothingToDo,
            detail: "No cleanup was left half done.".into(),
        }),
        Ok(n) => steps.push(JunkOptimizeStep {
            id: "resolve-interrupted".into(),
            label: "Check for interrupted cleanups".into(),
            status: JunkOptimizeStepStatus::Done,
            detail: format!(
                "Finished recording {}.",
                plural(n, "interrupted item", "interrupted items")
            ),
        }),
        Err(e) => steps.push(JunkOptimizeStep {
            id: "resolve-interrupted".into(),
            label: "Check for interrupted cleanups".into(),
            status: JunkOptimizeStepStatus::Failed,
            detail: e.message,
        }),
    }

    // 2. Remove what was set aside and whose undo window has ended.
    let (mut released, mut freed) = (0u32, 0u64);
    match junk::sweep(store, sink, now) {
        Ok(r) => {
            released = r.purged;
            freed = r.purged_bytes;
            let (status, detail) = if r.purged > 0 {
                let mut d = format!(
                    "Removed {} for good, freeing {}.",
                    plural(r.purged, "item", "items"),
                    mb(r.purged_bytes)
                );
                if r.failed > 0 {
                    d.push_str(&format!(
                        " {} couldn't be removed and will be tried again.",
                        plural(r.failed, "item", "items")
                    ));
                }
                (JunkOptimizeStepStatus::Done, d)
            } else if r.failed > 0 {
                (
                    JunkOptimizeStepStatus::Failed,
                    format!(
                        "{} couldn't be removed and will be tried again.",
                        plural(r.failed, "item", "items")
                    ),
                )
            } else {
                (
                    JunkOptimizeStepStatus::NothingToDo,
                    "Nothing set aside had reached the end of its undo window.".into(),
                )
            };
            steps.push(JunkOptimizeStep {
                id: "release-expired".into(),
                label: "Free space from expired undo copies".into(),
                status,
                detail,
            });
        }
        Err(e) => steps.push(JunkOptimizeStep {
            id: "release-expired".into(),
            label: "Free space from expired undo copies".into(),
            status: JunkOptimizeStepStatus::Failed,
            detail: e.message,
        }),
    }

    // 3. Measure again what may have changed.
    let (mut remeasured, mut reclaimable) = (0u32, 0u64);
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        steps.push(JunkOptimizeStep {
            id: "remeasure".into(),
            label: "Measure junk again".into(),
            status: JunkOptimizeStepStatus::Cancelled,
            detail: "Stopped before measuring.".into(),
        });
    } else {
        match junk_index::summaries(store, rules, env, now, false, cancel) {
            Ok(list) => {
                remeasured = u32::try_from(list.iter().filter(|s| !s.from_cache).count())
                    .unwrap_or(u32::MAX);
                reclaimable = list
                    .iter()
                    .filter(|s| {
                        rules
                            .iter()
                            .any(|r| r.id == s.rule_id && r.risk == Risk::Safe)
                    })
                    .map(|s| s.reclaimable_bytes)
                    .fold(0u64, u64::saturating_add);
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    steps.push(JunkOptimizeStep {
                        id: "remeasure".into(),
                        label: "Measure junk again".into(),
                        status: JunkOptimizeStepStatus::Cancelled,
                        detail: "Stopped; the locations measured so far are kept.".into(),
                    });
                } else {
                    steps.push(JunkOptimizeStep {
                        id: "remeasure".into(),
                        label: "Measure junk again".into(),
                        status: if remeasured > 0 {
                            JunkOptimizeStepStatus::Done
                        } else {
                            JunkOptimizeStepStatus::NothingToDo
                        },
                        detail: if remeasured > 0 {
                            format!(
                        "Measured {} again; {} rebuildable junk found. Nothing was removed.",
                        plural(remeasured, "location", "locations"),
                        mb(reclaimable)
                    )
                        } else {
                            "Every measurement was already up to date.".into()
                        },
                    });
                }
            }
            Err(e) => steps.push(JunkOptimizeStep {
                id: "remeasure".into(),
                label: "Measure junk again".into(),
                status: JunkOptimizeStepStatus::Failed,
                detail: e.message,
            }),
        }
    }

    let (waiting_items, next) = store.junk_waiting()?;
    let result = JunkOptimizeResult {
        ran_at: time::to_rfc3339(now),
        steps,
        released_items: released,
        freed_bytes: freed,
        waiting_items,
        waiting_bytes: store.junk_quarantined_bytes()?,
        next_release_at: next,
        remeasured_locations: remeasured,
        reclaimable_bytes: reclaimable,
    };
    if let Ok(json) = serde_json::to_string(&result) {
        store.junk_optimize_last_set(&json)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_store::junk::JunkItemRow;

    fn item(
        op: &str,
        seq: u32,
        rule: &str,
        mode: &str,
        state: &str,
        bytes: u64,
        dest: Option<&str>,
    ) -> JunkItemRow {
        JunkItemRow {
            op_id: op.into(),
            seq,
            rule_id: rule.into(),
            root: "/r".into(),
            src: format!("/r/{seq}"),
            mode: mode.into(),
            bytes,
            state: state.into(),
            dest: dest.map(str::to_string),
            quarantine_expires_at: (state == "quarantined")
                .then(|| "2026-12-29T00:00:00Z".to_string()),
            note: None,
        }
    }

    fn label(id: &str) -> String {
        format!("label:{id}")
    }

    #[test]
    fn history_summarizes_each_kind_of_cleanup() {
        let s = Store::open_in_memory().unwrap();
        // A cache cleanup: 2 set aside, 1 skipped, 1 failed.
        s.junk_op_create("a", "plan1", "2026-12-22T10:00:00Z")
            .unwrap();
        s.junk_item_insert(&item(
            "a",
            0,
            "caches",
            "quarantine",
            "quarantined",
            500,
            Some("/q/0"),
        ))
        .unwrap();
        s.junk_item_insert(&item(
            "a",
            1,
            "caches",
            "quarantine",
            "quarantined",
            300,
            Some("/q/1"),
        ))
        .unwrap();
        s.junk_item_insert(&item("a", 2, "caches", "quarantine", "skipped", 10, None))
            .unwrap();
        s.junk_item_insert(&item("a", 3, "logs", "trash", "failed", 10, None))
            .unwrap();
        s.junk_op_finish("a", "2026-12-22T10:01:00Z").unwrap();
        // Leftovers sent to the Trash: one known location, one not (Windows-style).
        s.junk_op_create("b", "plan2", "2026-12-22T11:00:00Z")
            .unwrap();
        s.junk_item_insert(&item(
            "b",
            0,
            "orphan:com.gone.app",
            "trash",
            "trashed",
            900,
            Some("/t/0"),
        ))
        .unwrap();
        s.junk_item_insert(&item(
            "b",
            1,
            "orphan:com.gone.app",
            "trash",
            "trashed",
            100,
            None,
        ))
        .unwrap();
        s.junk_op_finish("b", "2026-12-22T11:01:00Z").unwrap();
        // System cleanup, not undoable.
        s.junk_op_create("c", "system:sys-logs", "2026-12-22T12:00:00Z")
            .unwrap();
        s.junk_item_insert(&item("c", 0, "sys-logs", "purge", "purged", 4000, None))
            .unwrap();
        s.junk_op_finish("c", "2026-12-22T12:01:00Z").unwrap();
        // Everything put back.
        s.junk_op_create("d", "plan3", "2026-12-22T13:00:00Z")
            .unwrap();
        s.junk_item_insert(&item("d", 0, "caches", "quarantine", "restored", 50, None))
            .unwrap();
        s.junk_op_finish("d", "2026-12-22T13:01:00Z").unwrap();
        // Nothing changed.
        s.junk_op_create("e", "plan4", "2026-12-22T14:00:00Z")
            .unwrap();
        s.junk_item_insert(&item("e", 0, "caches", "quarantine", "skipped", 5, None))
            .unwrap();
        s.junk_op_finish("e", "2026-12-22T14:01:00Z").unwrap();
        // Still running.
        s.junk_op_create("f", "plan5", "2026-12-22T15:00:00Z")
            .unwrap();
        s.junk_item_insert(&item("f", 0, "caches", "quarantine", "pending", 5, None))
            .unwrap();

        let h = history(&s, &label, 10).unwrap();
        assert_eq!(h.total, 6);
        let ids: Vec<&str> = h.operations.iter().map(|o| o.op_id.as_str()).collect();
        assert_eq!(ids, ["f", "e", "d", "c", "b", "a"], "newest first");
        let by = |id: &str| h.operations.iter().find(|o| o.op_id == id).unwrap().clone();

        let a = by("a");
        assert_eq!(
            (a.kind, a.status),
            (JunkOperationKind::Cleanup, JunkOperationStatus::Done)
        );
        assert_eq!(
            (a.items, a.skipped, a.failed, a.undoable_items),
            (2, 1, 1, 2)
        );
        assert_eq!(a.set_aside_bytes, 800);
        assert!(a.can_undo && a.undo_until.as_deref() == Some("2026-12-29T00:00:00Z"));
        assert_eq!(a.locations.len(), 1);
        assert_eq!(
            (
                a.locations[0].label.as_str(),
                a.locations[0].items,
                a.locations[0].bytes
            ),
            ("label:caches", 2, 800)
        );

        let b = by("b");
        assert_eq!(b.kind, JunkOperationKind::Leftovers);
        assert_eq!((b.items, b.undoable_items, b.trashed_bytes), (2, 1, 1000));

        let c = by("c");
        assert_eq!(
            (c.kind, c.status, c.can_undo),
            (JunkOperationKind::System, JunkOperationStatus::Done, false)
        );
        assert_eq!((c.removed_bytes, c.expired_items), (4000, 0));

        assert_eq!(by("d").status, JunkOperationStatus::Undone);
        assert_eq!(by("e").status, JunkOperationStatus::NothingChanged);
        assert_eq!(by("f").status, JunkOperationStatus::InProgress);
        assert!(h.last_optimize.is_none());
    }

    #[test]
    fn a_cancelled_optimize_reports_the_stopped_step_and_keeps_the_others() {
        use fp_fs::junk_rules::{parse, Platform};
        use fp_fs::policy::Policy;
        let t = tempfile::tempdir().unwrap();
        let base = fp_fs::paths::canonicalize(t.path()).unwrap();
        let home = base.join("home");
        std::fs::create_dir_all(home.join("Library/Caches/com.a")).unwrap();
        std::fs::write(home.join("Library/Caches/com.a/f"), vec![1u8; 9000]).unwrap();
        let rules = parse(
            "[[rule]]\nid=\"caches\"\nlabel=\"C\"\nroot=\"~/Library/Caches\"\nrisk=\"safe\"\nmode=\"quarantine\"\nrebuild_note=\"n\"\n",
            Platform::Macos,
        )
        .unwrap();
        let env = RuleEnv {
            home: home.clone(),
            local_appdata: None,
            appdata: None,
            temp: None,
        };
        let policy = Policy::with_home(&home);
        let q = base.join("q");
        let trash =
            |_: &Path| -> Result<Option<std::path::PathBuf>, String> { Err("unused".into()) };
        let sink = Sink::new(&policy, &q, "o", &trash).unwrap();
        let store = Store::open_in_memory().unwrap();
        let r = optimize(
            &store,
            &sink,
            &q,
            &rules,
            &env,
            SystemTime::now(),
            &AtomicBool::new(true),
        )
        .unwrap();
        assert_eq!(r.steps.len(), 3);
        let m = r.steps.iter().find(|s| s.id == "remeasure").unwrap();
        assert_eq!(m.status, JunkOptimizeStepStatus::Cancelled);
        assert_eq!(r.remeasured_locations, 0);
        assert!(
            store.junk_index_all().unwrap().is_empty(),
            "nothing half-measured is saved"
        );
    }

    #[test]
    fn expired_items_and_partial_undo_are_told_apart() {
        let s = Store::open_in_memory().unwrap();
        s.junk_op_create("x", "p", "2026-12-01T10:00:00Z").unwrap();
        s.junk_item_insert(&item("x", 0, "caches", "quarantine", "purged", 700, None))
            .unwrap();
        s.junk_item_insert(&item("x", 1, "caches", "quarantine", "restored", 50, None))
            .unwrap();
        s.junk_op_finish("x", "2026-12-01T10:01:00Z").unwrap();
        let h = history(&s, &label, 10).unwrap();
        let x = &h.operations[0];
        assert_eq!(x.status, JunkOperationStatus::PartlyUndone);
        assert_eq!(
            (x.expired_items, x.removed_bytes, x.can_undo),
            (1, 700, false)
        );
    }

    #[test]
    fn history_is_capped_and_reports_the_total() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..60 {
            let id = format!("op{i:02}");
            s.junk_op_create(&id, "p", &format!("2026-12-22T10:{i:02}:00Z"))
                .unwrap();
            s.junk_op_finish(&id, &format!("2026-12-22T10:{i:02}:30Z"))
                .unwrap();
        }
        let h = history(&s, &label, 1000).unwrap();
        assert_eq!((h.operations.len() as u32, h.total), (HISTORY_LIMIT, 60));
        assert_eq!(h.operations[0].op_id, "op59");
    }

    #[test]
    fn optimize_releases_expired_items_reports_every_step_and_is_remembered() {
        use fp_core::dto::JunkPreviewRequest;
        use fp_fs::junk_rules::{parse, Platform};
        use fp_fs::policy::{Policy, Tri};
        use std::fs;
        use std::time::Duration;

        let t = tempfile::tempdir().unwrap();
        let base = fp_fs::paths::canonicalize(t.path()).unwrap();
        let home = base.join("home");
        let caches = home.join("Library/Caches");
        fs::create_dir_all(caches.join("com.a")).unwrap();
        fs::write(caches.join("com.a/f"), vec![1u8; 9000]).unwrap();
        let q = base.join("quarantine");
        let rules = parse(
            r#"
[[rule]]
id="caches"
label="Caches"
root="~/Library/Caches"
risk="safe"
mode="quarantine"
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
        let policy = Policy::with_home(&home);
        let store = Store::open_in_memory().unwrap();
        let now = SystemTime::now();
        let probe = |_: &str| Tri::No;
        let ctx = junk::Ctx {
            rules: &rules,
            env: &env,
            policy: &policy,
            platform: Platform::Macos,
            now,
            owner_probe: &probe,
        };
        let trash =
            |_: &Path| -> Result<Option<std::path::PathBuf>, String> { Err("unused".into()) };
        let sink = Sink::new(&policy, &q, "opx", &trash).unwrap();
        let cancel = AtomicBool::new(false);

        // Nothing to do yet: every step says so, and nothing is removed.
        let first = optimize(&store, &sink, &q, &rules, &env, now, &cancel).unwrap();
        assert_eq!(first.released_items, 0);
        assert_eq!(first.steps.len(), 3);
        assert!(first
            .steps
            .iter()
            .any(|s| s.id == "release-expired" && s.status == JunkOptimizeStepStatus::NothingToDo));
        assert!(first
            .steps
            .iter()
            .any(|s| s.id == "remeasure" && s.status == JunkOptimizeStepStatus::Done));
        assert!(first.reclaimable_bytes > 0);

        // Clean, then run Optimize inside and after the undo window.
        let plan = junk::preview(
            &store,
            &ctx,
            &JunkPreviewRequest {
                handling: None,
                ids: vec!["caches".into()],
                orphan_apps: None,
            },
        )
        .unwrap();
        junk::apply(&store, &sink, &q, &ctx, &plan.plan_id, "opx", &cancel).unwrap();
        assert!(!caches.join("com.a").exists());
        let inside = optimize(
            &store,
            &sink,
            &q,
            &rules,
            &env,
            now + Duration::from_secs(3600),
            &cancel,
        )
        .unwrap();
        assert_eq!(
            (inside.released_items, inside.waiting_items),
            (0, 1),
            "still undoable: untouched"
        );
        assert!(inside.waiting_bytes > 0 && inside.next_release_at.is_some());

        let after = optimize(
            &store,
            &sink,
            &q,
            &rules,
            &env,
            now + Duration::from_secs(8 * 86_400),
            &cancel,
        )
        .unwrap();
        assert_eq!((after.released_items, after.waiting_items), (1, 0));
        assert!(
            after.freed_bytes > 0 && after.waiting_bytes == 0 && after.next_release_at.is_none()
        );
        let step = after
            .steps
            .iter()
            .find(|s| s.id == "release-expired")
            .unwrap();
        assert_eq!(step.status, JunkOptimizeStepStatus::Done);
        assert!(step.detail.contains("for good"));

        // Remembered, and the cleanup now reads as expired in History.
        let h = history(&store, &label, 10).unwrap();
        assert_eq!(h.last_optimize.as_ref(), Some(&after));
        let op = &h.operations[0];
        assert_eq!((op.expired_items, op.can_undo), (1, false));
        // Nothing new was ever removed by Optimize itself: the home folder is intact.
        assert!(home.join("Library/Caches").exists());
    }
}
