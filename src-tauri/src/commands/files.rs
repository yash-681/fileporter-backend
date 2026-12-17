//! Folder grants, scanning and the file browser.

use fp_core::dto::{
    CancelRequest, FileDetail, FileItem, FileKind, FileListRequest, GrantFolderRequest,
    GrantFolderResponse, GrantedFolder, IdRequest, Page, PageRequest, ScanRequest, ScanStarted,
    ScanSummary,
};
use fp_core::{ids, AppError, AppResult, ErrorCode};
use fp_fs::guard::{is_volume_root, GuardError, PathGuard};
use tauri::{AppHandle, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;

use super::blocking;
use crate::services::scan::{self as scan_service, root_error, ScanJob};
use crate::state::AppState;

fn folder_not_found() -> AppError {
    AppError::not_found("That folder is no longer in FilePorter.")
}

// -------------------------------------------------------------- folders

/// Why a picked folder can't be granted. Missing and permission problems
/// get their usual messages; anything else is the drive itself (some RAM
/// disks, virtual, network and cloud drives can't report the real path of
/// a folder; `fp_fs::paths::canonicalize` already works around that for
/// folders that are there and readable).
fn grant_error(e: &std::io::Error) -> AppError {
    match e.kind() {
        std::io::ErrorKind::NotFound => AppError::new(
            ErrorCode::PathNotFound,
            "That folder doesn't exist any more, or its drive is disconnected.",
        )
        .with_details(serde_json::json!({ "os": e.to_string() })),
        std::io::ErrorKind::PermissionDenied => root_error(e),
        _ => AppError::new(
            ErrorCode::DestUnavailable,
            "FilePorter can't use a folder on this drive. If it's a network, cloud or virtual drive, check that it's connected and open in File Explorer or Finder, then try again.",
        )
        .with_details(serde_json::json!({ "os": e.to_string() })),
    }
}

/// `None` if `expect_path` is unset, doesn't itself resolve to an existing
/// folder, or canonicalizes to the same place as `canonical`. Otherwise the
/// folder actually picked, as a display string, so the caller can report a
/// mismatch without granting anything.
fn expect_path_mismatch(expect_path: Option<&str>, canonical: &std::path::Path) -> Option<String> {
    let expect = expect_path?;
    let expect_canonical = fp_fs::paths::canonicalize(expect).ok()?;
    (expect_canonical != canonical).then(|| canonical.to_string_lossy().into_owned())
}

/// Open the native folder picker and grant the chosen folder. The UI never
/// supplies a path.
#[tauri::command]
pub async fn folders_grant<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: Option<GrantFolderRequest>,
) -> AppResult<GrantFolderResponse> {
    let req = req.unwrap_or_default();
    let expect_path = req.expect_path;

    #[cfg(feature = "e2e")]
    let test_pick = crate::e2e::pick();
    #[cfg(not(feature = "e2e"))]
    let test_pick: Option<std::path::PathBuf> = None;
    let path = match test_pick {
        Some(p) => p,
        None => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut picker = app.dialog().file();
            if let Some(title) = req.title {
                picker = picker.set_title(title);
            }
            if let Some(start) = req.start_path.as_deref() {
                let start_dir = std::path::Path::new(start);
                if start_dir.is_dir() {
                    picker = picker.set_directory(start_dir);
                }
            }
            picker.pick_folder(move |picked| {
                let _ = tx.send(picked);
            });
            let Some(picked) = rx.await.ok().flatten() else {
                return Ok(GrantFolderResponse::default());
            };
            picked
                .into_path()
                .map_err(|_| AppError::invalid_input("Choose a folder on this computer."))?
        }
    };

    let store = state.store.clone();
    let watch = state.watch.clone();
    blocking(move || {
        let canonical = fp_fs::paths::canonicalize(&path).map_err(|e| grant_error(&e))?;
        if !canonical.is_dir() {
            return Err(AppError::invalid_input("Choose a folder, not a file."));
        }
        if is_volume_root(&canonical) {
            return Err(AppError::invalid_input("Choose a specific folder rather than a whole drive."));
        }
        if let Some(path) = expect_path_mismatch(expect_path.as_deref(), &canonical) {
            return Ok(GrantFolderResponse {
                folder: None,
                mismatch: true,
                path: Some(path),
            });
        }
        let display_name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| canonical.to_string_lossy().into_owned());
        let rec = store.folder_grant(&canonical, &display_name)?;
        watch.refresh();
        tracing::info!(folder_id = %rec.id, path = %fp_core::redact::path(&canonical), "folder granted");
        Ok(GrantFolderResponse {
            folder: Some(rec.to_dto()),
            mismatch: false,
            path: None,
        })
    })
    .await
}

#[tauri::command]
pub async fn folders_list(state: State<'_, AppState>) -> AppResult<Vec<GrantedFolder>> {
    let store = state.store.clone();
    blocking(move || Ok(store.folders_list()?.iter().map(|f| f.to_dto()).collect())).await
}

#[tauri::command]
pub async fn folders_revoke(state: State<'_, AppState>, req: IdRequest) -> AppResult<()> {
    let store = state.store.clone();
    let watch = state.watch.clone();
    blocking(move || {
        if store.folder_revoke(&req.id)? {
            watch.refresh();
            Ok(())
        } else {
            Err(folder_not_found())
        }
    })
    .await
}

// ----------------------------------------------------------------- scan

/// Start scanning a granted folder. Fails immediately (no events) if the
/// folder is unknown, missing or unreadable.
#[tauri::command]
pub async fn files_scan<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: ScanRequest,
) -> AppResult<ScanStarted> {
    let store = state.store.clone();
    let watch = state.watch.clone();
    let (folder, scan_id, operation_id) = blocking(move || {
        let folder = store
            .folder_get(&req.folder_id)?
            .ok_or_else(folder_not_found)?;
        std::fs::read_dir(&folder.path).map_err(|e| {
            root_error(&e).with_details(serde_json::json!({ "folderId": folder.id }))
        })?;
        if let Some(running) = store.scan_running_for(&folder.id)? {
            return Err(
                AppError::invalid_input("This folder is already being scanned.")
                    .with_details(serde_json::json!({ "operationId": running })),
            );
        }
        let scan_id = ids::new_id(ids::SCAN);
        let operation_id = ids::new_id(ids::OPERATION);
        watch.create_scan(&scan_id, &operation_id, &folder.id, req.include_hidden)?;
        let classifier = scan_service::classifier(&store);
        Ok((
            (folder, req.include_hidden, classifier),
            scan_id,
            operation_id,
        ))
    })
    .await?;

    let token = state.jobs.start(&operation_id);
    let store = state.store.clone();
    let (scan, op) = (scan_id.clone(), operation_id.clone());
    tracing::info!(operation_id = %op, folder_id = %folder.0.id, "scan started");
    tauri::async_runtime::spawn_blocking(move || {
        let job = ScanJob {
            scan_id: &scan,
            operation_id: &op,
            root: &folder.0.path,
            include_hidden: folder.1,
            classifier: folder.2,
        };
        scan_service::run(&store, &crate::events::TauriSink(app.clone()), job, &token);
        app.state::<AppState>().jobs.finish(&op);
    });

    Ok(ScanStarted {
        scan_id,
        operation_id,
    })
}

/// Alias of `operation_cancel` for scans, matching the Scan screen's contract.
#[tauri::command]
pub async fn files_cancel(state: State<'_, AppState>, req: CancelRequest) -> AppResult<()> {
    super::app::operation_cancel(state, req).await
}

#[tauri::command]
pub async fn scans_latest(state: State<'_, AppState>) -> AppResult<Option<ScanSummary>> {
    let store = state.store.clone();
    blocking(move || Ok(store.scan_latest()?)).await
}

/// The latest completed scan of every granted folder, newest first, for
/// Overview's Recent scans. `req` may be omitted.
#[tauri::command]
pub async fn scans_list(
    state: State<'_, AppState>,
    req: Option<PageRequest>,
) -> AppResult<Page<ScanSummary>> {
    let store = state.store.clone();
    blocking(move || {
        let (items, next_cursor) = store.scans_list(&req.unwrap_or_default())??;
        Ok(Page {
            items,
            next_cursor,
            total: None,
        })
    })
    .await
}

// --------------------------------------------------------------- browse

#[tauri::command]
pub async fn files_list(
    state: State<'_, AppState>,
    req: FileListRequest,
) -> AppResult<Page<FileItem>> {
    let store = state.store.clone();
    blocking(move || {
        let scan = store.scan_get(&req.scan_id)?.ok_or_else(|| {
            AppError::not_found(
                "Those scan results are no longer available. Scan the folder again.",
            )
        })?;
        if scan.status != "completed" {
            return Err(AppError::not_found("This scan hasn't finished."));
        }
        store.files_list(&req)?
    })
    .await
}

fn file_not_found() -> AppError {
    AppError::not_found("That file is no longer in the scan results.")
}

#[tauri::command]
pub async fn files_get_metadata(
    state: State<'_, AppState>,
    req: IdRequest,
) -> AppResult<FileDetail> {
    let store = state.store.clone();
    blocking(move || {
        let rec = store.file_get(&req.id)?.ok_or_else(file_not_found)?;
        let is_read_only = std::fs::symlink_metadata(rec.abs_path())
            .map(|m| m.permissions().readonly())
            .unwrap_or(false);
        let added_at = fp_fs::platform::added_time(&rec.abs_path()).map(fp_core::time::to_rfc3339);
        Ok(FileDetail {
            added_at,
            is_hidden: rec.is_hidden,
            is_read_only,
            content_hash: rec.content_hash.clone(),
            file: rec.item,
        })
    })
    .await
}

/// Return a bounded PNG thumbnail for a locally available scanned file
/// (from the thumbnail cache when the file hasn't changed since).
#[tauri::command]
pub async fn files_thumbnail(
    state: State<'_, AppState>,
    req: IdRequest,
) -> AppResult<Option<String>> {
    let store = state.store.clone();
    let cache = state.thumbnails();
    blocking(move || {
        let rec = store.file_get(&req.id)?.ok_or_else(file_not_found)?;
        if rec.item.is_placeholder || rec.item.is_symlink {
            return Ok(None);
        }
        fp_fs::thumbnail::cached(
            cache.as_ref(),
            &rec.root,
            &rec.rel_path,
            rec.item.file_kind == FileKind::Image,
        )
    })
    .await
}

/// Show the file in Finder / File Explorer.
#[tauri::command]
pub async fn files_reveal(state: State<'_, AppState>, req: IdRequest) -> AppResult<()> {
    let store = state.store.clone();
    blocking(move || {
        let rec = store.file_get(&req.id)?.ok_or_else(file_not_found)?;
        let guard = PathGuard::new(&rec.root).map_err(|e| match e {
            GuardError::Io(io) => root_error(&io),
            other => other.into(),
        })?;
        let path = guard.resolve(&rec.rel_path).map_err(|e| match e {
            GuardError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => AppError::new(
                ErrorCode::PathNotFound,
                "The file or folder no longer exists.",
            ),
            other => other.into(),
        })?;
        #[cfg(feature = "e2e")]
        if crate::e2e::reveal_disabled() {
            tracing::info!("e2e: reveal recorded, not opened");
            return Ok(());
        }
        fp_fs::reveal::reveal(&path).map_err(|e| AppError::from_io(&e))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::expect_path_mismatch;

    #[test]
    fn no_expectation_never_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = fp_fs::paths::canonicalize(dir.path()).unwrap();
        assert!(expect_path_mismatch(None, &canonical).is_none());
    }

    #[test]
    fn matching_expectation_is_not_a_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = fp_fs::paths::canonicalize(dir.path()).unwrap();
        let expect = canonical.to_string_lossy().into_owned();
        assert!(expect_path_mismatch(Some(&expect), &canonical).is_none());
    }

    #[test]
    fn different_folder_is_reported_without_erroring() {
        let picked = tempfile::tempdir().unwrap();
        let expected = tempfile::tempdir().unwrap();
        let canonical = fp_fs::paths::canonicalize(picked.path()).unwrap();
        let expect = expected.path().to_string_lossy().into_owned();
        let reported = expect_path_mismatch(Some(&expect), &canonical).unwrap();
        assert_eq!(reported, canonical.to_string_lossy());
    }

    #[test]
    fn an_expectation_that_does_not_resolve_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = fp_fs::paths::canonicalize(dir.path()).unwrap();
        assert!(expect_path_mismatch(Some("/no/such/path/at/all"), &canonical).is_none());
    }
}
