//! FilePorter Tauri app: wires the core crates to Tauri commands and events.
//!
//! This crate stays thin. Domain logic lives in `fp-*` crates so it can be
//! tested without a window.

mod commands;
mod events;
mod jobs;
mod logging;
mod platform;
mod services;
mod single_instance;
mod state;

use tauri::Manager;

use crate::state::AppState;

/// Every command the UI can call, as `module::command`. The app, the IPC
/// tests and `app_ping`'s `commands` list are all built from this one list.
macro_rules! with_commands {
    ($cb:ident) => {
        $cb!(
            app::app_ping,
            app::platform_capabilities,
            app::storage_volumes,
            app::space_insights,
            app::junk_scan,
            app::junk_index_refresh,
            app::junk_index_status,
            app::junk_nudge_set,
            protect::protected_paths_list,
            protect::protected_paths_add,
            protect::protected_paths_pick,
            protect::protected_paths_remove,
            junk::junk_orphans_scan,
            junk::junk_preview,
            junk::apps_list,
            junk::apps_preview,
            junk::apps_icons,
            junk::junk_apply,
            junk::junk_undo,
            junk::junk_sweep,
            junk::junk_release,
            junk::junk_optimize,
            junk::junk_cancel,
            junk::junk_history,
            junk::junk_system_scan,
            junk::junk_system_clean,
            organize::space_insights_preview,
            app::computer_access_status,
            app::startup_status,
            app::open_privacy_settings,
            app::settings_get,
            app::settings_set,
            app::operation_cancel,
            app::dev_simulate_job,
            app::app_update_check,
            app::app_update_install,
            files::folders_grant,
            files::folders_list,
            files::folders_revoke,
            files::computer_access_propose,
            files::computer_access_grant,
            files::files_scan,
            files::files_cancel,
            files::scans_latest,
            files::scans_list,
            files::files_list,
            files::files_get_metadata,
            files::files_thumbnail,
            files::files_reveal,
            organize::categories_summary,
            organize::categorize_preview,
            organize::categorize_count,
            organize::operation_apply,
            organize::operation_apply_selected,
            organize::history_list,
            organize::operation_detail,
            organize::plan_actions,
            organize::operation_undo,
            organize::history_prune,
            organize::overview_summary,
            organize::duplicates_find,
            organize::duplicates_check_status,
            organize::duplicates_list,
            organize::duplicates_preview,
            organize::duplicates_keep_group,
            organize::duplicates_unkeep_group,
            organize::regenerable_folders_list,
            organize::regenerable_folders_preview,
            organize::folder_duplicates_list,
            organize::folder_duplicates_preview,
            organize::rules_list,
            organize::rules_save,
            organize::rules_delete,
            organize::rules_preview,
            organize::rules_reorder,
            organize::rules_suggestions,
            sharing::device_self,
            sharing::devices_discover_start,
            sharing::devices_discover_stop,
            sharing::devices_list,
            sharing::devices_add_manual,
            sharing::devices_forget,
            sharing::pair_request,
            sharing::pair_respond,
            sharing::pair_cancel,
            sharing::transfer_pick_items,
            sharing::transfer_send,
            sharing::transfer_cancel,
            sharing::transfer_retry,
            sharing::transfer_resume,
            sharing::transfer_accept,
            sharing::transfer_decline,
            sharing::transfer_resolve_conflict,
            sharing::transfers_list,
            assist::suggestions_list,
            assist::suggestions_totals,
            assist::suggestions_dismiss,
            assist::suggestions_restore,
            assist::cleanup_preview,
            assist::transfer_items,
            assist::transfer_item_thumbnail,
            assist::history_item_thumbnail
        )
    };
}

macro_rules! handler_list {
    ($($m:ident :: $f:ident),* $(,)?) => {
        tauri::generate_handler![$($crate::commands::$m::$f),*]
    };
}

macro_rules! name_list {
    ($($m:ident :: $f:ident),* $(,)?) => {
        &[$(stringify!($f)),*]
    };
}

/// Registered handlers (see `with_commands!`).
macro_rules! app_handlers {
    () => {
        with_commands!(handler_list)
    };
}

/// Names of every command, in registration order (`app_ping.commands`).
pub const COMMANDS: &[&str] = with_commands!(name_list);

#[cfg(test)]
mod ipc_tests;

#[cfg(feature = "e2e")]
mod e2e;

/// The command handlers; e2e builds also count each call for the report.
fn handlers() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    fn typed<F: Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static>(f: F) -> F {
        f
    }
    let handler = typed(app_handlers!());
    #[cfg(feature = "e2e")]
    let handler = move |invoke: tauri::ipc::Invoke<tauri::Wry>| {
        e2e::record(invoke.message.command());
        handler(invoke)
    };
    handler
}

/// Test and development builds only: run a separate instance with its own
/// data folder (`FILEPORTER_DATA_DIR`). Release builds always use the
/// standard per-user folder.
fn data_dir_override() -> Option<std::path::PathBuf> {
    if cfg!(any(debug_assertions, feature = "e2e")) {
        std::env::var_os("FILEPORTER_DATA_DIR").map(std::path::PathBuf::from)
    } else {
        None
    }
}

/// Start the sharing node. Failure doesn't stop the app: file features still
/// work and sharing commands report the problem.
/// `key_dir` names the keychain entry of the device key: the data folder
/// the key was first stored for (see `run`), so it survives the folder
/// moving.
fn start_sharing<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
    data_dir: &std::path::Path,
    key_dir: &std::path::Path,
) -> Option<fp_net::Node> {
    let settings = state
        .store
        .settings_get(&state.default_settings)
        .unwrap_or_else(|_| state.default_settings.clone());
    let name = settings.device_name.clone();
    let downloads_dir = app
        .path()
        .download_dir()
        .unwrap_or_else(|_| data_dir.join("Received"));
    // Test runs receive into their own folder, never the real Downloads.
    #[cfg(feature = "e2e")]
    let downloads_dir = std::env::var_os("FILEPORTER_E2E_DOWNLOADS")
        .map(std::path::PathBuf::from)
        .unwrap_or(downloads_dir);
    let port = std::env::var("FILEPORTER_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(fp_net::DEFAULT_PORT);
    // The device key lives in the system keychain in release builds. Debug
    // and test builds (rebuilt often, so macOS would ask for keychain access
    // after each build) use a 0600 file unless FILEPORTER_KEYCHAIN=1.
    let use_keychain = if cfg!(any(debug_assertions, feature = "e2e")) {
        std::env::var("FILEPORTER_KEYCHAIN").is_ok_and(|v| v == "1")
    } else {
        true
    };
    let key_store = if use_keychain {
        fp_net::KeyStore::Keychain {
            service: format!("FilePorter device key ({})", key_dir.display()),
        }
    } else {
        fp_net::KeyStore::File
    };
    let cfg = fp_net::NodeConfig {
        data_dir: data_dir.to_path_buf(),
        key_store,
        store: state.store.clone(),
        events: std::sync::Arc::new(events::TauriSink(app.clone())),
        name,
        os_version: Some(platform::os_version()),
        port,
        downloads_dir,
        discovery: true,
        discoverable: settings.discoverable,
        trash: fp_net::Trash::System,
    };
    #[cfg(feature = "e2e")]
    e2e::hold_sharing();
    match tauri::async_runtime::block_on(fp_net::Node::start(cfg)) {
        Ok(node) => Some(node),
        Err(e) => {
            tracing::error!(error = %e.message, "sharing not started");
            None
        }
    }
}

/// Sharing starts on its own thread, so the window opens at once and can say
/// what is going on: macOS may ask about the device key in the Keychain
/// first, and the user can take as long as they like to answer.
fn start_sharing_in_background<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    data_dir: std::path::PathBuf,
    key_dir: std::path::PathBuf,
) {
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("sharing-start".into())
        .spawn(move || {
            let state = handle.state::<AppState>();
            let node = start_sharing(&handle, &state, &data_dir, &key_dir);
            state.sharing.started(node.clone());
            // Read again: Settings may have been changed while it was starting.
            if let (Some(node), Ok(settings)) =
                (node, state.store.settings_get(&state.default_settings))
            {
                commands::sharing::apply_settings(&state.store, &node, &settings);
            }
        });
    if let Err(e) = spawned {
        tracing::error!(error = %e, "sharing not started");
        app.state::<AppState>().sharing.started(None);
    }
}

/// Database clean-up that nothing at startup has to wait for, on its own
/// thread so the window isn't held back: History journals past the
/// retention setting, rows of scans replaced or interrupted before the last
/// exit, then free pages. Each step takes the database writer only briefly.
/// (Migrations and crash recovery stay in `AppState::open`: they must finish
/// before anything reads the database.)
fn start_maintenance(store: std::sync::Arc<fp_store::Store>) {
    let spawned = std::thread::Builder::new()
        .name("db-maintenance".into())
        .spawn(move || {
            // Let the first screen load before competing for the disk.
            std::thread::sleep(std::time::Duration::from_secs(2));
            state::prune_history(&store);
            store.maintenance();
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "database maintenance not started");
    }
}

/// Lock out a second copy of the app (same data folder) before anything
/// opens the database. `Err`: another copy runs and was asked to show its
/// window; exit. `Ok(None)`: no lock could be taken; run anyway.
fn claim_single_instance(identifier: &str) -> Result<Option<single_instance::Instance>, ()> {
    // Same folder as the data (Local AppData on Windows, Application
    // Support on macOS), or the test/dev instance's own.
    let dir = data_dir_override().or_else(|| dirs::data_local_dir().map(|d| d.join(identifier)));
    let Some(dir) = dir else {
        return Ok(None);
    };
    // Logging isn't set up yet (it lives in the data folder): stderr.
    match single_instance::acquire(&dir) {
        Ok(single_instance::Acquired::Primary(instance)) => Ok(Some(instance)),
        Ok(single_instance::Acquired::Secondary { notified }) => {
            eprintln!("FilePorter is already running (window shown: {notified}); exiting");
            Err(())
        }
        Err(e) => {
            eprintln!("FilePorter: single-instance lock unavailable ({e}); continuing");
            Ok(None)
        }
    }
}

/// Bring the main window to the front (another copy was started).
fn show_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = handle.get_webview_window("main") {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    });
}

/// If this process was started as the privileged helper (re-run by the app
/// with administrator rights for one system cleanup), do that job and exit
/// before any window, database or logging is set up.
fn run_helper_if_requested() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == fp_fs::elevate::HELPER_FLAG) {
        std::process::exit(fp_fs::elevate::helper_main(&args[i + 1..]));
    }
}

pub fn run() {
    run_helper_if_requested();
    let context = tauri::generate_context!();
    let Ok(instance) = claim_single_instance(&context.config().identifier) else {
        return;
    };
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build());
    #[cfg(feature = "e2e")]
    let builder = e2e::install(builder);
    builder
        .setup(move |app| {
            if let Some(instance) = instance {
                let handle = app.handle().clone();
                instance.on_show(move || show_main_window(&handle));
                app.manage(instance);
            }
            // Development and test builds can run a second, independent
            // instance (own identity, database and logs) to test sharing on
            // one computer.
            let data_override = data_dir_override();
            let roaming = app.path().app_data_dir()?;
            // Windows keeps the database in Local AppData (a roaming profile
            // could sync it while in use), moved there once from Roaming. If
            // the move fails, this run keeps using Roaming.
            let mut legacy_move = None;
            let data_dir = match &data_override {
                Some(d) => d.clone(),
                None if cfg!(windows) => {
                    let local = app.path().app_local_data_dir()?;
                    let moved = state::move_legacy_data(&roaming, &local);
                    let dir = if moved.is_ok() {
                        local
                    } else {
                        roaming.clone()
                    };
                    legacy_move = Some(moved);
                    dir
                }
                None => roaming.clone(),
            };
            // The keychain entry keeps the name it got under the original
            // (Roaming on Windows) folder, so the device identity and its
            // pairings survive the move.
            let key_dir = match &data_override {
                Some(d) => d.clone(),
                None => roaming,
            };
            let log_dir = match &data_override {
                Some(d) => d.join("logs"),
                None => app.path().app_log_dir()?,
            };
            let guard = logging::init(&log_dir);
            tracing::info!(
                version = env!("CARGO_PKG_VERSION"),
                contract = fp_core::CONTRACT_VERSION,
                "FilePorter starting"
            );
            match legacy_move {
                Some(Ok(moved)) if !moved.is_empty() => {
                    tracing::info!(
                        files = moved.len(),
                        "data moved from Roaming to Local AppData"
                    );
                }
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "data not moved to Local AppData; using Roaming");
                }
                _ => {}
            }

            let mut state = AppState::open(&data_dir, guard)?;
            // Thumbnails: the OS cache folder (~/Library/Caches on macOS,
            // Local AppData on Windows, ~/.cache on Linux), never the
            // roaming data folder. A separate test instance keeps its own.
            let thumbnail_dir = match &data_override {
                Some(d) => Some(d.join("cache").join("thumbnails")),
                None => app
                    .path()
                    .app_cache_dir()
                    .ok()
                    .map(|d| d.join("thumbnails")),
            };
            match thumbnail_dir {
                Some(dir) => state.set_thumbnail_cache(dir),
                None => tracing::warn!("no cache folder: thumbnails won't be cached"),
            }
            state
                .watch
                .start(std::sync::Arc::new(events::TauriSink(app.handle().clone())));
            start_maintenance(state.store.clone());
            state.junk_watch = std::sync::Arc::new(services::junk_watch::AppJunkWatch::on());
            state.sharing.starting();
            app.manage(state);
            start_sharing_in_background(app.handle().clone(), data_dir, key_dir);
            #[cfg(feature = "e2e")]
            e2e::listen(app);
            Ok(())
        })
        .invoke_handler(handlers())
        .build(context)
        .expect("error while running FilePorter")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                quit_sharing(app);
            }
        });
}

/// On exit: other computers drop this one from their lists at once, and
/// running transfers save exactly where they stopped. Bounded, so quitting
/// never hangs.
fn quit_sharing<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let Some(node) = app.try_state::<AppState>().and_then(|s| s.sharing.now()) else {
        return;
    };
    tauri::async_runtime::block_on(
        node.shutdown_gracefully(std::time::Duration::from_millis(1500)),
    );
}
