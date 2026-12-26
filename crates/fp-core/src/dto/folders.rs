use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::common::Timestamp;

/// A folder the user granted access to through the native picker. All file
/// access is confined to granted folders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GrantedFolder {
    pub id: String,
    /// Friendly label, e.g. "Downloads".
    pub display_name: String,
    /// Absolute path, for display according to the path display mode.
    pub path: String,
    pub granted_at: Timestamp,
    /// `false` if the folder is currently missing (e.g. drive unplugged).
    pub available: bool,
}

/// `folders_grant` request. The backend opens the native folder picker; the
/// UI never sends a path.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GrantFolderRequest {
    /// Purpose shown in the picker title, e.g. "Choose a folder to scan".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
    /// The picker's initial directory, e.g. "Choose Pictures" opening in
    /// Pictures. Used only if it exists as a directory right now; otherwise
    /// the picker falls back to its normal default with no error. The user
    /// can still navigate anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub start_path: Option<String>,
    /// If the folder the user picks doesn't canonicalize to this path,
    /// nothing is granted: the response reports `mismatch: true` and `path`
    /// (the folder actually picked) so the UI can confirm before anything is
    /// authorised. Ignored if it doesn't itself resolve to an existing
    /// folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expect_path: Option<String>,
}

/// `folders_grant` response. `folder` is absent if the user closed the
/// picker, or if `expectPath` didn't match (`mismatch: true`; nothing was
/// granted).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GrantFolderResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub folder: Option<GrantedFolder>,
    /// `true` only when `expectPath` was set and the user picked a
    /// different folder. `path` then has the folder they actually picked.
    #[serde(default)]
    pub mismatch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path: Option<String>,
}

/// Best-effort access checks for common macOS protected folders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ComputerAccessStatus {
    /// `unknown` when macOS has no existing protected location to probe.
    pub full_disk_access: FullDiskAccessStatus,
    pub protected_folders: Vec<ProtectedFolderAccess>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum FullDiskAccessStatus {
    Granted,
    Restricted,
    Unknown,
    NotApplicable,
}

/// Sharing starts in the background, because macOS may first ask about the
/// device key in the Keychain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SharingStatus {
    Starting,
    Ready,
    /// It couldn't start; the sharing commands say why.
    Unavailable,
}

/// How far FilePorter has got with starting up, for the setup screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StartupStatus {
    pub sharing: SharingStatus,
    /// Checked without making macOS show a question.
    pub full_disk_access: FullDiskAccessStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProtectedFolderAccess {
    /// Common folder name, never an absolute path.
    pub path: String,
    pub status: FolderAccessStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum FolderAccessStatus {
    Accessible,
    Restricted,
    Unavailable,
    Error,
}

/// A macOS Privacy & Security pane to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum PrivacySettingsPane {
    FilesAndFolders,
    FullDiskAccess,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OpenPrivacySettingsRequest {
    pub pane: PrivacySettingsPane,
}

/// A standard, well-known folder `computer_access_grant` can authorise
/// without a native picker (B-2). Not already granted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProposedLocation {
    /// Stable across calls; pass back in `computer_access_grant`.
    pub id: String,
    /// Friendly label, e.g. "Desktop", or the folder's own name for
    /// `other:*` ids.
    pub display_name: String,
    /// Absolute path, for display according to the path display mode.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ComputerAccessProposal {
    /// Existing standard locations not already granted. Empty once
    /// everything proposable has been granted.
    pub locations: Vec<ProposedLocation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ComputerAccessGrantRequest {
    /// Ids from `computer_access_propose`. An id that doesn't resolve (e.g.
    /// stale, or the folder was renamed or removed since) is reported
    /// `missing`, not an error for the whole call.
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ComputerAccessGrantOutcome {
    Granted,
    /// Already granted; not re-granted or duplicated.
    Duplicate,
    Missing,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ComputerAccessGrantResult {
    pub id: String,
    pub outcome: ComputerAccessGrantOutcome,
    /// Set for `granted` and `duplicate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub folder: Option<GrantedFolder>,
    /// Why, for `denied` and `missing`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ComputerAccessGrantResponse {
    /// Same order and length as the request's `ids`.
    pub results: Vec<ComputerAccessGrantResult>,
}
