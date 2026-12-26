# Commands

Status: ✅ implemented · 🧪 fixtures only (planned; milestone in brackets).
Request and response types are in [`/bindings`](../../bindings), and examples for each command are in `fixtures/commands/<command>.json`.

## App & settings

| Command | `req` | Response | Errors | Status |
|---|---|---|---|---|
| `app_ping` | — | `PingResponse` | — | ✅ |
| `platform_capabilities` | — | `Capabilities` | — | ✅ |
| `storage_volumes` | — | `VolumeStorageSummary` (live local volumes, independent of grants) | `E_INTERNAL` | ✅ |
| `space_insights` | — | `SpaceInsightsSummary` (read-only measurements from a fixed per-OS catalog) | — | ✅ |
| `junk_scan` | — | `JunkScanSummary` (read-only measurement of rule-defined app-cache, log, crash and developer-cache locations for the whole user profile, independent of granted folders) | — | ✅ |
| `junk_orphans_scan` | — | `OrphanScanSummary` (data left by apps that are no longer installed; review-only, never preselected) | `E_PERMISSION_DENIED` | ✅ |
| `junk_preview` | `JunkPreviewRequest { ids }` | `JunkPlan` (saved, expiring 30 min; grouped by rule, no paths) | `E_INVALID_INPUT`, `E_PATH_NOT_ALLOWED` | ✅ |
| `junk_apply` | `JunkApplyRequest { planId }` | `JunkApplyResult` | `E_NOT_FOUND`, `E_PLAN_STALE`, `E_INTERNAL` | ✅ |
| `junk_undo` | `JunkUndoRequest { opId }` | `JunkUndoResult` | `E_NOT_FOUND` | ✅ |
| `junk_sweep` | — | `JunkSweepResult` | — | ✅ |
| `apps_list` | none | `AppsList` (installed apps, each with the files it leaves behind) | none | ✅ |
| `apps_icons` | `AppIconsRequest { appIds }` (1 to 100 ids from `apps_list`) | `AppIcons { icons: [{ appId, dataUrl }] }` (PNG data URLs, 64 px; apps without a readable icon are left out) | `E_INVALID_INPUT` | ✅ |
| `apps_preview` | `AppsPreviewRequest { selections: [{ appId, keys }], handling? }` (1 to 50 apps) | `JunkPlan` | `E_INVALID_INPUT` | ✅ |
| `junk_release` | `JunkReleaseRequest { opIds }` (1 to 50 cleanup ids) | `JunkSweepResult` | `E_INVALID_INPUT` | ✅ |
| `junk_optimize` | — | `JunkOptimizeResult` (a visible tidy-up, reported step by step) | — | ✅ |
| `junk_cancel` | — | `JunkCancelResult { stoppedJobs }` | — | ✅ |
| `junk_history` | — | `JunkHistory` (past junk cleanups, newest first, with the last Optimize run) | — | ✅ |
| `junk_index_refresh` | — | `JunkScanSummary` (measures every location again, ignoring the index) | — | ✅ |
| `junk_index_status` | — | `JunkIndexStatus` | — | ✅ |
| `junk_nudge_set` | `JunkNudgeRequest` | `JunkIndexStatus` | — | ✅ |
| `protected_paths_list` | — | `ProtectedPaths` | — | ✅ |
| `protected_paths_add` | `ProtectedPathRequest` | `ProtectedPaths` (the whole list after the change) | `E_INVALID_INPUT` | ✅ |
| `protected_paths_pick` | `ProtectedPickRequest { kind: files \| folder, title? }`: backend opens the native picker | `ProtectedPicked { added, list }` (`added` empty if the picker was closed or everything was already protected) | `E_INVALID_INPUT` | ✅ |
| `protected_paths_remove` | `ProtectedPathRequest` | `ProtectedPaths` | — | ✅ |
| `junk_system_scan` | — | `SystemJunkSummary` (system-wide junk needing administrator rights; measuring needs none) | — | ✅ |
| `junk_system_clean` | `SystemCleanRequest { ids }` | `SystemCleanResult` | `E_INVALID_INPUT`, `E_PATH_NOT_ALLOWED`, `E_INTERNAL` | ✅ |
| `space_insights_preview` | `SpaceInsightsPreviewRequest { ids }` | `Plan` | `E_INVALID_INPUT`, `E_PATH_NOT_FOUND`, `E_PERMISSION_DENIED`, `E_PATH_NOT_ALLOWED`, `E_PLAN_STALE` | ✅ |
| `computer_access_status` | — | `ComputerAccessStatus` (best-effort protected-folder checks; `notApplicable` elsewhere) | `E_INTERNAL` | ✅ |
| `startup_status` | — | `StartupStatus { sharing: "starting"\|"ready"\|"unavailable", fullDiskAccess }`. Safe to poll: never makes macOS show a question | `E_INTERNAL` | ✅ |
| `open_privacy_settings` | `OpenPrivacySettingsRequest { pane: "filesAndFolders" \| "fullDiskAccess" }` | `null` | `E_INTERNAL`, `E_PERMISSION_DENIED`, `E_PATH_NOT_FOUND`, `E_INVALID_INPUT` (non-macOS) | ✅ |
| `computer_access_propose` | — | `ComputerAccessProposal { locations: ProposedLocation[] }` (Home, Desktop, Documents, Downloads, Pictures, Videos, Music, plus Home's other visible top-level folders; excludes anything already granted) | `E_INTERNAL` | ✅ |
| `computer_access_grant` | `ComputerAccessGrantRequest { ids }` (ids from `computer_access_propose`) | `ComputerAccessGrantResponse { results: ComputerAccessGrantResult[] }`, one per id, same order: `granted`\|`duplicate`\|`missing`\|`denied`, with `folder` (granted/duplicate) or `message` (missing/denied). Never opens a picker | — (per-id, never fails the whole call) | ✅ |
| `settings_get` | — | `Settings` | `E_INTERNAL` | ✅ |
| `settings_set` | `SettingsPatch` (only fields to change) | `Settings` (full, updated) | `E_INVALID_INPUT` | ✅ |
| `operation_cancel` | `CancelRequest { operationId }` | `null` | — (idempotent) | ✅ |
| `dev_simulate_job` | `SimulateJobRequest { steps, stepMs?, failAt? }` | `JobStarted` | `E_INVALID_INPUT`; `E_NOT_FOUND` in release builds | ✅ debug only |
| `app_update_check` | — | `UpdateInfo { version, currentVersion, notes? }`, or `null` when this is the newest version or updates come from elsewhere (Microsoft Store, development builds) | `E_INTERNAL` (offline, or the update server can't be reached) | ✅ |
| `app_update_install` | — | doesn't return on success: downloads the new version, checks its signature, installs it and restarts the app | `E_NOT_FOUND` (already up to date), `E_INTERNAL` (download, signature or install failed; nothing changed) | ✅ |

`dev_simulate_job` starts a fake job that emits `op://progress` and `op://completed` (with a `partial` status and `E_FILE_IN_USE` if `failAt` is set). Use it to build progress bars, cancel buttons and partial-failure banners before the real features exist.

`storage_volumes` enumerates mounted local disk-backed volumes on macOS and Linux, and fixed or removable drives on Windows; network and synthetic filesystems are excluded. Linux read-only mounts and macOS mounts marked hidden are omitted; the read-only macOS startup volume is retained. Other platforms return `{ "supported": false, "volumes": [] }`. Values are live and may change or be `null` if unavailable. `freeBytes` includes reserved blocks; `availableBytes` is the filesystem's user-available capacity, not a guarantee that the mount accepts writes. On macOS, `importantUsageAvailableBytes` is Foundation's separate estimate of capacity for important resources. `snapshotCount` and `purgeableSnapshotCount` are APFS snapshot counts from `diskutil`'s structured output; they are null for non-APFS or when that query fails or exceeds the shared three-second snapshot-query budget. On macOS, `purgeableBytes` is `importantUsageAvailableBytes - availableBytes` (0 when not positive): space the system can give back on demand (purgeable caches, local snapshots, iCloud copies). It is not a snapshot total, because no public API reports snapshot byte sizes; it is null when either input is unknown and on Windows. Volumes can share capacity (for example APFS volumes or Linux subvolumes), so do not sum them. This call does not grant access to files.

`ScanSummary.allocatedBytes` sums filesystem-reported allocation, deduplicating hard links but not APFS clone identities. Exact full clones and partially shared extents may be counted more than once, so this is not a guaranteed upper bound on physical space used. `ScanSummary.privateBytes` is the filesystem-reported lower-bound estimate of bytes exclusively owned by scanned files (currently available on supported APFS volumes). Display these separately, not as a guaranteed range or exact reclaimable total; missing values remain unknown.

`space_insights` measures only fixed cache, developer-data, crash-report, and backup locations for the current OS. It does not accept paths, read file contents, or follow symlinks. Measurements traverse each location without arbitrary time, entry-count, or depth cutoffs and can take longer on large folders. Inaccessible or changing entries and skipped cloud placeholders produce partial results with reasons; absent or inaccessible roots are unavailable. Unix reports allocated bytes for files and directories and deduplicates hard links within each location; Windows reports logical file bytes. A location total is not the same as the operating system's broader cache category or guaranteed reclaimable space. This measurement command is read-only; see `space_insights_preview` for restricted cleanup previews.

`apps_list` reads `/Applications`, one vendor-folder level inside it, and `~/Applications` on macOS. On Windows it reads the installed programs in the registry (for everyone and for this user) and the Microsoft Store apps; Linux answers `supported: false`. Per app it returns the app itself (first file, kind "Application") and what exists of its cache, web storage, saved window state, preferences, logs, launch agent, settings (`ready: false`, "review first"), containers and group containers. Apple's system apps, FilePorter itself and security/password/VPN tools are left out and counted in `hidden`. Sizes use the same allocated-byte rules as junk. `running` is true when the app is open. On Windows the other files are what the app keeps in AppData, `needsAdmin` means Windows will ask for permission, and `uninstaller` is true: the app is removed by its own uninstaller. `AppFile.key` is the display path (the app's name when its folder is unknown): it is what `apps_preview` takes back, never a path to act on.

`apps_preview` looks every app and key up on disk again, refuses anything the deletion policy refuses, and returns a `JunkPlan` (one group per app, `busy` set when the app is open). The plan goes to the Trash (default) or the Desktop review folder (`handling: "reviewFolder"`), never the hidden holding folder. Run it with `junk_apply` and reverse it with `junk_undo`; an open app and its files are skipped at apply time. An app that belongs to the system (`needsAdmin` in `apps_list`) is refused by the normal Trash call; on macOS `junk_apply` then asks Finder, which shows macOS's own password window (FilePorter never sees the password), and `junk_undo` puts it back the same way. The app goes first: while it is still installed its files are left alone, and `appProblems` names each such app with the reason. Such apps can't go to the review folder. On Windows `junk_apply` runs the app's own uninstaller first (quietly where it offers that; Windows shows its permission window) and moves the other files only once the app is gone. `uninstalled` and `uninstalledBytes` say what the uninstallers removed. `junk_undo` puts the other files back; the app itself has to be installed again and is counted in both `notUndoable` and `uninstalled`.

`apps_list` remembers sizes (table `app_sizes`): an app is measured again when its bundle changes or after 7 days, its files after 10 minutes. `apps_preview` always measures what was chosen.

`junk_release` removes, right now, what the named cleanups still hold in the quarantine, so the disk space comes back without waiting for the undo window. The user asks for it with a click; nothing calls it on its own. Those items can no longer be undone afterwards (history says "Removed on request"). Trashed items, other cleanups and items already restored are untouched. It returns the same `JunkSweepResult` as `junk_sweep`.

`junk_optimize` is the visible, user-started tidy-up; nothing runs it in the background. It performs three steps, each reported in `steps` with a plain sentence: (1) `resolve-interrupted` finishes recording items a crash left half done; (2) `release-expired` removes set-aside items whose 7-day undo window has ended (the same work as `junk_sweep`, which stays available); (3) `remeasure` measures again only the locations that may have changed (as `junk_scan` does) and reports the rebuildable junk found. It never removes new junk and never touches anything still inside its undo window. One failed step does not stop the others (`status: failed` with the reason). The result (`releasedItems`, `freedBytes`, `waitingItems`, `waitingBytes`, `nextReleaseAt`, `remeasuredLocations`, `reclaimableBytes`) is stored and returned as `JunkHistory.lastOptimize`.

`junk_cancel` stops whatever junk work is running: scans (`junk_scan`, `junk_index_refresh`, `junk_orphans_scan`), previews (`junk_preview`), cleanups (`junk_apply`) and `junk_optimize`. It needs no job id and does nothing (`stoppedJobs: 0`) when nothing is running. A cancelled scan, refresh or preview fails with `E_CANCELLED` and saves nothing (a half-measured location is never stored). A cancelled `junk_apply` returns normally with `cancelled: true`: it stops before the next item, items already moved stay journaled and undoable, and the rest stay untouched. A cancelled `junk_optimize` returns normally with the `remeasure` step marked `cancelled`. Not stoppable: `junk_system_clean` once the administrator prompt has been approved (cancelling the password prompt itself already returns `cancelled: true`), and a single item already being moved.

`junk_history` lists up to 50 past cleanups, newest first, read from the journal (so it includes system cleanups and leftover-app cleanups, and survives interface reinstalls); `total` counts all on record. Per operation: `kind` (`cleanup`, `leftovers`, `system`), `status` (`inProgress`, `done`, `undone`, `partlyUndone`, `nothingChanged`), item counts (`items`, `skipped`, `failed`, `undoableItems`, `restoredItems`, `expiredItems`, `toolItems`), bytes (`setAsideBytes` still undoable, `trashedBytes`, `removedBytes` gone for good), `undoUntil`, `canUndo` and the five biggest `locations`. Pass `opId` to `junk_undo`. `uninstalledItems` and `uninstalledBytes` are apps their own uninstallers removed (Windows). Trash items without a known location are not counted as undoable.

`protected_paths_*` keep a list of files and folders the user protects from every cleanup and optimization. A protected folder covers everything inside it; a protected path also blocks any cleanup entry that would contain it (a parent folder), while a rule whose location merely sits above it still runs and skips only the protected entry. The list is enforced by the deletion policy itself, so it applies to `junk_preview`, `junk_apply`, leftover-app cleanup and `junk_system_clean` (protected system entries are never sent to the administrator helper and are journaled as skipped, "You protected it"), not only to the screen that edits it. It does not yet cover the scan-based organize, duplicate and folder-cleanup plans, and tool-based rules (for example `brew cleanup`) act on whole tool caches rather than paths. `protected_paths_pick` opens the native file (several allowed) or folder picker in the backend, like `folders_grant`, and protects what was chosen, so the UI needs no dialog permission and never receives the path before it is stored; it grants no scan access. Closing the picker is not an error. `protected_paths_add` takes an absolute path of an existing file or folder (stored in canonical form), refuses a whole drive or the home folder (which would block every cleanup), and allows at most `limit` (500) entries. `protected_paths_remove` takes the path as listed and ignores one that is not listed. Entries whose file is gone stay listed with `exists: false`.

`junk_scan` is answered from a persistent index (table `junk_index`) and measures again only locations that may have changed: a row is reused while it is not marked stale by the folder watcher (which follows the `watchFolders` setting), was written by the current index version, is younger than 7 days (`JunkIndexStatus.ttlDays`) and the location's top-level fingerprint (its own and its direct children's names, sizes and modification times) is unchanged. Changes made while FilePorter was closed and changes deeper than the top level are therefore caught by the 7-day limit at the latest, or at once by `junk_index_refresh`. Each item carries `measuredAt` and `cached`. Cleanup (`junk_apply`, `junk_undo`, `junk_sweep`) marks the index stale. `junk_index_status` reports the index and the optional nudge: off by default (`junk_nudge_set`), suggested only when rebuildable (`safe`) locations hold at least 2 GiB and the last cleanup was at least 14 days ago. Nothing is ever cleaned automatically. `junk_scan` measures locations from the shipped per-OS rule files (macOS and Windows only; elsewhere `supported: false`). It accepts no paths and returns rule ids, never filesystem paths. Per location it reports `totalBytes` (everything under it) and `reclaimableBytes` (children old enough for the rule's `minAgeDays` and not excluded). Sizes are `min(allocated, logical)` per file on macOS (hard links counted once, exact APFS clones counted once) and logical bytes on Windows. Symlinks are never followed. Unreadable or protected entries, and skipped cloud placeholders, make a row `partial` (a lower bound, with `accessDenied` and notes; on macOS this usually means Full Disk Access is missing); a missing location is `unavailable`. `complete` is false only when a row is partial, cancelled, or unavailable because access was denied. Read-only; cleanup is a separate step.

`junk_orphans_scan` lists leftover app data. macOS: reverse-DNS named entries (at least three segments and a real top-level domain) in the user's Library folders (Caches, Logs, Application Support, Saved Application State, Containers, Group Containers, HTTPStorages, WebKit, Preferences, LaunchAgents) whose bundle id matches no installed app, no helper of one and no installed app from the same vendor, is not on the protected list (Apple, password managers, VPNs, security and device-management tools, cloud sync, virtualisation), and has not changed for 30 days. An app is listed only with a trace its own run leaves (caches, logs, a container, web data or a launch agent); Preferences, saved state and Application Support alone are not enough. Containers need matching container metadata, and launch agents are listed only when the program they start is gone. Windows: AppData folders matched by name against installed products (registry) and running programs, untouched for 90 days (a name-based heuristic; lower confidence). If the list of installed apps cannot be read, the command fails rather than listing everything. Read-only; entries are never paths. Clean chosen apps with `junk_preview { ids: [], orphanApps: [...] }`: everything goes to the Trash (review risk), is policy-checked and identity-bound like rule items, and an app that is running is skipped at apply.

`junk_preview` takes rule ids from `junk_scan` (distinct, known; never paths) and saves a plan that expires after 30 minutes and can be applied once. Each entry is re-validated by the deletion policy (inside the rule root, no symlinks, not a protected location, old enough, fully readable) and bound to the identity it had at preview time. `junk_apply` re-checks every entry before touching it: an entry that changed, was replaced by a symlink, vanished, or belongs to an app that is open (or whose state cannot be determined) is skipped with a reason, never deleted. Rebuildable caches (`mode: quarantine`) are moved to a holding folder inside FilePorter's data folder and removed by `junk_sweep` after 7 days; `junk_undo` puts them back (never overwriting) until then. `mode: trash` items go to the OS Trash (undoable on macOS and Windows; on a Windows drive without a Recycle Bin they go to the folder `FilePorter Recycle Bin` at the top of that drive, and Undo works the same). `mode: tool` groups run an allowlisted tool (for example `brew cleanup`) and are not undoable. Every item is journaled before it is touched, and items left pending by a crash are resolved at startup.

`junk_system_scan` and `junk_system_clean` cover system locations (macOS: `/Library/Caches`, `/Library/Logs`, crash reports, rotated logs in `/private/var/log`; Windows: `%SystemRoot%\Temp`, WER queue and archive, minidumps, Delivery Optimization cache). Measuring runs in the app without special rights. Cleaning shows the operating system's own administrator prompt once (macOS password dialog, Windows UAC) and re-runs the app itself as the helper for that one request; no daemon is installed and no signing identity is needed. The helper accepts only rule ids and entry names from its own embedded rule set, never paths; refuses unless every ancestor of the location is owned by the system and not writable by others (Windows: no symlink or junction on the path); skips anything that is a symlink, is not owned by the system, changed since measuring, is in use or is younger than the rule's minimum age; and removes items directly (rebuildable system caches only), so they are **not undoable**. On macOS the helper copy is verified against a SHA-256 taken by the app before it runs as root. If the prompt is cancelled the result has `cancelled: true` and nothing changed. Caveat: unsigned builds show an unknown publisher in the prompt; on Windows a per-user install can be modified by other software running as the same user before the prompt is approved.

`space_insights_preview` accepts distinct cleanup-eligible catalog IDs, never paths. Initially eligible IDs are macOS `user-caches`, `xcode-derived-data`, `xcode-documentation-cache`, and `simulator-caches`; Windows `user-temp` and `directx-shader-cache`. Backups, archives, simulator devices, application data, and diagnostic reports remain measurement-only; selecting one returns `E_PATH_NOT_ALLOWED`, including when mixed with an eligible ID. Grant and complete a scan of one folder covering every selected location first. The plan includes only eligible scanned files in those locations, not whole folders; hidden, skipped, newly added, symlink and cloud-placeholder files may be omitted. Scan settings and results therefore affect coverage, and plan sizes are logical bytes rather than the measured allocated bytes or a guarantee of recovered space. A selection with no eligible files or more than 10,000 files is rejected; unavailable locations, overlapping selections, stale files, and missing grants produce errors. Inspect the entire plan, including pages from `plan_actions`, before applying. Preview only saves a plan; `operation_apply` moves its files to Trash with normal duplicate-keeper checks, History and undo (automatic undo depends on whether the platform reports Trash locations). Insight plans created under earlier cleanup rules become stale.

## Added in 0.15.0

- Add `categorize_count`, the same match `categorize_preview` makes without writing a plan row, for badges and counts that don't need a full preview. `actionCount`/`totalBytes` are identical to the `Plan` `categorize_preview` would return for the same request.
- Add `Plan.byKind` on `categorize_preview` results: per-`FileKind` counts and (raw, pre-conflict-policy) bytes that sum to `actionCount`/`totalBytes`.
- Add `Plan.skippedUserProtected` (absent when none): items left out of Organize, Duplicates, file clean-up and folder clean-up previews because the user protected them (or they sit in or contain something protected). A plan with nothing left is refused with `E_PATH_NOT_ALLOWED` (details `skippedUserProtected`); `apply` refuses a plan whose items were protected after the preview.
- Add `suggestions_totals`, every kind's totals for several scans in one call instead of one `suggestions_list` per scan. A problem with one scan (for example `E_NOT_FOUND`) is reported in that scan's own entry and never fails the rest of the batch. Totals for a given scan and filters are identical to that scan's `suggestions_list(...).totals`.
- Add `FileItem.duplicateGroupId` and `isSuggestedKeep` to `files_list` results, populated once `duplicates_find` has finished for the scan. `isSuggestedKeep` reflects the same default keep order as `duplicates_list`'s `suggestedKeepId`, not a user's explicit `duplicates_keep_group` choice. `FileItem.organiseTo` (the file's prospective categorise destination) remains out of scope for this release.
- Add `scans_list`, the latest completed scan of every granted folder, newest first, for Overview's Recent scans (today only the single most recent scan across all folders is available via `scans_latest`).
- Add `GrantFolderRequest.startPath` (the native picker's initial directory) and `expectPath` (nothing is granted if the user picks a different folder; `GrantFolderResponse` gains `mismatch` and `path` to report it).
- Add `pathPrefix` (subfolder scope) to `files_list`, `categorize_preview`/`categorize_count`, and `categories_summary` (now `CategoriesSummaryRequest`, replacing its plain `ScanRef`). Not yet on `duplicates_list` or `suggestions_list`.
- Add `OperationSummary.bytesAffected` to `history_list` and `operation_detail`: total bytes moved, renamed, copied or trashed by the operation, excluding anything since undone (same row-set as the existing, unexposed `JournalCounts.doneRows` — replace/archive rows included). `None` only for an operation pruned before this field existed. This is **not** a claim that disk space was freed — it does not reconcile with `LifetimeTotals.bytesFreed`, which stays `null` per the 0.14.0 decision above. The optional `history_stats({from, bucket})` time-bucketed rollup discussed alongside this ticket is not implemented.
- Add `computer_access_propose`/`computer_access_grant` (B-2): batch standard-folder access with no native picker. `computer_access_propose` lists Home, Desktop, Documents, Downloads, Pictures, Videos, Music (whichever exist on this OS/account) plus Home's other visible top-level subfolders, excluding anything already granted; each gets a stable id (`"desktop"`, `"other:Projects"`, …) resolved fresh by `computer_access_grant`, not cached, so a folder renamed or removed between the two calls is simply reported `missing`. `computer_access_grant` grants by id — same canonicalisation, volume-root refusal and `GrantedFolder` persistence as `folders_grant`, plus a read-only probe (the same check `computer_access_status` uses) so a folder the app can't actually read from is reported `denied`, not silently granted. Granting an already-granted id is reported `duplicate`, not an error, and doesn't create a second row.

## Changed in 0.14.0

- **BREAKING:** `LifetimeTotals.bytesFreed` is a nullable number. `null` means actual reclaimed bytes are unavailable, not zero. Moving a file to Trash does not establish that physical space was freed.
- Completed scan results are marked stale when the app starts after watcher downtime. Scans are also marked stale when their folder is unmonitored or monitoring fails, and nested changes invalidate ancestor scans. A stale result with `changedSinceScan: 0` has unknown changes, not necessarily zero changes or confirmed changes. Open views may need a refresh after monitoring stops.
- Pruning History preserves the same item counts as the unpruned journal.

## Changed in 0.13.0

- Scan allocation totals deduplicate hard links but not clone identities; exact clones may count more than once.

## Added in 0.12.0

- Add APFS `VolumeStorage.snapshotCount` and `purgeableSnapshotCount` using structured `diskutil` output.
- Clarify that `privateBytes` is a lower bound while `allocatedBytes` sums filesystem-reported allocation and is not guaranteed to be an upper bound when clone extents are shared.

## Added in 0.11.0

- Add `space_insights_preview`, a user-selected cleanup plan restricted to cache/temp insight IDs. It requires a granted, completed scan; apply uses Trash and the existing History/undo path.

## Folders & scanning

| Command | `req` | Response | Errors | Status |
|---|---|---|---|---|
| `folders_grant` | `GrantFolderRequest { title?, startPath?, expectPath? }` (the whole `req` may be omitted): backend opens the native folder picker | `GrantFolderResponse { folder?, mismatch, path? }` (`folder` absent if the picker was closed, or if `expectPath` didn't match). Granting an already-granted folder returns the existing grant | `E_INVALID_INPUT` (a whole drive / volume root), `E_PERMISSION_DENIED` | ✅ |
| `folders_list` | — | `GrantedFolder[]` (oldest first; `available: false` if missing now) | — | ✅ |
| `folders_revoke` | `IdRequest { id }` | `null` | `E_NOT_FOUND` | ✅ |
| `files_scan` | `ScanRequest { folderId, includeHidden }` | `ScanStarted { scanId, operationId }`; then `scan://progress`, `scan://completed` (or `op://completed` with `cancelled` / `failed`) | Before the job starts: `E_NOT_FOUND` (folder revoked), `E_PATH_NOT_FOUND`, `E_PERMISSION_DENIED`, `E_INVALID_INPUT` (that folder is already being scanned; `details.operationId`) | ✅ |
| `files_cancel` | `CancelRequest { operationId }` | `null` | — (alias of `operation_cancel`) | ✅ |
| `files_list` | `FileListRequest { scanId, kind?, query?, sort?, direction?, cursor?, limit? }` | `Page<FileItem>` | `E_NOT_FOUND` (unknown, replaced or unfinished scan), `E_INVALID_INPUT` (bad cursor) | ✅ |
| `files_get_metadata` | `IdRequest { id }` | `FileDetail` | `E_NOT_FOUND` | ✅ |
| `files_thumbnail` | `IdRequest { id }` | PNG data URL or `null` when unsupported | `E_NOT_FOUND`, `E_PATH_NOT_FOUND`, `E_PERMISSION_DENIED`, `E_PATH_NOT_ALLOWED`, `E_INVALID_INPUT` | ✅ |
| `files_reveal` | `IdRequest { id }`: shows the file in Finder / File Explorer | `null` | `E_NOT_FOUND`, `E_PATH_NOT_FOUND` (moved since the scan), `E_PATH_NOT_ALLOWED` | ✅ |
| `scans_latest` | — | `ScanSummary` or `null` | — | ✅ |
| `scans_list` | `PageRequest { cursor?, limit? }` (`req` may be omitted; default 50, max 500) | `Page<ScanSummary>` (latest completed scan of every granted folder, newest first) | `E_INVALID_INPUT` (bad cursor) | ✅ |

### Scan behaviour

- **What's listed:** regular files and symlinks under the folder. Symlinks are listed with `isSymlink: true` and never followed. Folders count toward `foldersScanned` but aren't listed.
- **Hidden items:** names starting with `.`, and items with the OS hidden flag, are skipped unless `includeHidden` is set. Skipping a hidden folder skips everything inside it.
- **Never entered:** macOS packages (`.app`, `.photoslibrary`, `.fcpbundle`, …), even with `includeHidden`. Reorganising their contents would break them.
- **Cloud placeholders** (iCloud "dataless" files and `.name.icloud` stubs, OneDrive/Dropbox online-only files) are listed with `isPlaceholder: true` and are never opened. Stubs show the real file name and `sizeBytes: 0`.
- **Storage sizes:** `sizeBytes` is the logical file length. `ScanSummary.allocatedBytes` sums filesystem-reported allocations, counting hard-linked inodes once but not deduplicating APFS clone identities; exact full clones and partial shared extents may be counted more than once. It is not a guaranteed upper bound on physical usage. `ScanSummary.privateBytes`, when available on APFS, is a lower-bound estimate of exclusive bytes; it is absent if metadata or complete hard-link coverage is unavailable. Display the metrics separately, not as a guaranteed range or exact reclaimable total.
- **File thumbnails:** `files_thumbnail` reads only non-placeholder, non-symlink files in granted folders. JPEG, PNG, GIF and WebP images up to 20 MiB are decoded with resource limits and reduced to a 512px PNG. On macOS, Quick Look also supplies previews for supported videos, PDFs, Office documents, HEIC and TIFF files up to 2 GiB. Unsupported formats and platforms return `null`.
- **Unreadable entries** and names that aren't valid Unicode are skipped and counted in `ScanCompleted.skippedEntries`; the scan still succeeds.
- **Protected, unavailable, or cloud-only paths** are reported in `ScanSummary.skippedProtected` with a relative path and reason (`tcc`, `permission`, `unavailable`, or `cloud`). The list is capped at 50 entries; `skippedProtectedCount` gives the total. macOS TCC denials are identified from the OS permission error and reported without failing the rest of the scan. On macOS, broad ancestor scans prune `~/Library/CloudStorage` and `~/Library/Mobile Documents`; on Windows, cloud-placeholder directories are pruned using their OS attributes. Explicitly scanning a granted folder rooted inside a known cloud root remains allowed. Online-only files are never opened or hashed.
- **One result set per folder:** when a scan completes, the folder's previous scan results are deleted, so older `scanId`s and `fileId`s return `E_NOT_FOUND`. A cancelled or failed scan keeps nothing and leaves the previous results in place.
- **Search** (`query`) is a case-insensitive substring match on the file name that ignores Unicode composition (a typed "é" matches macOS's decomposed "é"). `%` and `_` are literal.
- **Sorting:** `name` (default), `kind`, `size`, `modified` (files without a time go last), `location`. Ties break by name.
- **Paging:** `limit` defaults to 50, max 500. Pass `nextCursor` back as `cursor`; it's absent on the last page.
- **Duplicate flags (0.15.0):** once `duplicates_find` has finished for the scan, `files_list` sets `FileItem.duplicateGroupId` and `isSuggestedKeep` for files in a duplicate group (both absent otherwise). `isSuggestedKeep` is the same default keep order as `duplicates_list`'s `suggestedKeepId` (oldest copy by modified time); it does not reflect a user's explicit `duplicates_keep_group` choice for that group. `FileItem.organiseTo` is not implemented.
- **Recent scans (0.15.0):** `scans_list` returns one row per granted folder (its latest completed scan only), newest `finishedAt` first. A folder with no completed scan yet, or a revoked folder, is left out; this is not a full scan history.
- **Subfolder scope (0.15.0):** `files_list.pathPrefix` and `categories_summary.pathPrefix` (`/`-separated, relative to the scanned folder, e.g. `"Work/Clients"`) limit results to that folder and everything inside it, recursively, without a new grant or scan. A leading `/`, `.` segments and a trailing `/` are ignored; `..` or a drive letter is `E_INVALID_INPUT` on field `pathPrefix`. Matching is on the exact relative path (case-sensitive, except where SQLite's `LIKE` folds ASCII case) — not the Unicode-aware fold `files_list.query` uses. `categorize_preview`/`categorize_count` have the same `pathPrefix`, matched case-insensitively (like `excludePaths`) since they already walk every file in memory; a path under both `pathPrefix` and `excludePaths` is left out. `duplicates_list` and `suggestions_list` do not have `pathPrefix` yet.
- **Picker start folder and expected path (0.15.0):** `folders_grant`'s `startPath` opens the native picker in that directory when it currently exists; otherwise the picker falls back to its own default with no error, and the user can still navigate anywhere. `expectPath`, if set, is canonicalized and compared with the folder the user actually picks: on a mismatch, nothing is granted and the response is `{ mismatch: true, path }` (the folder they picked) so the UI can confirm before anything is authorised; an `expectPath` that doesn't itself resolve is ignored.

## Organise: preview → apply → undo

| Command | `req` | Response | Errors | Status |
|---|---|---|---|---|
| `categories_summary` | `CategoriesSummaryRequest { scanId, pathPrefix? }` | `CategorySummary[]` | `E_NOT_FOUND`, `E_INVALID_INPUT` (`pathPrefix` escapes the scanned folder) | ✅ |
| `categorize_preview` | `CategorizePreviewRequest { scanId, destFolderId?, kinds?, conflictPolicy? }` | `Plan` (first 100 actions; see `plan_actions`) | `E_NOT_FOUND`, `E_PATH_NOT_ALLOWED`, `E_DEST_UNAVAILABLE` | ✅ |
| `categorize_count` | `CategorizePreviewRequest { scanId, destFolderId?, kinds?, conflictPolicy? }` (same shape as `categorize_preview`) | `CategorizeCount` (`{ actionCount, totalBytes }`) | `E_NOT_FOUND`, `E_PATH_NOT_ALLOWED`, `E_DEST_UNAVAILABLE` | ✅ |
| `duplicates_find` | `ScanRef { scanId }` | `JobStarted`; then `op://progress` (phase `hashing`), `op://completed` | `E_NOT_FOUND` | ✅ |
| `duplicates_check_status` | `DuplicatesFindRequest { scanId, scope? }` | `DuplicatesCheckStatus` (operation ID and optional progress), or `null` when no check is running | — | ✅ |
| `duplicates_list` | `DuplicatesListRequest { scanId, cursor?, limit? }` (default 50 groups, max 200) | `DuplicatesPage { items: DuplicateGroup[], nextCursor?, groupCount, fileCount, recoverableBytes, checked }` (totals cover all groups; `checked: false` and empty until `duplicates_find` has finished for this scan; kept across restarts) | `E_NOT_FOUND`, `E_INVALID_INPUT` (bad cursor) | ✅ |
| `duplicates_preview` | `DuplicatesPreviewRequest { scanId, fileIds, action }` | `Plan` (first 100 actions; see `plan_actions`) | `E_INVALID_INPUT` (would remove every copy in a group: `details.groupId`) | ✅ |
| `rules_list` | — | `Rule[]` | — | ✅ |
| `rules_save` | `Rule` (no `id` = create) | `Rule` (with `id`) | `E_INVALID_INPUT` (`details.field`), `E_PATH_NOT_ALLOWED`, `E_NOT_FOUND` (unknown `id`) | ✅ |
| `rules_delete` | `IdRequest { id }` | `null` | `E_NOT_FOUND` | ✅ |
| `rules_preview` | `RulePreviewRequest { ruleId, scanId, conflictPolicy? }` | `Plan` (may have 0 actions; first 100; see `plan_actions`) | `E_NOT_FOUND`, `E_PATH_NOT_ALLOWED`, `E_DEST_UNAVAILABLE` | ✅ |
| `plan_actions` | `PlanActionsRequest { planId, cursor?, limit? }` (default 100, max 500) | `Page<PlannedAction>` | `E_NOT_FOUND` (plan expired or unknown), `E_INVALID_INPUT` (plan already applied, bad cursor) | ✅ |
| `operation_apply` | `ApplyRequest { planId, confirmReplace }` | `JobStarted`; then `op://progress`, `op://completed` | `E_PLAN_STALE`, `E_INVALID_INPUT` (replace not confirmed), `E_NOT_FOUND` (plan expired or unknown), `E_PATH_NOT_ALLOWED` (folder removed), `E_DEST_UNAVAILABLE` | ✅ |
| `operation_apply_selected` | `ApplySelectedRequest { planId, actionIds, confirmReplace }` | `JobStarted`; then `op://progress`, `op://completed` | Same as `operation_apply`; also `E_INVALID_INPUT` for empty, duplicate or unknown selections | ✅ |
| `history_list` | `HistoryListRequest { cursor?, limit? }` | `Page<OperationSummary>` (newest first; scans not listed); `req` may be omitted | — | ✅ |
| `operation_detail` | `OperationDetailRequest { id, cursor?, limit? }` (default 100, max 500; `{ id }` alone works) | `OperationDetail { summary, items, nextCursor? }` (one page of per-file outcomes) | `E_NOT_FOUND`, `E_INVALID_INPUT` (bad cursor) | ✅ |
| `operation_undo` | `IdRequest { id }` | `JobStarted` (the undo is its own operation) | `E_UNDO_UNAVAILABLE`, `E_NOT_FOUND` | ✅ (moves; built early) |

**Large results are paged (0.6.0).** Previews return the first 100 actions in `Plan.actions`; when there are more, `Plan.nextActionsCursor` is set and `plan_actions` returns the rest. `actionCount` is the total, and `operation_apply` always applies the whole plan. A plan is complete when `actions.length === actionCount` or `nextActionsCursor` is set. `operation_detail`'s first page runs the full undo check; later pages a quick one. In `history_list`, operations with more than 500 changed files get a quick `undoable` from the journal (no per-file disk check); `operation_undo` always runs the full check and can still give `E_UNDO_UNAVAILABLE`.

A plan expires 30 minutes after it's created. Applying checks that every file still has the size and modified time it had in the preview; if any differ, the result is `E_PLAN_STALE` (with `details.changedItems`) and nothing changes.

### Organise behaviour (0.4.0)

- **Categorise** moves each scanned file into `Documents/`, `Images/`, `Videos/`, `Audio/`, `Archives/`, `Code/` or `Other/` under `destFolderId` (default: the scanned folder). Files already in their category folder and symlinks are left out.
- **A plan applies once.** Applying it again gives `E_INVALID_INPUT`. Unknown or expired plans give `E_NOT_FOUND`.
- **Selected suggestions.** `operation_apply_selected` accepts only action IDs in a categorization plan and applies exactly those actions. Replacement confirmation is required only when a selected action replaces a file. The entire plan is consumed after applying a selection; preview again to see remaining suggestions.
- **Conflicts.** `keepBoth` (default) names the file `name (2).ext`, `(3)` and so on, and `resolvedName` in the preview is the name it will get. `skip` leaves the file. `replace` moves the existing file to the Trash, and `operation_apply` needs `confirmReplace: true`. Two files in the same plan with the same name always keep both.
- **Never overwrites.** If a name gets taken between preview and apply, Keep both picks the next free name.
- **Journal.** Every change is recorded before it happens. On startup, operations a crash interrupted are settled from the journal (status `partial` or `failed`, detail ends with "Interrupted").
- **Scan results follow the moves.** `files_list` shows the new locations. Files moved to another granted folder leave this scan's list.
- **Undo** puts moved files back in reverse order, only if every one still has the size and modified time it was left with and nothing sits at its original place. Otherwise `E_UNDO_UNAVAILABLE` (with `details.changedItems`), and `history_list` shows `undoable: false` with `undoUnavailableReason`. Copies are moved to the Trash; renames are reversed. Files FilePorter sent to the Trash (Replace, duplicates) are restored on macOS, where the Trash location is known; elsewhere they stay there and the undo's detail says how many. Empty category and review folders are removed. Undo can't be undone. The original operation's status becomes `undone`.
- **Cancel** with `operation_cancel` stops between files; finished moves stay and can be undone.
- **Counting without a plan.** `categorize_count` (0.15.0) runs the same match as `categorize_preview` but doesn't write a plan row; use it for badges and counts you don't otherwise need a preview for. `Plan.byKind` (0.15.0) breaks `categorize_preview`'s totals down by `FileKind`; both use raw file size regardless of `conflictPolicy`, same as `actionCount`/`totalBytes` already do.
- **Subfolder scope.** `pathPrefix` (0.15.0) limits matching to one subfolder (recursive); see Subfolder scope above. Project detection still looks at every scanned file, in or out of scope, so a project that straddles the boundary is still recognised as one.

### Duplicates behaviour (0.5.0)

- **Finding.** `duplicates_find` compares files of the same size: first a BLAKE3 hash of the first 64 KB, then a full hash of those that still match. Empty files, symlinks and cloud placeholders are skipped, and so are files changed since the scan. It is a job (progress phase `hashing`, cancel with `operation_cancel`) but is not listed in History.
- **Groups.** `duplicates_list` returns pages of groups, most recoverable bytes first. `suggestedKeepId` is the oldest copy (by modified time). `files` lists at most 50 copies (`fileCount` is the real number), suggested keep first and always included; unlisted copies are kept unless their IDs are sent. `recoverableBytes` is an estimate based on allocated bytes, hard-link identity, and APFS private bytes when available; external hard links are excluded, and full-clone estimates use only reported private bytes. `groupId` is stable for the same content.
- **Preview.** `duplicates_preview` with `action: "trash"` plans moves to the Trash / Recycle Bin; `"moveToReview"` moves them to `FilePorter Review/` in the scanned folder (Keep both on name clashes). At least one copy of every group must stay out of `fileIds`, counting unlisted copies. Only the groups of the chosen files are checked.
- **Apply** also checks that the copies you kept still exist with the same size; otherwise `E_PLAN_STALE`, and nothing changes.

### Rules behaviour (0.5.0)

- **Conditions** all have to match: `nameContains`, `nameStartsWith` (case-insensitive), `extension` (without the dot, any case), `olderThan { days }`, `largerThan { bytes }`, `kind`. At least one is required.
- **Actions.** `move` / `copy` into `destination` (subfolders, created when needed) under the granted folder `destFolderId`; `rename` with a pattern using `{name}` (name without extension), `{ext}`, `{date}` (modified date, `yyyy-mm-dd`) and `{n}` (1, 2, 3… in file order). The pattern must use `{name}`, `{n}` or `{date}`; the original extension is kept when `{ext}` is left out. Folder and name segments may not contain `/`, `\`, `..` or control characters.
- **Preview** runs the rule against the scan's files. Moves and copies skip files already in the destination; renames skip names that wouldn't change. A disabled rule can still be previewed. `conflictPolicy` works as for categorise.
- **History.** Applied rules appear as kind `rule` and undo like any other operation.

## Assistant: suggestions

| Command | `req` | Response | Errors | Status |
|---|---|---|---|---|
| `suggestions_totals` | `SuggestionsTotalsRequest { scanIds, largeFileBytes?, olderThanDays? }` | `ScanSuggestionTotals[]` (one entry per requested `scanId`, in request order) | `E_INVALID_INPUT` (`scanIds` empty or over 500) | ✅ |

`suggestions_totals` (0.15.0) batches `suggestions_list`'s totals for several scans into one call. Each entry is either `{ scanId, totals, duplicatesChecked }` — identical to that scan's `suggestions_list(...).totals` and `.duplicatesChecked` for the same `largeFileBytes`/`olderThanDays` — or `{ scanId, error }` (for example `E_NOT_FOUND` for an unknown or no-longer-available scan); one scan's error never fails the rest of the batch. `suggestions_list`, `suggestions_dismiss`, `suggestions_restore` and `cleanup_preview` are listed under [Added in 0.7.0](#added-in-070).

## Devices & pairing

| Command | `req` | Response | Errors | Status |
|---|---|---|---|---|
| `devices_discover_start` | — | `null`; then `device://found / updated / lost` | `E_DISCOVERY_BLOCKED` | ✅ |
| `devices_discover_stop` | — | `null`. Discovery keeps advertising while the app is open so others can find this computer | — | ✅ |
| `devices_list` | — | `Device[]` | — | ✅ |
| `devices_add_manual` | `ManualDeviceRequest { host, port? }` | `Device` | `E_PEER_DISCONNECTED`, `E_PROTOCOL_MISMATCH` | ✅ |
| `devices_forget` | `DeviceRef { deviceId }` | `null` | `E_NOT_FOUND` | ✅ |
| `pair_request` | `DeviceRef { deviceId }` | `PairingStarted { pairingId, code, expiresAt }`; then `pair://result` | `E_PAIRING_FAILED` | ✅ |
| `pair_respond` | `PairRespondRequest { pairingId, accept }`: used on both sides after comparing codes | `null` | `E_PAIRING_FAILED` (expired) | ✅ |
| `pair_cancel` | `PairingRef { pairingId }` | `null` | — | ✅ |

### Sharing behaviour

- **Identity.** Each install creates a self-signed certificate once. `deviceId` is derived from it (BLAKE3, 16 bytes hex) and `fingerprint` is its first 16 hex digits in groups of four.
- **Discovery.** mDNS service `_fileporter._tcp.local.`, TXT `id`, `name`, `os`, `v` (protocol version). Default port 47800, or any free port if taken. `devices_add_manual` defaults to port 47800.
- **Pairing.** TLS 1.3 with both certificates; the 6-digit code comes from the session's exported keying material, so a man in the middle would make the codes differ. **Both** users call `pair_respond`; the device is trusted only when both accept. Expires after 2 minutes. `pair://result` arrives on both sides with each side's own `pairingId`.
- **Transfers.** Accepted only from trusted devices, and the sender checks the receiver's certificate against the paired `deviceId` before sending anything. The receiver approves (`transfer://incoming`, expires after 10 minutes) and all conflicts are settled before data moves. Item IDs in `transfer://conflict` look like `item-<n>`. Files are written as `<name>.fporter-part` and renamed only after their BLAKE3 hash matches; mismatches end the transfer `failed` with `E_INTEGRITY_FAILED`.
- **Replace** moves the existing file to the Trash / Recycle Bin first. If that fails, the incoming file is kept beside it (Keep both), so nothing is lost.
- **Paths from the sender** are sanitised: `..`, absolute paths and empty components refuse the whole transfer; `\ : * ? " < > |` and control characters become `_`. Nothing is ever written outside the chosen folder.
- **Retry** starts from the beginning. After a restart the selection is rebuilt from the files and folders that were picked, as they are on disk now (`E_NOT_FOUND` if they are gone). Transfers running when the app quit are marked `failed` on the next start.
- **Visibility.** With `discoverable: false` this computer isn't advertised and refuses pairing from new computers (`E_PAIRING_FAILED`, message says it is hidden). Trusted computers can still connect, and this computer still sees others.
- **Device key.** Release builds on macOS and Windows keep the private key in the Keychain / Credential Manager (an existing key file is moved there). Debug builds, Linux, and instances started with `FILEPORTER_DATA_DIR` use a 0600 file in the data folder; set `FILEPORTER_KEYCHAIN=1` or `0` to override.

## Transfers

| Command | `req` | Response | Errors | Status |
|---|---|---|---|---|
| `transfer_pick_items` | `PickItemsRequest { mode: files \| folder }`: backend opens the native picker | `PickedItems { selectionId?, items, totalBytes }` | — | ✅ |
| `transfer_send` | `SendRequest { deviceId, selectionId }` | `TransferStarted`; then `transfer://state`, `transfer://progress` | `E_NOT_PAIRED`, `E_PEER_DISCONNECTED` | ✅ |
| `transfer_cancel` | `TransferRef { transferId }` | `null` | — (idempotent) | ✅ |
| `transfer_retry` | `TransferRef { transferId }` | `TransferStarted` (new ID; starts again from the beginning) | `E_NOT_PAIRED` | ✅ |
| `transfer_accept` | `AcceptTransferRequest { transferId, destFolderId? }` | `null` | `E_DISK_FULL`, `E_NOT_FOUND` | ✅ |
| `transfer_decline` | `TransferRef { transferId }` | `null` | — | ✅ |
| `transfer_resolve_conflict` | `ResolveConflictRequest { transferId, itemId, choice, applyToAll }` | `null` | `E_NOT_FOUND` | ✅ |
| `transfers_list` | `TransfersListRequest { cursor?, limit? }` | `Page<TransferSummary>` | — | ✅ |

## Changes from the plan docx (for review)

- **Naming follows the prototype**, not the docx: `operation_apply` instead of `files_move` / `files_copy`, and `pair_*` / `transfer_*` instead of `sharing_*`. Events use `domain://name` (`scan://progress`) instead of `scan-progress`.
- **No direct `files_move` / `files_copy`.** Every change goes through a plan, so the "preview before any destructive action" rule holds by construction.
- **Added `transfer_pick_items` and `folders_grant`** so the UI never sends paths (security requirement in §9 of the docx).
- **Added `scans_latest`** for the Overview screen.
- **Transfer progress** uses `bytesDone` rather than the docx's `bytesSent`, because the receiver emits it too.

## Added in 0.7.0

Full request and response details for each command are in [`0.7.0/`](0.7.0), with an example of each in `fixtures/commands/<name>.json`.

| Command | Area | Doc |
|---|---|---|
| `device_self`, `transfer_resume` | Sharing | [sharing](0.7.0/sharing.md) |
| `duplicates_keep_group`, `duplicates_unkeep_group`, `regenerable_folders_list`, `regenerable_folders_preview`, `folder_duplicates_list`, `folder_duplicates_preview` | Duplicates | [duplicates](0.7.0/duplicates.md) |
| `overview_summary`, `rules_reorder`, `rules_suggestions`, `history_prune` | Overview, Rules, History | [tabs](0.7.0/tabs.md) |
| `suggestions_list`, `suggestions_dismiss`, `suggestions_restore`, `cleanup_preview`, `transfer_items`, `transfer_item_thumbnail`, `history_item_thumbnail` | Assistant, cleanup, previews | [frontend requests](0.7.0/frontend-requests.md) |

`overview_summary.duplicates` uses the same default filters and user exclusions as `duplicates_list`, so its totals match the first page's totals for `latestScan`.

Changed in 0.7.0 (additive): `duplicates_find`, `duplicates_list` (new defaults), `duplicates_preview`, `files_list`, `categorize_preview`, `operation_undo`, `history_list`, `rules_save`, `transfer_accept`, `settings_get`/`settings_set`, `platform_capabilities` and `app_ping`. New events: `folder://changed` and `rule://suggested`. Transfer events gain `reason`, `resumedFromBytes` and `secondsLeft`.

## Added in app 0.2.2 (additive)

`app_update_check` and `app_update_install`: signed automatic updates from the latest GitHub release (`latest.json`). The UI checks at launch and once a day and offers "Restart to update".

## Added in 0.8.0

- `computer_access_status` reports best-effort access checks for common protected macOS folders. `fullDiskAccess` is `granted` only when every existing probe folder (`~/Library/Mail`, `~/Library/Messages`, `~/Library/Safari`, and `~/Library/Calendars`) is readable, `restricted` when a probe is denied, and `unknown` when no probe can determine the state. This is a filesystem probe, not a query of macOS's private TCC database.
- `folders_grant` remains the user-mediated way to grant an individual folder. Full Disk Access itself must be granted by the user in System Settings.
- `open_privacy_settings` opens the macOS Files & Folders or Full Disk Access pane. On other platforms it returns `E_INVALID_INPUT`.
- `ScanSummary` includes `skippedProtected` (up to 50 relative paths) and `skippedProtectedCount` (the total skipped protected, unavailable, or cloud-only paths).
- `overview_summary.duplicates` follows the default `duplicates_list` filters and user exclusions.

## Added in 0.9.0

- Add optional `ScanSummary.privateBytes` from APFS clone-mapping metadata for bytes immediately freed if scanned files were deleted.
- Scan allocation totals deduplicate hard links but may count exact full APFS clones more than once; duplicate recovery uses per-file private bytes where reported. Exact extent maps and purgeable byte sizes remain unavailable.
- Add `space_insights`, a bounded read-only measurement of fixed known locations; no arbitrary path input or cleanup action is supported.

## Added in 0.10.0

- Enumerate local disk-backed volumes on macOS and Linux and fixed or removable drives on Windows.
- Add optional macOS `VolumeStorage.importantUsageAvailableBytes`; purgeable byte sizes remain unknown.
