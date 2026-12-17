//! Assistant suggestions, dismissals, cleanup/archive previews and previews
//! (thumbnails) for transfer and history items.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::common::{PageRequest, Timestamp};

// --------------------------------------------------------------- suggestions

/// Why a file is suggested for review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SuggestionKind {
    /// At least `largeFileBytes` (default 500,000,000).
    Large,
    /// A temporary or incomplete-download extension (`tmp`, `temp`, `part`,
    /// `crdownload`, `download`), or a FilePorter `.fporter-part` file older
    /// than 7 days.
    Temporary,
    /// An older installer or disk image in a Downloads or Desktop folder.
    /// This does not imply that the application is installed.
    Installer,
    /// A copy in a duplicate group other than the copy suggested to keep.
    /// Only from a scan whose duplicate check finished.
    Duplicates,
    /// Not modified in `olderThanDays` days (default 365). Visible files only.
    Old,
}

/// Default threshold for [`SuggestionKind::Large`].
pub const LARGE_FILE_BYTES: u64 = 500_000_000;
/// Default age for [`SuggestionKind::Old`].
pub const OLD_FILE_DAYS: u32 = 365;

/// `suggestions_list` request: one page of suggestions for a scan. Kinds are
/// listed in the order given (default: large, temporary, installer, duplicates, old).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SuggestionsListRequest {
    pub scan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kinds: Option<Vec<SuggestionKind>>,
    /// Threshold for `large` (default 500,000,000; at least 1,000,000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub large_file_bytes: Option<u64>,
    /// Age for `old` (default 365; 30–36,500).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub older_than_days: Option<u32>,
    #[serde(flatten)]
    pub page: PageRequest,
}

/// One suggestion. The same file can appear under more than one kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SuggestionItem {
    /// Stable across rescans while the file is unchanged: a hash of kind,
    /// folder, relative path, size and modified time. A changed file gets a
    /// new ID (so a dismissal no longer hides it).
    pub suggestion_id: String,
    pub kind: SuggestionKind,
    /// File ID in this scan (pass to `cleanup_preview`, `files_thumbnail`).
    pub file_id: String,
    pub name: String,
    /// Absolute path, display only.
    pub path: String,
    /// Folder segments relative to the scanned folder.
    pub location: Vec<String>,
    #[ts(type = "number")]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub modified_at: Option<Timestamp>,
    /// One-line, user-facing reason.
    pub reason: String,
    /// For `duplicates`: the copy that is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub keep_file_id: Option<String>,
}

/// Count and bytes of one kind's (not dismissed) suggestions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SuggestionTotal {
    pub kind: SuggestionKind,
    pub count: u32,
    #[ts(type = "number")]
    pub bytes: u64,
}

/// `suggestions_list` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SuggestionsPage {
    pub items: Vec<SuggestionItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
    /// One entry per requested kind, in request order.
    pub totals: Vec<SuggestionTotal>,
    /// `false`: no duplicate check has finished for this scan, so there are
    /// no duplicate suggestions yet (nothing is started automatically).
    pub duplicates_checked: bool,
}

/// `suggestions_totals` request: every kind's totals for several scans in
/// one call, instead of one `suggestions_list` per scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SuggestionsTotalsRequest {
    /// 1–500 scan IDs.
    pub scan_ids: Vec<String>,
    /// Threshold for `large` (default 500,000,000; at least 1,000,000).
    /// Applied to every scan the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub large_file_bytes: Option<u64>,
    /// Age for `old` (default 365; 30–36,500). Applied to every scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub older_than_days: Option<u32>,
}

/// One scan's entry in a `suggestions_totals` response. Either `totals` and
/// `duplicatesChecked` are set, or `error` is (e.g. `E_NOT_FOUND` for an
/// unknown or no-longer-available scan) — a problem with one scan never
/// fails the whole call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScanSuggestionTotals {
    pub scan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub totals: Option<Vec<SuggestionTotal>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duplicates_checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<crate::AppError>,
}

/// `suggestions_dismiss` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SuggestionIdsRequest {
    pub suggestion_ids: Vec<String>,
}

/// `suggestions_restore` request: the given IDs, or every dismissal with
/// `all: true`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SuggestionsRestoreRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub suggestion_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub all: Option<bool>,
}

/// `suggestions_dismiss` / `suggestions_restore` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DismissalsChanged {
    /// Rows added or removed by this call.
    pub changed: u32,
    /// Dismissals stored after the call.
    pub dismissed_total: u32,
}

// ------------------------------------------------------------------ cleanup

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum CleanupAction {
    /// Move to the Trash / Recycle Bin (never deleted).
    Trash,
    /// Move into a granted folder (default: "FilePorter Review" in the
    /// scanned folder).
    MoveToFolder,
    /// Zip into `<archiveName>.zip` in a granted folder, verify the zip, then
    /// move the originals to the Trash.
    Archive,
}

/// `cleanup_preview` request: a normal plan for explicitly chosen files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CleanupPreviewRequest {
    pub scan_id: String,
    /// 1–10,000 files of this scan.
    pub file_ids: Vec<String>,
    pub action: CleanupAction,
    /// `moveToFolder` / `archive`: where to put the files or the zip
    /// (default: the scanned folder; `moveToFolder` uses its review folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub dest_folder_id: Option<String>,
    /// `archive`: zip name without `.zip` (default "FilePorter Archive
    /// YYYY-MM-DD"). No slashes; at most 120 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub archive_name: Option<String>,
}

// ------------------------------------------------------- previews elsewhere

/// `transfer_items` request: one page of a transfer's files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferItemsRequest {
    pub transfer_id: String,
    #[serde(flatten)]
    pub page: PageRequest,
}

/// One file of a transfer, as recorded by this computer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferItem {
    /// `item-<n>`; the same ID `transfer://conflict` uses.
    pub item_id: String,
    pub name: String,
    /// Path inside the transfer, `/`-separated, starting with the top-level
    /// item's name.
    pub rel_path: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
}

/// `transfer_item_thumbnail` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TransferItemRef {
    pub transfer_id: String,
    pub item_id: String,
}

/// `history_item_thumbnail` request. `itemId` comes from
/// `OperationItem.itemId` in `operation_detail`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryItemRef {
    pub operation_id: String,
    pub item_id: String,
}
