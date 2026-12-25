//! Startup recovery: settle operations a crash or forced quit interrupted,
//! using the journal to see which changes happened.

use std::path::Path;
use std::time::SystemTime;

use fp_core::dto::{ActionKind, ItemOutcome, OperationStatus};
use fp_core::ErrorCode;
use fp_store::ops::JournalEnd;
use fp_store::Store;

use crate::apply::{describe, mtime_of};

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// Two names for one file (a move linked the new name but hadn't yet
/// removed the old one). Works on macOS, Linux and Windows.
fn same_file(a: &Path, b: &Path) -> bool {
    same_file::is_same_file(a, b).unwrap_or(false)
}

/// Settle a pending move or rename of `src` to `dst` from what's on disk.
/// Never deletes the only copy of a file.
fn settle_move<'a>(
    src: &Path,
    dst: &'a Path,
    started: Option<SystemTime>,
) -> (ItemOutcome, Option<&'a Path>) {
    use fp_fs::ops::{case_temp, has_exact_entry, is_case_variant, place_no_clobber};
    let parked = case_temp(dst);
    match (exists(src), exists(dst)) {
        // A case-only rename stopped between its two renames: the file is
        // at the in-between name. Finish it (or put it back).
        (false, false) if exists(&parked) => match place_no_clobber(&parked, dst) {
            Ok(()) => (ItemOutcome::Done, Some(dst)),
            Err(e) => {
                tracing::warn!(error = %e, "couldn't finish an interrupted rename");
                if !exists(src) {
                    // SAFE: crash recovery of FilePorter's own journaled temp and parked files
                    let _ = std::fs::rename(&parked, src);
                }
                (ItemOutcome::Failed, None)
            }
        },
        // `report.txt` → `Report.txt` on a case-insensitive disk: both
        // "exist" and are the same file. Never delete either; the spelling
        // on disk says whether the rename happened.
        (true, true) if is_case_variant(src, dst) => {
            if has_exact_entry(dst) && !has_exact_entry(src) {
                (ItemOutcome::Done, Some(dst))
            } else {
                (ItemOutcome::Failed, None)
            }
        }
        (false, true) => (ItemOutcome::Done, Some(dst)),
        // Linked but the old name not yet removed: undo the link.
        (true, true) if same_file(src, dst) => {
            // SAFE: crash recovery of FilePorter's own journaled temp and parked files
            let _ = std::fs::remove_file(dst);
            (ItemOutcome::Failed, None)
        }
        // Copied to another drive but the original not yet removed: remove
        // the copy, so the file isn't left in two places unrecorded.
        (true, true) if leftover_copy(src, dst, started) => {
            // SAFE: crash recovery of FilePorter's own journaled temp and parked files
            if let Err(e) = std::fs::remove_file(dst) {
                tracing::warn!(error = %e, "couldn't remove the copy an interrupted move left");
            }
            (ItemOutcome::Failed, None)
        }
        _ => (ItemOutcome::Failed, None),
    }
}

/// Whether `dst` is the copy an interrupted cross-volume move made of `src`
/// (not a file that was already there): on another device, written since
/// the operation `started`, same size, modified time and content. Unix
/// only (elsewhere there's no reliable "written since"): other systems
/// keep both.
#[cfg(unix)]
fn leftover_copy(src: &Path, dst: &Path, started: Option<SystemTime>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(a), Ok(b), Some(started)) = (
        std::fs::symlink_metadata(src),
        std::fs::symlink_metadata(dst),
        started,
    ) else {
        return false;
    };
    let since = started
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(i64::MAX, |d| d.as_secs() as i64);
    a.is_file()
        && b.is_file()
        && a.dev() != b.dev()
        && b.ctime() >= since
        && a.len() == b.len()
        && a.modified().ok() == b.modified().ok()
        && matches!(
            (fp_fs::archive::file_hash(src), fp_fs::archive::file_hash(dst)),
            (Ok(x), Ok(y)) if x == y
        )
}

#[cfg(not(unix))]
fn leftover_copy(_src: &Path, _dst: &Path, _started: Option<SystemTime>) -> bool {
    false
}

/// Returns how many operations were settled. Also tidies saved plans (see
/// [`crate::plan::tidy`]), as this runs once at startup.
pub fn recover(store: &Store) -> usize {
    let ops = match store.operations_interrupted() {
        Ok(o) => o,
        Err(e) => {
            tracing::error!(error = %e, "couldn't check for interrupted operations");
            return 0;
        }
    };
    for op in &ops {
        let started = fp_core::time::parse(&op.started_at);
        let rows = store.journal_rows(&op.id).unwrap_or_default();
        // Rows are journalled in blocks before any of their files is
        // touched, so a block can hold changes made, half made and never
        // started: each is settled from what's on disk.
        let mut ends = Vec::new();
        for r in rows.iter().filter(|r| r.status == ItemOutcome::Pending) {
            if r.action == ActionKind::Archive {
                crate::file_cleanup::recover_archive_row(store, &op.id, r);
                continue;
            }
            let src = Path::new(&r.src);
            let (status, dst) = match (r.action, r.dst.as_deref().map(Path::new)) {
                (ActionKind::Copy, Some(dst)) => {
                    let mut tmp = dst.as_os_str().to_os_string();
                    tmp.push(fp_fs::ops::TMP_SUFFIX);
                    // SAFE: crash recovery of FilePorter's own journaled temp and parked files
                    let _ = std::fs::remove_file(&tmp);
                    // A copy only appears under its name once complete.
                    if exists(dst) {
                        (ItemOutcome::Done, Some(dst))
                    } else {
                        (ItemOutcome::Failed, None)
                    }
                }
                (ActionKind::Move | ActionKind::Rename, Some(dst)) => {
                    // Leftover from a cross-volume copy.
                    let mut tmp = dst.as_os_str().to_os_string();
                    tmp.push(fp_fs::ops::TMP_SUFFIX);
                    // SAFE: crash recovery of FilePorter's own journaled temp and parked files
                    let _ = std::fs::remove_file(&tmp);
                    settle_move(src, dst, started)
                }
                (ActionKind::Trash | ActionKind::TrashFolder, _) => (
                    if exists(src) {
                        ItemOutcome::Failed
                    } else {
                        ItemOutcome::Done
                    },
                    None,
                ),
                _ => (ItemOutcome::Failed, None),
            };
            ends.push(JournalEnd {
                seq: r.seq,
                status,
                dst: dst.map(|d| d.to_string_lossy().into_owned()),
                mtime: dst.and_then(mtime_of),
                error_code: (status == ItemOutcome::Failed)
                    .then(|| ErrorCode::Cancelled.as_str().to_string()),
            });
        }
        if let Err(e) = store.journal_settle(&op.id, &ends, &[], None) {
            tracing::error!(error = %e, "couldn't settle an interrupted operation's journal");
        }
        let rows = store.journal_rows(&op.id).unwrap_or_default();
        let primary: Vec<_> = (0..rows.len())
            .filter(|&i| fp_store::ops::JournalRow::is_item(&rows, i))
            .map(|i| &rows[i])
            .collect();
        let ok = primary
            .iter()
            .filter(|r| r.status == ItemOutcome::Done)
            .count() as u32;
        let failed = primary
            .iter()
            .filter(|r| r.status == ItemOutcome::Failed)
            .count() as u32;
        let skipped = primary
            .iter()
            .filter(|r| r.status == ItemOutcome::Skipped)
            .count() as u32;
        let status = if ok == 0 {
            OperationStatus::Failed
        } else {
            OperationStatus::Partial
        };
        let detail = describe("changed", ok, skipped, failed, false)
            + " Interrupted: FilePorter closed before it finished.";
        let _ = store.operation_finish(&op.id, status, &detail);
        tracing::warn!(operation = %op.id, ok, failed, "settled an interrupted operation");
    }
    crate::plan::tidy(store);
    ops.len()
}
