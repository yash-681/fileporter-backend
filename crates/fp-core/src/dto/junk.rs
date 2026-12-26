//! Whole-user junk and app-cache measurement (`junk_scan`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::common::Timestamp;
use super::overview::SpaceInsightSizeBasis;

/// `junk_scan` response: read-only measurements of rule-defined locations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkScanSummary {
    /// False when this platform or the user's home path is unsupported.
    pub supported: bool,
    pub measured_at: Timestamp,
    /// False if any location was unavailable, partial or not measured.
    pub complete: bool,
    /// Sum of `totalBytes` over measured and partial rows (lower bound unless `complete`).
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// Sum of `reclaimableBytes`: only items old enough for their rule.
    #[ts(type = "number")]
    pub reclaimable_bytes: u64,
    pub items: Vec<JunkItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkItem {
    /// Stable rule id; never a path.
    pub id: String,
    pub label: String,
    /// Home-relative display path; never accepted back as a filesystem path.
    pub location: String,
    pub risk: JunkRisk,
    pub mode: JunkMode,
    pub status: JunkStatus,
    /// Everything under the location; a lower bound unless `measured`.
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// Part of `totalBytes` that is old enough and not excluded.
    #[ts(type = "number")]
    pub reclaimable_bytes: u64,
    pub file_count: u32,
    /// Entries that could be cleaned individually (0 for tool-cleaned rules).
    pub candidate_count: u32,
    pub size_basis: SpaceInsightSizeBasis,
    /// Why this is safe (or what is lost); shown with the item.
    pub rebuild_note: String,
    /// App that must be closed first, when the rule names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub owner_app: Option<String>,
    pub min_age_days: u32,
    /// True when macOS or Windows denied access to part of the location.
    pub access_denied: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// When this location was last measured (may be earlier than the response).
    pub measured_at: Timestamp,
    /// True when the numbers come from the index rather than a fresh walk.
    pub cached: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JunkRisk {
    /// Rebuildable.
    Safe,
    /// The user may care; never preselected.
    Review,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JunkMode {
    /// Moved to an undoable holding folder, removed after a delay.
    Quarantine,
    /// Sent to the OS Trash.
    Trash,
    /// Moved into a visible review folder (on the Desktop) the user can open.
    ReviewFolder,
    /// Cleaned by the owning tool (for example `brew cleanup`).
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JunkStatus {
    Measured,
    Partial,
    Unavailable,
    Cancelled,
}

// ---- cleanup: preview, apply, undo, sweep ----

/// `junk_preview` request: rule ids from `junk_scan`, never paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkPreviewRequest {
    pub ids: Vec<String>,
    /// Where the user wants the items to go. Absent: each location's own default
    /// (a 7-day holding folder for rebuildable caches). Tool-cleaned locations ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub handling: Option<JunkHandling>,
    /// Leftover apps (ids from `junk_orphans_scan`) to clean instead of rules.
    /// Give either `ids` or `orphanApps`, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub orphan_apps: Option<Vec<String>>,
}

/// The user's choice of where cleaned items go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JunkHandling {
    /// Send to the OS Trash (empty it to get the space back).
    Trash,
    /// Move into the review folder on the Desktop.
    ReviewFolder,
}

/// A saved, expiring preview of what `junk_apply` would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkPlan {
    pub plan_id: String,
    pub expires_at: Timestamp,
    pub item_count: u32,
    /// Bytes the plan would move (measured as in `junk_scan`).
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// Days quarantined items stay undoable.
    pub quarantine_days: u32,
    pub groups: Vec<JunkPlanGroup>,
}

/// How many blocked entries a group lists in `busy`; `ownerBusyCount` is always the full number.
pub const BUSY_LISTED: usize = 25;

/// One entry that will be skipped because the app that owns it is running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkBusyItem {
    /// The entry's name inside the group's location (never a full path).
    pub name: String,
    /// The app that owns it: a bundle id on macOS, a program name on Windows.
    pub app: String,
    /// The app's name as people know it (for example "Spotify"), when it could be found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub app_name: Option<String>,
    /// Where the entry lives, as shown elsewhere (for example `~/Library/Caches/com.spotify.client`).
    pub location: String,
    #[ts(type = "number")]
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkPlanGroup {
    pub id: String,
    pub label: String,
    pub location: String,
    pub risk: JunkRisk,
    pub mode: JunkMode,
    pub item_count: u32,
    #[ts(type = "number")]
    pub bytes: u64,
    /// A few entry names, for display.
    pub sample: Vec<String>,
    /// Entries left out (recent, partly unreadable, protected, or changed).
    pub skipped_count: u32,
    /// Entries whose owning app is running right now; they are skipped on apply
    /// unless the app is closed first.
    pub owner_busy_count: u32,
    /// The entries behind `ownerBusyCount` (at most `BUSY_LISTED`), so the screen can say which
    /// entry is blocked and which app holds it. Absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub busy: Vec<JunkBusyItem>,
    /// For tool-cleaned groups: the tool that will run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tool: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkApplyRequest {
    pub plan_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkApplyResult {
    pub op_id: String,
    pub moved: u32,
    pub skipped: u32,
    pub failed: u32,
    /// Bytes held in quarantine (undoable until they expire).
    #[ts(type = "number")]
    pub quarantined_bytes: u64,
    /// Bytes sent to the Trash.
    #[ts(type = "number")]
    pub trashed_bytes: u64,
    /// Bytes moved into the review folder.
    #[serde(default)]
    #[ts(type = "number")]
    pub reviewed_bytes: u64,
    /// The review folder the items went to (absent when nothing was moved there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub review_folder: Option<String>,
    /// Apps removed by their own uninstaller (Windows), with what went along. Counted in
    /// `moved`, but `junk_undo` can't bring them back: they have to be installed again.
    #[serde(default)]
    pub uninstalled: u32,
    #[serde(default)]
    #[ts(type = "number")]
    pub uninstalled_bytes: u64,
    pub tools_run: u32,
    pub cancelled: bool,
    pub skipped_reasons: Vec<JunkReasonCount>,
    /// Chosen apps that are still installed, and why. Their files were left alone too.
    #[serde(default)]
    pub app_problems: Vec<JunkAppProblem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkAppProblem {
    pub app_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkReasonCount {
    pub reason: String,
    pub count: u32,
}

/// `junk_release` request: remove what these cleanups set aside, now, without waiting for the undo window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkReleaseRequest {
    /// Cleanup ids (`opId` from `junk_apply` / `junk_history`). 1 to 50.
    pub op_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkUndoRequest {
    pub op_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkUndoResult {
    pub restored: u32,
    /// Items that cannot be put back (tool runs, Trash without a known
    /// location, expired or skipped items).
    pub not_undoable: u32,
    /// Those of `not_undoable` that an app's own uninstaller removed (Windows): the app
    /// has to be installed again.
    #[serde(default)]
    pub uninstalled: u32,
    /// Items that could not be restored now (for example the name is taken).
    pub failed: u32,
}

/// `junk_sweep` response: quarantine items whose undo window ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkSweepResult {
    pub purged: u32,
    #[ts(type = "number")]
    pub purged_bytes: u64,
    pub failed: u32,
    /// Bytes still held in quarantine afterwards.
    #[ts(type = "number")]
    pub quarantined_bytes: u64,
}

/// `junk_orphans_scan` response: data left behind by apps that are no longer
/// installed. Review-only; nothing is preselected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OrphanScanSummary {
    /// False when this platform or the user's home path is unsupported.
    pub supported: bool,
    pub measured_at: Timestamp,
    /// How many installed apps or products were found to compare against.
    pub installed_count: u32,
    #[ts(type = "number")]
    pub total_bytes: u64,
    pub apps: Vec<OrphanApp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OrphanApp {
    /// Bundle id (macOS) or folder name (Windows); never a path.
    pub id: String,
    #[ts(type = "number")]
    pub bytes: u64,
    /// Home-relative display paths of what would be removed.
    pub locations: Vec<String>,
    /// Latest change anywhere in the leftover data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_modified: Option<Timestamp>,
    /// Why FilePorter believes this is left over.
    pub evidence: Vec<String>,
}

// ---- system locations (administrator rights) ----

/// `junk_system_scan` response: system-wide junk that needs administrator
/// rights to remove. Measuring needs none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SystemJunkSummary {
    /// False when this platform or the user's home path is unsupported.
    pub supported: bool,
    /// Whether removal can be requested (the OS administrator prompt is used).
    pub helper_enabled: bool,
    pub measured_at: Timestamp,
    #[ts(type = "number")]
    pub total_bytes: u64,
    pub items: Vec<SystemJunkItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SystemJunkItem {
    /// Stable rule id (`sys-...`); never a path.
    pub id: String,
    pub label: String,
    pub location: String,
    pub status: JunkStatus,
    /// Old enough and removable by the helper.
    #[ts(type = "number")]
    pub total_bytes: u64,
    pub entry_count: u32,
    pub min_age_days: u32,
    pub rebuild_note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub note: Option<String>,
}

/// `junk_system_clean` request: system rule ids from `junk_system_scan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SystemCleanRequest {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SystemCleanResult {
    /// Journal id; empty when the administrator prompt was cancelled.
    pub op_id: String,
    pub removed: u32,
    #[ts(type = "number")]
    pub removed_bytes: u64,
    pub skipped: u32,
    /// The person declined the administrator prompt; nothing was changed.
    pub cancelled: bool,
    pub skipped_reasons: Vec<JunkReasonCount>,
}

// ---- index, refresh and the "junk piled up" nudge ----

/// `junk_index_status` response: what the persistent index holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkIndexStatus {
    /// Locations with an index row.
    pub entries: u32,
    /// Rows that will be measured again on the next `junk_scan`.
    pub stale_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub oldest_measured_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub newest_measured_at: Option<Timestamp>,
    /// Rows older than this many days are always measured again.
    pub ttl_days: u32,
    /// Reclaimable bytes of rebuildable (`safe`) locations, as last measured.
    #[ts(type = "number")]
    pub safe_reclaimable_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_cleaned_at: Option<Timestamp>,
    /// Off until the user turns it on.
    pub nudge_enabled: bool,
    /// True when the nudge is on, enough junk has piled up (2 GiB) and the
    /// last cleanup was at least 14 days ago.
    pub nudge_suggested: bool,
}

/// `junk_nudge_set` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkNudgeRequest {
    pub enabled: bool,
}

// ---- files and folders the user protects from every cleanup ----

/// One protected file or folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProtectedPath {
    /// Absolute path, as chosen by the user (a symlink is stored as its target).
    pub path: String,
    pub added_at: Timestamp,
    /// False when the file or folder is gone (the entry can still be removed).
    pub exists: bool,
    /// True for a folder: everything inside it is protected too.
    pub is_folder: bool,
}

/// `protected_paths_*` response: the whole list, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProtectedPaths {
    pub items: Vec<ProtectedPath>,
    /// Most entries allowed.
    pub limit: u32,
}

/// `protected_paths_pick` request: the backend opens the native picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProtectedPickRequest {
    pub kind: ProtectedPickKind,
    /// Picker window title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ProtectedPickKind {
    /// One or more files.
    Files,
    /// One folder.
    Folder,
}

/// `protected_paths_pick` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProtectedPicked {
    /// Paths newly protected by this pick (empty when the picker was closed,
    /// or everything picked was already protected).
    pub added: Vec<String>,
    /// The whole list afterwards.
    pub list: ProtectedPaths,
}

/// `protected_paths_add` and `protected_paths_remove` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProtectedPathRequest {
    /// Absolute path of an existing file or folder (for removal, as listed).
    pub path: String,
}

// ---- Optimize and history ----

/// `junk_optimize` response: a visible tidy-up, step by step. Nothing in it
/// removes anything that is still inside its undo window or any new junk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkOptimizeResult {
    pub ran_at: Timestamp,
    pub steps: Vec<JunkOptimizeStep>,
    /// Set-aside items whose undo window ended and which were removed for good.
    pub released_items: u32,
    #[ts(type = "number")]
    pub freed_bytes: u64,
    /// Items still set aside, and so still undoable.
    pub waiting_items: u32,
    #[ts(type = "number")]
    pub waiting_bytes: u64,
    /// When the first waiting item's undo window ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_release_at: Option<Timestamp>,
    /// Locations that were measured again (the rest were up to date).
    pub remeasured_locations: u32,
    /// Rebuildable (`safe`) junk found after measuring.
    #[ts(type = "number")]
    pub reclaimable_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkOptimizeStep {
    /// `release-expired`, `resolve-interrupted` or `remeasure`.
    pub id: String,
    pub label: String,
    pub status: JunkOptimizeStepStatus,
    /// One plain sentence about what happened.
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JunkOptimizeStepStatus {
    /// Did something.
    Done,
    /// Nothing to do.
    NothingToDo,
    Failed,
    /// Stopped by `junk_cancel` before it finished.
    Cancelled,
}

/// `junk_history` response: past cleanups, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkHistory {
    pub operations: Vec<JunkOperation>,
    /// All cleanups on record, including ones not listed.
    pub total: u32,
    /// The most recent Optimize run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_optimize: Option<JunkOptimizeResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkOperation {
    /// Pass to `junk_undo`.
    pub op_id: String,
    pub kind: JunkOperationKind,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub finished_at: Option<Timestamp>,
    pub status: JunkOperationStatus,
    /// Items that were moved, trashed, cleaned by a tool or removed.
    pub items: u32,
    pub skipped: u32,
    pub failed: u32,
    /// Bytes still set aside (undoable until the window ends).
    #[ts(type = "number")]
    pub set_aside_bytes: u64,
    /// Bytes sent to the Trash.
    #[ts(type = "number")]
    pub trashed_bytes: u64,
    /// Bytes moved into the review folder.
    #[serde(default)]
    #[ts(type = "number")]
    pub reviewed_bytes: u64,
    /// Bytes removed for good (system cleanups, or after the undo window).
    #[ts(type = "number")]
    pub removed_bytes: u64,
    /// Items that `junk_undo` could put back now.
    pub undoable_items: u32,
    /// Items already put back.
    pub restored_items: u32,
    /// Items removed for good after their undo window ended.
    pub expired_items: u32,
    /// Items cleaned by a tool (never undoable).
    pub tool_items: u32,
    /// Apps removed by their own uninstaller (never undoable), and their size.
    #[serde(default)]
    pub uninstalled_items: u32,
    #[serde(default)]
    #[ts(type = "number")]
    pub uninstalled_bytes: u64,
    /// When the first set-aside item's undo window ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub undo_until: Option<Timestamp>,
    pub can_undo: bool,
    /// The biggest locations touched, largest first (at most 5).
    pub locations: Vec<JunkOperationLocation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JunkOperationKind {
    /// App caches, logs and developer caches.
    Cleanup,
    /// Data left behind by removed apps.
    Leftovers,
    /// System locations, removed with administrator rights.
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JunkOperationStatus {
    InProgress,
    /// Finished; some or all of it may still be undoable.
    Done,
    /// Everything that was cleaned has been put back.
    Undone,
    PartlyUndone,
    /// Nothing was changed (everything was skipped or failed).
    NothingChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkOperationLocation {
    pub id: String,
    pub label: String,
    pub items: u32,
    #[ts(type = "number")]
    pub bytes: u64,
}

/// `junk_cancel` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JunkCancelResult {
    /// Junk jobs that were running and have been asked to stop (0: none).
    pub stopped_jobs: u32,
}
