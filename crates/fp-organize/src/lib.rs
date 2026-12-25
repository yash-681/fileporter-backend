//! Organisation: plan → apply → undo, with a journal.
//!
//! - `plan`: turns a request (categorise, duplicates, rules) into a
//!   concrete list of changes, stored so apply runs exactly what was shown.
//! - `apply`: checks the plan is still accurate, then makes each change,
//!   journalling it first. Never overwrites: Replace sends the existing file
//!   to the Trash.
//! - `undo`: reverses an operation if every file is still where it was left.
//! - `history`: summaries for the History screen.
//! - `recover`: settles operations a crash interrupted.
//! - `cleanup`: whole-folder cleanups (regenerable and duplicate folders).
//! - `file_cleanup`: trash, move or archive explicitly chosen files.

pub mod apply;
pub mod apps;
pub mod cleanup;
pub mod context;
pub mod duplicates;
pub mod dupsets;
pub mod file_cleanup;
pub mod history;
pub mod insights_cleanup;
pub mod junk;
pub mod junk_history;
pub mod junk_index;
pub mod plan;
pub mod protect;
pub mod recover;
pub mod rules;
#[cfg(feature = "sandbox")]
pub mod sandbox;
pub mod suggest;
pub mod undo;

pub use plan::StoredPlan;
