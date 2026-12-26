//! Installed apps and what they leave behind (`apps_list`, `apps_preview`).
//! Removing apps reuses the junk pipeline: `apps_preview` returns a `JunkPlan`, which
//! `junk_apply` runs and `junk_undo` reverses.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::junk::JunkHandling;

/// One file or folder that belongs to an app (the app itself, its cache, its settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppFile {
    /// Stable inside one app; sent back to `apps_preview`. Never a path to act on.
    pub key: String,
    /// Plain label: "Application", "Temporary cache", "Preferences", "Settings and local data".
    pub kind: String,
    /// Home-relative display path.
    pub path: String,
    #[ts(type = "number")]
    pub bytes: u64,
    /// True when safe to remove with the app (caches, preferences, the app itself).
    /// False means "review first": settings, sign-in data, documents.
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct InstalledApp {
    /// Bundle id on macOS, a registry key name on Windows.
    pub id: String,
    pub name: String,
    pub version: String,
    /// Size of the app itself.
    #[ts(type = "number")]
    pub bytes: u64,
    /// Days since it was last opened; absent when unknown.
    #[ts(type = "number | null")]
    pub used_days_ago: Option<u32>,
    #[ts(type = "number | null")]
    pub installed_days_ago: Option<u32>,
    /// Open right now: it cannot be removed until it is quit.
    pub running: bool,
    /// Installed for the whole computer (App Store, an installer): macOS asks for an
    /// administrator password before it goes to the Trash, Windows asks for permission.
    #[serde(default)]
    pub needs_admin: bool,
    /// Removed by its own uninstaller (Windows) instead of going to the Trash, so it can't be
    /// put back with Undo. Its other files still go to the Recycle Bin.
    #[serde(default)]
    pub uninstaller: bool,
    pub files: Vec<AppFile>,
}

/// `apps_list` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppsList {
    /// False on platforms where apps cannot be listed.
    pub supported: bool,
    pub apps: Vec<InstalledApp>,
    /// Apps FilePorter leaves out on purpose (system apps, FilePorter itself).
    #[ts(type = "number")]
    pub hidden: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppSelection {
    pub app_id: String,
    /// `AppFile.key`s to remove. The app itself is one of them.
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppsPreviewRequest {
    pub selections: Vec<AppSelection>,
    /// Trash (default) or the Desktop review folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub handling: Option<JunkHandling>,
}

/// `apps_icons` request: which apps' icons to fetch (1 to 100 ids from `apps_list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppIconsRequest {
    pub app_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppIcon {
    pub app_id: String,
    /// `data:image/png;base64,…`, at most 64 pixels wide.
    pub data_url: String,
}

/// `apps_icons` response. Apps without a readable icon are left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppIcons {
    pub icons: Vec<AppIcon>,
}
