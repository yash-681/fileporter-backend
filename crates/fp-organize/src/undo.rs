//! Undo: reverse an operation, only if every file is still exactly where the
//! operation left it. Undo is itself an operation with its own journal.
//!
//! - moves and renames are moved back;
//! - copies are moved to the Trash;
//! - files sent to the Trash are put back when the OS told us where they
//!   went (macOS, Windows). Otherwise the user restores them from the Trash.
//! - an archive's zip goes to the Trash, but only after every original came
//!   back; an archive whose originals can't all be restored automatically
//!   isn't undoable at all.

use std::path::{Path, PathBuf};

use fp_core::dto::{ActionKind, ConflictPolicy, ItemOutcome, OperationKind, OperationStatus};
use fp_core::events::{self as ev, emit, OpCompleted, OpPhase, OpProgress};
use fp_core::text::BIN;
use fp_core::{time, AppError, ErrorCode};
use fp_store::ops::{JournalRow, OperationRecord};
use fp_store::Store;
use tokio_util::sync::CancellationToken;

use crate::apply::{
    finished, finished_items, run_tasks, Change, Counts, Env, Journal, Step, Task, Throttle,
};
use crate::plan::{
    category_folder, is_month_folder, is_year_folder, StoredPlan, ALL_KINDS, UNDATED_FOLDER,
};

/// Folder duplicates are moved to with "Move to review folder".
pub const REVIEW_FOLDER: &str = "FilePorter Review";

static REVIEW_PARENT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Where the review folder goes (the user's Desktop). Set once at startup; unset in tests.
pub fn set_review_parent(parent: PathBuf) {
    let _ = REVIEW_PARENT.set(parent);
}

/// The review folder inside the configured parent (the Desktop), if one is configured.
pub fn review_dir_global() -> Option<PathBuf> {
    REVIEW_PARENT.get().map(|p| p.join(REVIEW_FOLDER))
}

/// Where "Move to review folder" puts files: `<Desktop>/FilePorter Review` when the Desktop
/// is inside a folder the user granted, otherwise `<root>/FilePorter Review` as before.
/// Returns the folder and, when it is outside `root`, the grant that covers it.
pub fn review_destination(
    store: &fp_store::Store,
    root: &std::path::Path,
) -> (PathBuf, Option<String>) {
    review_destination_in(store, root, REVIEW_PARENT.get().map(PathBuf::as_path))
}

fn review_destination_in(
    store: &fp_store::Store,
    root: &std::path::Path,
    parent: Option<&std::path::Path>,
) -> (PathBuf, Option<String>) {
    let Some(dir) = parent.map(|p| p.join(REVIEW_FOLDER)) else {
        return (root.join(REVIEW_FOLDER), None);
    };
    let Some(parent) = dir.parent() else {
        return (root.join(REVIEW_FOLDER), None);
    };
    if parent.starts_with(root) {
        return (dir, None);
    }
    let covering = store.folders_list().ok().and_then(|all| {
        all.into_iter().find(|f| {
            fp_fs::paths::canonicalize(&f.path)
                .map(|c| parent.starts_with(&c))
                .unwrap_or(false)
        })
    });
    match covering {
        Some(f) => (dir, Some(f.id)),
        None => (root.join(REVIEW_FOLDER), None),
    }
}

/// What undo would reverse, or why it can't.
#[derive(Debug)]
pub struct UndoCheck {
    pub op: OperationRecord,
    /// Moves, renames and copies, in journal order.
    pub changes: Vec<JournalRow>,
    /// Files sent to the Trash whose location is known.
    pub restores: Vec<JournalRow>,
    /// Files sent to the Trash that must be restored by hand.
    pub unrestorable: u32,
    /// Zips written by an archive cleanup (moved to the Trash last).
    pub archives: Vec<JournalRow>,
    /// Failed moves that left a verified, unchanged copy at the
    /// destination (the original never left `src`): removed outright, not
    /// sent to the Trash, since nothing was ever actually moved.
    pub copies_to_remove: Vec<JournalRow>,
    /// Only some files were chosen (`operation_undo { itemIds }`).
    pub partial: bool,
}

/// Item ID of a journal row (stable within its operation).
pub fn item_id(seq: u32) -> String {
    format!("i{seq}")
}

pub(crate) fn parse_item_id(id: &str) -> Option<u32> {
    id.strip_prefix('i')?.parse().ok()
}

/// Whether row `t` is the trash that made room for the Replace in `c`
/// (the change just before it put a file where `t`'s file was).
fn replace_pair(c: &JournalRow, t: &JournalRow) -> bool {
    t.action == ActionKind::Trash
        && c.action != ActionKind::Trash
        && c.seq + 1 == t.seq
        && c.dst.as_deref() == Some(t.src.as_str())
}

/// Done rows that can still be put back (trashed files with an unknown
/// location can't).
fn restorable(rows: &[JournalRow]) -> usize {
    rows.iter()
        .filter(|r| r.status == ItemOutcome::Done)
        .filter(|r| r.action != ActionKind::Trash || r.dst.is_some())
        .count()
}

/// Whether `copy` is still exactly the complete, unmodified copy a failed
/// cross-drive move left behind: `src` (the original, never actually
/// removed) and `copy` are both still regular files, same size and same
/// content. The row only records where a copy *was* made; this is checked
/// fresh, right before anything is deleted, in case either file has since
/// been touched. Never deletes without this: it must never remove the only
/// copy of a file.
fn verified_leftover_copy(src: &Path, copy: &Path) -> bool {
    let is_file = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    if !is_file(src) || !is_file(copy) {
        return false;
    }
    matches!(
        (fp_fs::archive::file_hash(src), fp_fs::archive::file_hash(copy)),
        (Ok(a), Ok(b)) if a == b
    )
}

fn unchanged(p: &Path, size: u64, mtime: &Option<String>) -> bool {
    std::fs::symlink_metadata(p)
        .ok()
        .filter(|m| m.is_file())
        .is_some_and(|m| m.len() == size && crate::plan::mtime_unchanged(p, mtime.as_deref()))
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!(
        "{n} file{} {}",
        if n == 1 { "" } else { "s" },
        if n == 1 { one } else { many }
    )
}

/// The checks that need no journal rows or disk access.
pub(crate) fn precheck(op: &OperationRecord) -> Result<(), AppError> {
    let unavailable = |msg: &str| Err(AppError::new(ErrorCode::UndoUnavailable, msg));
    match op.status {
        OperationStatus::Running => return unavailable("This operation is still running."),
        OperationStatus::Undone => return unavailable("This was already undone."),
        _ => {}
    }
    match op.kind {
        OperationKind::Undo => {
            unavailable("An undo can't be undone. Run the original change again instead.")
        }
        OperationKind::Scan => unavailable("Scans don't change files."),
        _ => Ok(()),
    }
}

pub fn check(store: &Store, op_id: &str) -> Result<UndoCheck, AppError> {
    check_items(store, op_id, None)
}

/// `check` for some files only (`item_ids` from `operation_detail`). A
/// Replace and the file it sent to the Trash go back together, so choosing
/// either includes both.
pub fn check_items(
    store: &Store,
    op_id: &str,
    item_ids: Option<&[String]>,
) -> Result<UndoCheck, AppError> {
    let op = store
        .operation_get(op_id)?
        .ok_or_else(|| AppError::not_found("That operation isn't in History any more."))?;
    let unavailable = |msg: String| AppError::new(ErrorCode::UndoUnavailable, msg);
    precheck(&op)?;
    if store.operation_pruned(op_id)? {
        return Err(unavailable(
            "History clean-up removed this operation's file-by-file record, so it can't be undone."
                .into(),
        ));
    }
    let all = store.journal_rows(op_id)?;
    let chosen: Option<std::collections::HashSet<u32>> = match item_ids {
        None => None,
        Some([]) => return Err(AppError::invalid_input("Choose at least one file to undo.")),
        Some(ids) => {
            let mut set = std::collections::HashSet::new();
            for id in ids {
                let seq = parse_item_id(id)
                    .filter(|s| all.iter().any(|r| r.seq == *s))
                    .ok_or_else(|| {
                        AppError::invalid_input(
                            "Some chosen files aren't part of this operation. Reload History.",
                        )
                    })?;
                set.insert(seq);
            }
            for w in all.windows(2) {
                if replace_pair(&w[0], &w[1])
                    && (set.contains(&w[0].seq) || set.contains(&w[1].seq))
                {
                    set.insert(w[0].seq);
                    set.insert(w[1].seq);
                }
            }
            Some(set)
        }
    };
    let partial = chosen.is_some();
    // A failed move that left a verified copy behind (the original never
    // actually left `src`): nothing to move back, just a stray copy to
    // clean up. Checked now, and again right before deletion in `undo`, in
    // case either file has changed since.
    let copies_to_remove: Vec<JournalRow> = all
        .iter()
        // Only Move/Rename reach `move_file`'s cross-device fallback (Copy
        // never does, so never leaves an *unwanted* copy; Trash/TrashFolder
        // never record a destination on failure; Archive always records its
        // zip's own path on its row regardless of outcome, which is not a
        // copy of anything and must never be matched here).
        .filter(|r| {
            r.status == ItemOutcome::Failed
                && r.dst.is_some()
                && matches!(r.action, ActionKind::Move | ActionKind::Rename)
        })
        .filter(|r| chosen.as_ref().is_none_or(|c| c.contains(&r.seq)))
        .filter(|r| verified_leftover_copy(Path::new(&r.src), Path::new(r.dst.as_deref().unwrap())))
        .cloned()
        .collect();
    let done: Vec<JournalRow> = all
        .into_iter()
        .filter(|r| r.status == ItemOutcome::Done)
        .filter(|r| chosen.as_ref().is_none_or(|c| c.contains(&r.seq)))
        .collect();
    let (archives, done): (Vec<_>, Vec<_>) = done
        .into_iter()
        .partition(|r| r.action == ActionKind::Archive);
    let (trashed, changes): (Vec<_>, Vec<_>) = done
        .into_iter()
        .partition(|r| matches!(r.action, ActionKind::Trash | ActionKind::TrashFolder));
    let (restores, lost): (Vec<_>, Vec<_>) = trashed.into_iter().partition(|r| r.dst.is_some());
    let unrestorable = lost.len() as u32;
    if !archives.is_empty() && unrestorable > 0 {
        return Err(unavailable(format!(
            "{} in the {BIN} and FilePorter doesn't know where, so the zip was kept. Restore {} from the {BIN}, then remove the zip if you no longer need it.",
            plural(unrestorable, "is", "are"),
            if unrestorable == 1 { "it" } else { "them" }
        )));
    }
    if changes.is_empty()
        && restores.is_empty()
        && archives.is_empty()
        && copies_to_remove.is_empty()
    {
        return Err(unavailable(if unrestorable > 0 {
            format!(
                "{} in the {BIN}. Restore {} from there.",
                plural(unrestorable, "is", "are"),
                if unrestorable == 1 { "it" } else { "them" }
            )
        } else if partial {
            "The chosen files were already put back or weren't changed.".into()
        } else {
            "Nothing was changed, so there's nothing to undo.".into()
        }));
    }
    // Places the reversed moves free up (a Replace trashed what was there).
    let freed: Vec<&str> = changes
        .iter()
        .filter(|r| r.action != ActionKind::Copy)
        .filter_map(|r| r.dst.as_deref())
        .collect();
    let mut changed = 0u32;
    for r in &changes {
        let Some(dst) = r.dst.as_deref().map(Path::new) else {
            changed += 1;
            continue;
        };
        let ok = unchanged(dst, r.size, &r.mtime)
            && (r.action == ActionKind::Copy || std::fs::symlink_metadata(&r.src).is_err());
        if !ok {
            changed += 1;
        }
    }
    for r in &restores {
        let at = Path::new(r.dst.as_deref().unwrap_or_default());
        let src_free =
            std::fs::symlink_metadata(&r.src).is_err() || freed.contains(&r.src.as_str());
        let there = std::fs::symlink_metadata(at).is_ok_and(|m| {
            if r.action == ActionKind::TrashFolder {
                m.is_dir()
            } else {
                m.len() == r.size
            }
        });
        if !there || !src_free {
            changed += 1;
        }
    }
    for r in &archives {
        let zip = Path::new(r.dst.as_deref().unwrap_or(&r.src));
        if !unchanged(zip, r.size, &r.mtime) {
            return Err(unavailable(format!(
                "The zip was moved or changed since, so undo won't touch it. Restore the originals from the {BIN} if you need them."
            )));
        }
    }
    if changed > 0 {
        return Err(unavailable(format!(
            "{} been moved, changed or replaced since, so undo could put the wrong thing back.",
            plural(changed, "has", "have")
        ))
        .with_details(serde_json::json!({ "changedItems": changed })));
    }
    Ok(UndoCheck {
        op,
        changes,
        restores,
        unrestorable,
        partial,
        archives,
        copies_to_remove,
    })
}

/// Reverse an operation that passed `check`. Blocking.
pub fn undo(
    env: &Env<'_>,
    undo_op: &str,
    chk: &UndoCheck,
    token: &CancellationToken,
) -> OpCompleted {
    let rec = OperationRecord {
        id: undo_op.to_string(),
        plan_id: None,
        kind: OperationKind::Undo,
        title: if chk.partial {
            let n = chk.changes.len() + chk.restores.len() + chk.copies_to_remove.len();
            format!(
                "Undo {n} file{}: {}",
                if n == 1 { "" } else { "s" },
                chk.op.title
            )
        } else {
            format!("Undo: {}", chk.op.title)
        },
        status: OperationStatus::Running,
        started_at: time::now(),
        finished_at: None,
        undo_of: Some(chk.op.id.clone()),
        detail: String::new(),
    };
    let mut c = Counts {
        succeeded: 0,
        failed: 0,
        skipped: 0,
        first_error: None,
    };
    if let Err(e) = env.store.operation_insert(&rec) {
        c.first_error = Some(e.into());
        return finished(
            env,
            undo_op,
            OperationKind::Undo,
            c,
            false,
            OperationStatus::Failed,
            "put back",
            "",
        );
    }
    let total =
        (chk.changes.len() + chk.restores.len() + chk.archives.len() + chk.copies_to_remove.len())
            as u32;
    // The original plan says which scans follow the files back.
    let sp = chk
        .op
        .plan_id
        .as_deref()
        .and_then(|p| env.store.plan_get(p).ok().flatten())
        .and_then(|rec| serde_json::from_str::<StoredPlan>(&rec.payload).ok());
    // Original rows put back are marked `undone` with each block's outcomes.
    let mut j = Journal::new(env.store, undo_op, sp.as_ref()).undoing(&chk.op.id);
    let mut seq = 0u32;
    let mut emptied: Vec<PathBuf> = Vec::new();
    let mut throttle = Throttle::default();
    let mut progress = |done: u32, force: bool| {
        if throttle.ready(force) {
            emit(
                env.sink,
                ev::OP_PROGRESS,
                &OpProgress {
                    operation_id: undo_op.to_string(),
                    phase: OpPhase::Undoing,
                    completed: done,
                    total: Some(total),
                    bytes_done: None,
                    bytes_total: None,
                },
            );
        }
    };
    let tally = |step: Step, c: &mut Counts| match step {
        Step::Done(_) => {
            c.succeeded += 1;
            true
        }
        Step::Skipped => {
            c.skipped += 1;
            false
        }
        Step::Failed(e) => {
            c.failed += 1;
            c.first_error.get_or_insert(e);
            false
        }
    };
    let dst_of = |r: &JournalRow| PathBuf::from(r.dst.as_deref().unwrap_or_default());
    // Pass 1: moves, renames and copies, newest first. Pass 2: restore
    // trashed files (a Replace's old file goes back where the new one was).
    let rows: Vec<&JournalRow> = chk
        .changes
        .iter()
        .rev()
        .chain(chk.restores.iter().rev())
        .collect();
    let dsts: Vec<PathBuf> = rows.iter().map(|r| dst_of(r)).collect();
    let tasks: Vec<Task<'_>> = rows
        .iter()
        .zip(&dsts)
        .map(|(r, dst)| {
            let src = Path::new(&r.src);
            match r.action {
                ActionKind::Copy => Task::Trash {
                    path: dst,
                    verify: None,
                },
                ActionKind::TrashFolder => Task::MoveDir {
                    src: dst,
                    dst: src,
                    size: r.size,
                },
                // Never overwrite: if something now sits at the original
                // place, skip.
                _ => Task::Change {
                    kind: ActionKind::Move,
                    src: dst,
                    dst: src,
                    size: r.size,
                    policy: ConflictPolicy::Skip,
                },
            }
        })
        .collect();
    progress(0, true);
    let mut cancelled = run_tasks(env, &mut j, &mut seq, &tasks, Some(token), |k, step, j| {
        let (r, dst) = (rows[k], dsts[k].clone());
        let src = PathBuf::from(&r.src);
        if tally(step, &mut c) {
            match r.action {
                ActionKind::Copy => {
                    j.undid(r.seq);
                    j.changed(Change::Removed(dst.clone()));
                    emptied.push(dst);
                }
                ActionKind::TrashFolder => {
                    fp_fs::recycle::put_back(&dst);
                    j.undid(r.seq);
                    j.changed(Change::RestoredTree(src));
                }
                ActionKind::Trash => {
                    fp_fs::recycle::put_back(&dst);
                    j.undid(r.seq);
                    j.changed(Change::Restored(src));
                }
                _ => {
                    j.undid(r.seq);
                    j.changed(Change::Moved(dst.clone(), src));
                    emptied.push(dst);
                }
            }
        }
        progress(k as u32 + 1, false);
    });
    // The zip goes only once every original is back where it was.
    let mut zip_kept = false;
    if !chk.archives.is_empty() {
        if !cancelled && c.failed == 0 && c.skipped == 0 {
            let zips: Vec<PathBuf> = chk
                .archives
                .iter()
                .map(|r| PathBuf::from(r.dst.as_deref().unwrap_or(&r.src)))
                .collect();
            let tasks: Vec<Task<'_>> = zips
                .iter()
                .map(|z| Task::Trash {
                    path: z,
                    verify: None,
                })
                .collect();
            let base = rows.len();
            run_tasks(env, &mut j, &mut seq, &tasks, None, |k, step, _| {
                tally(step, &mut c);
                progress((base + k) as u32 + 1, false);
            });
        } else {
            zip_kept = true;
        }
    }
    // Leftover copies from a failed cross-drive move: nothing to move
    // back (the original never left `src`), just the stray copy to
    // delete, re-verified right before it's removed.
    let mut copies_removed = 0u32;
    if !chk.copies_to_remove.is_empty() {
        let base = (rows.len() + chk.archives.len()) as u32;
        for (k, r) in chk.copies_to_remove.iter().enumerate() {
            if token.is_cancelled() {
                cancelled = true;
                break;
            }
            let src = Path::new(&r.src);
            if let Some(dst) = r.dst.as_deref().map(Path::new) {
                // SAFE: undo cleans up only copies it verified and empty folders it created
                if verified_leftover_copy(src, dst) && std::fs::remove_file(dst).is_ok() {
                    j.undid(r.seq);
                    j.changed(Change::Removed(dst.to_path_buf()));
                    c.succeeded += 1;
                    copies_removed += 1;
                } else {
                    c.skipped += 1;
                }
            } else {
                c.skipped += 1;
            }
            progress(base + k as u32 + 1, false);
        }
    }
    j.flush();
    progress(c.succeeded + c.failed + c.skipped, true);
    // Remove folders FilePorter created (category / date / review) if now
    // empty; for date folders the year too.
    for p in &emptied {
        let Some(parent) = p.parent() else { continue };
        let name = parent
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ours = name == REVIEW_FOLDER
            || name == UNDATED_FOLDER
            || is_month_folder(&name)
            || ALL_KINDS.iter().any(|k| name == category_folder(*k));
        // SAFE: undo cleans up only copies it verified and empty folders it created
        if ours && std::fs::remove_dir(parent).is_ok() && is_month_folder(&name) {
            if let Some(year) = parent.parent().filter(|y| {
                y.file_name()
                    .is_some_and(|n| is_year_folder(&n.to_string_lossy()))
            }) {
                // SAFE: undo cleans up only copies it verified and empty folders it created
                let _ = std::fs::remove_dir(year);
            }
        }
    }
    let status = crate::apply::final_status(&c, cancelled);
    // Fully undone once nothing restorable is left; partly once anything
    // was put back (now or by an earlier partial undo).
    if let Ok(rows) = env.store.journal_rows(&chk.op.id) {
        let left = restorable(&rows);
        let any_undone = rows.iter().any(|r| r.status == ItemOutcome::Undone);
        let new_status = if left == 0 && (any_undone || status == OperationStatus::Completed) {
            Some(OperationStatus::Undone)
        } else if any_undone {
            Some(OperationStatus::PartiallyUndone)
        } else {
            None
        };
        if let Some(st) = new_status {
            let _ = env.store.operation_set_status(&chk.op.id, st);
        }
    }
    let mut note = if zip_kept {
        " The zip was kept because not every original could be put back.".to_string()
    } else if chk.unrestorable > 0 && status == OperationStatus::Completed {
        format!(
            " {} still in the {BIN}.",
            plural(chk.unrestorable, "is", "are")
        )
    } else {
        String::new()
    };
    if copies_removed > 0 {
        note.push_str(&format!(
            " Removed {copies_removed} leftover cop{} the failed move left behind.",
            if copies_removed == 1 { "y" } else { "ies" }
        ));
    }
    let folders = !chk.restores.is_empty()
        && chk.changes.is_empty()
        && chk
            .restores
            .iter()
            .all(|r| r.action == ActionKind::TrashFolder);
    finished_items(
        env,
        undo_op,
        OperationKind::Undo,
        c,
        cancelled,
        status,
        if folders { "folder" } else { "file" },
        "put back",
        &note,
    )
}

#[cfg(test)]
mod review_destination_tests {
    use super::*;

    #[test]
    fn review_folder_goes_to_the_desktop_when_it_is_granted_otherwise_next_to_the_files() {
        let t = tempfile::tempdir().unwrap();
        let base = fp_fs::paths::canonicalize(t.path()).unwrap();
        let desktop = base.join("Desktop");
        let downloads = base.join("Downloads");
        std::fs::create_dir_all(&desktop).unwrap();
        std::fs::create_dir_all(&downloads).unwrap();
        let store = fp_store::Store::open_in_memory().unwrap();
        let dl = store.folder_grant(&downloads, "Downloads").unwrap();
        // Desktop is not granted: stay next to the files, as before.
        let (dir, grant) = review_destination_in(&store, &downloads, Some(&desktop));
        assert_eq!((dir, grant), (downloads.join(REVIEW_FOLDER), None));
        // Nothing configured (tests, odd systems): same.
        let (dir, _) = review_destination_in(&store, &downloads, None);
        assert_eq!(dir, downloads.join(REVIEW_FOLDER));
        // Desktop granted: the Desktop, and the covering grant is named so the plan may write there.
        let d = store.folder_grant(&desktop, "Desktop").unwrap();
        let (dir, grant) = review_destination_in(&store, &downloads, Some(&desktop));
        assert_eq!(dir, desktop.join(REVIEW_FOLDER));
        assert_eq!(grant.as_deref(), Some(d.id.as_str()));
        // Scanning the Desktop itself needs no extra grant.
        let (dir, grant) = review_destination_in(&store, &desktop, Some(&desktop));
        assert_eq!((dir, grant), (desktop.join(REVIEW_FOLDER), None));
        let _ = dl;
    }
}
