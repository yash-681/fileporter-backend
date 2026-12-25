//! Tauri command handlers, one module per domain. Every command:
//! - takes at most one argument named `req` (`invoke(name, { req })`),
//! - returns `Result<T, AppError>` so the UI always gets the contract error shape,
//! - runs database and filesystem work on the blocking pool.

pub mod app;
pub mod assist;
pub mod files;
pub mod junk;
pub mod organize;
pub mod protect;
pub mod sharing;

use fp_core::{AppError, AppResult};

/// Run a blocking closure (database, filesystem) off the async runtime.
pub(crate) async fn blocking<T, F>(f: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> AppResult<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| AppError::internal(format!("background task failed: {e}")))?
}
