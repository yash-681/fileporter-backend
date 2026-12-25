//! The Overview screen in one call (`overview_summary`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::common::Timestamp;
use super::files::ScanSummary;
use super::organize::{CategorySummary, OperationSummary};
use super::transfer::TransferSummary;

/// Live mounted local-volume statistics, independent of folder grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct VolumeStorageSummary {
    /// False when this platform does not implement volume enumeration.
    pub supported: bool,
    pub volumes: Vec<VolumeStorage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct VolumeStorage {
    pub mount_path: String,
    pub display_name: String,
    pub is_startup: bool,
    /// Null means the value could not be obtained or is unsupported.
    #[ts(type = "number | null")]
    pub total_bytes: Option<u64>,
    /// Free filesystem blocks, including space unavailable to this user.
    #[ts(type = "number | null")]
    pub free_bytes: Option<u64>,
    /// Space available to the current user, excluding reserved blocks.
    #[ts(type = "number | null")]
    pub available_bytes: Option<u64>,
    /// macOS capacity available for important resources; distinct from statfs availability.
    #[ts(type = "number | null")]
    pub important_usage_available_bytes: Option<u64>,
    /// macOS: `importantUsageAvailableBytes - availableBytes` (space the system can give
    /// back on demand: purgeable caches, local snapshots, iCloud copies), 0 when not
    /// positive. Not a snapshot total: no public API reports snapshot byte sizes. Null
    /// when either input is unknown and on Windows.
    #[ts(type = "number | null")]
    pub purgeable_bytes: Option<u64>,
    /// APFS snapshot count for this mounted volume. Null when unsupported or unavailable.
    #[ts(type = "number | null")]
    pub snapshot_count: Option<u32>,
    /// APFS snapshots marked purgeable by diskutil. Null when unavailable.
    #[ts(type = "number | null")]
    pub purgeable_snapshot_count: Option<u32>,
}

/// Read-only measurements of known storage locations outside
/// explicitly granted folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpaceInsightsSummary {
    /// False when this platform or the user's home path is unsupported.
    pub supported: bool,
    pub measured_at: Timestamp,
    /// Sum of measured and partial rows; incomplete when `complete` is false.
    #[ts(type = "number")]
    pub measured_bytes: u64,
    /// False if any location was unavailable, partial, or not measured.
    pub complete: bool,
    pub items: Vec<SpaceInsight>,
}

/// Preview cleanup only for explicitly selected catalog IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpaceInsightsPreviewRequest {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpaceInsight {
    /// Stable identifier from FilePorter's fixed per-OS catalog.
    pub id: String,
    pub label: String,
    /// Home-relative display path; never accepted back as a filesystem path.
    pub location: String,
    pub status: SpaceInsightStatus,
    /// Partial rows contain a lower bound; absent when unavailable or not measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub bytes: Option<u64>,
    pub file_count: u32,
    pub size_basis: SpaceInsightSizeBasis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SpaceInsightStatus {
    Measured,
    Partial,
    Unavailable,
    NotMeasured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SpaceInsightSizeBasis {
    Allocated,
    Logical,
}

/// `overview_summary` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OverviewSummary {
    /// Same as `scans_latest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub latest_scan: Option<ScanSummary>,
    /// Category totals of `latestScan` (empty without one), in the same
    /// order as `categories_summary`.
    pub categories: Vec<CategorySummary>,
    /// Duplicate totals of `latestScan`, once a duplicate check finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duplicates: Option<DuplicateTotals>,
    pub devices: DeviceCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_transfer: Option<TransferSummary>,
    /// The 5 newest History rows.
    pub recent_history: Vec<OperationSummary>,
    /// Free space per granted folder, oldest grant first.
    pub folders: Vec<FolderSpace>,
    pub lifetime: LifetimeTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicateTotals {
    pub group_count: u32,
    pub file_count: u32,
    #[ts(type = "number")]
    pub recoverable_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeviceCounts {
    /// Paired computers.
    pub paired: u32,
    /// Paired computers reachable now (0 while sharing is off).
    pub online: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderSpace {
    pub folder_id: String,
    pub display_name: String,
    /// `false` if the folder (or its drive) isn't there now.
    pub available: bool,
    /// Bytes free for this user on the folder's volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub free_bytes: Option<u64>,
    /// Size of the folder's volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub total_bytes: Option<u64>,
}

/// What FilePorter has done so far, from History. Undone changes don't
/// count; pruned operations keep counting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LifetimeTotals {
    /// Actual operation-attributable reclaimed bytes, or null when unavailable.
    #[ts(type = "number | null")]
    pub bytes_freed: Option<u64>,
    /// Duplicate copies removed (to the Trash or the review folder).
    pub duplicates_removed: u32,
    /// Files moved, renamed or copied by Organise and rules.
    pub files_organised: u32,
}
