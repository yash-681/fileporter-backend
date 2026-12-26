//! History rows and operation detail, built from operations + journal.

use std::path::Path;

use fp_core::dto::{
    HistoryListRequest, OperationDetail, OperationDetailRequest, OperationItem, OperationSummary,
    Page,
};
use fp_core::text::BIN;
use fp_core::{AppError, ErrorCode};
use fp_store::ops::OperationRecord;
use fp_store::Store;

fn file_name(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string())
}

/// "Can this be undone?" without loading journal rows or touching the disk:
/// the operation's status and kind, whether its journal was pruned, and
/// whether anything is still `done`. A file changed on disk since is only
/// found by the full [`crate::undo::check`] (operation detail, and Undo
/// itself, which always runs it).
fn quick_undo_check(store: &Store, op: &OperationRecord, done_rows: u32) -> Result<(), AppError> {
    crate::undo::precheck(op)?;
    let unavailable = |msg: &str| Err(AppError::new(ErrorCode::UndoUnavailable, msg));
    if store.operation_pruned(&op.id)? {
        return unavailable(
            "History clean-up removed this operation's file-by-file record, so it can't be undone.",
        );
    }
    if done_rows == 0 {
        return unavailable("Nothing was changed, so there's nothing to undo.");
    }
    Ok(())
}

/// `verify_files`: run the full undo check (stats every changed file);
/// otherwise the quick one (History list, Overview).
fn summarize(
    store: &Store,
    op: OperationRecord,
    verify_files: bool,
) -> Result<OperationSummary, AppError> {
    let c = store.journal_counts(&op.id)?;
    let bytes_affected = store.journal_bytes(&op.id)?;
    let check = if verify_files {
        crate::undo::check(store, &op.id).map(drop)
    } else {
        quick_undo_check(store, &op, c.done_rows)
    };
    let (undoable, reason) = match check {
        Ok(()) => (true, None),
        Err(e) => (false, Some(e.message)),
    };
    Ok(OperationSummary {
        operation_id: op.id,
        kind: op.kind,
        title: op.title,
        status: op.status,
        item_count: c.items,
        succeeded: c.succeeded,
        failed: c.failed,
        skipped: c.skipped,
        started_at: op.started_at,
        finished_at: op.finished_at,
        undoable,
        undo_unavailable_reason: reason,
        detail: op.detail,
        bytes_affected,
    })
}

pub fn list(store: &Store, req: &HistoryListRequest) -> Result<Page<OperationSummary>, AppError> {
    let (ops, next_cursor) = store.operations_filtered(req)??;
    let mut items = Vec::with_capacity(ops.len());
    for op in ops {
        items.push(summarize(store, op, false)?);
    }
    Ok(Page {
        items,
        next_cursor,
        total: None,
    })
}

const DETAIL_PAGE: u32 = 100;
const DETAIL_PAGE_MAX: u32 = 500;

/// An operation's summary and one page of its files. The first page runs the
/// full undo check; later pages reuse the quick one.
pub fn detail(store: &Store, req: &OperationDetailRequest) -> Result<OperationDetail, AppError> {
    let op = store
        .operation_get(&req.id)?
        .ok_or_else(|| AppError::not_found("That operation isn't in History any more."))?;
    let offset = fp_store::files::parse_cursor(req.page.cursor.as_deref())?;
    let limit = req
        .page
        .limit
        .unwrap_or(DETAIL_PAGE)
        .clamp(1, DETAIL_PAGE_MAX);
    let rows = store.journal_page(&op.id, offset, limit + 1)?;
    let more = rows.len() > limit as usize;
    let items = rows
        .iter()
        .take(limit as usize)
        .map(|r| OperationItem {
            item_id: Some(crate::undo::item_id(r.seq)),
            action: r.action,
            name: file_name(&r.src),
            from: r.src.clone(),
            to: r.dst.clone(),
            outcome: r.status,
            error: r.error_code.as_deref().map(error_for),
        })
        .collect();
    Ok(OperationDetail {
        summary: summarize(store, op, offset == 0)?,
        items,
        next_cursor: more.then(|| format!("o{}", offset + limit)),
    })
}

fn error_for(code: &str) -> AppError {
    let code: ErrorCode = serde_json::from_value(serde_json::Value::String(code.to_string()))
        .unwrap_or(ErrorCode::Internal);
    let in_use = format!("The file was in use or couldn't be moved to the {BIN}.");
    let msg = match code {
        ErrorCode::PermissionDenied => "FilePorter wasn't allowed to change this file.",
        ErrorCode::FileInUse => &in_use,
        ErrorCode::NotFound => "The file wasn't there any more.",
        ErrorCode::DiskFull => "There wasn't enough space.",
        ErrorCode::Cancelled => "FilePorter closed before this file was finished.",
        _ => "This file couldn't be changed.",
    };
    AppError::new(code, msg)
}

/// Preview of one item of an operation (`itemId` from `operation_detail`):
/// the file where it is now if the change still stands (moved, renamed or
/// copied: the destination; not done or undone: the original place). `None`
/// for files in the Trash, an archive's zip, files no longer inside a granted
/// folder, or formats without a preview.
pub fn item_thumbnail(
    store: &Store,
    operation_id: &str,
    item_id: &str,
) -> Result<Option<String>, AppError> {
    item_thumbnail_cached(store, operation_id, item_id, None)
}

/// [`item_thumbnail`], served from (and saved to) `cache` when given.
pub fn item_thumbnail_cached(
    store: &Store,
    operation_id: &str,
    item_id: &str,
    cache: Option<&fp_fs::thumbnail::ThumbnailCache>,
) -> Result<Option<String>, AppError> {
    use fp_core::dto::{ActionKind, ItemOutcome};
    let seq = crate::undo::parse_item_id(item_id).ok_or_else(|| {
        AppError::invalid_input("That item ID isn't valid.")
            .with_details(serde_json::json!({ "field": "itemId" }))
    })?;
    store
        .operation_get(operation_id)?
        .ok_or_else(|| AppError::not_found("That operation isn't in History any more."))?;
    let row = store
        .journal_row(operation_id, seq)?
        .ok_or_else(|| AppError::not_found("That item isn't part of this operation."))?;
    let path = match (row.action, row.status) {
        (ActionKind::Trash | ActionKind::Archive, ItemOutcome::Done) => return Ok(None),
        (ActionKind::Move | ActionKind::Rename | ActionKind::Copy, ItemOutcome::Done) => {
            match row.dst {
                Some(d) => d,
                None => return Ok(None),
            }
        }
        _ => row.src,
    };
    let path = Path::new(&path);
    for f in store.folders_list()? {
        let Ok(root) = fp_fs::paths::canonicalize(&f.path) else {
            continue;
        };
        if fp_fs::paths::is_within(path, &root) {
            return match fp_fs::thumbnail::preview_at_cached(cache, &root, path) {
                // Moved or deleted since: no preview rather than an error.
                Err(e) if e.code == ErrorCode::PathNotFound => Ok(None),
                r => r,
            };
        }
    }
    Ok(None)
}
