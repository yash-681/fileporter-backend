//! Devices, pairing and transfers: thin wrappers over `fp_net::Node`.

use std::path::PathBuf;

use fp_core::dto::{
    AcceptTransferRequest, Device, DeviceRef, DeviceSelf, ManualDeviceRequest, Page,
    PairRespondRequest, PairingRef, PairingStarted, PickItemsRequest, PickMode, PickedItems,
    ResolveConflictRequest, SendRequest, Settings, TransferRef, TransferStarted, TransferSummary,
    TransfersListRequest,
};
use fp_core::{AppError, AppResult};
use fp_net::{Node, Selection};
use fp_store::Store;
use tauri::{AppHandle, Runtime, State};
use tauri_plugin_dialog::DialogExt;

use super::blocking;
use crate::state::AppState;

/// Waits while sharing is still starting.
async fn node(state: &AppState) -> AppResult<Node> {
    // Report why sharing didn't start (e.g. Keychain access was denied).
    state.sharing.wait().await.ok_or_else(|| {
        Node::start_error().unwrap_or_else(|| {
            AppError::internal(
                "Sharing couldn't start on this computer. Restart FilePorter and try again.",
            )
        })
    })
}

/// The settings-driven parts of sharing: keep awake, upload limit and the
/// default receive folder (shown on incoming cards).
fn apply_transfer_settings(store: &Store, node: &Node, s: &Settings) {
    node.set_keep_awake(s.keep_awake_during_transfers);
    node.set_bandwidth_limit_kbps(s.bandwidth_limit_kbps);
    node.set_default_dest(default_receive_dir(store, s));
}

/// Everything in Settings the running node follows.
pub fn apply_settings(store: &Store, node: &Node, s: &Settings) {
    node.set_name(&s.device_name);
    node.set_discoverable(s.discoverable);
    apply_transfer_settings(store, node, s);
}

/// The default receive folder from Settings, if it's still granted and
/// reachable; `None` means Downloads.
fn default_receive_dir(store: &Store, s: &Settings) -> Option<PathBuf> {
    let id = s.default_receive_folder_id.as_deref()?;
    let f = store.folder_get(id).ok().flatten()?;
    f.path.is_dir().then_some(f.path)
}

// -------------------------------------------------------------- devices

/// This computer's ID, name, addresses and port, for "Add by IP" on the
/// other computer.
#[tauri::command]
pub async fn device_self(state: State<'_, AppState>) -> AppResult<DeviceSelf> {
    let node = node(&state).await?;
    blocking(move || Ok(node.device_self())).await
}

/// Start advertising and looking for other computers (idempotent). Results
/// arrive as `device://found / updated / lost`.
#[tauri::command]
pub async fn devices_discover_start(state: State<'_, AppState>) -> AppResult<()> {
    node(&state).await?.discover_start()
}

/// Kept for the contract. Discovery keeps running so this computer stays
/// visible to others while FilePorter is open.
#[tauri::command]
pub async fn devices_discover_stop() -> AppResult<()> {
    Ok(())
}

#[tauri::command]
pub async fn devices_list(state: State<'_, AppState>) -> AppResult<Vec<Device>> {
    let node = node(&state).await?;
    blocking(move || Ok(node.devices_list())).await
}

#[tauri::command]
pub async fn devices_add_manual(
    state: State<'_, AppState>,
    req: ManualDeviceRequest,
) -> AppResult<Device> {
    node(&state).await?.add_manual(&req.host, req.port).await
}

#[tauri::command]
pub async fn devices_forget(state: State<'_, AppState>, req: DeviceRef) -> AppResult<()> {
    let node = node(&state).await?;
    blocking(move || node.forget(&req.device_id)).await
}

// -------------------------------------------------------------- pairing

#[tauri::command]
pub async fn pair_request(state: State<'_, AppState>, req: DeviceRef) -> AppResult<PairingStarted> {
    node(&state).await?.pair_request(&req.device_id).await
}

#[tauri::command]
pub async fn pair_respond(state: State<'_, AppState>, req: PairRespondRequest) -> AppResult<()> {
    node(&state)
        .await?
        .pair_respond(&req.pairing_id, req.accept)
}

#[tauri::command]
pub async fn pair_cancel(state: State<'_, AppState>, req: PairingRef) -> AppResult<()> {
    node(&state).await?.pair_cancel(&req.pairing_id);
    Ok(())
}

// ------------------------------------------------------------ transfers

/// Open the native picker. The UI gets a selection token and a summary,
/// never paths.
#[tauri::command]
pub async fn transfer_pick_items<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: PickItemsRequest,
) -> AppResult<PickedItems> {
    let node = node(&state).await?;
    #[cfg(feature = "e2e")]
    if let Some(p) = crate::e2e::pick() {
        let paths = match req.mode {
            PickMode::Folder => vec![p],
            PickMode::Files => std::fs::read_dir(&p)
                .map_err(|e| AppError::from_io(&e))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file())
                .collect(),
        };
        let _ = &app;
        return blocking(move || Ok(node.add_selection(Selection::build(&paths)?))).await;
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<Vec<PathBuf>>>();
    let picker = app.dialog().file().set_title("Choose what to send");
    match req.mode {
        PickMode::Files => picker.pick_files(move |p| {
            let _ = tx.send(p.map(|v| v.into_iter().filter_map(|f| f.into_path().ok()).collect()));
        }),
        PickMode::Folder => picker.pick_folder(move |p| {
            let _ = tx.send(p.and_then(|f| f.into_path().ok()).map(|p| vec![p]));
        }),
    }
    let Some(paths) = rx.await.ok().flatten().filter(|p| !p.is_empty()) else {
        return Ok(PickedItems {
            selection_id: None,
            items: vec![],
            total_bytes: 0,
        });
    };
    blocking(move || Ok(node.add_selection(Selection::build(&paths)?))).await
}

#[tauri::command]
pub async fn transfer_send(
    state: State<'_, AppState>,
    req: SendRequest,
) -> AppResult<TransferStarted> {
    node(&state)
        .await?
        .send(&req.device_id, &req.selection_id)
        .await
}

#[tauri::command]
pub async fn transfer_cancel(state: State<'_, AppState>, req: TransferRef) -> AppResult<()> {
    node(&state).await?.transfer_cancel(&req.transfer_id);
    Ok(())
}

/// Continue an interrupted transfer where it stopped (either side).
#[tauri::command]
pub async fn transfer_resume(state: State<'_, AppState>, req: TransferRef) -> AppResult<()> {
    node(&state).await?.transfer_resume(&req.transfer_id).await
}

#[tauri::command]
pub async fn transfer_retry(
    state: State<'_, AppState>,
    req: TransferRef,
) -> AppResult<TransferStarted> {
    node(&state).await?.retry(&req.transfer_id).await
}

/// Accept into a granted folder, or the default receive folder from
/// Settings (Downloads if none). Fails with `E_DISK_FULL` if the folder
/// lacks space; the transfer then keeps waiting.
#[tauri::command]
pub async fn transfer_accept(
    state: State<'_, AppState>,
    req: AcceptTransferRequest,
) -> AppResult<()> {
    let node = node(&state).await?;
    let store = state.store.clone();
    let defaults = state.default_settings.clone();
    blocking(move || {
        let dest = match &req.dest_folder_id {
            Some(id) => {
                let f = store.folder_get(id)?.ok_or_else(|| {
                    AppError::not_found("That folder is no longer in FilePorter.")
                })?;
                if !f.path.is_dir() {
                    return Err(AppError::new(
                        fp_core::ErrorCode::DestUnavailable,
                        "That folder isn't available. Reconnect the drive or pick another folder.",
                    ));
                }
                f.path
            }
            None => {
                let settings = store.settings_get(&defaults)?;
                default_receive_dir(&store, &settings)
                    .unwrap_or_else(|| node.downloads_dir().to_path_buf())
            }
        };
        node.transfer_accept(&req.transfer_id, dest)
    })
    .await
}

#[tauri::command]
pub async fn transfer_decline(state: State<'_, AppState>, req: TransferRef) -> AppResult<()> {
    node(&state).await?.transfer_decline(&req.transfer_id);
    Ok(())
}

#[tauri::command]
pub async fn transfer_resolve_conflict(
    state: State<'_, AppState>,
    req: ResolveConflictRequest,
) -> AppResult<()> {
    node(&state).await?.resolve_conflict(
        &req.transfer_id,
        &req.item_id,
        req.choice,
        req.apply_to_all,
    )
}

#[tauri::command]
pub async fn transfers_list(
    state: State<'_, AppState>,
    req: Option<TransfersListRequest>,
) -> AppResult<Page<TransferSummary>> {
    let store = state.store.clone();
    let page = req.unwrap_or_default().page;
    blocking(move || store.transfers_list(&page)?).await
}
