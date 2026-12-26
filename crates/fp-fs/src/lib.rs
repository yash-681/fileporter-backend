//! Filesystem layer for FilePorter: path guard, scanner, metadata,
//! categoriser, no-clobber file operations, trash and platform adapters.
//!
//! No Tauri and no database here: callers pass callbacks for progress,
//! results and cancellation, so everything is testable against a temp dir.

pub mod apps;
pub mod archive;
pub mod categorize;
pub mod disk;
pub mod elevate;
pub mod finder;
pub mod guard;
pub mod hash;
pub mod insights;
pub mod junk_rules;
pub mod junk_scan;
pub mod ops;
pub mod orphans;
pub mod paths;
pub mod platform;
pub mod policy;
pub mod privileged;
pub mod recycle;
pub mod reveal;
pub mod scan;
#[cfg(windows)]
pub mod shell_image;
pub mod sink;
pub mod thumbnail;
pub mod tool_runner;
pub mod win;
pub mod winapps;

pub use categorize::{kind_for_extension, Classifier};
pub use guard::{GuardError, PathGuard};
pub use scan::{scan, ScanError, ScanOptions, ScanStats, ScannedFile};
pub mod trash;
