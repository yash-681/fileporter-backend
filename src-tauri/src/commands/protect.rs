//! Files and folders the user protects from every cleanup and optimization.
//! The list is enforced by the deletion policy, so it applies to every run
//! that goes through it (junk, leftovers, system junk), not just the screen
//! that edits it.

use std::path::{Path, PathBuf};

use fp_core::dto::{
    ProtectedPath, ProtectedPathRequest, ProtectedPaths, ProtectedPickKind, ProtectedPickRequest,
    ProtectedPicked,
};
use fp_core::{AppError, AppResult};
use fp_store::Store;
use tauri::{AppHandle, Runtime, State};
use tauri_plugin_dialog::DialogExt;

use super::blocking;
use crate::state::AppState;

/// Most protected paths a person can keep.
pub const LIMIT: u32 = 500;

/// The user's protected paths as paths (for the policy). Fails closed: if the list cannot
/// be read the run is refused, never treated as "nothing is protected".
pub fn load(store: &Store) -> AppResult<Vec<PathBuf>> {
    Ok(store
        .protected_paths_list()
        .map_err(|e| {
            AppError::internal(format!(
                "Could not read your protected files and folders, so nothing was changed: {e}"
            ))
        })?
        .into_iter()
        .map(|(p, _)| PathBuf::from(p))
        .collect())
}

fn list(store: &Store) -> AppResult<ProtectedPaths> {
    let items = store
        .protected_paths_list()?
        .into_iter()
        .map(|(path, added_at)| {
            let meta = std::fs::symlink_metadata(&path).ok();
            ProtectedPath {
                exists: meta.is_some(),
                is_folder: meta.is_some_and(|m| m.is_dir()),
                path,
                added_at,
            }
        })
        .collect();
    Ok(ProtectedPaths {
        items,
        limit: LIMIT,
    })
}

fn bad(msg: &str) -> AppError {
    AppError::invalid_input(msg).with_details(serde_json::json!({ "field": "path" }))
}

/// Validate and canonicalize a path the user wants to protect.
fn check_new(path: &str) -> AppResult<PathBuf> {
    let p = Path::new(path);
    if !p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(bad("Choose a file or folder by its full path."));
    }
    let canon =
        fp_fs::paths::canonicalize(p).map_err(|_| bad("That file or folder doesn't exist."))?;
    if fp_fs::guard::is_volume_root(&canon) {
        return Err(bad(
            "That is a whole drive. Protect a folder on it instead.",
        ));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .and_then(|h| fp_fs::paths::canonicalize(&h).ok());
    if home.as_ref().is_some_and(|h| h.starts_with(&canon)) {
        return Err(bad(
            "That would protect your whole home folder and block every cleanup. Choose a folder inside it.",
        ));
    }
    Ok(canon)
}

#[tauri::command]
pub async fn protected_paths_list(state: State<'_, AppState>) -> AppResult<ProtectedPaths> {
    let store = state.store.clone();
    blocking(move || list(&store)).await
}

/// Validate and store one path. `None` when it was already protected.
fn add_one(store: &Store, path: &str) -> AppResult<Option<String>> {
    let canon = check_new(path)?;
    if store.protected_paths_list()?.len() >= LIMIT as usize {
        return Err(bad("The protected list is full. Remove something first."));
    }
    let text = canon.to_string_lossy().into_owned();
    Ok(store
        .protected_path_add(&text, &fp_core::time::now())?
        .then_some(text))
}

#[tauri::command]
pub async fn protected_paths_add(
    state: State<'_, AppState>,
    req: ProtectedPathRequest,
) -> AppResult<ProtectedPaths> {
    let store = state.store.clone();
    blocking(move || {
        add_one(&store, &req.path)?;
        list(&store)
    })
    .await
}

/// Open the native file or folder picker and protect what was chosen. The UI
/// never receives or supplies the path, and this grants no access to scan it.
#[tauri::command]
pub async fn protected_paths_pick<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: ProtectedPickRequest,
) -> AppResult<ProtectedPicked> {
    #[cfg(feature = "e2e")]
    let test_pick = crate::e2e::pick().map(|p| vec![p]);
    #[cfg(not(feature = "e2e"))]
    let test_pick: Option<Vec<PathBuf>> = None;
    let paths = match test_pick {
        Some(p) => p,
        None => {
            let (tx, rx) = tokio::sync::oneshot::channel::<Option<Vec<PathBuf>>>();
            let mut picker = app.dialog().file();
            if let Some(title) = req.title {
                picker = picker.set_title(title);
            }
            match req.kind {
                ProtectedPickKind::Files => picker.pick_files(move |p| {
                    let _ = tx.send(
                        p.map(|v| v.into_iter().filter_map(|f| f.into_path().ok()).collect()),
                    );
                }),
                ProtectedPickKind::Folder => picker.pick_folder(move |p| {
                    let _ = tx.send(p.and_then(|f| f.into_path().ok()).map(|p| vec![p]));
                }),
            }
            rx.await.ok().flatten().unwrap_or_default()
        }
    };
    let store = state.store.clone();
    blocking(move || {
        let mut added = Vec::new();
        for path in &paths {
            if let Some(p) = add_one(&store, &path.to_string_lossy())? {
                added.push(p);
            }
        }
        Ok(ProtectedPicked {
            added,
            list: list(&store)?,
        })
    })
    .await
}

/// Remove a path as it was listed. A path that is not listed is not an error.
#[tauri::command]
pub async fn protected_paths_remove(
    state: State<'_, AppState>,
    req: ProtectedPathRequest,
) -> AppResult<ProtectedPaths> {
    let store = state.store.clone();
    blocking(move || {
        store.protected_path_remove(&req.path)?;
        list(&store)
    })
    .await
}
