//! Shared domain types for FilePorter.
//!
//! Everything that crosses the Tauri boundary is defined here, so this crate is
//! the single source of truth for the contract in `/docs/contracts`. The
//! TypeScript types in `/bindings` are generated from it by `cargo test`.

pub mod dto;
pub mod error;
pub mod events;
pub mod ids;
pub mod names;
pub mod redact;
pub mod text;
pub mod time;

pub use error::{AppError, AppResult, ErrorCode};

/// Version of the command/event contract. Bump on every breaking DTO change
/// and record it in `docs/contracts/CHANGELOG.md`.
pub const CONTRACT_VERSION: &str = "0.16.0";

/// Version of the device-to-device wire protocol (sharing). 2 adds
/// heartbeats and resume; 3 adds offers sent in parts (very large folders)
/// and per-file "couldn't send" reasons. Older peers still work (protocol 1:
/// full sends only).
pub const PROTOCOL_VERSION: u32 = 3;

/// Oldest wire protocol this build still talks to.
pub const MIN_PROTOCOL_VERSION: u32 = 1;
