//! Categories, duplicates, rules, plans (preview), operations and history.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::common::{PageRequest, Timestamp};
use super::files::{FileItem, FileKind};
use super::settings::DuplicateAction;

// ---------------------------------------------------------------- categories

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CategorySummary {
    pub kind: FileKind,
    pub file_count: u32,
    #[ts(type = "number")]
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScanRef {
    pub scan_id: String,
}

/// `categories_summary` request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CategoriesSummaryRequest {
    pub scan_id: String,
    /// Scope to a subfolder of the scanned folder (`/`-separated, relative,
    /// recursive), e.g. `"Work/Clients"`. Same shape as
    /// `CategorizePreviewRequest.pathPrefix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path_prefix: Option<String>,
}

/// `categorize_preview` request: plan moving every scanned file into a
/// category folder (e.g. `Documents/`) under `destFolderId` (default: the
/// scanned folder itself).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CategorizePreviewRequest {
    pub scan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub dest_folder_id: Option<String>,
    /// Limit to these kinds; all kinds when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kinds: Option<Vec<FileKind>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conflict_policy: Option<ConflictPolicy>,
    /// Folder layout: by type (default) or by modified date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub layout: Option<OrganizeLayout>,
    /// Subfolders (relative to the scanned folder, `/`-separated) left out
    /// of the plan, e.g. `["Work/Clients"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub exclude_paths: Option<Vec<String>>,
    /// Also move files inside detected code projects (default `false`:
    /// moving files out of a project breaks it). See `Plan.skippedProjects`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub include_projects: Option<bool>,
    /// Scope to one subfolder of the scanned folder (`/`-separated,
    /// relative, recursive), e.g. `"Work/Clients"`: only match files inside
    /// it. Combines with `excludePaths` (a path under both is left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path_prefix: Option<String>,
}

/// `categorize_count` response: the same match `categorize_preview` would
/// report, without writing a plan row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CategorizeCount {
    pub action_count: u32,
    #[ts(type = "number")]
    pub total_bytes: u64,
}

/// How `categorize_preview` names the folders it sorts into.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum OrganizeLayout {
    /// `Documents/`, `Images/`, … (the default).
    #[default]
    Type,
    /// `2026/03 March/` by the file's modified time (local time zone);
    /// files without one go to `Undated/`.
    Date,
}

// ---------------------------------------------------------------- duplicates

/// A set of files with identical content (same size and BLAKE3 hash).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicateGroup {
    pub group_id: String,
    /// BLAKE3 hex digest shared by every file in the group.
    pub content_hash: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// The suggested copy first, then by path. At most
    /// [`DUPLICATE_GROUP_FILES`] in `duplicates_list`; `fileCount` is the
    /// group's real size.
    pub files: Vec<FileItem>,
    /// Copies in the group (may be more than `files.len()`).
    pub file_count: u32,
    /// The copy suggested to keep (oldest by default). Always one per group,
    /// and always included in `files`.
    pub suggested_keep_id: String,
    /// Space freed by removing every copy except one.
    #[ts(type = "number")]
    pub recoverable_bytes: u64,
    /// Where the copies live, most protective first: `project` if any copy
    /// is in a code project, else `dependency` if any is in a dependency or
    /// build folder, else `user`.
    #[serde(default)]
    pub context: CopyContext,
    /// `safe`: loose media/documents or obvious copy names; `keep`: project
    /// or dependency files (removing them can break a project); `review`:
    /// the rest.
    #[serde(default)]
    pub confidence: DuplicateConfidence,
    /// One plain line explaining the group, e.g. "Same photo saved twice in
    /// Downloads".
    #[serde(default)]
    pub reason: String,
    /// Whether the UI should pre-select the extra copies (`confidence ==
    /// safe`). The suggested copy is never selected.
    #[serde(default)]
    pub preselect: bool,
    /// The user chose to keep every copy (`duplicates_keep_group`). Only
    /// listed with `includeKept`.
    #[serde(default)]
    pub kept: bool,
}

/// Where a copy lives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum CopyContext {
    /// A loose file of the user's (Downloads, Documents…).
    #[default]
    User,
    /// Inside a code project (a folder with package.json, Cargo.toml, .git…).
    Project,
    /// Inside a dependency or build folder (node_modules, .terraform, venv,
    /// target, build, dist…).
    Dependency,
}

/// How sure FilePorter is that the extra copies can go.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum DuplicateConfidence {
    Safe,
    #[default]
    Review,
    Keep,
}

/// Which copy `duplicates_list` suggests keeping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum KeepPolicy {
    /// Oldest modified (then shortest path).
    #[default]
    Oldest,
    /// Newest modified (then shortest path).
    Newest,
    /// Shortest path (then alphabetical).
    ShortestPath,
    /// A copy inside `keepFolderPath` (then oldest).
    InFolder,
}

/// Which files are compared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum DuplicateScope {
    /// Only the files of `scanId`.
    #[default]
    Scan,
    /// The latest completed scan of every granted folder.
    AllFolders,
}

/// Groups, files and bytes for one context, in `DuplicatesPage.contextCounts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ContextCount {
    pub context: CopyContext,
    pub group_count: u32,
    pub file_count: u32,
    #[ts(type = "number")]
    pub recoverable_bytes: u64,
}

/// `duplicates_find` request. `scope: "allFolders"` also hashes files whose
/// size matches a file in another granted folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicatesFindRequest {
    pub scan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope: Option<DuplicateScope>,
}

/// `duplicates_check_status` response (`null` when no check is running): the
/// duplicate check running now for a scan and scope (request:
/// `DuplicatesFindRequest`), with the last `op://progress` it sent. Lets a
/// screen opened mid-check show it and follow it instead of starting another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicatesCheckStatus {
    pub operation_id: String,
    /// Absent until the check has reported progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub progress: Option<crate::events::OpProgress>,
}

/// `duplicates_keep_group` / `duplicates_unkeep_group` request. Kept groups
/// are remembered by content, so they stay kept after a rescan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicateGroupRef {
    pub scan_id: String,
    pub group_id: String,
}

/// Files listed per group in `duplicates_list`.
pub const DUPLICATE_GROUP_FILES: usize = 50;

/// `duplicates_list` request: one page of groups, most space to free first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicatesListRequest {
    pub scan_id: String,
    #[serde(flatten)]
    pub page: PageRequest,
    /// Contexts to list. Default `["user"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub contexts: Option<Vec<CopyContext>>,
    /// Hide groups whose files are smaller than this. Default 65,536; `0`
    /// lists everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub min_size_bytes: Option<u64>,
    /// Which copy to suggest keeping. Default `oldest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub keep_policy: Option<KeepPolicy>,
    /// For `keepPolicy: "inFolder"`: a folder relative to the scanned folder
    /// (or an absolute path inside a granted folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub keep_folder_path: Option<String>,
    /// Also list groups kept with `duplicates_keep_group`. Default `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub include_kept: Option<bool>,
    /// Default `scan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope: Option<DuplicateScope>,
}

/// Default `DuplicatesListRequest.minSizeBytes`.
pub const DUPLICATE_MIN_SIZE: u64 = 65_536;

/// `duplicates_list` response: a page of groups plus totals for all of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicatesPage {
    pub items: Vec<DuplicateGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
    pub group_count: u32,
    pub file_count: u32,
    #[ts(type = "number")]
    pub recoverable_bytes: u64,
    /// `true` once a duplicate check has finished for this scan (kept across
    /// restarts). `false` means the groups are empty because nobody checked
    /// yet, not because there are no duplicates.
    #[serde(default)]
    pub checked: bool,
    /// Every group of the scan per context (whatever the filters; kept
    /// groups not counted), so the UI can say "31,900 project groups hidden".
    /// Always the three contexts, in the order user, project, dependency.
    #[serde(default)]
    pub context_counts: Vec<ContextCount>,
    /// Groups hidden because they were kept (`duplicates_keep_group`).
    #[serde(default)]
    pub kept_group_count: u32,
    /// Groups of the chosen contexts hidden by `minSizeBytes`.
    #[serde(default)]
    pub small_group_count: u32,
}

/// `duplicates_preview` request. The backend refuses a plan that would remove
/// every copy in a group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicatesPreviewRequest {
    pub scan_id: String,
    pub file_ids: Vec<String>,
    pub action: DuplicateAction,
    /// The scope the files were listed with. Default `scan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope: Option<DuplicateScope>,
}

// ------------------------------------------------- regenerable folders

/// What kind of dependency or build folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RegenerableKind {
    /// node_modules, bower_components.
    Packages,
    /// .terraform.
    Terraform,
    /// venv, .venv.
    PythonEnv,
    /// __pycache__, .mypy_cache, .pytest_cache, .tox, .gradle.
    Cache,
    /// target, build, dist, .next, .nuxt.
    BuildOutput,
    /// vendor, Pods.
    Vendor,
}

/// A dependency or build folder that can be deleted and created again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RegenerableFolder {
    /// Absolute path (display only).
    pub path: String,
    /// Path relative to the scanned folder; pass it to
    /// `regenerable_folders_preview`.
    pub rel_path: String,
    pub name: String,
    pub kind: RegenerableKind,
    /// Scanned files inside (hidden files only if the scan included them).
    #[ts(type = "number")]
    pub size_bytes: u64,
    pub file_count: u32,
    /// The project folder holding it, relative to the scanned folder (`""`
    /// for the scanned folder itself).
    pub project_rel_path: String,
    pub project_name: String,
    /// How to get it back, e.g. "npm install".
    pub restore_hint: String,
}

/// `regenerable_folders_list` response: top-most folders only (a
/// node_modules inside another is part of it), biggest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RegenerableFolders {
    pub items: Vec<RegenerableFolder>,
    #[ts(type = "number")]
    pub total_bytes: u64,
    pub file_count: u32,
}

/// `regenerable_folders_preview` / `folder_duplicates_preview` request:
/// whole folders to move to the Trash, by `relPath`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderPathsRequest {
    pub scan_id: String,
    pub folder_paths: Vec<String>,
}

// ------------------------------------------------ whole-folder duplicates

/// One copy in a [`FolderDuplicateSet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DuplicateFolder {
    /// Absolute path (display only).
    pub path: String,
    /// Relative to the scanned folder; pass it to `folder_duplicates_preview`.
    pub rel_path: String,
    pub name: String,
    pub context: CopyContext,
}

/// Folders whose whole trees are identical (same relative paths, sizes and
/// content hashes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderDuplicateSet {
    pub set_id: String,
    /// Size of one copy.
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// Files in one copy.
    pub file_count: u32,
    /// The suggested copy first (shortest path), then by path.
    pub folders: Vec<DuplicateFolder>,
    pub suggested_keep_rel_path: String,
    #[ts(type = "number")]
    pub recoverable_bytes: u64,
}

/// `folder_duplicates_list` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderDuplicatesListRequest {
    pub scan_id: String,
    #[serde(flatten)]
    pub page: PageRequest,
}

/// `folder_duplicates_list` response, most space to free first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderDuplicatesPage {
    pub items: Vec<FolderDuplicateSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
    pub set_count: u32,
    #[ts(type = "number")]
    pub recoverable_bytes: u64,
    /// Same as `DuplicatesPage.checked`: folder duplicates use the hashes
    /// from the last duplicate check.
    pub checked: bool,
}

// --------------------------------------------------------------------- rules

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum RuleCondition {
    /// Name contains any of the values (case-insensitive).
    NameContains { values: Vec<String> },
    /// Name starts with any of the values (case-insensitive).
    NameStartsWith { values: Vec<String> },
    /// Extension is one of the values (without dot, case-insensitive).
    Extension { values: Vec<String> },
    /// Last modified more than `days` ago.
    OlderThan { days: u32 },
    /// Larger than `bytes`.
    LargerThan {
        #[ts(type = "number")]
        bytes: u64,
    },
    /// File kind is one of the values.
    Kind { values: Vec<FileKind> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum RuleAction {
    /// Move into `destination` (folder segments under `destFolderId`).
    Move {
        #[serde(rename = "destFolderId")]
        dest_folder_id: String,
        destination: Vec<String>,
    },
    /// Copy into `destination`.
    Copy {
        #[serde(rename = "destFolderId")]
        dest_folder_id: String,
        destination: Vec<String>,
    },
    /// Rename using a pattern: `{name}`, `{ext}`, `{date}` (YYYY-MM-DD of
    /// modified time), `{n}` (counter).
    Rename { pattern: String },
}

/// Whether a file must match all of a rule's conditions or any one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RuleMatch {
    #[default]
    All,
    Any,
}

/// What starts a rule's preview. Triggered rules never change files on
/// their own: they store a preview and emit `rule://suggested`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum RuleTrigger {
    /// Only when the user previews it (default).
    #[default]
    Manual,
    /// When a watched granted folder changes (needs `watchFolders`).
    OnChange,
    /// Once a day at `time`, local "HH:MM" (24-hour).
    Daily { time: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Rule {
    /// Absent when creating a new rule via `rules_save`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub id: Option<String>,
    pub name: String,
    pub enabled: bool,
    /// `all` (default): every condition must match; `any`: one is enough.
    #[serde(rename = "match", default)]
    pub match_mode: RuleMatch,
    pub conditions: Vec<RuleCondition>,
    pub action: RuleAction,
    #[serde(default)]
    pub trigger: RuleTrigger,
    /// Position in the list, 1 first (read-only: change it with
    /// `rules_reorder`). Earlier rules win when triggered rules overlap.
    #[serde(default)]
    pub order: u32,
}

/// `rules_reorder` request: every rule ID, in the new order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RulesReorderRequest {
    pub ids: Vec<String>,
}

/// A triggered rule's pending preview (`rules_suggestions`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RuleSuggestion {
    pub rule_id: String,
    pub rule_name: String,
    pub folder_id: String,
    /// Open plan: show it with `plan_actions`, apply with `operation_apply`.
    pub plan_id: String,
    pub action_count: u32,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RulePreviewRequest {
    pub rule_id: String,
    pub scan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conflict_policy: Option<ConflictPolicy>,
}

// --------------------------------------------------------------------- plans

/// What to do when a destination already exists. `replace` moves the existing
/// file to Trash (so it can be undone) and needs `confirmReplace` on apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ConflictPolicy {
    KeepBoth,
    Skip,
    Replace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum PlanKind {
    Categorize,
    Duplicates,
    Rule,
    Undo,
    /// `cleanup_preview`: trash, move or archive chosen files.
    Cleanup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ActionKind {
    Move,
    Copy,
    Rename,
    Trash,
    /// A whole folder to the Trash (regenerable and duplicate folders).
    /// `fileId` holds the folder's path relative to the scanned folder.
    TrashFolder,
    /// Added to a zip (`to` is the zip), then the original goes to the Trash.
    /// In History, the zip itself is one `archive` row; each original is a
    /// `trash` row.
    Archive,
}

/// One concrete change in a plan, shown in the preview table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PlannedAction {
    pub action_id: String,
    pub action: ActionKind,
    pub file_id: String,
    pub name: String,
    /// Absolute source path (display only).
    pub from: String,
    /// Absolute destination path (display only). Absent for `trash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub to: Option<String>,
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// Present when the destination already exists; says how it will be
    /// resolved and, for `keepBoth`, the new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conflict: Option<PlannedConflict>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PlannedConflict {
    pub policy: ConflictPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub resolved_name: Option<String>,
}

/// A previewed set of changes. Nothing has been touched yet. Apply it with
/// `operation_apply({ planId })` before `expiresAt`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Plan {
    pub plan_id: String,
    pub kind: PlanKind,
    pub title: String,
    /// The first [`PLAN_PREVIEW_ACTIONS`] actions; page through the rest with
    /// `plan_actions`. `actionCount` is the total.
    pub actions: Vec<PlannedAction>,
    /// Cursor for `plan_actions` when `actions` holds only the first part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_actions_cursor: Option<String>,
    pub action_count: u32,
    pub conflict_count: u32,
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// `true` if any action replaces an existing file.
    pub needs_replace_confirmation: bool,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    /// `categorize_preview` only: code projects left out (see
    /// `includeProjects`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub skipped_projects: Option<u32>,
    /// Online-only files (iCloud / OneDrive placeholders) left out because
    /// the change would download them: copies, and moves to another drive.
    /// Absent when none were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub skipped_online_only: Option<u32>,
    /// Files and folders left out because you protected them (Settings, protected paths),
    /// or because they sit in or contain something you protected. Absent when none were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub skipped_user_protected: Option<u32>,
    /// `categorize_preview` only: per-kind breakdown of `actions`, in the
    /// same kind order as `categories_summary`. Counts and bytes use the
    /// same raw-size approximation as `actionCount` / `totalBytes` (a file
    /// a conflict policy later skips is still counted). Absent when there
    /// are no actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub by_kind: Option<Vec<PlanKindTotal>>,
}

/// One entry of `Plan.byKind`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PlanKindTotal {
    pub kind: FileKind,
    pub count: u32,
    #[ts(type = "number")]
    pub bytes: u64,
}

/// `operation_apply` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ApplyRequest {
    pub plan_id: String,
    /// Must be `true` if the plan has `needsReplaceConfirmation`.
    #[serde(default)]
    pub confirm_replace: bool,
}

/// Apply only explicitly selected actions from a categorization plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ApplySelectedRequest {
    pub plan_id: String,
    pub action_ids: Vec<String>,
    #[serde(default)]
    pub confirm_replace: bool,
}

// ------------------------------------------------------- operations/history

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum OperationKind {
    Scan,
    Categorize,
    Duplicates,
    Rule,
    Undo,
    Cleanup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum OperationStatus {
    Running,
    Completed,
    Partial,
    Cancelled,
    Failed,
    Undone,
    /// Some of its files were put back with `operation_undo { itemIds }`;
    /// the rest can still be undone.
    PartiallyUndone,
}

/// One row in History.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OperationSummary {
    pub operation_id: String,
    pub kind: OperationKind,
    pub title: String,
    pub status: OperationStatus,
    pub item_count: u32,
    pub succeeded: u32,
    pub failed: u32,
    pub skipped: u32,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub finished_at: Option<Timestamp>,
    /// `true` if `operation_undo` is currently safe.
    pub undoable: bool,
    /// Why undo is unavailable, user-facing (absent when undoable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub undo_unavailable_reason: Option<String>,
    /// One-line user-facing summary, e.g. "12 moved to Trash. 2 skipped.".
    pub detail: String,
    /// Total bytes moved, renamed, copied or trashed by this operation,
    /// excluding anything since undone. `None` only for an operation pruned
    /// before this field existed.
    ///
    /// This is not a claim that disk space was freed — a Trash move doesn't
    /// establish that. It does not reconcile with
    /// [`crate::dto::LifetimeTotals::bytes_freed`], which stays `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub bytes_affected: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ItemOutcome {
    Pending,
    Done,
    Skipped,
    Failed,
    Undone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OperationItem {
    /// Stable within the operation; pass to `operation_undo { itemIds }` or
    /// `history_item_thumbnail`. Absent once the operation's journal was pruned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub item_id: Option<String>,
    pub action: ActionKind,
    pub name: String,
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub to: Option<String>,
    pub outcome: ItemOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<crate::AppError>,
}

/// `operation_detail` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OperationDetail {
    pub summary: OperationSummary,
    /// One page of the operation's files (see `OperationDetailRequest`).
    pub items: Vec<OperationItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
}

/// `operation_detail` request. Without a cursor, returns the summary and the
/// first page of items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OperationDetailRequest {
    pub id: String,
    #[serde(flatten)]
    pub page: PageRequest,
}

/// `plan_actions` request: a page of a plan's actions. Previews carry only
/// the first [`PLAN_PREVIEW_ACTIONS`]; `actionCount` is the total.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PlanActionsRequest {
    pub plan_id: String,
    #[serde(flatten)]
    pub page: PageRequest,
}

/// Actions included in a preview's `Plan.actions`.
pub const PLAN_PREVIEW_ACTIONS: usize = 100;

/// `history_list` request. Every filter is optional and they combine.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryListRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kind: Option<OperationKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub status: Option<OperationStatus>,
    /// Started at or after (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub from: Option<Timestamp>,
    /// Started before (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub to: Option<Timestamp>,
    /// Case-insensitive text in the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub query: Option<String>,
    #[serde(flatten)]
    pub page: PageRequest,
}

/// `operation_undo` request. Without `itemIds` every remaining change is
/// undone; with them only those files (IDs from `operation_detail`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UndoRequest {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub item_ids: Option<Vec<String>>,
}

/// `history_prune` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryPruneRequest {
    /// Finished operations that started more than this many days ago (1 or
    /// more) lose their file-by-file record. They stay in History.
    pub older_than_days: u32,
}

/// `history_prune` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryPruneResult {
    /// Operations whose journal was removed by this call.
    pub pruned: u32,
}
