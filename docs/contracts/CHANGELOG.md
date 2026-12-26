# Contract changelog

## 0.16.0 — draft

- Add `startup_status`: whether sharing is `starting`, `ready` or `unavailable`, and whether FilePorter has Full Disk Access. Never makes macOS show a question, so it can be polled. Types `StartupStatus`, `SharingStatus`.
- Windows: `apps_list`, `apps_icons` and `apps_preview` now work (registry and Microsoft Store apps). An app is removed by its own uninstaller; its other files go to the Recycle Bin or review folder. `InstalledApp` gains `uninstaller`, `JunkApplyResult` gains `uninstalled` and `uninstalledBytes`, `JunkOperation` gains `uninstalledItems` and `uninstalledBytes`, `JunkUndoResult` gains `uninstalled` (the part of `notUndoable` that needs the app to be installed again). A run that uninstalled an app has `canUndo: false`: the app has to be installed again, and its files stay in the Recycle Bin.
- Windows: `platform_capabilities.trashUndo` is now `true`. Files sent to the Recycle Bin can be put back by Undo, and junk that holds user data goes to the Recycle Bin instead of the 7-day holding folder. On a drive without a Recycle Bin, files go to a folder named `FilePorter Recycle Bin` at the top of that drive, and Undo works the same.
- Sharing now starts after the window opens, because macOS may first ask about the device key in the Keychain. The device, pairing and transfer commands wait for it to finish starting instead of failing; `overview_summary` counts no computer as online until then.

## 0.15.0 — draft

- Add `apps_icons`: the real icons of installed apps as small PNG data URLs (macOS; empty elsewhere). Types `AppIconsRequest`, `AppIcons`, `AppIcon`.
- Add `apps_list` and `apps_preview`: installed apps with the files they leave behind, and a removal plan that reuses `junk_apply` / `junk_undo` (Trash or review folder). macOS only; other platforms answer `supported: false`. New types `AppsList`, `InstalledApp`, `AppFile`, `AppSelection`, `AppsPreviewRequest`.
- Add `junk_release`: removes what the named cleanups still hold in the quarantine right now, instead of after 7 days (user-started, irreversible for those items). Request `JunkReleaseRequest { opIds }`, response `JunkSweepResult`.
- Add `JunkPlanGroup.busy` (absent when none): the entries behind `ownerBusyCount` (at most 25 per group), each with its `name` inside the group's location (never a full path), the owning `app` (bundle id on macOS, program name on Windows) and `bytes`. `ownerBusyCount` stays the full count. New type `JunkBusyItem`.
- Add `Plan.skippedUserProtected` (absent when none): files and folders left out of Organize, Duplicates, file clean-up and folder clean-up previews because you protected them, or because they sit in or contain something protected. A plan with nothing left is refused with `E_PATH_NOT_ALLOWED`; `apply` refuses a plan whose items were protected after the preview.
- Add `junk_cancel`: stops running junk scans, previews, cleanups and Optimize. `JunkOptimizeStepStatus` gains `cancelled`.
- Add `protected_paths_pick`: native file/folder picker in the backend that protects the chosen paths (no dialog permission needed in the UI).
- Add `junk_optimize` (visible tidy-up reported step by step; nothing runs it silently) and `junk_history` (past junk cleanups from the journal, with the last Optimize run).
- Add `protected_paths_list`, `protected_paths_add`, `protected_paths_remove`: files and folders the user protects from every junk, leftover and system cleanup (enforced by the deletion policy). Journal reason "You protected it".
- Add `junk_index_status`, `junk_index_refresh` and `junk_nudge_set`; `junk_scan` is now answered from a persistent index (7-day TTL, watcher and fingerprint invalidation) and `JunkItem` gains `measuredAt` and `cached`.
- `VolumeStorage.purgeableBytes` is now filled on macOS (`importantUsageAvailableBytes - availableBytes`); it stays null on Windows and is not a snapshot total.
- Add `junk_scan`: read-only, whole-user measurement of rule-defined junk and app-cache locations (macOS and Windows), with partial-result reporting. Linux cleanup ids are removed from `space_insights_preview`.
- Add `junk_system_scan` and `junk_system_clean`: system-wide junk removed through a one-shot administrator prompt (no daemon, no signing identity), journaled, not undoable.
- Add `junk_orphans_scan` and `junk_preview { orphanApps }`: review-only detection and Trash-based cleanup of data left by uninstalled apps.
- Add `junk_preview`, `junk_apply`, `junk_undo`, `junk_sweep`: journaled, undoable cleanup of rule-defined junk (quarantine for rebuildable caches, Trash for user data, allowlisted tools), outside granted folders.
- Add `categorize_count` (same match as `categorize_preview`, no plan row written) and `Plan.byKind` (per-`FileKind` totals on `categorize_preview`).
- Add `suggestions_totals`, batching `suggestions_list`'s totals for several scans in one call; a bad scan ID in the batch reports its own `error` without failing the rest.
- Add `FileItem.duplicateGroupId` and `isSuggestedKeep` to `files_list`, populated once `duplicates_find` has finished for the scan. `FileItem.organiseTo` remains unimplemented.
- Add `scans_list`, the latest completed scan of every granted folder, newest first.
- Add `GrantFolderRequest.startPath`/`expectPath` and `GrantFolderResponse.mismatch`/`path`, so the picker can open in a given folder and report (without granting) when the user picks somewhere else.
- Add `pathPrefix` (subfolder scope) to `files_list`, `categorize_preview`/`categorize_count`, and `categories_summary` (now `CategoriesSummaryRequest { scanId, pathPrefix? }`, replacing its plain `ScanRef`; the wire shape for existing callers is unchanged). Not yet on `duplicates_list` or `suggestions_list`.
- Add `OperationSummary.bytesAffected` (`history_list`, `operation_detail`): bytes moved, renamed, copied or trashed by the operation, excluding anything since undone. `null` only for an operation pruned before this field existed. Does not reconcile with `LifetimeTotals.bytesFreed`, which stays `null`. The optional `history_stats({from, bucket})` rollup is not implemented.
- Add `computer_access_propose`/`computer_access_grant` (B-2): batch standard-folder access (Home, Desktop, Documents, Downloads, Pictures, Videos, Music, plus Home's other top-level folders) with no native picker per folder. Ids are resolved fresh, not cached; granting is idempotent (`duplicate`, not a new row) and a volume root or unreadable folder is reported (`denied`), never granted.

## 0.14.0 — draft

- **BREAKING:** `LifetimeTotals.bytesFreed` is nullable. `null` means actual reclaimed bytes are unavailable; journaled file sizes and Trash moves are not evidence of freed space.
- Mark scans stale when watcher monitoring is unavailable, interrupted or stopped, including on restart; nested changes invalidate ancestor scans. A zero `changedSinceScan` does not mean files definitely changed. Open views may need a refresh after monitoring stops.
- Preserve History item counts consistently when operation journals are pruned.

## 0.13.0 — draft

- Clarify that scan allocation totals deduplicate hard links but may count exact full APFS clones more than once.

## 0.12.0 — draft

- Add APFS `snapshotCount` and `purgeableSnapshotCount` per mounted volume, using structured `diskutil` output.
- Add `privateBytes` and `allocatedBytes` scan metrics; 0.13.0 clarifies that they do not form a guaranteed range.

## 0.11.0 — draft

- Add `space_insights_preview` for explicitly selected cache/temp insight IDs, using granted scans and the existing Trash-backed cleanup plan.
- Expand the bounded insights catalog with Xcode support/cache paths, Windows DirectX cache and WER, and Linux thumbnail cache.
- Restrict cleanup previews to cache/temp IDs; backups, archives, simulator devices, application data, and diagnostics remain measurement-only.

## 0.10.0 — draft
- Enumerate mounted local volumes on Linux and Windows (including removable drives), and omit hidden mounts on macOS.
- Add macOS `VolumeStorage.importantUsageAvailableBytes` as a separate Foundation capacity estimate; do not infer purgeable bytes.

## 0.9.0 — draft

- Add optional `ScanSummary.privateBytes` for filesystem-reported immediate-free bytes on APFS clone-mapping volumes.
- Count exact full clones once in scan allocation totals and use private bytes for duplicate recovery estimates when available; partial APFS extent sharing remains approximate.

## 0.8.0 — 2026-12-16

- Add `ScanSummary.skippedProtected` and `skippedProtectedCount` so scans report protected or unavailable subfolders and continue scanning the rest.
- Add `computer_access_status` for best-effort macOS Full Disk Access and common protected-folder checks.
- Add `open_privacy_settings({ pane })` for Files & Folders and Full Disk Access panes on macOS.
- Make `overview_summary.duplicates` use the same default filters and user exclusions as `duplicates_list`.
- Skip macOS cloud-provider roots during broad ancestor scans and cloud-placeholder directories on Windows to avoid downloading online-only files; report them as `cloud` skipped paths. Explicit scans rooted inside a granted cloud folder remain available.
- Add optional filesystem-reported allocated bytes alongside logical sizes; scan totals count hard links once and remain absent when allocation metadata is unavailable. APFS clone-shared extents are explicitly not inferred.