//! Request/response DTOs for every Tauri command, grouped by domain.
//!
//! Conventions (see `docs/contracts/README.md`):
//! - JSON field names are camelCase (`#[serde(rename_all = "camelCase")]`).
//! - Optional fields are omitted when absent, except explicitly nullable volume metrics.
//! - Byte counts are `number` in TypeScript (safe up to 9 PB).
//! - Timestamps are RFC 3339 strings in UTC, e.g. `2026-12-12T09:41:00Z`.
//! - IDs are opaque strings (see [`crate::ids`]).

pub mod app;
pub mod apps;
pub mod assist;
pub mod common;
pub mod devices;
pub mod files;
pub mod folders;
pub mod junk;
pub mod organize;
pub mod overview;
pub mod settings;
pub mod transfer;

pub use app::*;
pub use apps::*;
pub use assist::*;
pub use common::*;
pub use devices::*;
pub use files::*;
pub use folders::*;
pub use junk::*;
pub use organize::*;
pub use overview::*;
pub use settings::*;
pub use transfer::*;
