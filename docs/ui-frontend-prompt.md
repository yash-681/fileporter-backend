# Prompt for the frontend session (branch `ui-ux-new-experience`)

Paste everything below the line into a Claude Code session opened in `fileporter-frontend/`.

---

You are working in `fileporter-frontend` (React, Tauri v2, TypeScript) on branch `ui-ux-new-experience`. The Rust backend lives in `../fileporter-backend`. **Do not edit the backend.** Types are generated into `../fileporter-backend/bindings` and imported as `@bindings/...`; contracts are in `../fileporter-backend/docs/contracts/commands.md`; sample payloads are in `../fileporter-backend/fixtures/commands/*.json`. Background and reasoning: `../fileporter-backend/docs/ui-recommendation-protected-paths.html` and `../fileporter-backend/docs/junk-revamp-decisions.html`. Do not commit, push or create branches. Gate every new command with `hasCommand(ping, "<command>")` (see `src/backend/features.ts`), as the existing junk code does.

## Goal
Bring the Clean and Settings screens in line with the backend's junk-cleanup work and with the decisions already taken. Make the app visibly helpful: nothing cleans in the background without the user knowing.

## Tasks (in this order)

1. **Remove the silent sweep.** In `src/components/clean/liveStore.ts`, `loadJunk` ends with `void api.junkSweep().catch(() => {})`. Delete it. Add a visible **Optimize** button on the Clean screen that calls `junk_optimize` (`JunkOptimizeResult`). Show the result as a short checklist, one row per entry in `steps` (`label`, `status`: done / nothingToDo / failed, and `detail`, which is already a plain sentence), then a summary: `freedBytes` released from `releasedItems` items, `waitingItems` / `waitingBytes` still set aside and undoable until `nextReleaseAt`, and `reclaimableBytes` of rebuildable junk found. It removes nothing new, so no confirmation dialog is needed, but it must only ever run from a click. A failed step shows its `detail`; the other steps still count. No automatic call anywhere. `junk_sweep` stays in the API but nothing in the UI should call it.

2. **API wrappers.** In `src/backend/api.ts` add `junkOptimize`, `junkHistory`, `junkIndexStatus`, `junkNudgeSet`, `protectedPathsList`, `protectedPathsAdd`, `protectedPathsRemove` for the commands `junk_optimize`, `junk_history`, `junk_index_status`, `junk_nudge_set`, `protected_paths_list`, `protected_paths_add`, `protected_paths_remove`. Types already exist in `bindings` (`JunkOptimizeResult`, `JunkHistory`, `JunkOperation`, `JunkIndexStatus`, `JunkNudgeRequest`, `ProtectedPaths`, `ProtectedPath`, `ProtectedPathRequest`).

3. **Settings: "Protected files and folders"** (`src/pages/LiveSettings.tsx`, new group in the folders section, or its own section if that reads better).
   - Helper text: "Never cleaned, moved or removed by FilePorter, including everything inside a protected folder."
   - Under it, in muted text: "Applies to junk, leftover-app and system cleanups." (Do **not** say "all cleanups": the scan-based Organize, Duplicates and folder-cleanup plans do not honour the list yet.)
   - List: folder or file icon, full path, added date, **Remove** button. If `exists` is false show "Not found" muted; it can still be removed. Empty state: "Nothing is protected yet. Add the folders you never want touched."
   - **Add folder…** and **Add file…** call `protected_paths_pick` (`{ kind: "folder" }` or `{ kind: "files" }`). The backend opens the native picker and protects the choice itself; do not use the dialog plugin and do not call `folders_grant` (that would grant scan access). Use `added` from the response to confirm ("Protected {n}"); an empty `added` means the picker was closed or the paths were already protected. Drag and drop onto the list and a paste-a-full-path field (`protected_paths_add`) stay as extras.
   - Show the backend's error message as given for `E_INVALID_INPUT` (not a full path, does not exist, a whole drive, the home folder, list full at `limit` = 500). Adding the same path twice is fine. The stored path may differ from the picked one (symlinks are stored as their target).
   - Add an optional toggle "Remind me when junk piles up" using `junkNudgeSet`, off by default, read from `junkIndexStatus.nudgeEnabled`. If `nudgeSuggested` is true, show a quiet line on Clean: "About {size} of rebuildable junk has piled up." with a button to review it. No popups.

4. **Fix the recent-clean notice** (`src/components/junk/RecentNotice.tsx`). It says "of system junk" for every run, but these are mostly app caches. New text: "You cleaned {n} items {ago}. {size} is set aside and can be put back until it expires."

5. **Undo for Trash items** (`src/components/clean/junkClean.ts`). Undo is only recorded when `quarantinedBytes > 0`. Items sent to the Trash are also undoable on a Mac through `junk_undo`. Record the run when `moved > 0` and it was not tools-only (`toolsRun` vs `moved`), and show `notUndoable` from the undo result (already done in `RecentNotice`). Do not promise undo on Windows for Trash items.

6. **Purgeable wording** (`src/components/VolumeStorage.tsx`, the Purgeable row and the note on line ~44). `purgeableBytes` is now filled on macOS (`important − available`). Replace the note with: "Purgeable is space macOS can give back on demand (caches, local snapshots, iCloud copies). Volumes can share space, so don't add them up." Keep "Unavailable" when null (Windows).

7. **Freshness** (`src/components/clean/junkData.ts`). Items use `modifiedAt: item.measuredAt`, which shows the measurement time as a modified date. Show "Measured {ago}" and "from the last scan" when `cached` is true, next to the existing Refresh button (which already uses `junk_index_refresh`). Optional: "N locations out of date" from `junkIndexStatus.staleCount`.

8. **Skipped wording** (`CleanupDialog.tsx`, `JunkNotes`). Keep the "left alone because they are recent, protected or changed" line; once Settings has the list, make "protected" a link to it. A skip reason "You protected it" arrives in `skippedReasons`; show it as returned.

9. **Stop button** (`junkClean.ts`, `shouldStop`, scans, Optimize). Call `junk_cancel` (no arguments, returns `{ stoppedJobs }`) when the user clicks Stop. A cancelled `junk_apply` returns normally with `cancelled: true` (what was already moved stays undoable); a cancelled scan, refresh or preview fails with `E_CANCELLED`, which is not an error to show: just say "Stopped". A cancelled Optimize returns normally with a step whose `status` is `cancelled`. Keep the button label "Stop" and say what was already done. The system password step cannot be stopped once approved.

10. **History from the backend** (`src/pages/LiveHistory.tsx`, `src/components/junk/recent.ts`, `RecentNotice.tsx`). Replace the `localStorage` list with `junk_history`. Show junk cleanups in History next to the existing operations, newest first. Per row: a title from `kind` ("App caches and logs", "Leftovers of removed apps", "System junk"), the date, `items` cleaned, the size (`setAsideBytes` + `trashedBytes` + `removedBytes`), and the top `locations` labels. Status text from `status`: inProgress "Running or interrupted", done, undone "Put back", partlyUndone "Partly put back", nothingChanged "Nothing was changed". If `canUndo`, show an **Undo** button (`junk_undo` with `opId`) and "You can put these back until {undoUntil}" when `undoUntil` is set. If `expiredItems > 0` and `canUndo` is false, say "The undo window ended; the set-aside copies were removed." System rows never show Undo. Show `lastOptimize` as a small "Last optimized {ranAt}: freed {freedBytes}" line. Show a "Show more" hint when `total` is larger than the list. Delete `recent.ts` once nothing uses it; keep `RecentNotice` only as a short banner built from the newest undoable operation.

11. **E2E mocks.** In `e2e/harness.js` and `e2e/junk.mjs` add mocks and a test for the new commands. Use the samples in `../fileporter-backend/fixtures/commands/` (`junk_optimize.json`, `junk_history.json`, `junk_index_status.json`, `junk_nudge_set.json`, `protected_paths_*.json`).

## Do not change
Item mapping in `junkData.ts` (rule and app ids only, never paths back to the backend), the preview and apply flow, the system-junk password note, leftover-app defaults (never preselected).

## Not available yet (do not build, do not fake)
- Protection for the Organize, Duplicates and folder-cleanup plans.
- Undo of Trash items on Windows (the backend reports them as not undoable).

## Acceptance
- `npm run build` (or the project's typecheck) passes with no type errors; existing e2e checks still pass; new e2e covers adding, listing, removing a protected path and the error cases.
- No call to `junk_sweep` or `junk_optimize` happens without a user click (`junk_sweep` should have no UI caller at all). Verify by searching the code.
- All new copy is plain words, no jargon, sentence case. Check light and dark themes and a narrow window.
- Report what you changed per task number, anything you could not do, and any backend contract gap you hit.
