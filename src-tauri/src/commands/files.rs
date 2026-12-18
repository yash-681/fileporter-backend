//! Folder grants, scanning and the file browser.

use fp_core::dto::{
    CancelRequest, ComputerAccessGrantOutcome, ComputerAccessGrantRequest,
    ComputerAccessGrantResponse, ComputerAccessGrantResult, ComputerAccessProposal, FileDetail,
    FileItem, FileKind, FileListRequest, GrantFolderRequest, GrantFolderResponse, GrantedFolder,
    IdRequest, Page, PageRequest, ScanRequest, ScanStarted, ScanSummary,
};
use fp_core::{ids, AppError, AppResult, ErrorCode};
use fp_fs::guard::{is_volume_root, GuardError, PathGuard};
use tauri::{AppHandle, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;

use super::blocking;
use crate::platform;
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

/// Standard locations (Home, Desktop, Documents, …) not already granted, so
/// the UI can offer a batch grant with no native picker (B-2).
#[tauri::command]
pub async fn computer_access_propose(
    state: State<'_, AppState>,
) -> AppResult<ComputerAccessProposal> {
    let store = state.store.clone();
    blocking(move || {
        let granted: Vec<_> = store.folders_list()?.into_iter().map(|f| f.path).collect();
        Ok(ComputerAccessProposal {
            locations: platform::computer_access_propose(&granted),
        })
    })
    .await
}

/// Grant several standard locations at once, by id from
/// `computer_access_propose`. Never opens a picker.
#[tauri::command]
pub async fn computer_access_grant(
    state: State<'_, AppState>,
    req: ComputerAccessGrantRequest,
) -> AppResult<ComputerAccessGrantResponse> {
    let store = state.store.clone();
    let watch = state.watch.clone();
    blocking(move || {
        let already: Vec<_> = store.folders_list()?.into_iter().map(|f| f.path).collect();
        let mut granted_any = false;
        let results = req
            .ids
            .into_iter()
            .map(|id| {
                let path = platform::resolve_standard_location(&id);
                let result = grant_resolved(&store, &already, &id, path);
                if result.outcome == ComputerAccessGrantOutcome::Granted {
                    granted_any = true;
                }
                result
            })
            .collect();
        if granted_any {
            watch.refresh();
        }
        Ok(ComputerAccessGrantResponse { results })
    })
    .await
}

/// Grant one already-resolved `computer_access_propose` id (`path` from
/// [`platform::resolve_standard_location`], split out so this part — the
/// canonicalize/volume-root/store-grant logic — is testable with any path,
/// not just the real machine's real standard folders). Never opens a
/// picker; a path that would need one (missing, denied, a whole drive) is
/// reported back, not treated as a hard error for the rest of the batch.
fn grant_resolved(
    store: &fp_store::Store,
    already_granted: &[std::path::PathBuf],
    id: &str,
    path: Option<std::path::PathBuf>,
) -> ComputerAccessGrantResult {
    let not_found = || ComputerAccessGrantResult {
        id: id.to_string(),
        outcome: ComputerAccessGrantOutcome::Missing,
        folder: None,
        message: Some("That location doesn't exist any more.".to_string()),
    };
    let Some(path) = path else {
        return not_found();
    };
    let canonical = match fp_fs::paths::canonicalize(&path) {
        Ok(p) => p,
        Err(e) => {
            let err = grant_error(&e);
            let outcome = if err.code == ErrorCode::PathNotFound {
                ComputerAccessGrantOutcome::Missing
            } else {
                ComputerAccessGrantOutcome::Denied
            };
            return ComputerAccessGrantResult {
                id: id.to_string(),
                outcome,
                folder: None,
                message: Some(err.message),
            };
        }
    };
    if !canonical.is_dir() {
        return not_found();
    }
    // Already trusted: report it, don't re-probe or re-validate.
    if already_granted.iter().any(|g| g == &canonical) {
        let display_name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| canonical.to_string_lossy().into_owned());
        return match store.folder_grant(&canonical, &display_name) {
            Ok(rec) => ComputerAccessGrantResult {
                id: id.to_string(),
                outcome: ComputerAccessGrantOutcome::Duplicate,
                folder: Some(rec.to_dto()),
                message: None,
            },
            Err(e) => ComputerAccessGrantResult {
                id: id.to_string(),
                outcome: ComputerAccessGrantOutcome::Denied,
                folder: None,
                message: Some(AppError::from(e).message),
            },
        };
    }
    if is_volume_root(&canonical) {
        return ComputerAccessGrantResult {
            id: id.to_string(),
            outcome: ComputerAccessGrantOutcome::Denied,
            folder: None,
            message: Some("Choose a specific folder rather than a whole drive.".to_string()),
        };
    }
    // A cheap, read-only probe: the same check `computer_access_status`
    // already uses to detect a macOS TCC block, so a folder the app can't
    // actually read from is never silently granted.
    if let Err(e) = std::fs::read_dir(&canonical) {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            return ComputerAccessGrantResult {
                id: id.to_string(),
                outcome: ComputerAccessGrantOutcome::Denied,
                folder: None,
                message: Some(root_error(&e).message),
            };
        }
    }
    let display_name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| canonical.to_string_lossy().into_owned());
    match store.folder_grant(&canonical, &display_name) {
        Ok(rec) => ComputerAccessGrantResult {
            id: id.to_string(),
            outcome: ComputerAccessGrantOutcome::Granted,
            folder: Some(rec.to_dto()),
            message: None,
        },
        Err(e) => ComputerAccessGrantResult {
            id: id.to_string(),
            outcome: ComputerAccessGrantOutcome::Denied,
            folder: None,
            message: Some(AppError::from(e).message),
        },
    }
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
    use super::{expect_path_mismatch, grant_resolved, ComputerAccessGrantOutcome};
    use fp_store::Store;

    #[test]
    fn granting_a_new_folder_succeeds() {
        let store = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Desktop");
        std::fs::create_dir(&folder).unwrap();

        let result = grant_resolved(&store, &[], "desktop", Some(folder.clone()));
        assert_eq!(result.outcome, ComputerAccessGrantOutcome::Granted);
        assert_eq!(result.id, "desktop");
        let canonical = fp_fs::paths::canonicalize(&folder).unwrap();
        assert_eq!(result.folder.unwrap().path, canonical.to_string_lossy());
        assert_eq!(store.folders_list().unwrap().len(), 1);
    }

    #[test]
    fn granting_an_already_granted_folder_is_reported_as_duplicate_not_regranted() {
        let store = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Documents");
        std::fs::create_dir(&folder).unwrap();
        let canonical = fp_fs::paths::canonicalize(&folder).unwrap();

        let first = grant_resolved(&store, &[], "documents", Some(folder.clone()));
        assert_eq!(first.outcome, ComputerAccessGrantOutcome::Granted);

        let second = grant_resolved(&store, &[canonical], "documents", Some(folder));
        assert_eq!(second.outcome, ComputerAccessGrantOutcome::Duplicate);
        assert_eq!(store.folders_list().unwrap().len(), 1, "no duplicate row");
    }

    #[test]
    fn an_unresolved_or_removed_location_is_reported_missing() {
        let store = Store::open_in_memory().unwrap();
        let unresolved = grant_resolved(&store, &[], "unknown-id", None);
        assert_eq!(unresolved.outcome, ComputerAccessGrantOutcome::Missing);

        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("no-such-folder");
        let removed = grant_resolved(&store, &[], "videos", Some(gone));
        assert_eq!(removed.outcome, ComputerAccessGrantOutcome::Missing);
        assert!(store.folders_list().unwrap().is_empty());
    }

    #[test]
    fn a_volume_root_is_still_refused() {
        let store = Store::open_in_memory().unwrap();
        let result = grant_resolved(&store, &[], "home", Some(std::path::PathBuf::from("/")));
        assert_eq!(result.outcome, ComputerAccessGrantOutcome::Denied);
        assert!(store.folders_list().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_read_access_is_reported_denied() {
        use std::os::unix::fs::PermissionsExt;

        let store = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Locked");
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();

        let result = grant_resolved(&store, &[], "desktop", Some(folder.clone()));

        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(result.outcome, ComputerAccessGrantOutcome::Denied);
        assert!(store.folders_list().unwrap().is_empty());
    }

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
