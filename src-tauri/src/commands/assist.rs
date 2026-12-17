//! Assistant suggestions and cleanup, plus previews (thumbnails) for
//! transfer and History items.

use std::path::{Path, PathBuf};

use fp_core::dto::{
    CleanupPreviewRequest, DismissalsChanged, HistoryItemRef, Page, Plan, ScanSuggestionTotals,
    SuggestionIdsRequest, SuggestionsListRequest, SuggestionsPage, SuggestionsRestoreRequest,
    SuggestionsTotalsRequest, TransferDirection, TransferItem, TransferItemRef,
    TransferItemsRequest,
};
use fp_core::{AppError, AppResult, ErrorCode};
use fp_organize::{file_cleanup, history, suggest};
use fp_store::Store;
use tauri::State;

use super::blocking;
use crate::state::AppState;

#[tauri::command]
pub async fn suggestions_list(
    state: State<'_, AppState>,
    req: SuggestionsListRequest,
) -> AppResult<SuggestionsPage> {
    let store = state.store.clone();
    blocking(move || suggest::list(&store, &req)).await
}

#[tauri::command]
pub async fn suggestions_totals(
    state: State<'_, AppState>,
    req: SuggestionsTotalsRequest,
) -> AppResult<Vec<ScanSuggestionTotals>> {
    let store = state.store.clone();
    blocking(move || suggest::totals(&store, &req)).await
}

#[tauri::command]
pub async fn suggestions_dismiss(
    state: State<'_, AppState>,
    req: SuggestionIdsRequest,
) -> AppResult<DismissalsChanged> {
    let store = state.store.clone();
    blocking(move || suggest::dismiss(&store, &req.suggestion_ids)).await
}

#[tauri::command]
pub async fn suggestions_restore(
    state: State<'_, AppState>,
    req: SuggestionsRestoreRequest,
) -> AppResult<DismissalsChanged> {
    let store = state.store.clone();
    blocking(move || suggest::restore(&store, &req)).await
}

/// Plan trashing, moving or archiving chosen files. Apply with
/// `operation_apply`, like every other plan.
#[tauri::command]
pub async fn cleanup_preview(
    state: State<'_, AppState>,
    req: CleanupPreviewRequest,
) -> AppResult<Plan> {
    let store = state.store.clone();
    blocking(move || {
        let _ = store.plans_prune(&fp_core::time::now());
        Ok(file_cleanup::preview(&store, &req)?.into_preview())
    })
    .await
}

const ITEMS_PAGE: u32 = 100;
const ITEMS_PAGE_MAX: u32 = 500;

fn transfer_not_found() -> AppError {
    AppError::not_found("That transfer isn't in the list any more.")
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// Files of a transfer, as this computer recorded them. When no per-file
/// rows were recorded (transfers from before this version, and today's
/// received transfers until sharing records them), a sent transfer lists the
/// items that were chosen to send (`src-<n>`); otherwise the list is empty.
fn transfer_items_blocking(
    store: &Store,
    req: &TransferItemsRequest,
) -> AppResult<Page<TransferItem>> {
    let t = store
        .transfer_get(&req.transfer_id)?
        .ok_or_else(transfer_not_found)?;
    let offset = fp_store::files::parse_cursor(req.page.cursor.as_deref())?;
    let limit = req
        .page
        .limit
        .unwrap_or(ITEMS_PAGE)
        .clamp(1, ITEMS_PAGE_MAX);
    let (rows, total) = store.transfer_items_page(&req.transfer_id, offset, limit)?;
    if total > 0 {
        let end = offset + rows.len() as u32;
        return Ok(Page {
            items: rows
                .into_iter()
                .map(|r| TransferItem {
                    name: r
                        .rel_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&r.rel_path)
                        .to_string(),
                    item_id: r.item_id,
                    rel_path: r.rel_path,
                    size_bytes: r.size,
                })
                .collect(),
            next_cursor: (end < total).then(|| format!("o{end}")),
            total: None,
        });
    }
    let roots = match t.direction {
        TransferDirection::Sent => store.transfer_source(&req.transfer_id)?.unwrap_or_default(),
        _ => Vec::new(),
    };
    let total = roots.len() as u32;
    let items: Vec<TransferItem> = roots
        .iter()
        .enumerate()
        .skip(offset as usize)
        .take(limit as usize)
        .map(|(i, p)| {
            let name = name_of(p);
            TransferItem {
                item_id: format!("src-{i}"),
                rel_path: name.clone(),
                name,
                size_bytes: std::fs::symlink_metadata(p)
                    .ok()
                    .filter(|m| m.is_file())
                    .map_or(0, |m| m.len()),
            }
        })
        .collect();
    let end = offset + items.len() as u32;
    Ok(Page {
        items,
        next_cursor: (end < total).then(|| format!("o{end}")),
        total: None,
    })
}

#[tauri::command]
pub async fn transfer_items(
    state: State<'_, AppState>,
    req: TransferItemsRequest,
) -> AppResult<Page<TransferItem>> {
    let store = state.store.clone();
    blocking(move || transfer_items_blocking(&store, &req)).await
}

/// Where a transfer item is on this computer, and the folder it must stay
/// inside, from what FilePorter itself recorded.
fn transfer_item_location(
    store: &Store,
    req: &TransferItemRef,
) -> AppResult<Option<(PathBuf, PathBuf)>> {
    store
        .transfer_get(&req.transfer_id)?
        .ok_or_else(transfer_not_found)?;
    if let Some(r) = store.transfer_item_get(&req.transfer_id, &req.item_id)? {
        let Some(path) = r.local_path else {
            return Ok(None);
        };
        let root = r.base_dir.or_else(|| path.parent().map(Path::to_path_buf));
        return Ok(root.map(|root| (root, path)));
    }
    if let Some(i) = req
        .item_id
        .strip_prefix("src-")
        .and_then(|n| n.parse::<usize>().ok())
    {
        let roots = store.transfer_source(&req.transfer_id)?.unwrap_or_default();
        return Ok(roots
            .get(i)
            .and_then(|p| p.parent().map(|d| (d.to_path_buf(), p.clone()))));
    }
    Err(AppError::not_found(
        "That file isn't part of this transfer.",
    ))
}

/// Preview a transferred file. `null` when the file isn't on this computer
/// (any more), wasn't recorded, or has no preview.
#[tauri::command]
pub async fn transfer_item_thumbnail(
    state: State<'_, AppState>,
    req: TransferItemRef,
) -> AppResult<Option<String>> {
    let store = state.store.clone();
    let cache = state.thumbnails();
    blocking(move || {
        let Some((root, path)) = transfer_item_location(&store, &req)? else {
            return Ok(None);
        };
        let (Ok(root), Ok(path)) = (fp_fs::paths::canonicalize(&root), canonical_parent(&path))
        else {
            return Ok(None);
        };
        match fp_fs::thumbnail::preview_at_cached(cache.as_ref(), &root, &path) {
            Err(e) if e.code == ErrorCode::PathNotFound => Ok(None),
            r => r,
        }
    })
    .await
}

/// `path` with its parent folder canonicalised (the file itself is not
/// resolved, so a symlink stays a symlink and gets no preview).
fn canonical_parent(path: &Path) -> std::io::Result<PathBuf> {
    let parent = path.parent().ok_or(std::io::ErrorKind::NotFound)?;
    let name = path.file_name().ok_or(std::io::ErrorKind::NotFound)?;
    Ok(fp_fs::paths::canonicalize(parent)?.join(name))
}

/// Preview a file from an operation in History (`itemId` from
/// `operation_detail`).
#[tauri::command]
pub async fn history_item_thumbnail(
    state: State<'_, AppState>,
    req: HistoryItemRef,
) -> AppResult<Option<String>> {
    let store = state.store.clone();
    let cache = state.thumbnails();
    blocking(move || {
        history::item_thumbnail_cached(&store, &req.operation_id, &req.item_id, cache.as_ref())
    })
    .await
}
