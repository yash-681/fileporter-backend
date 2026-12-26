//! Cleanup of explicitly chosen files (from suggestions or any file list):
//! move to the Trash, move into a folder, or archive into a verified zip.
//!
//! Trash and move are ordinary plans. Archive is a plan whose items all point
//! at one zip; applying it:
//!
//! 1. journals one `archive` row for the zip (pending), then writes
//!    `<zip>.fporter-tmp`, reads it back and checks every entry against the
//!    BLAKE3 hash of the bytes read from the original, and only then gives it
//!    its real name (never replacing a file). Any failure leaves the
//!    originals untouched and no zip behind.
//! 2. sends each original to the Trash (a journalled `trash` row), but only
//!    if it still hashes to what went into the zip.
//!
//! Undo puts the originals back from the Trash, then moves the zip to the
//! Trash only if every original came back. It's refused when the Trash
//! location of an original isn't known (Windows/Linux), so a zip is never
//! removed while an original can't be restored automatically.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use fp_core::dto::{
    ActionKind, CleanupAction, CleanupPreviewRequest, ConflictPolicy, ItemOutcome, OperationKind,
    OperationStatus, PlanKind,
};
use fp_core::events::{self as ev, emit, OpCompleted, OpPhase, OpProgress};
use fp_core::text::BIN;
use fp_core::{AppError, ErrorCode};
use fp_fs::archive::{self, ArchiveError, Entry};
use fp_store::files::FileRecord;
use fp_store::ops::JournalRow;
use fp_store::Store;
use tokio_util::sync::CancellationToken;

use crate::apply::{
    finished, mtime_of, run_tasks, Change, Counts, Env, Journal, Step, Task, Throttle,
};
use crate::plan::{completed_scan, dest_folder, Builder, StoredPlan};

/// Most files one cleanup may change.
pub const MAX_CLEANUP_FILES: usize = 10_000;

fn invalid(msg: &str, field: &str) -> AppError {
    AppError::invalid_input(msg).with_details(serde_json::json!({ "field": field }))
}

/// Default zip name: "FilePorter Archive YYYY-MM-DD" (local date, like the
/// date folders).
fn default_archive_name() -> String {
    format!("FilePorter Archive {}", crate::plan::local_today())
}

fn archive_name(req: &CleanupPreviewRequest) -> Result<String, AppError> {
    let Some(raw) = req.archive_name.as_deref() else {
        return Ok(default_archive_name());
    };
    let name = raw.trim();
    let name = name.strip_suffix(".zip").unwrap_or(name).trim();
    let bad = name.is_empty()
        || name.chars().count() > 120
        || name.starts_with('.')
        || name.chars().any(fp_core::names::is_forbidden_char);
    if bad {
        return Err(invalid(
            "Use a zip name of up to 120 characters without slashes or other special characters.",
            "archiveName",
        ));
    }
    // `CON.zip` and the like can't be opened or deleted on Windows.
    if let Some(msg) = fp_core::names::problem(&format!("{name}.zip")) {
        return Err(invalid(
            &format!("Choose another zip name. {msg}"),
            "archiveName",
        ));
    }
    Ok(name.to_string())
}

/// Plan the cleanup of `req.file_ids`. Refuses unknown or removed files, and
/// a plan that would remove every copy of a known duplicate group.
pub fn preview(store: &Store, req: &CleanupPreviewRequest) -> Result<StoredPlan, AppError> {
    preview_with_insight_roots(store, req, Vec::new(), 0)
}

pub(crate) fn preview_with_insight_roots(
    store: &Store,
    req: &CleanupPreviewRequest,
    insight_roots: Vec<PathBuf>,
    insight_policy_version: u32,
) -> Result<StoredPlan, AppError> {
    let (scan, root) = completed_scan(store, &req.scan_id)?;
    if req.file_ids.is_empty() || req.file_ids.len() > MAX_CLEANUP_FILES {
        return Err(invalid("Choose between 1 and 10,000 files.", "fileIds"));
    }
    let mut seen = HashSet::new();
    let ids: Vec<String> = req
        .file_ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .cloned()
        .collect();
    let recs = store.files_get_in_scan(&req.scan_id, &ids)?;
    let mut files: Vec<FileRecord> = Vec::with_capacity(recs.len());
    for (id, r) in ids.iter().zip(recs) {
        match r {
            Some(f) if !f.item.is_symlink && !f.item.is_placeholder => files.push(f),
            Some(_) => {
                return Err(AppError::invalid_input(
                    "Shortcuts and files that aren't downloaded can't be cleaned up here.",
                )
                .with_details(serde_json::json!({ "fileId": id })))
            }
            None => {
                return Err(AppError::not_found(
                    "A chosen file is no longer in this scan. Scan the folder again.",
                )
                .with_details(serde_json::json!({ "fileId": id })))
            }
        }
    }

    // Never remove the last copy of a known duplicate group.
    let mut keepers = Vec::new();
    if req.action != CleanupAction::MoveToFolder {
        let chosen: HashSet<&str> = ids.iter().map(String::as_str).collect();
        for g in store.dup_groups_for_files(&req.scan_id, &ids)? {
            let kept: Vec<&FileRecord> = g
                .iter()
                .filter(|f| !chosen.contains(f.item.id.as_str()))
                .collect();
            if kept.is_empty() {
                let hash = g[0].content_hash.clone().unwrap_or_default();
                return Err(AppError::invalid_input(
                    "These files are identical copies. Keep at least one of them.",
                )
                .with_details(serde_json::json!({
                    "groupId": format!("dup-{}", &hash[..hash.len().min(16)])
                })));
            }
            keepers.extend(kept.iter().map(|f| (f.abs_path(), f.item.size_bytes)));
        }
    }

    let mut folder_ids = vec![scan.folder.id.clone()];
    let dest = match &req.dest_folder_id {
        Some(id) => {
            let d = dest_folder(store, id)?;
            if *id != scan.folder.id {
                folder_ids.push(id.clone());
            }
            Some(d)
        }
        None => None,
    };
    let count = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
    let mut b = Builder::new(ConflictPolicy::KeepBoth);
    b.protect(store)?;
    b.insight_roots = insight_roots;
    b.insight_policy_version = insight_policy_version;
    let (title, verb) = match req.action {
        CleanupAction::Trash => {
            let mut trashed = 0;
            for f in &files {
                let src = if b.insight_roots.is_empty() {
                    f.abs_path()
                } else {
                    fp_fs::scan::rel_to_path(&root, &f.rel_path)
                };
                if b.skip_protected(&src, None) {
                    continue;
                }
                b.add(f, ActionKind::Trash, src, None);
                trashed += 1;
            }
            (
                format!("Move {} to {BIN}", count(trashed)),
                format!("moved to the {BIN}"),
            )
        }
        CleanupAction::MoveToFolder => {
            let to = match dest {
                Some(d) => d,
                None => {
                    let (dir, grant) = crate::undo::review_destination(store, &root);
                    if let Some(id) = grant {
                        if !folder_ids.contains(&id) {
                            folder_ids.push(id);
                        }
                    }
                    dir
                }
            };
            let mut moved = 0;
            for f in &files {
                let src = f.abs_path();
                let in_to = src
                    .parent()
                    .and_then(|p| fp_fs::paths::strip_root(p, &to))
                    .is_some_and(|rel| rel.as_os_str().is_empty());
                if in_to {
                    continue; // already there
                }
                let dst = to.join(&f.item.name);
                if b.skip_protected(&src, Some(&dst)) {
                    continue;
                }
                b.add(f, ActionKind::Move, src, Some(dst));
                moved += 1;
            }
            if moved == 0 && b.protected_skipped() > 0 {
                return Err(AppError::new(
                    ErrorCode::PathNotAllowed,
                    "Everything chosen is in or around something you protected, so nothing would change.",
                )
                .with_details(serde_json::json!({ "skippedUserProtected": b.protected_skipped() })));
            }
            if moved == 0 {
                return Err(invalid(
                    "The chosen files are already in that folder.",
                    "fileIds",
                ));
            }
            let folder = to
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            (
                format!("Move {} to “{folder}”", count(moved)),
                format!("moved to “{folder}”"),
            )
        }
        CleanupAction::Archive => {
            let name = archive_name(req)?;
            let dir = dest.unwrap_or_else(|| root.clone());
            let taken = |p: &std::path::Path| {
                std::fs::symlink_metadata(p).is_ok() || archive::temp_path(p).exists()
            };
            let wanted = dir.join(format!("{name}.zip"));
            let zip = if taken(&wanted) {
                fp_fs::ops::unique_name(&wanted, 2, &taken)
            } else {
                wanted
            };
            let zip_name = zip
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut archived = 0;
            for f in &files {
                if b.skip_protected(&f.abs_path(), Some(&zip)) {
                    continue;
                }
                b.add_archive(f, f.abs_path(), &zip);
                archived += 1;
            }
            (
                format!("Archive {} into “{zip_name}”", count(archived)),
                format!("archived into “{zip_name}”"),
            )
        }
    };
    b.finish(
        store,
        PlanKind::Cleanup,
        title,
        &verb,
        folder_ids,
        &req.scan_id,
        root,
        keepers,
    )
}

/// Names inside the zip: paths relative to the scanned folder (unique by
/// construction); " (n)" added in the rare case two still clash.
fn entry_names(sp: &StoredPlan) -> Vec<String> {
    let mut used: HashMap<String, u32> = HashMap::new();
    sp.items
        .iter()
        .map(|it| {
            let rel = sp
                .scan_root
                .as_deref()
                .and_then(|r| fp_fs::paths::strip_root(&it.src, r))
                .map(|r| {
                    r.components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    it.src
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "file".into())
                });
            let key = rel.to_lowercase();
            let n = used.entry(key).or_insert(0);
            *n += 1;
            if *n == 1 {
                rel
            } else {
                match rel.rsplit_once('.') {
                    Some((stem, ext)) if !stem.is_empty() && !stem.ends_with('/') => {
                        format!("{stem} ({n}).{ext}")
                    }
                    _ => format!("{rel} ({n})"),
                }
            }
        })
        .collect()
}

fn progress(env: &Env<'_>, op: &str, phase: OpPhase, done: u32, total: u32, bytes: (u64, u64)) {
    emit(
        env.sink,
        ev::OP_PROGRESS,
        &OpProgress {
            operation_id: op.to_string(),
            phase,
            completed: done,
            total: Some(total),
            bytes_done: Some(bytes.0),
            bytes_total: Some(bytes.1),
        },
    );
}

fn archive_failure(e: &ArchiveError) -> AppError {
    match e {
        ArchiveError::Cancelled => AppError::new(ErrorCode::Cancelled, "Archiving was cancelled. Nothing was changed."),
        ArchiveError::Changed(name) => AppError::new(
            ErrorCode::PlanStale,
            format!("“{name}” changed while it was being archived, so nothing was changed. Preview again."),
        ),
        ArchiveError::Exists => AppError::new(
            ErrorCode::PlanStale,
            "A file with the zip's name appeared, so nothing was changed. Preview again.",
        ),
        ArchiveError::Verify => AppError::internal(
            "The zip didn't match the original files when it was checked, so it was removed and nothing was changed.",
        ),
        ArchiveError::Io(io) => {
            let mut err = AppError::from_io(io);
            err.message = format!("{} Nothing was changed.", err.message);
            err
        }
        ArchiveError::Zip(z) => AppError::internal(format!("The zip couldn't be written ({z}). Nothing was changed.")),
    }
}

/// Apply an archive plan (the operation row already exists). Blocking.
pub(crate) fn run_archive(
    env: &Env<'_>,
    op: &str,
    sp: &StoredPlan,
    token: &CancellationToken,
) -> OpCompleted {
    let kind = OperationKind::Cleanup;
    let mut c = Counts {
        succeeded: 0,
        failed: 0,
        skipped: 0,
        first_error: None,
    };
    let Some(zip) = sp.items.first().and_then(|i| i.dst.clone()) else {
        c.first_error = Some(AppError::internal("This archive plan has no zip."));
        return finished(
            env,
            op,
            kind,
            c,
            false,
            OperationStatus::Failed,
            "archived",
            "",
        );
    };
    let total = sp.items.len() as u32;
    let bytes_total = sp.plan.total_bytes;
    let names = entry_names(sp);
    let entries: Vec<Entry> = sp
        .items
        .iter()
        .zip(&names)
        .map(|(it, name)| Entry {
            src: it.src.clone(),
            name: name.clone(),
            size: it.size,
        })
        .collect();

    // 1. The zip, journalled before it's started (recovery removes a
    //    half-written temp file).
    let zip_s = zip.to_string_lossy().into_owned();
    let row = JournalRow {
        seq: 0,
        action: ActionKind::Archive,
        src: zip_s.clone(),
        dst: Some(zip_s.clone()),
        size: 0,
        mtime: None,
        status: ItemOutcome::Pending,
        error_code: None,
    };
    if let Err(e) = env.store.journal_begin(op, &row) {
        c.first_error = Some(e.into());
        return finished(
            env,
            op,
            kind,
            c,
            false,
            OperationStatus::Failed,
            "archived",
            "",
        );
    }
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut done_bytes = 0u64;
    let sizes: Vec<u64> = entries.iter().map(|e| e.size).collect();
    let written = archive::write_verified(&zip, &entries, &|| token.is_cancelled(), &mut |i| {
        if i > 0 {
            done_bytes += sizes[i - 1];
        }
        if i == 0 || last.elapsed() >= Duration::from_millis(100) {
            last = Instant::now();
            progress(
                env,
                op,
                OpPhase::Archiving,
                i as u32,
                total,
                (done_bytes, bytes_total),
            );
        }
    });
    let written = match written {
        Ok(w) => w,
        Err(e) => {
            let err = archive_failure(&e);
            let cancelled = matches!(e, ArchiveError::Cancelled);
            let _ = env.store.journal_end(
                op,
                0,
                ItemOutcome::Failed,
                None,
                None,
                Some(err.code.as_str()),
            );
            c.failed = total;
            c.first_error = Some(err);
            let status = if cancelled {
                OperationStatus::Cancelled
            } else {
                OperationStatus::Failed
            };
            return finished(env, op, kind, c, cancelled, status, "archived", "");
        }
    };
    let zip_size = std::fs::metadata(&zip).map(|m| m.len()).unwrap_or(0);
    let _ = env.store.journal_set_size(op, 0, zip_size);
    let m = mtime_of(&zip);
    let _ = env
        .store
        .journal_end(op, 0, ItemOutcome::Done, None, m.as_deref(), None);

    // 2. The originals to the Trash, each only if it's still exactly what
    //    went into the zip. Not cancellable: the zip is complete either way,
    //    and stopping halfway would only leave a mix.
    let mut seq = 1u32;
    let mut j = Journal::new(env.store, op, Some(sp));
    let tasks: Vec<Task<'_>> = sp
        .items
        .iter()
        .zip(&written)
        .map(|(it, w)| Task::Trash {
            path: &it.src,
            verify: Some((w.hash, w.size)),
        })
        .collect();
    let mut throttle = Throttle::default();
    let mut trashing = |done: u32, force: bool| {
        if throttle.ready(force) {
            progress(
                env,
                op,
                OpPhase::Trashing,
                done,
                total,
                (bytes_total, bytes_total),
            );
        }
    };
    trashing(0, true);
    run_tasks(env, &mut j, &mut seq, &tasks, None, |i, step, j| {
        match step {
            Step::Done(_) => {
                c.succeeded += 1;
                j.changed(Change::Removed(sp.items[i].src.clone()));
            }
            Step::Skipped => c.skipped += 1,
            Step::Failed(e) => {
                c.failed += 1;
                c.first_error.get_or_insert(e);
            }
        }
        trashing(i as u32 + 1, false);
    });
    j.flush();
    trashing(total, true);
    let status = crate::apply::final_status(&c, false);
    let note = if c.skipped > 0 {
        " Files that changed after they were zipped were left where they were."
    } else {
        ""
    };
    finished(env, op, kind, c, false, status, &sp.verb, note)
}

/// Settle an `archive` row a crash left pending: drop the temp file; a zip
/// already under its real name was verified before it got that name.
pub(crate) fn recover_archive_row(store: &Store, op: &str, r: &JournalRow) {
    let zip = PathBuf::from(r.dst.as_deref().unwrap_or(&r.src));
    // SAFE: removes the temporary zip this cleanup created itself
    let _ = std::fs::remove_file(archive::temp_path(&zip));
    if std::fs::metadata(&zip).is_ok_and(|m| m.is_file()) {
        let size = std::fs::metadata(&zip).map(|m| m.len()).unwrap_or(0);
        let _ = store.journal_set_size(op, r.seq, size);
        let m = mtime_of(&zip);
        let _ = store.journal_end(op, r.seq, ItemOutcome::Done, None, m.as_deref(), None);
    } else {
        let _ = store.journal_end(
            op,
            r.seq,
            ItemOutcome::Failed,
            None,
            None,
            Some(ErrorCode::Cancelled.as_str()),
        );
    }
}
