use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::common::{PageRequest, SortDirection, Timestamp};

/// Category derived from extension / metadata. Matches the prototype's
/// category cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum FileKind {
    Document,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Other,
}

/// `files_scan` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScanRequest {
    pub folder_id: String,
    #[serde(default)]
    pub include_hidden: bool,
}

/// `files_scan` response. Progress arrives on `scan://progress`, the result
/// on `scan://completed` (or `op://completed` with a failed/cancelled status).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScanStarted {
    pub scan_id: String,
    pub operation_id: String,
}

/// One scanned file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FileItem {
    pub id: String,
    pub name: String,
    /// Absolute path for display only; never send it back to the backend.
    pub path: String,
    /// Folder segments relative to the scanned folder, for friendly display,
    /// e.g. `["Work", "2026"]`.
    pub location: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub extension: Option<String>,
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// Filesystem-reported allocation; APFS clone-shared extents may be
    /// counted more than once. Absent when the platform doesn't report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub allocated_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub created_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub modified_at: Option<Timestamp>,
    pub file_kind: FileKind,
    /// Cloud placeholder (iCloud / OneDrive) not downloaded locally. Such
    /// files are never read or hashed.
    #[serde(default)]
    pub is_placeholder: bool,
    #[serde(default)]
    pub is_symlink: bool,
    /// The duplicate group this file belongs to, from `files_list`'s own
    /// scan. Present only once a duplicate check has finished; absent (not
    /// `null`) otherwise, so a client can tell "not checked" from "no
    /// duplicate".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duplicate_group_id: Option<String>,
    /// Within `duplicateGroupId`, whether this is the copy the default keep
    /// order suggests keeping (oldest modified, then shortest path — the
    /// same default `suggestions_list`'s `duplicates` kind uses). Does not
    /// reflect a group the user has explicitly kept a different copy of
    /// with `duplicates_keep_group`; load the group for that. Present
    /// exactly when `duplicateGroupId` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub is_suggested_keep: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum FileSortKey {
    Name,
    Kind,
    Size,
    Modified,
    Location,
    /// Shortcut for the biggest files first (size, descending, whatever
    /// `direction` says).
    Largest,
}

/// `files_list` request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FileListRequest {
    pub scan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kind: Option<FileKind>,
    /// Case-insensitive substring match on the file name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sort: Option<FileSortKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub direction: Option<SortDirection>,
    /// Only files of at least this many bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub min_size: Option<u64>,
    /// Only files of at most this many bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub max_size: Option<u64>,
    /// Only files modified at or after this time (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub modified_after: Option<Timestamp>,
    /// Only files modified before this time (RFC 3339). Files without a
    /// modified time are left out when either date filter is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub modified_before: Option<Timestamp>,
    /// Scope to a subfolder of the scanned folder (`/`-separated, relative,
    /// e.g. `"Work/Clients"`): only files inside it (recursively). The
    /// match is on the exact relative path, so it's case-sensitive except
    /// where SQLite's own `LIKE` folds ASCII case. A leading `/`, `.` and
    /// empty segments are ignored; `..` and drive letters are rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path_prefix: Option<String>,
    #[serde(flatten)]
    pub page: PageRequest,
}

/// `files_get_metadata` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FileDetail {
    pub file: FileItem,
    #[serde(default)]
    pub is_hidden: bool,
    #[serde(default)]
    pub is_read_only: bool,
    /// BLAKE3 content hash (hex), present once computed by duplicate detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub content_hash: Option<String>,
    /// When the file was put in its current folder ("Date Added" in
    /// Finder). Windows keeps no such date: there it is when this copy was
    /// created, which copying or downloading into the folder sets too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub added_at: Option<Timestamp>,
}

/// Summary of the most recent completed scan (used by Overview).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScanSummary {
    pub scan_id: String,
    pub folder_id: String,
    pub folder_name: String,
    pub files_scanned: u32,
    pub folders_scanned: u32,
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// Filesystem-reported allocation sums, deduplicating hard links only.
    /// APFS clones (including exact full clones) and partially shared extents may
    /// be counted more than once; this is not a guaranteed upper bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub allocated_bytes: Option<u64>,
    /// Filesystem-reported lower-bound estimate of bytes exclusively owned
    /// by scanned files (currently APFS). This is separate from allocatedBytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub private_bytes: Option<u64>,
    pub finished_at: Timestamp,
    /// `true` once a watched folder changed after this scan finished (or
    /// while it ran). Rescan to refresh. Best effort: watching may be off.
    #[serde(default)]
    pub stale: bool,
    /// How many changed paths the watcher reported since the scan (best
    /// effort; one file can count more than once).
    #[serde(default)]
    pub changed_since_scan: u32,
    /// Protected, unavailable, or cloud-only paths skipped during the scan. Capped at 50.
    #[serde(default)]
    pub skipped_protected: Vec<SkippedProtectedPath>,
    /// Total protected, unavailable, or intentionally skipped paths, including
    /// those omitted from `skippedProtected` due to the cap.
    #[serde(default)]
    pub skipped_protected_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SkippedProtectedPath {
    /// Path relative to the scanned folder, using `/` separators.
    pub path: String,
    pub reason: ProtectedFolderSkipReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ProtectedFolderSkipReason {
    Tcc,
    Permission,
    Unavailable,
    Cloud,
}
