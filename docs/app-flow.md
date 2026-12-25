# FilePorter: how the app works today, button by button

Snapshot of the **desktop app** (macOS build, December 2026), written from the code. Nothing here was run through a stopwatch or a user test, so "friction" notes are code-based observations to discuss, not measurements. Where something could not be found in code it says so.

**How to read this file**

1. *The map* shows every screen and how you get to it.
2. *Biggest flow problems* is the short list to decide on first.
3. Parts A to C are the detail: for each screen, a table of every control (what it does, what you see next, which backend command it calls, loading/empty/error states) and a "UX observations" list.

## The map

```
Top bar tabs:  Clean | Apps | Organize | Transfer | History        (gear icon = Settings)

Clean  ──► Clean landing ("Choose what to scan" / pick scope / Review results)
              └─► Ready to clean  (junk, leftovers, old/large files, duplicates, temp files)
                     └─► Clean-up dialog:  [Move to Trash | Move to a review folder | Zip]
                            └─► "Please confirm" ─► "Yes, clean up" ─► progress ─► result / Undo toast
Apps   ──► installed apps (macOS only) ─► select + tick leftovers ─► Remove N ─► checking ─► confirm ─► result / Undo
Organize ► Scan page with chips: To organise | Duplicates | ...  ─► Apply changes ─► "Move N files?" ─► Move files
Transfer ► Send | Incoming | Outgoing | History   (Nearby Devices only from Send step 2)
History ──► past operations with Undo; junk clean-ups; "Clear old undo details"
Settings ─► folders, protected paths, junk reminder, updates, appearance

Not reachable by a normal user today:  Storage (dev builds only), Rules (no link), Devices page (one hidden entry),
the full Duplicates page (redirects to a simpler view on Organize), the organise options (destination, by date, ...).
```

Where things go when you clean up:

| Action | Where the files go | Undo |
|---|---|---|
| Move to Trash (files, junk, apps) | Trash (Recycle Bin on Windows) | In the app on macOS; on Windows only by hand from the Recycle Bin |
| Move to a review folder, junk and apps | `~/Desktop/FilePorter Review` | In the app (put back) |
| Move to a review folder, files and duplicates | `FilePorter Review` inside the scanned folder, or the Desktop one when the Desktop is a granted folder | In the app |
| Zip | One zip is made and checked, then the originals go to Trash | Via History |
| Old holding folder (earlier junk clean-ups) | Hidden folder in Application Support, 7 days | Undo, or **Delete now** to free the space at once |
| Tool-based junk (e.g. Homebrew cleanup) and system-wide junk | Removed for good (system-wide asks for your password once) | **None** |

## Biggest flow problems (my reading, in the order I would fix them)

| # | Problem | Why it hurts | Suggested change | Effort |
|---|---|---|---|---|
| 1 | **Several screens cannot be reached**: Rules, Devices, the full Duplicates page, Storage, the organise options. Their code works, but there is no button or tab. | Features exist that users will never find; the Organize page quietly offers less than the code can do. | Decide per screen: add a visible entry (for example Organize gets "Duplicates" and "Rules" sub-tabs; Transfer gets a "Computers" tab; Storage gets a nav item) or delete the dead code. | M |
| 2 | **Two different clean-up UIs** (the Ready to clean dialog, and the Organize page's selection bar + Preview + plan card) with different wording, steps and undo. | The same job feels different depending on where you start. | One shared confirm dialog (options, where it goes, one confirm, one result) for every clean-up. | L |
| 3 | **"Review folder" means different places** and the dialog never says where. | You cannot find your files afterwards. | Show the exact folder in the dialog ("Goes to Desktop > FilePorter Review") and put one location everywhere. | S |
| 4 | **Undo lives in five places with different wording and different confirmations** (toast, Ready to clean notice, History rows, History junk list, Apps dialog). | Unclear which is "the" undo; some ask first, some do not. | One Undo vocabulary and one place that always shows the last clean-up; keep the toast as a shortcut to it. | M |
| 5 | **Irreversible actions look like reversible ones**: system-wide junk, tool runs and **Delete now** use the same two-click pattern as Trash. | Easy to lose data by habit. | A different button colour and a plain "This cannot be undone" line on the confirm step; require typing or a hold-to-confirm for Delete now. | S |
| 6 | **Disabled buttons with no reason** (Review results while scanning, sort direction, Preview for an unnamed zip, the main dialog button). | The user does not know what to do next. | Always a visible one-line reason next to a disabled button, or a tooltip that is keyboard reachable. | S |
| 7 | **Things are pre-ticked on arrival** (all duplicates, temp files, safe junk, cache folders) and the "Clean up" bar can already show a total. | Feels like the app decided for you; risk of a rushed click. | Keep safe defaults but show a banner "We pre-selected N safe items. Review". Never pre-tick duplicates. | S |
| 8 | **Wording drifts**: Clean / Clean up / Ready to clean / Review results; Organize / organise; allowed / authorised; scan / index; "set aside", "kept for 7 days", "review folder". | Users learn three names for one thing. | A one-page glossary, then one pass over every label. | S |
| 9 | **Forced animation**: Review results always plays about 3.6 s with no skip. | Wasted time on every run. | Add Skip, or cut the delay when results are ready. | S |
| 10 | **First run is one button** ("Choose what to scan") with no explanation of access, no Full Disk Access guidance, no "Keep it?" check on a wrong folder, and a card that says "Grant computer access first" with no button. | The most important moment gives the least help. | A short 3-step first run: what FilePorter does, pick scope (with the right access button), then scan. | M |
| 11 | **Raw error codes and "Something unexpected went wrong"** appear in some banners and dialogs. | Not actionable. | Map every code to a plain sentence plus a "Try again" or "Copy details" button. | S |
| 12 | **Windows is weaker**: no in-app undo from the Recycle Bin, no Apps page. | Windows users get less without being told up front. | Say so on the screen where it matters; finish Windows apps (R-105) and Recycle Bin restore. | L |
| 13 | **Settings save model is mixed**: some controls save at once, others need "Save changes"; "Use existing folder" is stored only in the front end. | Users cannot tell what is saved. | Save everything at once with a small "Saved" tick, or mark unsaved changes clearly. | S |
| 14 | **No Stop and no determinate progress** for scans on Ready to clean and for junk apply; system-wide clean cannot be stopped. | Long waits with no control. | Show counts or bytes done; add Stop where the backend supports it, and say plainly where it does not. | M |

Smaller items found while reading (full list in the parts below): the storage refresh icon runs a full re-index with no progress; ⌘Z, ⌘O, ⌘F jump to other pages rather than doing what they say; the week bars in the savings chart do nothing when clicked; "Trim history" is actually "Clear old undo details" at the bottom of History; the Rules save toast says "Run on all folders" but the button says "Run"; removing folder access has no confirmation.

---

# Part A: app shell, Clean landing, Storage


Source: `fileporter-frontend/src`, read-only. This describes the **desktop (Tauri) build as the code works today**. "Not found in code" means I searched and found nothing. I did not run the app. Backend command names come from the `api.*` calls and `../fileporter-backend/docs/contracts/commands.md`.

Four findings change how to read the rest:
1. The desktop **Overview page is only `CleanLanding`** (`pages/LiveOverview.tsx` returns `<CleanLanding/>`). It does not use `ComputerAccessSection`, `SavingsWidget`, `Suggestions`, `AssistantSuggestions`, `LifetimeStats`, `Impact` or `DashboardCard`.
   - `ComputerAccessSection` is defined in `components/ComputerAccess.tsx` but never rendered anywhere.
   - `SavingsWidget`, `SpaceInsights` and `DiskStorage` appear only on the Storage page.
   - `LifetimeStats` appears only in Settings.
   - `AssistantSuggestions` appears only in `LiveCategories`.
   - `Impact` and `DashboardCard` are not imported anywhere.
2. The **Storage page has no navigation entry**. It is reachable only by URL (`?page=storage`), and only in dev builds. In a production build it shows the "coming in a future release" placeholder.
3. **Window chrome (`WindowChrome`) and the top bar (`TopBar`) never render on desktop.**
4. **`ModalHost` is effectively unused on desktop.** Only prototype pages call `openModal`. The real desktop dialogs are page-local.

---

## 1. App shell and navigation

### 1.1 Window and layout (`App.tsx`, `src-tauri/tauri.conf.json`)

| Item | Behaviour |
|---|---|
| Native window | Title "FilePorter", opens at 1440×900, minimum 1100×700. No custom decorations or drag region found in the config or the code (`decorations` not set, so the OS title bar is used). |
| `WindowChrome` (fake traffic lights or Windows min/max/close) | Rendered only when `mode === "development"`. In `Shell`, `mode` is forced to `"normal"` when `isDesktop()` or in production, so **it never renders on desktop**. The `.chrome-slot` is an empty, inert div. |
| `TopBar` (Mode: Development/Normal, Platform: macOS/Windows, "ⓘ Screen notes") | Rendered only when `!production && !isDesktop()`. **Browser prototype only; never on desktop.** |
| `SpecPanel` ("About this screen") | Browser prototype only. |
| `TopNav` | Always rendered (see 1.2). |
| `UpdateBanner` | Desktop only, above the page content (see 1.4). |
| Page container | `#content` scrolls to top and takes focus on every navigation. It plays a 220 ms fade/slide unless reduced motion is set. |
| Screen-reader live region | `.sr[aria-live=polite]` carries the latest toast text. |
| Page rendering on desktop | `ActivePageContent` picks `LiveOverview`, `LiveCleanReview`, `LiveApps`, `LiveScan`, `LiveDuplicates`, `LiveRules`, `LiveStorage`, `LiveHistory`, `LiveDevices` or `TransfersWorkspace`. Settings and the Organize panes stay mounted once opened (hidden, not unmounted). |
| Fallback copy | If `page.future` and the page is not in `LIVE_DESKTOP_PAGES`: **"{title} is coming in a future release"** / "It isn't available in this version yet." If no live body exists for a page: "This feature is not connected yet. No sample data is shown." |
| Redirects | On desktop, `page === "duplicates"` redirects to `scan` with focus "duplicates", and `page === "categories"` redirects to `scan` with focus "organise". |
| URL / history | Every `go()` does `history.pushState("?page=…")`. Browser Back/Forward (`popstate`) are honoured. Unknown `?page=` falls back to Overview. `?page=scan&show=…&type=…&sort=…&dir=desc` encodes the Scan filter. |
| Unsaved-Settings guard | Leaving Settings with unsaved changes opens a native `<dialog>` instead of navigating (see 1.6). |

### 1.2 TopNav (`components/TopNav.tsx`)

| Control (exact label) | What it does when pressed | What the user sees next | Backend command | States |
|---|---|---|---|---|
| Logo + "FilePorter" (brand) | Not a button; nothing happens. | — | — | Looks like a home link but is not one. |
| **Clean** | `go("overview")`. Stays highlighted for `overview` and `review`. | Clean landing (section 2). If the user is in "Ready to clean" (`review`), pressing Clean goes back to the landing, not to the review. | none directly | Underline slides to the active tab. |
| **Apps** | `go("apps")` | Apps page (out of scope here) | — | — |
| **Organize** | `go("scan", rememberedScanFilter())`. Highlighted for `scan`, `categories`, `duplicates` and `rules`. | "Clean up" workspace (Scan), behind `ScopeGate` (see 1.5). The previous Scan filter is restored. | — | Page title and breadcrumb say **"Clean up"**, not "Organize". |
| **Transfer** | `go("transfers")`. Highlighted for `transfers`, `send` and `devices`. | Transfers workspace. A numeric badge shows incoming transfers plus newly discovered devices (`aria-label` "N waiting"). | — (counts come from `SharingContext`) | Badge hidden when 0. |
| **History** | `go("history")` | History page | — | — |
| Settings icon (sliders, `aria-label`/title "Settings") | `go("settings")` | Settings page. If the user is already on Settings it re-navigates (the content fade replays). | — | The only labelled-by-icon control; there is no text label. |
| *(none)* Storage | **Not found in code.** There is no nav entry for Storage. | — | — | — |

Observed in the nav: the tab "Organize" opens a page titled "Clean up", and the tab "Clean" opens an Overview that is a "Clean" landing. "Rules" is highlighted under Organize, but there is no visible way to reach Rules from the TopNav. Rules is probably reached from inside Scan, which I did not read.

### 1.3 First run, onboarding and folder-access gating

There is **no onboarding wizard, welcome screen or Full Disk Access prompt** in the shell. Gating happens in two places.

**(a) Clean landing "never scanned" state** (`useClean` → `never`):
- No granted folders → title **"Find space you can free up"**, with the sub text below and the button **"Choose what to scan"**.
  - Sub text: "Choose a folder for FilePorter to look through. Your home folder covers Desktop, Documents and Downloads. Nothing changes until you confirm."
  - The button calls `folders_grant` with the picker title `homePickerTitle()` ("To give FilePorter access to all your files, click your home folder, then click Open"). While waiting, the button reads **"Waiting for your choice…"** and is disabled.
  - On success it calls `folders_list` again, then `startScan([folder])`, which runs `files_scan` and then `duplicates_find`. The hero switches to the scanning animation.
  - If the user cancels the picker: note **"No folder chosen. Nothing changed."** If the backend errors, the error message is shown as the note.
- Folders granted but never scanned (`breakdown.pending`) → title **"Ready when you are"**, sub text "FilePorter will look through {names}. Nothing changes until you confirm.", button **"Scan now"**, which runs the same scan and sets no busy state.

**(b) `ScopeGate` on Organize → Scan** (`components/ScopeGate.tsx`; used for the "cleanup" workspace):
- No scope chosen → **"What do you want to clean up?"** / "Nothing changes until you approve it." Two cards:

| Control | Press result | Backend | States |
|---|---|---|---|
| Card **"Entire computer"** (sub text: "Checking access…" / "Everything FilePorter can access" / "Grant computer access first") | `scope.chooseAll(folders)`. This is client-side scope selection, and a scan is shown or started from the Scan page. | `folders_list` (via `useGrantedFolders`) | Disabled while folders are loading or when no folder is available. When disabled the sub text says "Grant computer access first", but **there is no button or link on this card to do that.** |
| Card **"A folder"** (sub text "Pick one folder to focus on" / "Waiting for the folder picker…") | `scope.pickFolder()` opens the native picker. | `folders_grant`, then scan | Disabled and `aria-busy` while waiting. An error is shown as an inline red line with **Dismiss**. |

- Once a scope is set, a slim bar shows the scope. **"← Clean up"** (`scope-back`, title "Back to choose what to clean up") resets the scope and filter and returns to the chooser. The scope dropdown (aria "Change what you work with") contains:
  - "Work with" heading → **"All accessible files & folders"**.
  - "Authorised folders" list → each folder (disabled and suffixed "· unavailable" if the volume is missing; click calls `useFolder`).
  - **"Choose another folder…"** (picker).
  - **"Start over"** (reset).
  - For "Entire computer" there is also a **Location** select ("Choose a location…" / "{name} · N files" / "· not indexed" / "(unavailable)"). Choosing one calls `showLocation` and starts a scan if the location is not indexed.
- Body states inside `ScopeGate`:
  - "This folder is no longer authorised" → **Choose again**.
  - "Nothing indexed yet" or "No locations authorised" (text only, **no button**, only "Pick a location above" / "Authorise one to begin").
  - Indexing progress: "Indexing {name}…" with file and folder counts and a **Cancel** button (disabled until `operationId` exists).
  - "Not indexed yet" / "Indexing cancelled" / "Indexing failed" → **Index {folder}**.
- ⌘/Ctrl+O while on an Organize page and not "ready" opens the same folder picker (the `ScopeGate` shortcut handler).

**macOS Full Disk Access:** the only mentions are text.
- `liveStore.ts`: a note "On a Mac, allow Full Disk Access to see everything".
- `LiveScan`: "Allow Full Disk Access in System Settings → Privacy & Security, then rescan."
- `LiveSettings`: a **"Full Disk Access"** row on Mac / **"Controlled folder access"** on Windows (Settings is out of scope).
- `COMPUTER_ACCESS_COMMANDS` (`computer_access_propose`, `computer_access_grant`, `computer_access_status`, `open_privacy_settings`) are gated by `computerAccessSupported(ping)`. The Settings code uses it. **No button opens System Settings from the shell or the Overview.**

### 1.4 Update banner (`components/UpdateBanner.tsx`)

- Appears only if `app_update_check` is in the backend's command list and it returns an update. It checks at launch and then every 24 h. Production desktop builds only in practice: the backend returns null for dev and Store builds.
- Check failures are silent in the banner (the error is kept only for Settings).

| Control | Press result | Next | Backend | States |
|---|---|---|---|---|
| Banner text "**FilePorter {version} is available** (you have {current}.)" + optional notes | — | — | `app_update_check` | — |
| **Restart to update** | `api.appUpdateInstall()` | The label changes to "Updating…" and both buttons are disabled. On success the app restarts. On `E_NOT_FOUND`, the banner is dismissed and the toast says "FilePorter is already up to date." On other errors, the toast says "The update couldn't be installed. Nothing was changed; try again later." (or the message). | `app_update_install` | — |
| **Later** | Hides the banner (`setUpdate(null)`) | Gone until the next check (next launch or 24 h). | none | Disabled while installing. |

There is no download progress. The label says "Restart to update" although the update is downloaded and installed first.

### 1.5 Toasts (`components/Toasts.tsx`, `AppContext.toast`)

- Bottom stack. Each has an optional **bold title + detail**, an "ok" check icon, and an optional **action button** that runs its callback and dismisses.
- Default life is 5000 ms. Toasts have no close "×" and no pause on hover; only the action button dismisses early.
- Toasts that fire from Overview/shell code:
  - "{item} won't be suggested again unless it changes." (Undo → `suggestions_restore`, if the backend has it). That fires from the Review page's Not now, not from the landing.
  - "Couldn't hide {item}…"
  - "Couldn't show {item}…" (reveal failed)
  - "Cleaned up N items · size" with an Undo or History action (from the cleanup dialog).
  - "Settings saved."
  - "FilePorter is already up to date."
  - "Access gained" (only in `ComputerAccessSection`, which is not rendered).

### 1.6 Unsaved-settings dialog (`UnsavedSettingsDialog`)

Triggers when leaving Settings with unsaved changes (TopNav click, Back, shortcuts).

| Control | Result |
|---|---|
| **Cancel** (focused by default; Esc also does this) | Stays in Settings. |
| **Discard changes** | Discards, then navigates. |
| **Save changes** (shows "Saving…") | Saves, navigates, toast "Settings saved." If it fails: red "Could not save your changes. Cancel to review the error in Settings and try again." |

Also: a "Wait for the current Settings action to finish." line, with the Discard/Save buttons disabled while a Settings action is running.

### 1.7 `ModalHost` (`components/ModalHost.tsx`)

- Hosts the prototype dialogs: `pickFolder`, `permission`, `operation`, `confirmReplace`, `undo`, `keepOneCopy`, `duplicatesConfirm`, rule dialogs, `pair`, `forget`, `incomingPair`, `cancelTransfer`, `incomingConflict`. Esc closes it. Focus goes to `[data-focus]` or the first button.
- **On desktop nothing opens it**: `openModal` is called only from `useActions.ts` and from the prototype pages (`Rules`, `Send`, `Devices`, `Transfers`, `ScanDialogs`).
- Desktop uses `SharingOverlays` instead: a global **Pair with {device}** dialog and a global **A file already exists** dialog.
  - Pair dialog buttons: **Decline/Cancel** and **Codes match** (disabled after the code expires, with a countdown "Code expires in N seconds").
  - Conflict dialog: a select (Keep both / Replace existing file / Skip incoming file), a "replace" confirmation checkbox, an "Apply this choice to all conflicts" checkbox, and one **Continue** button. It has no cancel and no Esc handling.
  - Both appear over any page when the sharing context has a pending pairing or conflict. Those are outside my three areas, so I did not read the sharing backend commands.

### 1.8 Keyboard shortcuts (`App.tsx`, `AppContext`)

Active only when no text field, select or contenteditable has focus. Shift combos are ignored.

| Shortcut | Effect | Backend |
|---|---|---|
| ⌘/Ctrl+**O** | Navigates to Clean up (`scan`) and triggers "choose a folder". Opens the picker (via `ScopeGate` or `LiveScan.start(true)`). | `folders_grant` |
| ⌘/Ctrl+**F** | Navigates to Clean up (`scan`) and focuses the search box. If a scan is running, it waits. While a search input has focus, ⌘F refocuses it. | none |
| ⌘/Ctrl+**Z** | Navigates to **History** and asks to undo the most recent undoable operation. Opens a confirm, or the toast "There's nothing recent to undo." | `history_list` (and later the undo command) |
| ⌘/Ctrl+**Delete / Backspace** | Fires a window event. **Only two screens listen**: Apps (when in "uninstall" view with no confirm open) and Review ("Ready to clean", when ready and not confirming). Elsewhere, including the Overview, nothing happens. | none until the confirm dialog |
| **Esc** | Closes `ModalHost` (prototype dialogs). Unsaved dialog handles its own Esc. | none |

There is no on-screen hint of these shortcuts outside Settings. I did not read Settings' `Keys` component, so I can't say whether it lists all four.

**UX observations (shell)**
- The ⌘Z shortcut yanks the user to History from any screen, even in the middle of something else. That is a surprising jump for an "undo" key.
- ⌘O and ⌘F force a jump to the Clean up page instead of acting on the current page.
- ⌘+Delete silently does nothing on most screens (no toast or hint).
- The tab label "Organize" and the page title "Clean up" disagree. The tab "Clean" lands on Overview, where the call to action is "Review results" and the next page is called "Ready to clean". "Clean", "Clean up", "Organize" and "Ready to clean" are overlapping words for neighbouring steps.
- The Transfer badge counts new devices and incoming transfers together without saying which.
- The Settings icon has no visible label. The brand logo is not clickable.
- The update banner has no progress and no release notes link. "Later" hides it only until the next check (24 h or next launch), and the text does not say that. A failed check is invisible.
- Toasts cannot be dismissed manually. The action button vanishes after 5 s. The toast for a failed Undo or for a long operation may be missed.
- No first-run explanation of what FilePorter will and will not touch. The only first-run copy is "Nothing changes until you confirm." on the landing.
- The "Entire computer" card says "Grant computer access first" but offers no way to grant it from that card. The user has to know to use "A folder" or go to Settings.
- Navigation away from "Ready to clean" through the Clean tab goes to the landing instead of the previous state.
- Scan scope bar's "← Clean up" button label equals the page title, which reads as "go to the page I'm already on".

---

## 2. Overview / Clean landing (`pages/LiveOverview.tsx` → `components/clean/Landing.tsx`)

Layout: the **hero canvas** (animated brain/folder scene, `role="img"`, not clickable), a headline, a sub line, one big button, a link row, then `JunkTidy` (desktop, once not loading), then a footer line. The state is decided by `useDesktopClean`, in this priority order: scanning → run error → backend startup error → loading → never scanned → results-load error → results.

### 2.1 Controls by state

| State (when) | Control (exact label) | What it does | What the user sees next | Backend | Error / empty / loading |
|---|---|---|---|---|---|
| **Loading** (folders or backend not ready, or results not loaded) | Skeleton + disabled **Review results** | Nothing | Grey skeleton lines | `folders_list`, `app_ping`, `suggestions_list` / `regenerable_folders_list` loads | No timeout copy. |
| **Never scanned, no folder** | **Choose what to scan** (→ "Waiting for your choice…") | See 1.3(a) | Native folder picker, then hero scans | `folders_grant`, `files_scan`, `duplicates_find` | Note below button: "No folder chosen. Nothing changed." or the backend error. |
| **Never scanned, folders pending** | **Scan now** | `rescan` → `junk_scan` etc. plus a file scan of the pending locations | Scanning state | `files_scan`, `duplicates_find`, `junk_scan`, `junk_orphans_scan`, `junk_system_scan`, `junk_index_refresh` | Run errors go to the error state. |
| **Scanning** | Disabled **Review results** | Nothing | Hero loops a "load" animation. Title "Scanning your computer…" or "Checking for identical copies…", detail "Looking through {folder} · N files checked · location i of n", and a progress bar only during the duplicate check. | — | — |
| Scanning | **Stop scanning** (text link; only if the run is tracked) | `cancelScan` | Run stops. Whatever finished remains. | `operation_cancel`, falling back to `files_cancel` | Cancel failure is swallowed. |
| **Run error** | **Try again** (`retryLabel`) | `rescan` | Scanning state | as above | Title "We couldn't finish the scan" plus the backend message. |
| Run error | **Check access in Settings** (link; for scan errors only) | `go("settings")` | Settings opens at its default section (it does not jump to the access section; `takeRequestedSection` only supports "folders" and is not requested here) | — | — |
| **Backend startup error** | **Restart FilePorter** | `window.location.reload()` | The webview reloads | — | Title "FilePorter couldn't start", message "Backend startup failed. Check the application logs." |
| **Folders-list error** | **Try again** | Reload folders | Loading again | `folders_list` | Title "We couldn't check which folders FilePorter can use" |
| **Results-load error** | **Try again** | `live.reload` | Loading | `suggestions_list`, `regenerable_folders_list` | "We couldn't load your results" |
| **Nothing found** (`itemCount` is 0) | Headline "Your computer has room to breathe" / "Nothing to clean up right now." + **Scan again** | `rescan` | Scanning state | scan commands | Button hidden if no targets. |
| **Results** | **Review results** (primary, large) | `requestCategory(null)`, then: with reduced motion, goes straight to `review`. Otherwise `preparing` begins: hero plays a ~3.6 s storyboard, headline "Preparing your review…", captions that change ("Opening your results" etc.), and the hidden button stays in layout. At the end of the animation it calls `go("review")`. | "Ready to clean" page | none at this step | Leaving the tab during the animation cancels the jump. **There is no skip.** |
| Results | **Scan again** (accent link after "N items in M categories ·") | `rescan` | Scanning state | scan commands | — |
| Results | **{size} large files / {size} duplicates / {size} unnecessary files** (link row, each with `aria-label` "Review {size} of {label}"; only groups with >0 bytes are shown) | `requestCategory(firstOfGroup)`, `go("review")` immediately with no hero animation | "Ready to clean" opened on that group's first category | none | — |
| Results | Run note (read-only line) | — | e.g. "Couldn't scan X. The results below don't include it." plus junk notes | — | — |
| Results (rarely) | Junk note text | — | e.g. "Some app caches couldn't be fully measured… allow Full Disk Access" | — | — |

Headline for results: **"{size} found"** with sub "N items in M categories".

### 2.2 Under the landing: `JunkTidy` (desktop, once not loading)

| Control | What it does | What the user sees | Backend | States |
|---|---|---|---|---|
| **Free up space now** (text link; only if `junk_sweep` exists) | `junk_sweep` | Label "Freeing up space…", then a note: "Freed X by removing N items whose undo time had ended." / "Nothing was ready to remove yet. … Nothing is set aside right now." / error "Couldn't free up space. …" | `junk_sweep` | Disabled while running. The label is vague: it deletes only already-expired undo items. |
| "About X of rebuildable junk has piled up. **Review it**" (nudge; shown only if the user turned the nudge on and the backend suggests it) | `requestCategory("junk")`, `go("review")` | "Ready to clean" on the junk category | `junk_index_status` | — |
| **Optimize** button (nudge only) + **Cancel** link while running | `junk_optimize`; Cancel calls `junk_cancel` (errors ignored) | Step list, summary ("Freed X.", "N items (size) still set aside and can be undone.", "…rebuildable junk can be cleaned.") plus "Just now". Cancelled → "Stopped. Items already moved can still be undone." | `junk_optimize`, `junk_cancel` | Button disabled "Optimizing…" |
| "N junk locations may be out of date. Scan again to refresh them." (text only) | — | — | — | — |

### 2.3 Footer (`.clean-foot`)

- Text: "{disk name} · X available of Y" · "Last scanned {ago}" · "Junk measured {ago}, from the last scan" · "Updating…". The disk part uses `storage_volumes`.
- **Cancel** link shows when results are refreshing and the backend has `junk_cancel`. It calls `junk_cancel`. "Refreshing" is also true while results are just loading, so Cancel can appear during a plain results refresh where it stops only junk work. The label does not say what it cancels.
- The "Preview state" switch (Never scanned / Scanning / …) appears only in the browser prototype.

**UX observations (Overview)**
- The Overview is spare (one button), but the 3.6 s hero storyboard before "Review results" is forced. There is no skip, and the headline is replaced by "Preparing your review…" for the whole time. The same destination opens instantly from the three link-row links, so the behaviour is inconsistent.
- The "Review results" button is disabled and greyed with no explanation while loading and while scanning (the headline does explain scanning).
- "Scan again" appears as a small text link in the sub line and as a button only on the empty state. In results, a rescan has no button emphasis and no confirmation. It re-measures junk as well as files.
- The error state's "Check access in Settings" lands on the top of Settings, not on the access/Full Disk Access row.
- The landing never shows computer-access state (the `ComputerAccessSection` that did is unused), so users can't see which folders FilePorter covers or add more from here. The only way to add folders from Overview is the first-run button; after that, it is Settings or the Clean up scope bar.
- The first-run picker asks the user to find their home folder in a native dialog (the title tells them to click it), which is a fiddly step with no way to open the dialog at the home folder. A wrong pick starts a scan of that wrong folder immediately (no "Keep it?" confirmation; that logic exists only in the unused `ComputerAccessSection`).
- Terminology: "Review results" → "Ready to clean" → cleanup dialog; "Free up space now" and "Optimize" are separate junk actions with similar names. "Free up space now" actually only removes already-expired undo items, so a user expecting it to free space now will usually see "Nothing was ready to remove yet."
- The footer **Cancel** is unlabelled as to what it cancels.
- "Storage" insights and "FilePorter has saved you" (lifetime stats) have no link from Overview (`SavingsWidget`'s `onOpen` link "Storage analytics" is not passed in `LiveStorage`, and the nav has no Storage entry).
- Hero `canvas` is decorative but takes about a third of the viewport. Nothing on it is clickable.
- No empty-state action when there are no targets (`rescan` is null): "Your computer has room to breathe" has no button, and no way to add a folder.

---

## 3. Storage page and Space insights (`pages/LiveStorage.tsx`)

### 3.0 Reachability

- **Not in TopNav, not linked from any screen** (searched for `go("storage")`: none outside the page registry).
- `LIVE_DESKTOP_PAGES = import.meta.env.DEV ? ["storage"] : []`. In a **dev desktop build** `?page=storage` opens the live page. In a **production build** the same URL shows the page header "Storage Analytics" plus a "future" chip, and the body is the placeholder **"Storage Analytics is coming in a future release — It isn't available in this version yet."**
- That placeholder is the same string pattern the coordinator flagged for Apps. In `App.tsx` this branch is `page.future && !LIVE_DESKTOP_PAGES.has(page)`. Whether Apps hits it depends on `appsPage.future` in `pages/Apps.tsx`, which is outside this task.
- Page header: "Storage Analytics" / "See what is using space and where." (from `pages/Insights.tsx`).

### 3.1 Controls

Loading state: "Loading storage…" until `overview_summary` returns or errors. An error shows a red banner "Couldn't load storage. {message}" with **no retry button** (a reload happens only on scan/operation/folder events or when the folder count changes). The three sections still render below the banner with the data they have.

**Storage panel (`DiskStorage`)**

| Control (label) | What it does | What the user sees | Backend | States |
|---|---|---|---|---|
| Refresh icon button (no visible text; aria "Refresh disk space and indexed files" / "Refreshing storage"; tooltip "Refresh disk space and indexed files") | `onRefresh`: reloads `overview_summary` and `storage_volumes`, then **re-indexes every indexed location** (full `files_scan` each). | Spinner on the icon, status text "Refreshing…", then "Updated" for 3 s. The bar reveal animation replays. | `overview_summary`, `storage_volumes`, `files_scan` per location (via `access.index`) | Disabled while running. Re-index can take minutes with only a spinner. **No progress text, no stop button.** Per-folder scan failures are not shown (`index()` returns failures but `onRefresh` ignores them). Error: banner "Couldn't refresh disk space. The figures shown may be out of date." with **Try again** and **×**. |
| Location tabs "**All locations**" / one tab per location (shown when 2–3 indexed locations); a **Location** select when 4 or more | Filters the file-type bar to one location | Bar, legend and totals change, and the reveal animation replays | none (data already loaded) | Hidden when only one location is indexed. |
| Coloured bar segments (each is a button; aria "{type}: {size}, N files in {where}"; title "Show {type} in Clean up") | `scope.chooseAll(folders)`, then `go("scan", {kind, sort: "largest"})` | Jumps to **Organize → Clean up**, showing the files of that type, biggest first. **It silently replaces the Clean up scope with "Entire computer".** | `folders_list` (scope), then scan list commands on the next page | Hover/focus shows a tooltip with size, percent and file count. |
| Legend rows (button per type: swatch, name, size, count) | Same as the bar segment | Same | Same | — |
| **Index remaining location** / **Index N remaining locations** (footer; only when some authorised locations aren't indexed) | `access.index(pending)` | Button text "Indexing…" with a spinning icon, disabled. When it ends, the breakdown refreshes. | `files_scan` | **No progress, per-folder failures or Stop shown on this page** (`IndexProgress` is only in the unused `ComputerAccessSection`). |
| Static: Local volumes list | Read-only: Total, Free, Available to you, Available for important use, Purgeable, APFS snapshots, Purgeable snapshots, per volume | — | `storage_volumes` | States: "Local volume statistics require a newer backend." / "Couldn't load local volumes. Refresh to try again." / "Loading local volumes…" / "…not supported on this platform." / "No local disk-backed volumes found." |
| Static: footer status | "Partly indexed" / "All authorised locations indexed" / "Nothing indexed yet" + "Not indexed: {names}" | — | — | Empty indexed files: "File types appear once an authorised location is indexed." (no action link). |

**"FilePorter has saved you" (`SavingsWidget`)**

| Control | What it does | Backend | Notes |
|---|---|---|---|
| Big total + "N duplicates removed · N files organised" | Read-only count-up | `overview_summary` (lifetime) | — |
| Legend toggle buttons **Duplicates removed**, **Files cleaned up**, **Files organised** (`aria-pressed`) | Show/hide that series in the chart. **The last visible series cannot be hidden** (the click is ignored with no feedback). | none | — |
| "Last 8 weeks" label | text | — | — |
| Week columns (buttons, aria "Week of {date}: …") | Hover/focus shows a tooltip. **Clicking does nothing.** | `history_list` (last 8 weeks, limit 500) | Empty state: "Nothing yet. Space you free and files you organise with FilePorter show up here." While loading: "Loading activity…" History fetch errors are swallowed and look like "Nothing yet". |
| "Storage analytics →" link | Rendered only if `onOpen` is passed; `LiveStorage` does not pass it, so it is **not shown**. | — | — |

Notes on the data: the chart counts only `completed` and `partial` operations, in the categories duplicates, cleanup, and categorize/rule. At most 500 history rows are read, so heavy users' older weeks can undercount.

**Known storage locations (`SpaceInsights`)**

Renders nothing at all if the backend does not list `space_insights`. Otherwise:

| Control | What it does | What the user sees | Backend | States |
|---|---|---|---|---|
| **Refresh** (label becomes "Measuring…") | Re-measures every fixed location | Rows refresh. Notes: "Measurements completed." or "Some locations are incomplete or unavailable." | `space_insights` | Disabled while measuring. Error: "Couldn't measure known locations. {message}". First load: "Measuring known locations… Large folders can take longer." |
| **Preview cleanup** (per row; only for IDs that can be cleaned: macOS `user-caches`, `xcode-derived-data`, `xcode-documentation-cache`, `simulator-caches`; Windows `user-temp`, `directx-shader-cache`; Linux `user-caches`, `legacy-thumbnail-cache`) | Creates a cleanup plan for that location only | "Checking what can be moved… Nothing has changed yet." then the plan card (below) | `space_insights_preview` (→ `plan_actions` pages) | Disabled when busy, or when the row's status is not "measured" or "partial". Other rows show "Measurement only" (text). If the backend lacks the preview command: "Cleanup preview requires a newer backend". Errors via `PlanStatus` (e.g. `E_PATH_NOT_ALLOWED`, `E_PERMISSION_DENIED`, `E_PLAN_STALE` → "Files changed since the preview" + **Preview again**). Linux IDs are listed in the frontend, but the backend doc only lists macOS and Windows IDs as eligible, so a Linux "Preview cleanup" probably returns an error (not verified). |
| Row text: label, location, "{size} · {status} · {basis} bytes · N files · {note}" | read-only | — | — | Sizes are raw status words ("measured", "partial", "allocated"/"logical") shown to the user. |

**Plan card (`PlanCard`, shared with other flows)**

| Control | What it does | What the user sees | Backend |
|---|---|---|---|
| **Cancel** | Discards the plan (`setPlan(null)`) | Card closes | none (the plan expires server-side) |
| **Move N to {Trash}** (red) / **Archive N files** etc. (label from the plan; for review-first kinds "Confirm: …") | `apply()` → starts the operation | Button "Starting…", then the progress panel | `operation_apply` |
| Checkbox "I understand existing files will move to {Trash} and be replaced." | Required before apply, when the plan says `needsReplaceConfirmation` | — | — |
| **Previous / Next** | Pages the list, 50 rows per page | — | none (actions were already loaded) |

The apply button is disabled when the plan is expired, incomplete (not all actions loaded), empty, or needs a replace confirmation that is not ticked. The card shows "Valid for N min", expiry ("This preview has expired." + **Preview again**), incomplete-preview banner, protected-files note, and skipped-files notes.

**Progress and result (`PlanStatus`)**

| Control | What it does | Backend |
|---|---|---|
| **Cancel** (during the operation) | Cancels the running operation | `operation_cancel` |
| Result banner: "Done / Partly done / Cancelled / Failed" + counts | read-only | `op://completed` event |
| **Try again** (failed and retryable) / **Preview again** (stale or retryable error) | Re-runs the preview | `space_insights_preview` |
| **Undo…** (when something succeeded) | `requestShortcut("undoLatest")` + `go("history")` | History page asks to confirm the undo | `history_list`, then the undo command |
| **History** | `go("history")` | History page | none |
| **×** (dismiss) | Hides the banner | none |

When the operation finishes, `SpaceInsights.reload()` re-measures; the Storage panel and lifetime numbers refresh on `op://completed` through the page's event listener.

**UX observations (Storage / Space insights)**
- The page cannot be found from the UI. No nav entry, no link, and in a production build the URL shows a "coming in a future release" notice. Anyone testing the feature in a packaged build will think it is missing.
- The refresh icon is unlabelled as text and does much more than "refresh numbers". It runs a full re-index of every location. There is no progress, no Stop, and failures are swallowed.
- Indexing on this page has no visible progress (the progress component is not used here), only a disabled "Indexing…" button.
- Clicking a file-type bar or legend row changes the global Clean up scope to "Entire computer" without saying so, even if the user had chosen a single folder.
- The "FilePorter has saved you" chart week bars look clickable (they are buttons) but do nothing on click. Hiding the last series is silently ignored.
- A History fetch failure is indistinguishable from "Nothing yet".
- The Storage page's error banner has no retry button.
- The volume list is dense (seven fields per volume, with macOS-only fields such as APFS snapshots and Purgeable shown on every OS as "Unavailable"). The notes use technical terms ("Available for important use", "logical bytes", "APFS snapshots", "sizeBasis").
- Space-insight rows show raw status words ("measured", "partial") and a raw size-basis word in the same line. The "Preview cleanup" button is disabled with no explanation when a row is "unavailable".
- The help text says "To preview eligible files, first grant and scan a folder covering the location, including hidden files if needed." The Index buttons on this page scan with `includeHidden: false`, so following the advice may fail with no way to include hidden files from this page. The failure then appears as an error from the preview.
- "Known storage locations" measurements can overlap with the volume figures; the page says so in small print.
- Space-insights cleanup's "Undo…" flow goes via History with a confirm, so it is two jumps away from the card.
- Storage and Space insights are labelled "Storage Analytics" (page title), "Storage" (panel), and "Known storage locations" (section) with no "Insights" tab to tie them together.

---

## 4. Other components in the requested list, and where they actually live

| Component | Where it is used on desktop |
|---|---|
| `ComputerAccessSection` (card: "This computer", status mark, **Grant computer access**, mismatch "Keep it?" with **Remove it** / **Keep**, `IndexProgress` with **Stop**) | **Not rendered anywhere.** Only `useComputerAccess` is used (Settings, Storage). The "grant home folder" flow, mismatch confirmation and progress UI are therefore unreachable. |
| `Suggestions` | `components/Suggestions.tsx`: used by `AppContext`, `OperationDialogs`, `LiveCategories` and `Insights` (prototype). Not on the Overview. Not read in detail. |
| `AssistantSuggestions` | `LiveCategories` only. |
| `LifetimeStats` (rows "Space freed", "Duplicates removed", "Files organised") | Settings, "What FilePorter has done for you". Read-only. |
| `VolumeStorage` / `StorageBreakdown` | Storage page, and `useClean` uses `useVolumeStorage` for the landing footer and `useIndexedBreakdown` for the scan targets. |
| `Impact`, `DashboardCard` | Not imported anywhere (dead code). |
| `KeepAwakeNote`, `ProtectedNotice` | Transfers (`LiveSend`, `LiveTransfers`) and Clean up (`LiveScan`, `LivePlan`, `LiveCategories`). |

## 5. Backend commands touched in these areas

`app_ping` (bootstrap), `app_update_check`, `app_update_install`, `folders_list`, `folders_grant`, `folders_revoke` (unused path), `files_scan`, `files_cancel`, `operation_cancel`, `operation_apply`, `duplicates_find`, `suggestions_list`, `suggestions_dismiss`, `suggestions_restore`, `regenerable_folders_list`, `junk_scan`, `junk_orphans_scan`, `junk_system_scan`, `junk_index_refresh`, `junk_index_status`, `junk_sweep`, `junk_optimize`, `junk_cancel`, `junk_history`/`junk_undo` (review side), `storage_volumes`, `overview_summary`, `categories_summary`, `files_list` (nested-scan coverage check), `history_list`, `space_insights`, `space_insights_preview`, `device_self` (unused card only).

---

# Part B: the clean-up journey


Source root: `fileporter-frontend/src`. Read-only analysis; nothing edited. "Desktop" = `isDesktop()` true (Tauri). Browser-prototype/sample paths are ignored except where noted.
Command names are the Rust/IPC commands behind `api.*` (e.g. `api.junkApply` = `junk_apply`).

## 0. Map: how the screens connect

Top nav tabs (`components/TopNav.tsx`): **Clean** · **Apps** · **Organize** · **Transfer** · **History**, plus a settings icon (aria-label "Settings").

| Tab | Page key(s) | Desktop component |
|---|---|---|
| Clean | `overview`, `review` | `LiveOverview` → `CleanLanding` (landing); `LiveCleanReview` ("Ready to clean") |
| Organize | `scan`, `categories`, `duplicates`, `rules` | `ScopeGate` → `LiveScan` (visible). `LiveCategories`/`LiveDuplicates` are mounted but **redirected away from** (see below) |
| History | `history` | `LiveHistory` |
| Settings | `settings` | `LiveSettings` (folders section = add/remove access) |

**Important finding — "Plan" is gone on desktop.** `App.tsx` (lines ~41-45) runs an effect: if `state.page === "duplicates"` → `go("scan",{focus:"duplicates"})`; if `"categories"` → `go("scan",{focus:"organise"})`. `lib/navigation.ts` `parseLocation` does the same for URLs. `ORGANIZE_TABS` contains only `Scan`. So:
- There is no visible "Categories" or "Plan" page. The "organize plan and apply" journey now lives inside **Scan → "To organise" chip → Apply changes**.
- `LiveCategories` (the "Move [all files] from … to … into … by … but leave out …" sentence, "More options", Suggestions popup, "Clean up N selected files") is still **mounted** (hidden pane in `App.tsx`, no `visited` gate, so it runs `categories_summary`, `suggestions_list` and `categorize_preview` in the background whenever the Organize scope is ready) but its controls are **not reachable**. Its `SuggestionsLauncher` renders through a React portal into `<main>`; a portal ignores the pane's `hidden` attribute, so a floating lightbulb "Open FilePorter Suggestions, N pending" button *may* show on other pages. **Not verified at runtime — check this.**
- `LivePlan.tsx` is not a page; it exports `usePlanFlow`, `PlanCard`, `PlanStatus` (the shared preview → confirm → progress → result strip) used by `LiveScan` (and the hidden `LiveCategories`).

End-to-end connection:
```
Clean landing ──Review results──▶ Ready to clean (review) ──Clean up──▶ CleanupDialog ──▶ toast / result ──▶ History (Open History / Undo)
        └ Scan again (scan every allowed folder + re-measure junk)
Organize tab ▶ ScopeGate ("What do you want to clean up?") ▶ LiveScan ──To organise: Apply changes──▶ op://… ▶ PlanStatus banner ──▶ History
                                                           └ select files ▶ Preview… ▶ PlanCard ▶ Confirm ▶ PlanStatus banner ▶ History
Settings ▶ folders: Allowed folders / Add a folder… / Allow home folder… / Protected paths (feeds "protected" skips in both pipelines)
History ▶ Undo (file ops) ; "Junk clean-ups" list ▶ Undo (junk) ; Optimize
```
Two **separate pipelines** exist and the UI mixes them:
1. File pipeline: `cleanup_preview` / `regenerable_folders_preview` → `operation_apply` → `op://progress|completed` events → undo via `operation_undo` (History).
2. Junk pipeline: `junk_preview` → `junk_apply` (or `junk_system_clean`) → undo via `junk_undo` (History "Junk clean-ups" list, or the notice on Ready to clean). Junk is not in the normal History feed (`components/junk/recent.ts` comment: "Junk cleanups aren't in History yet").

### Where files actually go

| Choice | Applies to | Destination (exact) | Undo |
|---|---|---|---|
| **Move to Trash** (label from `caps.trashLabel`: "Trash"/"Recycle Bin") | files, dependency/build folders; junk with `mode: trash` (and leftovers-of-removed-apps always "Moved to {trash}") | OS Trash / Recycle Bin | Files: History ▸ Undo (`operation_undo`); also Finder "Put back". Junk-in-Trash: `junk_undo` only on macOS (`ping.os === "macos"`, `trashUndoable`); elsewhere "You can put it back from there" (`RecentNotice`) |
| **Move to a review folder** | files: `cleanup_preview` `action: moveToFolder` | Dialog text only says "a FilePorter Review folder". The (hidden) LiveCategories option text says “FilePorter Review” **in the scanned folder**. Duplicates contract says `FilePorter Review/` in the scanned folder. Exact path for `moveToFolder` **not found in contract docs**. | History ▸ Undo ("Empty category and review folders are removed" on undo) |
| same | junk (`handling: "reviewFolder"`) | **Desktop review folder** (`JunkNotes`: "FilePorter Review folder on your Desktop"; contract: "the Desktop review folder") | `junk_undo`, listed under "Junk clean-ups"; if only `reviewedBytes` > 0 it counts as restorable |
| **Zip into an archive** | files only (radio disabled for caches/junk: "Only available for files and folders, not for caches.") | Zip named `FilePorter Archive YYYY-MM-DD` or the typed "Zip name"; location not shown in the dialog (the Scan-page PlanCard shows "Files are zipped into <path>"). Then **originals are moved to Trash** after the zip is verified | History ▸ Undo ("Undo puts them back") |
| Junk `mode: quarantine` (rebuildable caches — the default for System junk) | rule-based junk | **Hidden holding folder inside FilePorter's data folder**, auto-removed by `junk_sweep` after `quarantineDays` (7; fallback const `QUARANTINE_DAYS = 7`) | Undo for 7 days (Ready-to-clean notice, History ▸ Junk clean-ups, toast). **Delete now** = `junk_release` frees it immediately, no undo |
| Junk `mode: tool` | e.g. `brew cleanup` | runs a tool | **not undoable** |
| System-wide junk | `junk_system_clean` | removed for good, via OS admin password prompt (macOS password dialog / Windows UAC) | **none** |
| Dev folders (node_modules etc.) | `regenerable_folders_preview` | **always Trash**, even if "review folder" or "zip" chosen (note shown: "Developer folders always move to Trash; only files are zipped/set aside.") | History ▸ Undo |

A zip chosen with junk selected: junk silently falls back to **Trash** handling (`junkHandling = method==="moveToFolder" ? "reviewFolder" : "trash"`). The dialog does not say this except that the radio is disabled only when there are *no* file items.

---

## 1. Clean landing (`components/clean/Landing.tsx`, route `overview`) — the entry point

Not strictly asked but it is step 0 of the journey.

| Control (label) | When pressed | User sees next | Backend | States |
|---|---|---|---|---|
| **Review results** (big button) | `requestCategory(null)`; if reduced-motion → `go("review")` else starts a hero "loading storyboard" | Heading becomes "Preparing your review…" with rotating caption "Opening your results"; button hidden (invisible placeholder); when animation ends (`onSequenceEnd`) → navigates to Ready to clean. Leaving the tab cancels the jump. | none | Disabled (greyed) while `loading` or `scanning`. Only rendered as enabled when items found |
| Breakdown links "`139 GB large files` · `x duplicates` · `y unnecessary files`" (aria "Review {size} of {label}") | `requestCategory(firstOfGroup)` → `go("review")` immediately (no animation) | Review opens with that group's first category expanded, scrolled and focused | none | Only groups with bytes > 0 are shown |
| **Scan again** (small link next to "N items in M categories", and big button on "Your computer has room to breathe") | `rescan()`: `loadJunk(refresh=true)` (`junk_index_refresh`, `junk_orphans_scan`, `junk_system_scan`) **and** `startScan(all allowed folders)` | Hero switches to scanning: "Scanning your computer…" + "Looking through {folder} · N files checked · location i of n"; then "Checking for identical copies…" with %. | `files_scan` then `duplicates_find` per folder; `operation_cancel`/`files_cancel` | If all folders fail → error state "We couldn't finish the scan" + **Try again**; if some fail → note "Couldn't scan X. The results below don't include it." |
| **Stop scanning** (link) | `cancelScan()` | stops after current op; run ends, `reload()` | `operation_cancel` (fallback `files_cancel`) | — |
| **Check access in Settings** (error state link) | `go("settings")` (no section jump) | Settings opens on its default section, not "folders" | none | shown only when `error.access` |
| **Try again / Restart FilePorter** (error) | retry scan / `window.location.reload()` | — | — | Variants: "FilePorter couldn't start", "We couldn't check which folders FilePorter can use", "We couldn't load your results" |
| **Choose what to scan** (never-scanned) | `choose()`: native folder picker with title "To give FilePorter access to all your files, click “{home}” under Locations, then click Open"; then reload granted folders; if a folder was chosen → scan it | Button text becomes "Waiting for your choice…"; then scanning; if cancelled: note "No folder chosen. Nothing changed." | `folders_grant`, `files_scan`, `duplicates_find` | |
| **Scan now** (never-scanned but folders already allowed) | `rescan` | "Ready when you are – FilePorter will look through X, Y. Nothing changes until you confirm." | same | |
| **Free up space now** (link, JunkTidy) | `junk_sweep` immediately, **no confirmation** | Link text "Freeing up space…"; then a line: "Freed 1.2 GB by removing N items whose undo time had ended." or "Nothing was ready to remove yet. … Nothing is set aside right now." | `junk_sweep` | Error line "Couldn't free up space. {msg}". Only shown if `junk_sweep` exists |
| **Review it** (nudge line "About X of rebuildable junk has piled up.") | `requestCategory("junk")`, `go("review")` | Review opens with System junk expanded | none | Only if Settings ▸ "Remind me when junk piles up" is ON and backend suggests |
| **Optimize** (button inside the nudge) | `junk_optimize` | label "Optimizing…", steps list + summary "Freed …/…still set aside and can be undone/…of rebuildable junk can be cleaned." | `junk_optimize`, `junk_cancel` | **Cancel** link shown only while busy |
| **Cancel** (footer link, shown while `refreshing`) | `stopJunk()` → `junk_cancel` | stops junk re-measure | `junk_cancel` | Footer text: "{disk} · Last scanned … · Junk measured … · Updating…" |
| Footer text "N junk locations may be out of date. Scan again to refresh them." | passive text (no button) | — | `junk_index_status` | |

UX observations (landing):
- "Review results" is disabled with no reason while scanning/loading (the sub text explains scanning, not why the button is dead).
- A forced animation delay (hero storyboard) before navigating; only the breakdown links skip it. Inconsistent.
- "Check access in Settings" lands on the wrong Settings section (folders section exists but is not requested here).
- "Free up space now" and "Optimize" are two different "free space" actions with overlapping wording ("Frees expired undo items…") and neither is explained at the point of use; "Free up space now" runs without confirm and *deletes undo copies*.
- "Scan again" re-measures junk with the **full** refresh, so a click also cancels/refreshes things the user did not ask about; the junk "Cancel" is only in the footer.
- Wording drift: "Clean" tab → heading "N GB found" → page "Ready to clean" → button "Clean up · N GB" → dialog "Clean up N items?". Same action, 4 names.

---

## 2. Ready to clean (`pages/LiveCleanReview.tsx`, `components/clean/ReviewParts.tsx`, `components/junk/RecentNotice.tsx`)

Header: title **Ready to clean**; sub-line: `"{selected} selected of {total} found."` (or "Review what FilePorter found." / "Scanning your computer. Results appear here when it finishes."), plus "Updating…" while a reload/junk measure runs.

### 2.1 Controls

| Control (exact label) | What it does | What the user sees next | Backend | Error / empty / loading |
|---|---|---|---|---|
| **✕** (aria "Close and go back to Clean", tooltip "Back to Clean (Esc)") | `go("overview")` | Clean landing | none | Esc does the same; Esc first closes the Details panel if open. Ignored while a dialog is open |
| Category checkbox (aria "Select all in {category}") — tri-state | selects/deselects **all loaded items** of the category | counts "n/N selected" and size "X / Y" update; selection bar appears | none | disabled if category has 0 listed items |
| Category row button (name + description + size + chevron; sr text "Show files"/"Hide files") | expand/collapse list of items | Items list, 60 per page | none | — |
| **Show {n} more of {m}** | reveals 60 more rows (client side) | list grows | none | — |
| Note "N more items (X) aren't listed here. Clean these first, then scan again to see the rest." | text only | — | — | appears when backend total > loaded pages (max 4 pages × 500 per kind) |
| Item checkbox (aria "Select {name}") | toggles one item | selection bar updates | none | — |
| Item row main button (name + folder; aria "{name}, {folder}. Show details") | opens right-hand **Details** drawer | drawer: preview, kind·size, Location, Measured, Modified/Last used, "What happens", Note (tagged "Library cache" / "Weaker evidence" / "Evidence"), "Why it can go" or "Why it's listed" (+ "FilePorter can't tell whether you still need this, so you decide.") | `files_thumbnail` for image/video/document files | thumbnail fails silently to icon |
| Evidence dot (filled = proof, hollow = hint) + reason text | passive | tooltip = reason | — | legend line at bottom: "A filled dot means FilePorter found proof, such as an identical copy. A hollow dot is only a hint, so you decide. Nothing changes until you confirm." |
| **Not now** eye icon in row (aria "Not now: {name}", tooltip "Not now") | hides that suggestion | row disappears; toast "{name} won't be suggested again unless it changes." with **Undo** (if `suggestions_restore` exists) | `suggestions_dismiss` / `suggestions_restore` | error toast "Couldn't hide {name}. {msg}". Only on rows with a `suggestionId` (not on junk, leftovers, system, dev folders) — blank gap elsewhere |
| Drawer: **Select for clean up / Deselect** | toggles item | — | none | — |
| Drawer: **Show in {Finder/File Explorer}** | reveals file | OS file manager | `files_reveal` | only for `file` targets; toast "Couldn't show {name}. …" |
| Drawer: **Not now** | same as row icon, then closes drawer | toast as above | `suggestions_dismiss` | only with suggestionId |
| Drawer ✕ (aria "Close details") | closes drawer | — | — | drawer also closes automatically if item disappears |
| Selection bar: **Clear selection** | empties selection | bar disappears | none | — |
| Selection bar: **Clean up · {size}** (also ⌘/Ctrl+Delete) | opens CleanupDialog for all selected | modal dialog (section 3). Shortcut only opens the dialog; never deletes | none yet | button has `disabled={busy}` but `busy` is never passed → never disabled; bar only exists if ≥1 selected |
| **Scan again** (empty state "You're all clear", and note "{folders} haven't been checked for identical copies yet.") | `rescan` (as landing) | skeleton/scanning state (no stop button here) | scan cmds | — |
| **Try again / Restart FilePorter** (error box) | retry | — | — | titles as landing |
| **Scan now / Choose what to scan** (never-scanned empty) | as landing | — | — | |

Page states: loading/scanning → 5 skeleton rows + "Scanning your computer…" line; error → red box; never → "Find space you can free up" / "Ready when you are"; no categories → "You're all clear — No copies, leftovers or large files were found in the folders FilePorter can see."; otherwise category list. Warnings above the list: `runNote` (failed folders, junk measuring problems e.g. "Some app caches couldn't be fully measured, so sizes may be larger. On a Mac, allow Full Disk Access to see everything").

### 2.2 Categories, order and **what is preselected**
Order = `CATEGORY_DEFS`; only non-empty categories show; items sorted largest first.

| Category (label) | Description shown | Preselected? |
|---|---|---|
| Duplicate files | "Identical copies, checked byte for byte. One copy of each is always kept." | **Yes, all** (kept copy is never offered) |
| Temporary files | "Unfinished downloads and temporary files that apps no longer need." | **Yes, all** |
| Developer files | "Dependency and build folders that can be created again, such as node_modules." | Only folders of kind `cache` or `buildOutput`; other kinds (e.g. dependencies) **not** preselected even though the description names node_modules and the category def says `preselect: true` |
| System junk | "App caches, logs and crash reports across your computer. Apps make these again when they need them." | Junk rules with `risk === "safe"` **and** `mode === "quarantine"`. Newly appearing junk after first load is preselected once (`knownExtras`); previously seen junk keeps the user's choice |
| Leftovers from removed apps | "Data that apps left behind after you uninstalled them. Nothing here is selected for you." | No |
| System-wide junk | "Caches and logs outside your account. Cleaning asks for your computer password and can't be undone." | No |
| Installers | "Installer files for apps. Once an app is installed, you rarely need these." | No |
| Large files | "Over 500 MB. Nothing here is selected for you, so look through them first." | No |
| Old files | "Not changed in over a year. Nothing here is selected for you." | No |

A file listed for several reasons shows once (order duplicates → temporary → installer → large → old); files inside a rebuildable folder are covered by the folder. Selection survives reloads of the same results.

### 2.3 Recent-cleanup notice (top of the page, `RecentJunkNotice`, desktop only)
Source of truth is `localStorage["fileporter:junk-recent"]` (last 8 runs, dropped after their `days`), written by `applyJunk`. Up to 3 shown.

| Control | Does | Sees next | Backend |
|---|---|---|---|
| Text "You cleaned N items {ago}. X is kept for 7 days. You can undo. Your free space grows after the 7 days, or now if you delete them." (or "X was moved to Trash. You can put it back from there.") | passive | — | — |
| **Undo** | `junk_undo` for that run | toast "Put back N items." (+ "M couldn't be restored right now." / "K can't be undone."), notice disappears, junk re-measured | `junk_undo`; on `E_NOT_FOUND` the entry is removed; other errors toast "Couldn't undo. {msg}" |
| **Delete now** (only if quarantined bytes and `junk_release` exists) | swaps the line to confirm: "Delete X for good? This can't be undone." | buttons **Delete now** / **Keep for undo** | `junk_release` → toast "Freed X." ; error toast "Couldn't delete them. {msg}" |

### 2.4 "Optimize", "history of junk" — **where they actually are**
- **Not on the Ready to clean page.** `JunkOptimize` is on the **Clean landing** (inside the nudge only) and in **History** (footer, `JunkHistoryList` → "Junk clean-ups" section with its own **Optimize** button). `JunkTidy` ("Free up space now") is on the landing only.
- History footer "Junk clean-ups": each row "{Junk clean-up | Leftovers of removed apps | System clean-up} · N items · {In progress | Done | Undone | Partly undone | Nothing changed} · {ago} · X set aside · Y freed · undo until {date}" + **Undo** (disabled while another undo runs; label "Undoing…"); result line "Restored N items. M couldn't be restored." / "Couldn't undo. {msg}". Empty: "No junk clean-ups yet." Backend: `junk_history`, `junk_undo`, `junk_optimize`.

### 2.5 Numbered flow (review)
1. User clicks **Review results** on Clean → hero animation "Preparing your review…" → Ready to clean opens (or a breakdown link opens it on a category).
2. App shows categories with boxes ticked per 2.2 and a bottom bar "N items selected · X would be freed" once anything is ticked.
3. User expands a category / opens details / ticks or unticks. Nothing is sent to the backend yet.
4. User clicks **Clean up · X** (or ⌘/Ctrl+Delete) → CleanupDialog (section 3).
5. After the dialog: list refreshes (items removed immediately if status "completed"; for "partial"/"failed" the list is re-fetched by the `op://completed` watcher ~400 ms later, junk re-measured).

### 2.6 UX observations (review)
- **Preselected junk + duplicates means the page opens with a big "Clean up" bar already showing**, before the user has looked at anything. Only wording "Nothing changes until you confirm" protects them.
- **"N/N selected" count is per loaded items**, but the category total size includes unloaded "more" bytes; Select-all does not include the "more" items → header "all selected" can still hide items.
- Evidence dot meaning is explained only in a small hint at the page bottom, below a long list. Hollow vs filled dot has no text label in the row except tooltip/sr-only.
- "Not now" has two meanings across the app (hide suggestion until it changes) and appears only on some rows; blank space where it isn't available; no UI to review hidden suggestions here (only Settings ▸ "Show them again").
- Details drawer button "Select for clean up" vs bar "Clean up" vs dialog "Move N items to Trash": three different verbs.
- Dev-folder rows (folders) have no "Show in Finder" (only `file` targets) and no "Not now".
- Optimize / junk history / "Free up space now" are not discoverable from the review page where junk lives; the notice's Undo is only there for 7 days and relies on localStorage (clearing storage loses the only in-page Undo, though History ▸ Junk clean-ups still has it).
- Scan in progress on this page: skeleton with **no Stop button** (Stop exists only on the landing).
- `SelectionBar` "Clean up" is never disabled even while a re-measure runs (`busy` prop unused).
- Esc closes the whole review page (→ Clean) if no drawer is open — easy to lose selections by accident? Selection is module state so it persists; fine, but not obvious.
- Jargon: "Weaker evidence", "Library cache", "Measured … from the last scan", "indexed", "set aside", "quarantine" (not shown; "kept for 7 days" is used).

---

## 3. Clean-up dialog (`components/clean/CleanupDialog.tsx`, `junkClean.ts`)

Title: **"Clean up {N items}?"** Lead: "{size} will be freed. Nothing is deleted permanently yet." (Trash) / "{size} will be set aside. Nothing is deleted." (review folder) / "{size} will be freed. The zip stays on your computer." (zip); + " Check the notes below before you continue." if system-wide junk is included.

### 3.1 Controls

| Control (exact) | Does | Sees next | Backend | States |
|---|---|---|---|---|
| Radio **Move to {Trash}** — hint "You can put items back from Trash until you empty it, or undo in History." | `method="trash"` | previews recomputed | `cleanup_preview`/`regenerable_folders_preview` (files, folders) and `junk_preview` (`handling: trash`) | default option |
| Radio **Move to a review folder** — "Sets them aside in a FilePorter Review folder. No space is freed until you delete that folder." | `method="moveToFolder"` | lead changes to "will be set aside"; previews recomputed; junk previewed with `handling: reviewFolder` | same with `action: moveToFolder` | |
| Radio **Zip into an archive** — "Compresses them into one zip, checks it, then moves the originals to Trash." | `method="archive"` | field **Zip name** appears (placeholder `FilePorter Archive YYYY-MM-DD`; `/` and `\` stripped; max 120); previews recomputed after 400 ms | `cleanup_preview` with `archiveName` | Disabled (greyed) with text "Only available for files and folders, not for caches." when selection has no files/folders. If zip name invalid → backend error shown, confirm blocked |
| "Checking" state | on open and on every method change: paragraph with spinner "Checking what can be cleaned. Looking for files in use, protected files and anything that changed since the scan. This can take a moment; the button turns on when it is done." ; main button reads **Checking…** (disabled) | list switches from the scan's items to the backend plan's items (junk shown as groups "{label} · N items") | `cleanup_preview` (≤10 000 files per request, one per scan), `regenerable_folders_preview`, `junk_preview` (rules and leftover apps previewed separately), then `plan_actions` (via `loadPlanActions`) | If preview errors: red note with message + **Try again** (if retryable). Junk-only error: same note + **Try again** |
| **i** button (Info icon next to the yellow warning "N items belong to an app that is open and will be skipped. Close the app first to include them.") — aria "Show which items are blocked and which app holds them", tooltip "Which items, and which app?" | toggles `review-busy-list` | per group: item name, size, "held by {App name (bundle id)}", "in {location}"; "and N more items" if truncated; fallback text "The list of items is not available from this version of the backend. N items in this group are blocked." | data already in the junk plan (`ownerBusyCount`, `busy[]`) | |
| Link **check again** (inside that list: "Quit the app(s) above, then check again to include these items.") | re-runs junk preview | list/counters refresh | `junk_preview` | |
| Link **protected** (in "N entries will be left alone because they are recent, protected or changed.") | `requestSettingsSection("folders")`, close dialog, `go("settings")` | Settings ▸ folders (Protected paths) | none | |
| Yellow note "N items aren't proven unnecessary. FilePorter can't tell whether you still need them: a, b and more." | passive | — | | shown for any non-proof items (large, old, installers, leftovers…) |
| Notes (passive): "Rebuildable caches are kept for 7 days. You can undo, then they are removed for good." · "Some items may hold your own files. They are kept for 7 days…" · "Items go to Trash. Empty it to get the space back." · "Items go to the FilePorter Review folder on your Desktop. Delete them there when you are sure." · "{tool} will run to clean up. That can't be undone." · "Developer folders always move to Trash; only files are zipped/set aside." · "N items changed or moved since the scan and will be left as they are." · "N online-only files were left out so they aren't downloaded." · "N items have the same name as something already there." · "Nothing to clean up: these items changed since the scan. Scan again to refresh." · "System-wide junk needs your computer password. You'll be asked once. N locations will be cleaned for good: this can't be undone." | | | | |
| Checkbox **Replace the existing items with the same name** | required when `needsReplaceConfirmation` | enables main button | `operation_apply{confirmReplace}` | main button disabled until ticked |
| **Preview again** (note "This preview has expired.") | bump attempt → previews again | new plans | preview cmds | plan expiry is 30 min (junk) / `expiresAt` for files; checked every 5 s |
| Footer left: **Cancel** | closes dialog, nothing happens | back to review | none | Esc same (blocked while running) |
| Main button — first press: **Move N items to {Trash}** · {size} / **Move to review folder** · {size} / **Zip and clean up** · {size} | does **not** run; sets `confirming` | red/yellow box "Please confirm — N items (X) will be moved to Trash. Your free space grows when you empty it." / "…moved to your FilePorter Review folder. No space is freed until you delete that folder." / "…zipped, then the originals moved to Trash." + " Some steps run a tool and can't be undone." + " System-wide junk is removed for good and asks for your password." ; button becomes **Yes, clean up · {size}**, left button becomes **Go back** | none | Trash option button is red ("dan"), the others blue ("pri") |
| Main button — second press: **Yes, clean up · X** | `applyDesktop()` | Running state (3.2) | see below | Disabled when `blocked`: not ready, nothing planned, expired, replace not ticked, zip + error, junk error without prep. **No tooltip/reason** on the disabled button except the status paragraph/notes |

### 3.2 Running / progress / stop
1. Fields lock (fieldset disabled), box shows "Cleaning up · step i of n · done of total" (or "Zipping …") with a progress bar (indeterminate 8 % when no total). Button reads **Working…** (disabled).
2. Plans are applied **sequentially**: each file/folder plan → `operation_apply{planId, confirmReplace}`, progress from `op://progress`, finish from `op://completed`.
3. Then junk plans, one `junk_apply` each (no progress events: bar sits at step "i of n", total unknown), then `junk_system_clean` (OS password prompt appears here, once; the app waits).
4. Left button **Stop** (files only) or **Stop after this step** (when junk is included) → `operation_cancel` for the running op and `junk_cancel`; no further plans start. Dialog Esc is ignored while running. System clean "once started" is **not stoppable** (contract line on `junk_cancel`).

### 3.3 Outcome
- Status rules: 0 succeeded → "failed" (or "cancelled"); some failed or stopped → "partial"; else "completed".
- **Completed:** dialog closes automatically; toast "Cleaned up N items · X" (8 s) with detail text and an action: **Undo** (if exactly one file operation, or junk-only → undoes that junk run via `junk_undo`, toast "Put back N items."), **History** (if more than one file operation), none otherwise (e.g. zero ops and no junk undo, or system-only). The **Undo** for a single file operation just `requestShortcut("undoLatest")` + `go("history")` → History opens with its "Undo “…”?" confirmation.
- **Partly done / Stopped / Couldn't clean up / (failed):** dialog stays and shows a **Result** screen: title "Partly done" | "Stopped" | "Couldn't clean up" | "Done"; "N items cleaned up. M items couldn't be cleaned up and are still selected. K items skipped." + detail note (backend details, "Skipped: reason (count)", "System locations skipped: …", error message); hint "Stopped. Items already moved can still be undone." (junk stop); "You can undo this in History." (if any file op); "Items kept for a few days can be undone from the notice at the top of Ready to clean." (if junk undo exists). Buttons **Open History** (only if a file op ran) and **Close**.

### 3.4 What differs by selection type

| Selection | Previews | Apply | Password | Undo |
|---|---|---|---|---|
| Files only | `cleanup_preview` per scan (plus `plan_actions` paging) | `operation_apply` per plan | no | History; toast Undo |
| Dev folders only | `regenerable_folders_preview` | `operation_apply` | no | History; Trash |
| Junk (rules/leftovers) only | `junk_preview` ×2 kinds | `junk_apply` per plan | no | toast Undo, Ready-to-clean notice, History ▸ Junk clean-ups. Not recorded as restorable if only tools ran or (non-macOS) only Trash |
| System-wide only | none (just measured values, listed by name) | `junk_system_clean` | **yes, once** | **none** |
| Mixed (files + junk) | all of the above; "Zip" disables itself only if no files | files first, junk second, system last | if system included | file toast Undo covers **only the file operation**; junk undo is only in the notice / History list. Result screen says both |

### 3.5 Numbered flow
1. User clicks **Clean up · X** → dialog opens, focus lands on the main button (or Cancel while checking), radio "Move to Trash" selected, "Checking what can be cleaned…" shown.
2. App computes the plan; list of exact things appears (files by name, folders, junk groups "label · N items"), notes appear, button becomes **Move N items to Trash · X**.
3. User may switch radio → app re-checks (spinner again) → new numbers.
4. User clicks the main button → "Please confirm" box + **Yes, clean up · X** / **Go back**.
5. User clicks **Yes, clean up** → progress → (system password prompt if needed) → toast with Undo (if all succeeded) or Result screen.
6. Review list updates; recent-junk notice appears if junk was kept.

### 3.6 UX observations (dialog)
- **Two confirmations** (main button, then "Yes, clean up") for a reversible Trash move; no way to skip. Meanwhile **System-wide junk** (irreversible, password) uses the same two-step, with the strongest warning only as a yellow note.
- Plan expiry and "Preview again" are surfaced only after the fact; the 5-s expiry poll can flip an enabled button to disabled while the user reads.
- Switching radio always blocks with "Checking…" (and Zip waits 400 ms) — even though the file plan only differs by action.
- The yellow busy-app warning and **i** icon are tiny; "held by Spotify client (com.spotify.client)" can be a derived guess from a bundle id (`appLabel`).
- **Where is the review folder?** File moves say "a FilePorter Review folder" (no location); junk says "on your Desktop"; hidden LiveCategories text says "in the scanned folder". Inconsistent, and the dialog never states the path for files.
- The zip is never told where it will be saved in this dialog.
- Zip silently becomes Trash for junk; only the disabled radio reason (when there are no files) hints at this.
- Toast "Undo" semantic differs: it navigates to History and opens another confirm instead of undoing; for junk-only it undoes immediately with no confirm.
- Result screen says failed items "are still selected", but items removed from the list by `onCleaned` happen only for status "completed"; for partial results the list refreshes by reload — selection of the failed ones persists (kept keys exist) but this is not obvious.
- After a "completed" run the dialog disappears instantly: the only feedback is an 8-second toast; no summary of destination.
- `Done`/`Stopped` titles reuse generic words; "Stopped" with partial success could mislead.

---

## 4. Scan page (`pages/LiveScan.tsx`, tab **Organize**, page key `scan`) and the scope gate

### 4.1 First step: `ScopeGate` (shared by Scan/Plan/Duplicates; `components/ScopeGate.tsx`)

| Control | Does | Sees next | Backend |
|---|---|---|---|
| Heading **What do you want to clean up?** "Nothing changes until you approve it." | passive | | |
| Card **Entire computer** (sub: "Everything FilePorter can access" / "Checking access…" / "Grant computer access first") | `chooseAll(folders)` → scope "all", location = newest indexed folder | shows Scan for that location (or "Nothing indexed yet" panel) | none (uses `folders_list`) |
| Card **A folder** (sub: "Pick one folder to focus on" / "Waiting for the folder picker…") | native picker, title "Choose a folder to work with"; then scans it only if never indexed | "Indexing {folder}…" panel | `folders_grant`, `files_scan` |
| Panel "This folder is no longer authorised" → **Choose again** | `scope.reset` | back to chooser | |
| Panel "Nothing indexed yet" / "No locations authorised" | passive | | |
| Panel "Indexing {folder}…" N files · M folders + **Cancel** | `files_cancel` (disabled until operationId known) | "Indexing cancelled" panel | `files_cancel` |
| Panel "Not indexed yet / Indexing cancelled / Indexing failed" → **Index {folder}** | `scope.scan` | indexing panel | `files_scan` |
| Scope bar: **← Clean up** (back, title "Back to choose what to clean up") | clears scan filter, `scope.reset` | chooser | |
| Scope bar popover (button shows "Entire computer" or folder name; aria "Change what you work with"): **All accessible files & folders** / "Authorised folders" list (disabled + "· unavailable" if not reachable) / **Choose another folder…** / **Start over** | change scope | re-gate / re-index if not indexed | `folders_grant`, `files_scan` |
| Scope bar **Location** select (only in "all" mode): "{name} · N files" / "· not indexed" / "(unavailable)" | `showLocation`, scans if not indexed | one location at a time ("FilePorter shows one location at a time") | `files_scan` |
| Dismissable error line | | | |

UX observations (gate): the tab is called **Organize** but the chooser asks "What do you want to clean up?" and the back button says "← Clean up" (while the Clean tab is a different feature). "Authorised" (British) here vs "allowed" in Settings. "Entire computer" actually means "the single newest indexed location", with a Location drop-down that contradicts the name. "Index" vs "Scan" used interchangeably ("Indexing…" panel vs "Scan" tab/"Rescan"). Scope is *separate* from Clean's scan list (Clean scans **all** allowed folders; Organize works on one at a time).

### 4.2 Scan page controls

| Control (exact) | Does | Sees next | Backend | States |
|---|---|---|---|---|
| Status line "Scanned {ago} · N files · size" (+ chip "Up to date"/"Scan cancelled"/"Last scan failed"/stale message) | passive | | | stale when `folder://changed` event or `summary.stale` |
| **Search files…** input | filters list (server-side) | list reloads, page 1 | `files_list{query}` | "No files named “x”" + **Clear search and filters** |
| **Sort** select (Name, Type, Size, Date modified, Location, Largest first / "Most space to free" when Duplicates) | sorts | list reloads | `files_list{sort}` or client sort for grouped views | |
| Direction toggle (aria "Sorted ascending; switch to descending") | flips | | | disabled when sort = "Largest first" (no tooltip why) |
| **Filters** (badge count) | opens panel: File size At least/At most (MB), Date modified After/Before, "Next rescan: **Include hidden files**", **Reset**, **Done** | list reloads on change; filter chips "≥ 5 MB" appear with ✕ (aria "Remove filter …") and **Clear all** | `files_list` filters | hidden-files checkbox takes effect only on **next rescan** |
| View selector (`FileViewSelector`: small/medium/large) | changes layout | large view adds **Select all** | | stored locally |
| **Rescan** (bar and in stale note) | `files_scan` of this folder with the hidden-files toggle | progress bar "Scanning N files · M folders so far" + **Cancel scan** | `files_scan`, `files_cancel` | button disabled while busy/scanning; "Scan cancelled. Your previous results are still shown." |
| Chips: **All files {N}** · **To organise {n}** · **Duplicates {n}** · **Large {n}** (aria-pressed) and **Type** select (All types / Documents … with counts) | set focus/type filter; focus and type combine | context banner (below) | `categories_summary`, `categorize_preview` per kind (to organise counts), `files_list` with `minSize` 500 MB for Large | counts for Type in "organise" mode come from 7 preview calls (one per kind) |
| Context banner (when a chip is on): title "Files needing organisation" / "Large files" / "Duplicate files"; text e.g. "N files could be sorted into category folders." / "N files are over 500 MB." / "Showing N matching files in M groups."; **Clear filter** | passive / clears focus+type | | | |
| (To organise) arrow strip "N files · size → ~/Documents ~/Images …" tooltip "Files keep their names. If a name is taken, both copies are kept. Undo any time from History & Undo." | passive | | | |
| (To organise) **Apply changes** → inline "Move N files?" **Move files** / **Cancel** | `applyOrganise()` applies the same plan whose numbers are on screen (`operation_apply`); with a type selected it applies that type's plan | `PlanStatus`: "Organising… {phase} n of m files" + **Cancel**; result banner **Done N files** + **Undo…** / **History** / ✕ | `operation_apply`, `operation_cancel` | `E_PLAN_STALE` → banner "Files changed since the preview" + **Preview again**; if replace needed: "Some moves would replace existing files. Set name clashes to “Keep both” in Settings and try again." (no link to that setting) |
| (Duplicates) group header "N copies · size each · X reclaimable · {reason}"; row chips **Keep** / **Duplicate** | passive; "Keep" = `suggestedKeepId` | | `duplicates_list` paged 50 groups | **Show more groups** |
| Empty (duplicates) "No duplicate files" → **Check for duplicates** / **Show all files** | `duplicates_find` in place | "Checking N%…" then list reloads | `duplicates_find` | |
| Empty (large) "No large files" + buttons "{n} in {Folder} · Show" (other indexed locations that have large files) + macOS Full Disk Access tip + **Show all files** | `scope.showLocation` | | `suggestions_list` on other scans | |
| Empty (organise) "Nothing to organise — Every file is already in its category folder." | | | | all-protected → `ProtectedNotice` "Everything you picked is protected, so nothing was changed. **Open protected list**" |
| Row checkbox / header checkbox (aria "Select every file on this page" / "…shown") / **Select all** (large view) | select files | **selection bar** (below) | none | checkboxes disabled while an operation is running |
| Row **ⓘ** (aria "Details for {name}") | expands inline details: Location, Modified, Kind, Storage "Cloud file, not downloaded", Link; **More info** (opens bottom "file-detail" card with created/modified/added/permissions, **Close**) and **Show in {Finder}** | `files_get_metadata`, `files_reveal` | errors go to the red banner |
| Chips on rows: **Large** (≥ 500 MB), **Cloud file**, **Link**, **To organise**, **Keep/Duplicate** | passive | | |
| **Previous / Next** + "Page N" (flat list) / **Show more files/groups** (grouped) | paging | | `files_list` cursor | |
| Selection bar: "N selected · size", **Show in {Finder}** (single), action select **Move to {Trash}** / **Move to review folder** / **Zip into archive** (+ **Archive name** field), **Preview…**, **Clear** (Esc also clears) | `cleanup_preview` with chosen action | `PlanStatus` "Checking what can be moved… Nothing has changed yet." then **PlanCard** (below) | `cleanup_preview` | `Preview…` disabled for zip until a name is typed (no hint why); bar hidden while a plan is shown |
| **PlanCard** (`LivePlan.tsx`): title, "N files · size → Trash", "Valid for N min", note "Will move to Trash. Nothing has changed yet.", list of files with paths (50 per page, **Previous/Next**), conflicts "N name conflicts" + chips "Keep both / Replaces existing / Skipped", checkbox "I understand existing files will move to Trash and be replaced.", buttons **Cancel** and **Confirm: Move N to Trash** (red) / "Confirm: Archive N files" (for review-first kinds `cleanup`/`duplicates` the buttons sit **above** the list) | Cancel dismisses; Confirm → `operation_apply` | progress strip "Moving to Trash… n of m files" + **Cancel**, then result banner "Done N files" + **Undo…**(→ History confirm), **History**, ✕ | `operation_apply`, `operation_cancel`, `plan_actions` | expired → "This preview has expired." **Preview again**; incomplete → "The preview is incomplete, so it can't be applied."; "N items skipped because you protected them. **Open protected list**"; "N online-only files were left out so they aren't downloaded."; "N code projects were left out." |

### 4.3 Numbered flows

**A. Organize files ("Plan → apply")**
1. User opens **Organize** → picks "Entire computer"/"A folder" → app indexes (progress) → Scan list.
2. User clicks chip **To organise** → app builds the organise plan (`categorize_preview`), shows the moves strip.
3. (Optional) type select / search / filters narrow the view; with a type selected **Apply changes** applies only that type.
4. **Apply changes** → "Move N files?" → **Move files** → progress → "Done N files" banner with **Undo…** / **History**.
5. Files move into `Documents/ Images/ Videos/ Audio/ Archives/ Code/ Other/` under the scanned folder; undo is History ▸ Undo (reverses in reverse order only if files unchanged, else `E_UNDO_UNAVAILABLE`).
There is **no** UI on desktop to change destination, "into", "by date", exclusions or conflict policy (that is the unreachable `LiveCategories` sentence). Conflict policy comes from Settings.

**B. File clean-up from Scan (old / large / duplicate files, ad hoc)**
1. Chip **Large** (or **Duplicates**, or All files + sort) → tick rows.
2. Bar: choose action → **Preview…** → PlanCard → **Confirm: …** → progress → banner.
This is a **second, different clean-up UI** from Ready to clean's dialog (different wording: "Move to review folder" vs "Move to a review folder", "Zip into archive" vs "Zip into an archive", "Preview…" vs checking-then-confirm, no password/junk/blocked-app handling). There is no "Old files" filter on Scan (age) — only Ready to clean has "Old files" (> 1 year) and "Large files" (> 500 MB), "Installers", and dev folders (`regenerable_folders_list`).

### 4.4 UX observations (Scan/Organize)
- Dead end: **Plan page/Categories tab is removed**, but `LiveCategories` still loads data in the background and its Suggestions launcher may leak onto other pages (verify). Dead code costs three backend calls per scope change.
- "Apply changes" appears in the *context banner* of one chip only; users who stay on "All files" never see how to organise.
- Direction arrow disabled with no explanation when "Largest first" is picked.
- Two parallel confirmation styles (inline "Move N files? Move files/Cancel" vs PlanCard "Confirm: …" vs CleanupDialog two-step).
- Error banner shows the raw error `code` (e.g. `E_PERMISSION_DENIED`) beside the message.
- "Include hidden files" is under a heading "Next rescan" inside Filters, easy to miss; the Filters panel has both view filters and a scan setting.
- Replace conflicts: error tells the user to change a Settings option but offers no link.
- Chip counts and type counts use different sources ("To organise" mode recomputes counts via 7 preview calls); can show spinner-less empty counts.
- "Preview…" for zip is disabled silently when name empty (placeholder "Archive name" only); the Ready-to-clean dialog instead provides a default name.

---

## 5. History hand-off (`pages/LiveHistory.tsx`) — where undo happens

| Control | Does | Backend |
|---|---|---|
| Chips **All · Clean up · Organize · Transfers · Scans**; **Search history** | filter feed | `history_list`, `transfers_list` |
| Row button (title/detail/time, expands) | shows files and reason | `operation_detail`, `history_item_thumbnail` |
| **Undo** (row) → dialog "Undo “{title}”?" "Files are restored only where it's still safe to do so. Anything that changed since stays as it is." **Keep it** / **Undo** ("Starting…") | `operation_undo`; row shows "Putting back n of m" + **Stop** | `operation_undo`, `operation_cancel` |
| "Can't undo" (info) | expands the reason | |
| Detail panel: per-file checkboxes + **Put back** | partial undo ("Put back N selected files?") | `operation_undo{itemIds}` |
| Footer "Junk clean-ups" (section 2.4) and **Clear old undo details** (Older than [90] days → **Clear**) | `history_prune`: "Entries stay listed, but you can no longer undo them or see their files." | `history_prune` |
| ⌘/Ctrl+Z on History | confirm undo of newest undoable op, else toast "There's nothing recent to undo." | `history_list` |
Observations: junk clean-ups are **not** in the main feed (they live in a footer list, plus a localStorage notice elsewhere) so "Clean up" filter does not show them; Undo exists in four places (toast, notice, History row, Junk list) with different confirms. Trash-only items on Windows are "not undoable" but the toast may still say "Cleaned up"; the notice says "You can put it back from there".

---

## 6. Folder add / remove / permissions (Settings ▸ folders, `pages/LiveSettings.tsx`, `ComputerAccess.tsx`, `ProtectedPaths.tsx`)

| Control | Does | Sees next | Backend |
|---|---|---|---|
| Intro: "FilePorter can only look at folders you've allowed. Changes here apply right away. Removing access never deletes or moves any files." | passive | | |
| Row per folder: name, path, chip **Allowed** / **Not reachable** | passive | | `folders_list` |
| **Remove access** (aria "Remove access to {name}") | revokes immediately, **no confirmation**; clears that folder's scan from Clean/Organize | folder disappears; Clean results of that folder are dropped | `folders_revoke` |
| `Remove access` disabled while a scan runs (tooltip "Wait for the current scan to finish") | | | |
| Row **Allow access** (standard locations Desktop/Documents/… not yet covered) | picker titled "Choose your {Desktop} folder, then click Open" | message "FilePorter can now use {name}." or "{name} already had access. Nothing changed." | `folders_grant` |
| **Add a folder…** | picker "Choose a folder for FilePorter to work with"; button shows "Waiting for the picker…" | | `folders_grant` |
| **Allow home folder…** (Computer permissions) | picker titled "…click “{home}” under Locations, then click Open" (the OS picker can't open at a path) | chip **Allowed** when covered | `folders_grant` |
| **Full Disk Access / Controlled folder access** | status text only: "Managed by the system" | user must go to OS settings; no button to open them | none |
| Protected: **Add folder**, **Add file**, text field + **Protect**, **Remove** per entry (aria "Stop protecting {path}") | maintain "never clean" list | list updates; "The list is full (N). Remove something to add more." | `protected_paths_*` |
| Reminders: switch **Remind me when junk piles up** | toggles nudge | landing shows the nudge line | `junk_nudge_set` |
| **Show them again** | restores all dismissed suggestions | "N dismissed suggestions are back." | `suggestions_restore{all}` |
Notes: `ComputerAccessSection` (with "Remove it"/"Keep" mismatch handling) exists but is **not rendered anywhere** (no usage found). Per `commands.md` line 68, protected paths are enforced for the junk pipeline but "do not yet cover the scan-based organize, duplicate and folder-cleanup plans" (tool rules act on whole caches), yet the dialog's "protected" link and PlanCard's "skipped because you protected them" imply they do.

UX observations: folder removal is one click, no undo and no confirmation; macOS picker instruction is long and the user must find "Locations" in a native dialog; no in-app deep link to Full Disk Access; "Allowed folders" has no scan/size info; folder grants happen in 4 places (Clean "Choose what to scan", Organize chooser, scope menu, Settings).

---

## 7. Cross-cutting issues (ranked)

1. **Two clean-up UIs** (Ready to clean dialog vs Scan page selection bar + PlanCard) with different words, steps, and capabilities. Same for undo (4 places).
2. **Plan/Categories page is gone but its code is live** → organise options (destination, folder, by date, exclusions, conflict policy) unreachable; possible stray Suggestions lightbulb.
3. **Preselection**: duplicates, temporary, safe junk, cache/build folders pre-ticked on arrival, with a "Clean up" bar already visible.
4. **Review folder location is inconsistent** (Desktop for junk vs scanned folder for files; dialog never names it).
5. **Irreversible actions** (system-wide junk, tool runs, Delete now) vs reversible ones share the same two-click pattern and button colors (Trash = red, others blue).
6. **Disabled buttons with no explanation**: Review results (landing), sort-direction, Preview… (zip), Remove access (has tooltip), main dialog button (explained only by paragraph).
7. **Terminology**: Clean / Clean up / Ready to clean / Review results; Organize / organise (UK) / organize; allowed / authorised; index / scan; "set aside" / "kept for 7 days" / "review folder" / "quarantine" (hidden); "Not now"; "Optimize" vs "Free up space now".
8. Junk lives outside the main History feed; its only Undo-in-context is a localStorage-backed notice.
9. Raw error codes shown in Scan page banner.
10. Progress for junk apply has no determinate progress; Stop granularity is "after this step"; system clean not stoppable.

Files of record: `src/pages/LiveCleanReview.tsx`, `src/components/clean/{CleanupDialog,ReviewParts,Landing,junkClean,junkData,liveStore,useClean,model}.ts(x)`, `src/components/junk/{RecentNotice,JunkOptimize,JunkTidy,recent}.ts(x)`, `src/pages/{LiveScan,LiveCategories,LivePlan,LiveHistory,LiveSettings}.tsx`, `src/components/{ScopeGate,ComputerAccess}.tsx`, `src/state/scope.ts`, `src/lib/navigation.ts`, `src/App.tsx`, `../fileporter-backend/docs/contracts/commands.md`.

---

# Part C: Duplicates, Rules, History, Settings, Apps, Transfers

Duplicates · Rules · History · Settings · Apps · Devices / Send / Transfers

Source: `fileporter-frontend/src` (desktop = `isDesktop()` Tauri path). Backend contract: `../fileporter-backend/docs/contracts/commands.md`. Row format: **Control | What it does | What the user sees next | Backend command | Error/empty/loading**. "n/f" = not found in code.

## 0. Reachability findings (read first — they change how the rest should be read)

| Page | How a user gets there today (desktop) | Evidence |
|---|---|---|
| Top nav | Tabs: **Clean** (overview/review), **Apps**, **Organize** (scan), **Transfer** (transfers), **History**; gear icon = **Settings** | `TopNav.tsx` TABS |
| **Duplicates page (`LiveDuplicates`)** | **Effectively unreachable as a visible page.** On desktop, `PageContent` has `useEffect: if page==="duplicates" → go("scan",{focus:"duplicates"})`. `LiveDuplicates` is mounted hidden (`org-pane hidden`) and the user is bounced to the Scan page's "Duplicates" chip, which is a *different, simpler* UI (`LiveScan` focus list: Keep/Duplicate chips, `duplicates_find` button, no keep-policy / filters / hidden groups / regenerable folders / identical folders). Header says "Clean up", not "Duplicates". | `App.tsx` lines 40-45, 62; `LiveScan.tsx` 140, 181-195, 574 |
| **Rules page (`LiveRules`)** | **No in-app link found.** `go("rules")` appears nowhere in `src`. "Organize" tab highlights for `rules` but its click target is `scan`. Only reachable by a `?page=rules` URL (not available in a packaged Tauri window). | `TopNav.tsx` line 17; grep `go("rules")` = 0 hits |
| **Devices page (`LiveDevices`)** | Only one entry: the **Nearby Devices** button in Send step 2 when no paired computer is online. Transfers workspace tabs are Send / Incoming / Outgoing / History — **no Devices tab**. The top-nav "Transfer" tab keeps highlighted for `devices`. | `LiveSend.tsx` line 92; `TransfersWorkspace.tsx` TABS |
| Storage page | Dev builds only (`LIVE_DESKTOP_PAGES`) — out of scope | `navigation.ts` 98 |

So sections 1, 2 and 6b below describe code that exists and works, but a normal user may not be able to open it. This is the biggest flow problem in this part.

Shared pieces used by several screens:
- **`usePlanFlow` / `PlanCard` / `PlanStatus`** (`LivePlan.tsx`) — preview → confirm → progress → result. Used by Duplicates, Rules. Commands: `operation_apply`, `operation_cancel`, `plan_actions` (via `loadPlanActions`), events `op://progress`, `op://completed`.
- **`RowMenu`** (⋯ button): opens a menu; ↑/↓ move, Esc closes, picking an item closes and runs it.
- Trash name: `capabilities.trashLabel` ("Trash" on macOS, "Recycle Bin" on Windows).

---

## 1. Duplicates (`LiveDuplicates`, `DuplicateParts`) — reachable only via the hidden route above

Header (when mounted): three tabs **Duplicate files / Rebuildable folders / Duplicate folders** (the last two only shown if the backend lists `regenerable_folders_list` / `folder_duplicates_list`) + an ⓘ "About this view" popover with one-line hint per tab. Needs a finished scan (`state.liveScan.summary`), otherwise renders nothing (`null`, blank page).

### 1a. Duplicate files tab

| Control (label) | What it does | What the user sees next | Backend | Error / empty / loading |
|---|---|---|---|---|
| Toolbar **Look in** (select: *<scanned folder name>* / *All folders*) | Changes scope; reloads groups for that scope | List reloads; if that scope was never checked, auto-runs a check | `duplicates_check_status`, `duplicates_find`, `duplicates_list` | disabled while busy; default = "All folders" if Clean-up scope is "all" |
| **Copy to keep** (select: Oldest copy / Newest copy / Shortest path / Copy in folder…) | Sets the keep policy sent with every list request; the suggested keep + preselected ticks follow it | List reloads, "Keep · suggested" marker moves | `duplicates_list` (`keepPolicy`, `keepFolderPath`) | disabled while busy |
| Text box "Folder name, e.g. Photos" + **Apply** (only when "Copy in folder…") | Applies the folder keyword as `keepFolderPath` (Enter also submits) | List reloads | `duplicates_list` | Apply disabled when empty; nothing tells the user how the name is matched (name vs. path) |
| **Filters** (popover, badge = number on) → **Your… "Also show"**: checkboxes *Project files*, *Dependency files*, *Small files (all sizes)*, *Groups you kept* | Reveal groups hidden by default (project/dependency copies, files under the size floor, groups the user chose to keep) | List reloads; badge count updates | `duplicates_list` (`contexts`, `minSizeBytes:0`, `includeKept`) | disabled while busy. "Your files" is always on (not shown as a control) |
| **View** Small/Medium/Large (FileViewSelector) | Changes row density (shared preference with Settings → Appearance) | Immediate | none | — |
| **Check for duplicates** (first time) / **Check again** (⟳) | Starts (or re-attaches to) a duplicate scan of the scope | Note bar "Comparing file contents in …" + spinner + "N of M files" + **Cancel**; on finish a green note with the backend's `detail` and ✕ Dismiss; list reloads | `duplicates_check_status` (if supported), `duplicates_find`, `op://progress/completed` | disabled while busy; failure → banner from `PlanStatus` |
| **Cancel** (in "Comparing…" bar) | Cancels the scan | Bar disappears | `operation_cancel` | error shows in banner |
| Empty state **Check for duplicates** (button in "Duplicates haven't been checked…") | Same as above | Same | same | Also auto-runs once per scan+scope when `checked:false` |
| Empty state "🎉 No duplicates to show" (+ " with these filters") | — | — | — | emoji in an otherwise plain UI |
| **Hidden groups** bar (e.g. "3 project · 12 small · 2 kept") → **Show / Hide**; rows with **Show**, **Show all sizes**, **Show** | Expands the list of hidden categories; each row's link turns on the matching filter | Group list reloads with those groups | `duplicates_list` | links disabled while busy |
| **Select extra copies** | Ticks every non-suggested copy in every non-kept group | Counters + meter update; any open preview is discarded | none | disabled while busy |
| **Clear selection** | Unticks all | same | none | — |
| **Review for {Trash}…** (primary if Settings default = trash) | Builds a plan to move ticked copies to the Trash/Recycle Bin | "Checking what can be moved… Nothing has changed yet." then **PlanCard** (see 1d) | `duplicates_preview` (`action:"trash"`) | disabled when busy, nothing ticked, or any group would lose all copies (then red note "Keep at least one copy in each group…") |
| **Move to folder…** (primary if default = review folder) | Plan to move ticked copies to a review folder | PlanCard with destination | `duplicates_preview` (`action:"moveToReview"`) → backend puts them in `FilePorter Review/` **inside the scanned folder** (Keep-both on name clash) | same disabling |
| Group header (chevron + name) | Collapses/expands the group's copies | Immediate | none | — |
| Group status chip ("Safe to remove" / "Check first" / "Part of a project" / "Kept" / "Keep one copy") | Display only | — | — | "Keep one copy" shows when every copy in the group is ticked |
| Group **⋯ "More actions for <name>"** → **Show details / Hide details** | Reveals Why / Match / Type / Status / Suggested keep / Not listed / Content hash | Inline panel | none | — |
| ⋯ → **Keep all copies** / **Stop keeping** | Marks the whole group as "kept" (never offered for removal) / undoes that | Group flips to "Kept", checkboxes locked; list reloads | `duplicates_keep_group` / `duplicates_unkeep_group` | disabled while busy |
| Per-copy **checkbox** (aria "Remove <name>") | Toggles that copy for removal; clears any open preview | Chip flips "Keep"/"Keep · suggested" ↔ "Remove"; group turns "selected"/"error" tone | none | disabled while busy or group is Kept |
| Per-copy **ⓘ Details** | Shows Location / Modified / Kind / (Cloud file, not downloaded) / (Symbolic link) | inline | none | — |
| **Show more groups** | Loads next 50 groups (cursor) | appended; new groups get default ticks | `duplicates_list` (cursor) | button text "Loading…" |

Default selection: `initialSelection` ticks every non-suggested copy **only if the backend marks the group `preselect` and it is not kept**; the suggested keep is never auto-ticked.

### 1b. Rebuildable folders tab (node_modules, build output)

| Control | Does | User sees | Backend | States |
|---|---|---|---|---|
| Folder rows' checkbox (aria "Remove <name>") | Ticks folder for removal | Status "Remove" vs "Rebuild with `<command>`" | `regenerable_folders_list` (load) | "Looking for project folders…"; empty "No rebuildable project folders … in <folder>" |
| **Review N for removal…** | Plan to move ticked folders to Trash | PlanCard + yellow note "You'll need to run `npm install` … in that project before using it again." | `regenerable_folders_preview` | disabled when nothing ticked/busy |
| ⓘ per row | Folder / Project / Contents / "To get it back" | inline | none | — |

Nothing is pre-ticked here. View size "Large" is downgraded to Medium.

### 1c. Duplicate folders tab

| Control | Does | User sees | Backend | States |
|---|---|---|---|---|
| Folder checkboxes | Pre-ticked: every folder except the suggested keep per set | Chip Remove/Keep | `folder_duplicates_list` | "Looking for identical folders…"; if no check yet: "Run a duplicate check on the Duplicate files tab first; duplicate folders are found from it."; empty "No identical folders in <folder>." |
| **Review N for removal…** | Plan to trash selected folders | PlanCard | `folder_duplicates_preview` | disabled if nothing ticked, or all copies in a set ticked (red note "Keep at least one copy of each folder.") |
| **Show more sets** | Next page | appended | `folder_duplicates_list` | — |

### 1d. Plan card → apply → where files go (shared)

1. User clicks **Review for Trash… / Move to folder… / Review N for removal…** → "Checking what can be moved… Nothing has changed yet."
2. PlanCard appears (scrolls into view, takes focus): title, "N files · size → Trash", "Valid for N min" countdown, note "Will move to Trash. Nothing has changed yet.", paged list (50/page, **Previous / Next**), skip notes (protected files, online-only files, code projects left out). For duplicates and cleanup the confirm button sits at the **top** (beside the title).
3. **Cancel** → plan discarded. **Confirm: Move N to Trash** (red) / **Confirm: Move N files** (primary) → `operation_apply`.
4. Progress bar "Moving to Trash… X of Y files" with **Cancel**; labels per phase (Comparing contents, Moving files, Putting files back…).
5. Result banner: **Done / Partly done / Cancelled / Failed** with counts, plus **Undo…** (→ requests "undo latest" then opens History), **History**, ✕. **Try again** only if failed and retryable.
6. Where files go: Trash/Recycle Bin (Undo restores automatically only on macOS; elsewhere "they stay there" per contract), or `FilePorter Review/` in the scanned folder. Errors: `E_PLAN_STALE` "Files changed since the preview" + **Preview again**; plan expired → yellow bar "This preview has expired." + **Preview again**; incomplete preview can't be applied; "Replace" plans need a checkbox "I understand existing files will move to Trash and be replaced."

### UX observations — Duplicates
1. **Page not reachable** (see §0): the rich keep-policy / filter / rebuildable / identical-folder UI is hidden behind a redirect to a lighter Scan view.
2. Page returns `null` (blank) if no scan summary exists — no "scan first" message.
3. Two near-identical primary actions: "Review for Trash…" vs "Move to folder…". "Move to folder…" doesn't say *which* folder; the destination (a `FilePorter Review` folder inside the scanned folder) only appears in the preview. Settings calls it "a review folder"; Apps calls it "A review folder on the Desktop" — **inconsistent location wording** (duplicates: inside scanned folder; apps/junk: Desktop).
4. Labels disagree: tab "Duplicate files", toolbar "Copy to keep", status "Keep · suggested", group "Keep one copy", top "Potential space recovery", button "Review … for removal…" (folders) vs "Review for Trash…" (files).
5. "Hidden groups" row + "Filters" popover are two places for the same thing; `Show all sizes` vs checkbox `Small files (all sizes)` vs chip "small".
6. Buttons disabled with no reason: Review buttons grey when nothing ticked (no hint "tick copies first"); popover/selects disabled while busy without message.
7. "Select extra copies" is only needed when the backend did not pre-select; for most groups it is a no-op the user can't tell is already applied.
8. Jargon: "Content hash", "Match: Identical content, byte for byte", "Dependency files", "regenerable/Rebuildable", `restoreHint` commands.
9. Preview expires in minutes (countdown) — user who walks away gets "This preview has expired" and must redo.
10. After a remove, "Undo…" jumps to History and asks again for confirmation: 2 extra steps.
11. 🎉 emoji in empty state breaks tone elsewhere.

---

## 2. Rules (`LiveRules`) — no in-app entry found (§0)

Banners at top: suggestion banners (from `rule://suggested`, `rules_suggestions`), run banner, plan status, delete confirm.

| Control (exact label) | What it does | What the user sees next | Backend | Error / empty / loading |
|---|---|---|---|---|
| Empty state: **Create your first rule** (text "No rules yet … You always see a preview first.") | Opens editor | "New rule" panel | none | — |
| **＋ New rule** | Opens editor (disabled while editor open) | "New rule" panel | none | — |
| Toolbar text "N of M enabled · earlier rules win when they match the same file" | Info | — | — | — |
| "If a name exists: **Keep both / Skip / Replace**" + **Change in Settings** | Shows the default clash policy; link opens Settings page | Settings (General → "When a file name already exists") | `settings_get` (load) | Policy not editable here |
| Row **toggle switch** (aria "Enable/Disable <rule>") | Flips `enabled` | Row greys (is-off), pill "Enabled/Disabled", count updates | `rules_save` then `rules_list` | disabled while busy/running |
| Row text "Rule name + condition summary", "Action" column ("Move to Downloads › T"), "Runs" ("Manually / Daily at 09:00 / When files change"), "Last run" (date or "—"), "Status" pill | Display. Last run is found by searching History titles for the rule name | — | `history_list(kind:"rule")` | name-substring match → wrong/missing last run if rule names overlap or are renamed |
| Row drag (whole row draggable) | Reorders priority | Order saved | `rules_reorder` | on error reload list |
| **Run** | Runs this rule over **every available granted folder**, one folder at a time (see flow 2b) | Blue banner "Running "X" on all folders · 1 of N: <folder>" | `folders_list`, `scan` per folder, `rules_preview` | disabled if rule disabled (tooltip "Enable the rule to run it"), busy; error "Grant a folder in Settings first." when none |
| Row **⋯ More actions for <rule>** → **Edit** | Opens editor prefilled | Edit rule panel | none | — |
| ⋯ → **Move up / Move down** | Reorders by one | list reorders | `rules_reorder` | first/last disabled |
| ⋯ → **Disable / Enable** | Same as toggle | | `rules_save` | |
| ⋯ → **Delete…** (red) | Shows inline confirm "Delete "X"? The rule is removed. Files it already moved stay where they are; undo them from History." | **Cancel** / **Delete rule** | `rules_delete` | success toast "Rule deleted" |
| Footer hint "Drag rows to change the order. Running a rule scans each granted folder, then shows a preview before anything moves." | Info | | | |
| Suggestion banner "Rule X has N files to tidy." **Review** / **Apply** | Review = loads that plan into PlanCard; Apply = applies immediately **without** preview | PlanCard / progress + result | `plan_actions`, `operation_apply` | expired suggestions (24 h) hidden; Apply gives no confirmation |

### 2a. Rule editor (numbered 1–4)
| Control | Does | Notes |
|---|---|---|
| 1 **Name** (placeholder "e.g. Receipts to Finance") | free text | Save disabled until non-empty |
| 2 **Which files** select (*name contains / name starts with / extension is / is older than (days) / is larger than (MB)*) + value box (hint changes: "invoice, receipt", "Screenshot", "dmg, exe, msi", "30", "100") | One condition only; comma list for text kinds | Extra conditions of an existing rule are kept ("This rule has N more condition(s), which are kept") with an "all/any condition" select; the `kind` condition type can't be edited |
| 3 **What to do** select (*Move to / Copy to / Rename using pattern*) | | |
| 3 **Destination** select (granted folders + **Choose another folder…** which opens the native picker via `folders_grant`) + text "Folder name, e.g. T or Finance / Receipts" + checkbox **Use existing folder if it's already there** (disabled until a name is typed) + dynamic hint | Sets destination folder id + sub-path; checkbox is stored **locally only** (`saveUsesExistingFolder`, not in backend) | Hint warns "Automatic runs … still use the existing folder until the backend supports this option." |
| 3 **Pattern** (rename) | `{name} {ext} {date} {n}` | help text |
| 4 **When to run** select (*Only when I preview it / When files change / Every day at*) + time input | Trigger | "Triggered rules rescan the folder and only suggest changes. You still review and apply them." Invalid time → "Enter a time like 09:00." |
| **Cancel** / **Save rule** ("Saving…") | Saves; closes | toast "Rule saved. Use "Run on all folders" to preview it." | `rules_save` | error banner with backend message |

### 2b. Run flow
1. User clicks **Run** → banner "Checking the destination folder…" (only when the "use existing folder" box is off).
2. If the checkbox was off, app scans the destination, picks a unique folder name ("T", or "T (2)") and, when the name changed, creates a **hidden disabled copy of the rule** (`rules_save` name "<rule> → <name>") to preview.
3. Banner "Running … 1 of N: <folder>" + "Scanning <folder> (i of N)…", then PlanCard for that folder (`rules_preview` with the saved conflict policy).
4. User **Cancel**s the preview, or clicks the confirm button (**Move N files** / **Copy N files** / **Rename N files**) → progress → result line appended to the banner; if 0 actions the folder is auto-skipped ("nothing to move").
5. Banner buttons: **Skip this folder**, **Stop**. At the end: toast "“X” checked N folders." and the hidden copy is deleted (`rules_delete`).

### UX observations — Rules
1. **No navigation path to the page** (§0).
2. Button says **Run** but the editor-save toast and hints say **"Run on all folders"** — label mismatch; the user is told to press a button that doesn't exist.
3. "Run" always means *all* granted folders; no way to run on one folder; N folders = N sequential confirmations.
4. Banner during run says "Running…" but nothing runs until the user confirms each preview — "Run" is really "Preview".
5. "Use existing folder" is a front-end-only setting: it is lost on another computer/reinstall and ignored by automatic runs (the hint admits it).
6. Rule triggers "When files change / Every day" never apply on their own — they only create suggestions the user must approve; the "Apply" suggestion button applies without preview (inconsistent with "Every rule is previewed").
7. Conflict policy is displayed but cannot be changed here ("Change in Settings" navigation; unsaved edits there prompt).
8. Editor only edits the first condition; rules with `kind` conditions show nothing editable.
9. Draggable rows with no drag handle or visual hint except the footer sentence.
10. "Last run" derives from substring-matching rule name in History titles.
11. Temp "A → B" rule is briefly stored in the backend (visible to other clients/History); if the app is killed mid-run it stays orphaned (disabled, hidden only in this session).
12. Delete uses an inline red bar at top of page, far from the row clicked.

---

## 3. History (`LiveHistory`, `components/history/*`)

| Control (label) | What it does | What the user sees next | Backend | Error / empty / loading |
|---|---|---|---|---|
| Heading "History" + retention line ("Cleanups, moves and transfers. Kept for N days; older entries stay listed but can't be undone." / "kept until you clear them.") | Info; value comes from Settings | — | `settings_get` | silent if load fails |
| **Search history** box (✕ **Clear search**, Esc clears) | Debounced 300 ms; operations are searched server-side, transfers client-side on title+detail | List reloads with skeleton | `history_list(query)`, `transfers_list` | empty: "No matching activity — Try another search or filter." + **Clear filters** |
| Chips **All / Clean up / Organize / Transfers / Scans** | Filter by kind (Clean up = cleanup + duplicates; Organize = categorize + rule; Transfers = transfers only; Scans = scan) | Reload | `history_list(kind)` per kind, `transfers_list` | merged newest-first from several paged lists |
| Day headings (Today / Yesterday / weekday date) | Grouping | — | — | — |
| Row (click anywhere on title) | Expands/collapses details panel (one open at a time) | Panel with summary "N done / N skipped / N failed" and file list | `operation_detail` (100/page) or `transfer_items` | skeleton rows; error "Couldn't load the files. …" + **Try again**; empty "No file details are kept for this entry." / "File details for this entry were cleared." |
| Row time ("12 min ago" today, clock time otherwise; hover = full date) | Display | | | |
| **Undo** (↶) on an undoable row | Opens confirm dialog "Undo “<title>”?" | Dialog | none until confirmed | disabled while another undo runs |
| Dialog **Keep it** / **Undo** ("Starting…") | Cancel / run undo; Esc & backdrop = Keep it | Row shows spinner + "Putting back X of Y" + **Stop**; on finish toast "Undone. N files put back." or a Notice (warn "Partly undone"/"Undo stopped", red "Couldn't undo"/"Can't undo this any more") | `operation_undo`, `operation_cancel`, `op://…` | Notice stays until ✕ **Dismiss** |
| **Can't undo** (ℹ, on non-undoable rows) | Opens the row and shows "Can't undo. <reason>" | Panel | — | reason from backend `undoUnavailableReason` |
| Status text on rows without Undo: In progress / Undone / Failed / Cancelled / Done / Partly done / Completed / Declined | Display | | | |
| **Retry** / **Send again** (sent transfers that failed/cancelled/declined) | Re-queues the transfer then jumps to the Send tab | Send page shows new transfer | `transfer_retry` | Notice "Couldn't send again" |
| In details: per-file checkbox, "Select files to put back only those" (select-all with indeterminate), **Put back selected** | Opens dialog "Put back N selected files?" → **Keep it / Put back** | Same progress as Undo but partial | `operation_undo(itemIds)` | only files with outcome "done" on undoable ops are selectable |
| **Show more (X of Y)** in details | Next 100 files | appended | `operation_detail(cursor)` | |
| **Show older activity** (bottom) | Pulls next pages from every list until something new can be shown | appended | `history_list`, `transfers_list` | inline "Couldn't load older entries …" + **Try again** |
| Initial error panel "Couldn't load your history" + **Try again** | Reload | | | |
| Empty: "No history yet — Cleanups, moves and transfers show up here, and most can be undone." | | | | |
| **Ctrl/⌘+Z** while on History (or "Undo…" from another page) | Finds the latest undoable operation and opens the Undo confirm; if none: toast "There's nothing recent to undo." | | `history_list` | error Notice "Couldn't check what to undo" |
| Live refresh | On any `op://completed` or transfer state change the list reloads after 0.7 s | | | |

Footer:
| Control | Does | Sees | Backend |
|---|---|---|---|
| **Junk clean-ups** box (only if backend has `junk_history`): lists "Junk clean-up / Leftovers of removed apps / System clean-up · N items · Done/Undone/Partly undone · 3 h ago · X set aside · Y freed · undo until <date>" with **Undo** (no confirmation dialog, button text "Undoing…") | Reverses a junk operation | text "Restored N items." or "N items couldn't be restored." / "Couldn't undo. …" | `junk_history`, `junk_undo` |
| **Optimize** (with **Cancel** while running) | User-started tidy: finishes interrupted records, frees expired set-aside items, re-measures junk | Step list + summary "Freed X. N items still set aside…" ; "Last run <ago>"; error "Couldn't optimize. …"; "Stopped. Items already moved can still be undone." | `junk_optimize`, `junk_cancel`, `junk_history` |
| **Clear old undo details** (collapsible `<details>`) → "Older than [90] days" + **Clear** ("Clearing…") | Prunes undo/detail data older than N days (default = retention setting); entries stay listed | toast "Cleared undo details from N entries." / "Nothing that old to clear." ; Notice on error "Couldn't clear old details" | `history_prune` |

(There is **no control labelled "Trim history"** in the code — the equivalent is "Clear old undo details".)

### UX observations — History
1. Two undo systems on one page: the main list (with confirm dialog, "Undo") and the "Junk clean-ups" box (no confirm dialog, separate wording "Restored N items"); junk operations are **not** in the main list/filters, so "All" is not all.
2. "Clear old undo details" is a hidden `<details>` at the very bottom, after a long list; destructive (cannot be undone) yet has no confirmation, and "Clear" doesn't say what is cleared until the sentence below.
3. Heading copy says "Cleanups, moves and transfers" but filter chips say "Clean up / Organize / Scans"; "Scans" rows exist in History but scans are not undoable and the retention line doesn't mention them. (Contract: `history_list` doesn't list scans by default; chip may be empty.)
4. "Can't undo" is a button that only expands the row; the reason is not visible without a click.
5. Undo restores "only where it's still safe"; dialog gives no count/size of what will be restored.
6. Search/filters reset the list to skeleton (slow feel); the filter chips don't show counts.
7. Time column shows only clock time for older days — fine under day headings, but no year or full date unless hovering.
8. Undo of Trash items works automatically only on macOS; on Windows the toast still says "put back" while contract says files stay in the Recycle Bin (the result text carries the count; the dialog doesn't warn upfront).
9. Per-file "Put back selected" requires expanding the row, finding the checkboxes — low discoverability.
10. Retry button on a transfer row navigates away to Send with no confirmation of what will be re-sent.

---

## 4. Settings (`LiveSettings`, `components/settings/*`, `SettingsActions`, `UnsavedSettingsDialog`)

Layout: heading "Settings" + left list of sections **General / Folder access / Appearance / Scanning & exclusions / Transfers / About** (arrow keys move; Home/End). Most settings are a **draft** saved with the bottom bar; some apply instantly (folder access, protected paths, junk reminder, dismissed suggestions, file view size, protected paths).

**Save model**: when anything differs a bar appears: "You have unsaved changes" (+ problem text "Add a computer name to save.") with **Discard** and **Save changes**. Leaving Settings (any nav) with unsaved changes → dialog **"Save your changes?"** — "You changed some settings but haven't saved them. Save them before you leave, or discard them." Buttons: **Cancel** (default focus, Esc), **Discard changes**, **Save changes**; disabled while a Settings action runs ("Wait for the current Settings action to finish."). Closing the window with unsaved changes triggers the browser/OS beforeunload prompt. Save → `settings_set` (only changed fields) then theme saved locally (localStorage); message "Settings saved." (4 s) or "Settings saved. Rescan your folders to apply the new categories."

### 4.1 General
| Control | What it does | Sees | Backend |
|---|---|---|---|
| **Computer name** (text, max 63) | Name nearby computers see | Inline error "Enter a name for this computer."; Save blocked and jumps here with banner "Computer name cannot be empty." | `settings_set` |
| **When a file name already exists** (select: Keep both (add a number) / Skip the file / Replace (asks first)) | Default conflict policy for organise/move/rules | — | `settings_set` |
| **Keep undo history for** (30 days / 90 days / 6 months / 1 year / Forever; shows a custom value if backend has one) | Retention for undo | — | `settings_set` |
| "What FilePorter has done for you" (lifetime stats) | Display or "Nothing yet" | | `overview_summary` |
| "At a glance": **Manage** (folders) → switches to Folder access section; "Last scan", "Paired computers (n online now)", "Free space on <folder>" (max 3) | Display | | `overview_summary` |

### 4.2 Folder access (applies immediately)
| Control | What it does | Sees | Backend |
|---|---|---|---|
| Note "FilePorter can only look at folders you've allowed… Removing access never deletes or moves any files." | Info | | |
| Allowed folders list: name + path + pill **Allowed / Not reachable** + **Remove access** (aria "Remove access to X") | Revokes the grant; clears scan results for that folder | list updates; disabled while scanning with tooltip "Wait for the current scan to finish" | `folders_revoke`, `folders_list` |
| Rows for missing standard locations (Desktop, Documents…) with **Allow access** | Opens the native picker titled "Choose your X folder, then click Open" | Message "FilePorter can now use X." / "X already had access. Nothing changed." | `folders_grant` |
| **Add a folder…** ("Waiting for the picker…") | Native folder picker | same message | `folders_grant` |
| **Protected files and folders**: list (icon, path, "Added <date>" / "Not found · added …") + **Remove** (aria "Stop protecting <path>") | Removes protection | list refreshes | `protected_paths_remove` |
| **Add folder** / **Add file** (only if backend has `protected_paths_pick`) | Native picker | list refreshes; closing picker is not an error | `protected_paths_pick` |
| Text box "Drop a file or folder here, or paste its full path" + **Protect** | Adds typed path | list refreshes; error text under box | `protected_paths_add` |
| Drag a file/folder from Finder/Explorer onto the list | Adds each dropped path (only while this section is showing; list highlights on hover) | | `protected_paths_add` |
| Notes: "Applies to junk, leftover-app and system cleanups." / "Built in. System folders and sensitive Library folders … always protected" ; "The list is full (N)…" disables add buttons | | | |
| **Reminders → Remind me when junk piles up** (switch; off by default) | Turns on a quiet reminder line on Clean | switch disabled while saving; error text under row | `junk_nudge_set`, `junk_index_status` |
| **Computer permissions → Access to all your files**: **Allow home folder…** (shows "Allowed" when granted); hint explains which item to click in the picker | Grants home folder in one step | | `folders_grant` |
| **Full Disk Access** (mac) / **Controlled folder access** (Windows): status text "Managed by the system" / "Not checked by this version" | Display only — **no button to open System Settings** | | (`open_privacy_settings` exists in a pending list, not used here) |

### 4.3 Appearance
| Control | Does | Notes |
|---|---|---|
| **Theme** radio cards: Graphite Dark (default), Midnight Blue, Aurora Purple, Emerald Dark, Cyber Cyan, Vice City – Neon Nights, Crimson Noir – Red Edition | Previews the theme inside Settings only; applied app-wide when saved | arrow keys move |
| **Show file locations as** (Friendly labels (Downloads › Work) / Shortened path / Full path) | Path display everywhere | `settings_set` |
| **File view size** Small / Medium / Large | Applies instantly (local preference, not part of Save bar) | |

### 4.4 Scanning & exclusions
| Control | Does | Backend |
|---|---|---|
| **Watch folders for changes** (switch) "Tells you when files change after a scan." | | `settings_set` |
| **Remove duplicates by** (Moving to the Trash / Moving to a review folder) | Which action is primary in duplicates | `settings_set` |
| **Dismissed suggestions → Show them again** (instant) | Restores all dismissed suggestions | toast-like message "N dismissed suggestions are back." / "No suggestions were dismissed." | `suggestions_restore` |
| **Never check these folders** (textarea, one per line) / **Never check these names** (wildcards) | Duplicate-check exclusions | `settings_set` |
| **File categories** (collapsed "More"): one text field per category (Documents, Images…, comma-separated extensions) + **Reset to built-in categories** | Custom extension → category; error "“x” can't be used…" marks the field and jumps to this section | applies from next scan | `settings_set` |

### 4.5 Transfers
| Control | Does |
|---|---|
| **Visible to nearby computers** (switch) "When off, new pairing requests are refused. Paired computers can still send." |
| **Stay awake during transfers** (switch; only if capability `keepAwake`) |
| **Upload speed limit** (number, MB/s, blank = none) |
| **Save received files to** (Downloads (default) + granted folders) |

### 4.6 About
| Control | Does | Backend |
|---|---|---|
| Version + build + OS | Display | `app_ping` |
| **Check for updates** ("Checking…"; shows pill "Up to date" for 10 s) / when an update exists: title "Version X is available" + **Restart to update** ("Updating…") | Update check is also automatic at launch and daily; Install downloads a signed update and restarts | `app_update_check`, `app_update_install` ("Not available in this version" when command missing; dev builds don't update) |
| **Keyboard shortcuts** (display): ⌘/Ctrl+O choose folder, +F search, +Z undo latest, +Delete clean/remove selection, Esc | | |
| **Copy diagnostics** | Copies versions/capabilities JSON (no paths) to clipboard | message "Diagnostics copied. Paste them into a bug report." / "Couldn't copy diagnostics." | — |
| **Connection and system details** (collapsed): contract match/different, protocol, database ready, commands count, "Removed files go to", "Show files in", feature yes/no list | Display | | |

Also update banner (`UpdateBanner`, shown app-wide): "FilePorter X is available (you have Y)" with **Restart to update** / **Later**.

**Not found in code**: reset-all-settings, export settings/data, clear app data/cache, privacy/telemetry toggles, language, launch-at-login. (Only "Reset to built-in categories", "Clear old undo details" (History page) and theme/draft **Discard** exist.)

### UX observations — Settings
1. Mixed save model: some controls save instantly (folder access, protected paths, reminder, "Show them again", file view size), others need **Save changes** — nothing on screen says which is which except a sentence in Folder access.
2. Save bar appears at the bottom only when dirty; a Folder-access change next to an unsaved name change shows both models together with no cue.
3. "Remove access" on a folder while scanning is disabled with only a tooltip.
4. Full Disk Access / Controlled folder access rows are read-only text — user is told to go to System Settings but there is no button to open it.
5. Protected paths ask the user to paste a full path (placeholder says "or paste its full path") — Add folder/Add file buttons exist only if the backend ships `protected_paths_pick`.
6. History retention lives in General while "Clear old undo details" lives on the History page.
7. "Remove duplicates by" lives under "Scanning & exclusions"; "When a file name already exists" is in General; Rules page shows the latter but can't edit it.
8. Theme preview inside Settings only; "Save your changes to use it everywhere" — easy to miss that theme needs Save.
9. Update row: when a dev build or Store build returns null, user sees "Up to date" even though updating isn't supported by that build (only the hint changes).
10. Section names: "Folder access" vs title "Allowed folders" vs "Computer permissions".
11. "Reset to built-in categories" only marks the draft dirty; nothing is reset until Save.
12. File categories are buried under a collapsed "More"-style group with no summary of how many are customised.

---

## 5. Apps (`pages/Apps.tsx → LiveApps`, `components/apps/*`)

Entry: top-nav **Apps**. Heading "Apps — Uninstall apps you no longer use, along with the files they leave behind." Desktop mounts `LiveApps` (the sample/prototype `AppsBody` is browser-only).

### 5.0 Page states
| State | Trigger | What user sees |
|---|---|---|
| Backend lacks `apps_list` | older backend | Panel "Removing apps isn't available in this version yet — Finding your installed apps and the files they leave behind needs a FilePorter update. Nothing on your Mac/PC is checked or changed here." (**this is the message the user reported**; it means `app_ping.commands` doesn't include `apps_list`) |
| Loading | first load | 5 grey skeleton rows ("Finding your apps…") |
| Error | `apps_list` fails | "Couldn't load your apps" + backend message + **Try again** (shows loading again) |
| `supported:false` (backend reports the OS can't be listed; per contract **only macOS is supported**, other platforms return `supported:false`) | Windows/Linux | Panel "Apps can't be listed on this PC yet — FilePorter doesn't support finding installed apps on this system. Nothing on your PC is checked or changed here." |
| Empty list | | "No apps to show — No apps were found that you can remove." |
| Search no match | | "No matching apps — Nothing is called “x”. Try a different name." + **Clear search** |
| Footnote | hidden > 0 | "N system apps are not shown." |

### 5.1 List controls
| Control | What it does | What the user sees | Backend |
|---|---|---|---|
| **Search apps** box (✕ Clear search) | Filters by name (contains, case-insensitive), instant | List narrows; state kept in a module store, survives leaving and returning | none (client side) |
| **Sort by** select: App size (Biggest first) / Name (A to Z) / Last used (Longest ago first) / Installed (Newest first) | Sets sort, resets direction | list reorders | none |
| ↓/↑ button (aria "Sort order: … Change order", title "Change order") | Reverses direction | icon flips | none |
| Section header "Installed apps · N apps · total size · Removing an app also finds its leftover files" | Info | | |
| **App row** (click anywhere on name area; chevron) | Expands/collapses file list. Expanded & unselected shows "Files that would be removed" (read-only) with hint "Select <app> to choose what to remove." | | none (files came with `apps_list`) |
| Row subtitle "<version> · <size> · last used …/active today/last used unknown" and **open now** tag | Display; "open now" = `running` | | |
| **Select <app>** checkbox (right side) | Selects the app: ticks all *ready* files (app, caches, prefs…), leaves "review first" files (settings/sign-in data) **unticked**, auto-expands the row | Row highlights; "Removes X · Y more to review" summary on row; bottom bar appears | none |
| Per-file checkbox ("Include <kind> of <app>") (only when app selected) | Include/exclude that file kind | Row summary recalculates; **unticking the last file deselects the app** | none |
| "Review first" tag on files not pre-ticked | Display | | |

### 5.2 Selection bar (appears at bottom when ≥1 app selected)
| Control | What it does | Sees |
|---|---|---|
| App icons (up to 4, "+N") + "**N apps · size**" | Display | |
| **Also remove data** ⇄ **Keep data** (link) | "Also remove data" ticks all review-first files (settings/sign-in) of every selected app; when anything is left to review the link reads "Also remove data", otherwise "Keep data" which unticks them again | Totals change |
| **Clear selection** | Deselects all and clears ticks | Bar disappears |
| **Remove N** (red-primary) | Opens the confirm dialog. Also triggered by ⌘/Ctrl+Delete when not in a text field | Dialog (below) |

### 5.3 Remove dialog (LiveRemoveDialog + RemoveAppsDialog) — numbered flow
1. User clicks **Remove N** → modal "**Remove N apps?**" opens and immediately runs **`apps_preview`** (selections + handling). Under the dialog's action row: "**Checking what can be removed…**" with spinner. The main button reads **"Checking…"** and is disabled; the handling select is disabled.
2. Preview ready → lead text "X will be moved to the Trash, including the app's caches and preferences. You can put it back until you empty the Trash." + list (icon, name, "N items", size). Note: either blue "X of settings and sign-in data is kept. Choose “Also remove data” if you want that gone too." or yellow "Settings and sign-in data will also be removed. You may need to sign in again if you reinstall."
3. **Move them to** select: **The Trash / The Recycle Bin** or **A review folder on the Desktop**. Changing it re-runs `apps_preview` (checking state again).
4. Blocked-item warnings:
   - Yellow "**Some files are in use by apps that are open, so they will be skipped. Quit the app, then check again.**" + per app "<app>: N items in use by <owner> (names… and M more)" with **check again** link (re-runs preview).
   - Yellow "Nothing can be removed right now. Quit the app first, then **check again**." — and the main button stays disabled when the plan has 0 items.
   - Yellow "<name> is open and can't be removed until you quit it." (from `running`) — but the button is *not* disabled for this reason alone.
   - Red "Couldn't check what can be removed. <message> **Try again**" — button disabled.
5. Buttons: **Cancel** (Esc too) and red **"Move N to Trash · size"** / **"Move N to review · size"** (disabled until preview OK with ≥1 item). Total shown = backend plan bytes, not the ticked sum.
6. Click confirm → title "**Removing N apps…**", "Moving apps and their files to the Trash.", spinner "This can take a moment for big apps.", "Please keep FilePorter open." **No Cancel; Esc ignored.** Calls `junk_apply`.
7. Result screen: title "**Removed N apps**" (+ ". M couldn't be removed") or "**Nothing was removed**"; lead "X moved to the Trash. A and B were removed." (or "…to a review folder on the Desktop"). Red notes per blocked app ("<app> is open, so some or all of it was skipped. Quit it, then try again."), grey notes "Skipped: reason (n).", "N items couldn't be moved. They are still where they were.", "Removal was stopped before it finished.", "Nothing was moved."
8. **Undo** button (only if undoable) → `junk_undo`; list refreshes; toast "N items put back" (+ "N items couldn't be put back. Look in the Trash."); dialog closes. **Done** closes; list reloads via `apps_list` (quietly). If not undoable the lead adds "Open the Trash to put them back." (or "You can find them in the review folder on your Desktop.").
   - Undo availability (`canUndoApply`): review-folder or set-aside items always; Trash items only on macOS.
9. The app's removal is also recorded as a "recent" junk operation (`addRecent`) and appears in History → "Junk clean-ups".

Backend commands: `apps_list`, `apps_icons` (≤100 ids, loaded after the list; failure keeps letter tiles), `apps_preview`, `junk_apply`, `junk_undo`.

### 5.4 Icons
`AppIcon` shows the real PNG (`apps_icons` data URL, 64 px) when present, else a coloured **letter tile**. Icons are requested only when the backend lists `apps_icons`, only for the **first 100 apps**, and apps without a readable icon are omitted by the backend; an `<img>` error falls back to the letter tile. The dialog and the selection bar reuse the icon. **Not shown when**: backend lacks `apps_icons`; > 100 apps (rest stay letters); icon call fails (silent: `() => {}`); the list is refreshed after a removal (icons are re-requested, so tiles flash letters briefly).

### 5.5 Startup tab & Windows
- **Startup tab is hidden on desktop**: `LiveApps` doesn't pass `startup`, so the "Uninstall | Startup" switch only exists in the browser prototype (sample data `SAMPLE_STARTUP`, toggles only show a toast). No backend command exists for startup items.
- **Windows**: per `commands.md`, `apps_list` is macOS-only (other platforms `supported:false`) → "Apps can't be listed on this PC yet". Wording in the dialog is already platform-aware (Recycle Bin), but there is no Windows listing or removal. (To-do per coordinator.)

### UX observations — Apps
1. The unavailable message ("isn't available in this version yet… needs a FilePorter update") is shown only when the **backend binary lacks `apps_list`**; it blames the user's version but the real fix is rebuilding/updating the sidecar. No Retry button.
2. On Windows/Linux the page is a dead end with no explanation of platform support or an alternative.
3. Two "remove data" ideas: row checkboxes by kind (jargon: "Application", "Cache", "Preferences"…), the bar link "Also remove data / Keep data" (a *toggle* whose label is the action, not the state), and dialog text "Choose “Also remove data”" referring to a link that's on the previous screen — user must cancel the dialog to use it.
4. Dialog title "Remove N apps?" but button "Move N to Trash · size", progress "Removing…", result "Removed" — three verbs for the same action; "Remove" is only truthful if the Trash is later emptied.
5. Lead text always says "moved to the Trash … until you empty the Trash" even when "review folder" is chosen; and review folder is "on the Desktop" here but inside the scanned folder for duplicates.
6. The red "app is open" note doesn't disable the button, so the user can proceed and then get a "partly skipped" result; whereas the blocked-by-other-app note says "will be skipped" — two different behaviours.
7. Checking state: button text "Checking…" disabled with no explanation if the check takes long; no timeout/cancel; re-check on every handling change.
8. While removing: no Cancel, Esc disabled, no progress number — long removals feel frozen.
9. Undo on Windows is hidden (not undoable) and the explanation comes only on the result screen.
10. Unticking the last file silently deselects the app (row collapses selection) — surprising.
11. Selection and ticked files persist when leaving and re-entering the page (module-level store) — can resurface stale selections.
12. "Review first" tag/"more to review" never explains what must be reviewed.
13. Sort direction button communicates state only via aria-label/tooltip.
14. "last used unknown" for many apps; sort "Last used" puts unknown last.

---

## 6. Devices / Send / Transfers

### 6a. Transfers workspace (top-nav **Transfer**)
Tabs: **Send · Incoming (badge count) · Outgoing · History**. Opening via nav restores the last tab; a new incoming request auto-switches Send → Incoming. Top-nav "Transfer" tab shows a badge = pending incoming + "Not paired" nearby devices. Switching tabs never interrupts a transfer (state in `SharingContext`).

Global overlays (any page): **Pair dialog** and **Conflict dialog** (below).

### 6b. Devices (`LiveDevices`) — only entered from Send's "Nearby Devices" button
| Control | What it does | Sees | Backend | States |
|---|---|---|---|---|
| (automatic on open) | Starts discovery; stops on leaving | "Searching for devices…" radar for ≥1.8 s | `devices_discover_start/stop`, `devices_list`; events `device://found/updated/lost` | Banner "Can't search the network … You can still add a computer by address." (`E_DISCOVERY_BLOCKED`) / "Couldn't reach nearby computers" + **Try again** if retryable; warning "Automatic discovery isn't available on this computer. Add one by address." |
| **Search again** (header and empty state) | Re-runs discovery | "Searching for devices…" then "N found" | same | disabled while searching |
| Nearby card: name, OS, status chip (Not paired / Pairing…) | Display | | | Empty: "No devices found yet — Make sure both computers are running FilePorter and connected to the same network." |
| **Details** (collapsible) | System / Address / Last seen / Fingerprint | | | |
| **Pair** | Sends pairing request | **Pair dialog** (see below) | `pair_request` | error banner; disabled while busy |
| (when state is "Pairing…") text "Compare the code on both computers." | Info | | | |
| **Add a computer manually**: "IP address or host name" + "Port" (empty = 47800) + **Add device**; ⓘ tooltip explains | Adds device by address | New card highlighted ("is-new") in Nearby | `devices_add_manual` | "Enter a host and a port between 1 and 65535." / backend error under form |
| **This computer**: name + address (e.g. 192.168.1.5[:port]) + **Copy** / "Copied" ; **Connection details** (port, address + copy icon) | Copies address for typing on the other computer | | `device_self` | "Loading this device…" / "Not available in this version." / "No network address right now" |
| **Paired computers** cards: name, OS, "seen/last seen N min ago", pill **Online/Offline**, `N of M online` | Display | | | Empty: "No paired computers yet. Pair one from Nearby computers to start sending files." |
| **Details**, **Forget** → inline "Forget <name>? You'll need to pair again to send files." **Cancel / Forget** | Removes pairing | list refreshes | `devices_forget` | |
| **Send files** (only Online) | Preselects device and opens Send tab | Send step 1 | none | Offline devices: no send button and no explanation |

**Pair dialog (modal)**: "Pair with <name>": "Compare this code on both computers. Both people must approve the match." Big 6-digit code "123 456", "Code expires in N seconds." Buttons: **Cancel** (outgoing) / **Decline** (incoming, until approved) and **Codes match** (disabled after expiry or once approved). After approving: "Waiting for the other computer…". Result toast: "Pairing approved on both computers." or the error / "Pairing <outcome>." Commands: `pair_respond`, `pair_cancel`, event `pair://result`, `pair://incoming`.

### 6c. Send tab (`LiveSend`)
Stepper: Choose files → Choose device → Receiver approval → Transfer → Verify → Done.
1. **Step 1 "What do you want to send?"**: two tiles **Choose files** ("Pick one or more files") and **Choose a folder** ("Send a whole folder") → native picker (`transfer_pick_items`). After picking: summary "N items · size", file list, header buttons **Choose files…** / **Choose folder…** (replace the selection), **Next: choose a computer →** (disabled until something is chosen). Note "Sent encrypted and checked on arrival."
2. **Step 2 "Send to"**: radio list of **paired + online** computers; hint "N other computers aren't paired or online."; empty: "No paired computers online — Pair a computer in Nearby Devices, then come back." + **Nearby Devices** (→ Devices page). **← Back**, **Send to <name>** ("Sending request…") disabled until a trusted device is selected → `transfer_send`.
3. **Waiting**: panel "Waiting for receiver approval" with status chip, route animation, "Waiting for <name> to accept…", **Cancel**.
4. **Transferring / Verifying**: percent, "X of Y · n of m files · speed · current file", Keep-awake note; **Cancel**.
5. **Paused** ("Paused · <reason>"): message + "FilePorter keeps retrying for 10 minutes."; **Resume** (`transfer_resume`), **Retry from start** (only after a resume failure that needs it), **Cancel**.
6. **Done**: banner "Sent to <name> — Every file arrived and was verified." / "The other computer declined" / "Transfer cancelled" / "Transfer failed"; buttons **Retry / Send again** (`transfer_retry`, when allowed), **New transfer**, **View transfers**.
Errors: red "Couldn't continue" + message + × dismiss.

### 6d. Incoming / Outgoing / History tabs (`LiveTransfers`)
| Control | Does | Backend |
|---|---|---|
| **Incoming request card** "<device> wants to send N files" + file list + **Save to** select ("Default folder (…)" or any allowed folder; hidden when resuming) + **Decline** / **Accept** | Accept starts receiving; Decline refuses; errors show text + code ("E_DISK_FULL … Choose another folder, or free up space and accept again.") | `transfer_accept`, `transfer_decline` |
| Transfer row title ▸/▾ (when backend has `transfer_items`) | Expands file list (100/page, **Show more files**) | `transfer_items`, thumbnails |
| Row actions: **Resume** (interrupted, if `transfer_resume`), **Retry / Send again** (sent, failed-retryable/cancelled/declined; also jumps to Send tab), **Cancel** (active) | | `transfer_resume`, `transfer_retry`, `transfer_cancel` |
| Progress bar, status chips, "Verified" pill, error line, "Waiting for approval…" | | `transfer://progress/state` |
| History tab: search "Search by name or computer…" + status segmented **All / Completed / Failed / Declined / Cancelled** | Client-side filters of the current page | `transfers_list` |
| **Previous / Next** + "Page N" (pager) | Cursor paging (50) | `transfers_list` |
| Empty states: "No incoming requests", "No outgoing transfers", "No transfer history yet", "No matching transfers"; non-incoming ones have **Send files** | | |
| Toast on incoming request: "Incoming transfer from <name>." **Open** (→ Transfers) 10 s | | |

**Conflict dialog** (modal, global): "A file already exists" + file name, "Incoming: X · Existing: Y", **Choose an action** (Keep both / Replace existing file / Skip incoming file), Replace requires checkbox "I understand the existing file will be moved to <Trash>.", checkbox "Apply this choice to all conflicts in this transfer", **Continue** — **no Cancel button and no Esc**, so the user must choose. → `transfer_resolve_conflict`.

### Real vs not connected (Part 6)
- **Real (all call backend commands)**: device discovery/manual add/forget, pair request & respond, send/accept/decline/cancel/resume/retry, conflict resolution, transfer lists, thumbnails, `device_self`, settings (name, discoverable, keep-awake, bandwidth, receive folder).
- Gated by `app_ping.commands`: `transfer_items` (file expansion), `transfer_resume` (Resume), `device_self` ("Not available in this version."), keepAwake capability, `lanDiscovery` capability.
- **Not connected / not found in code**: QR/code-based pairing (`PageKey` "qr" exists with no live page), download-speed limit (only upload limit), per-transfer pause button (only Cancel; pause is automatic "interrupted"), notifications beyond in-app toast, sending to an offline paired device (button hidden).

### UX observations — Devices / Send / Transfers
1. **Devices has no tab** in the Transfers workspace; first-time user must press Send → Next → "Nearby Devices" (dead end of empty list) to find pairing. Top-nav badge counts "Not paired" devices but clicking opens Send/Incoming, not Devices.
2. Naming: "Nearby Devices" (button), "Nearby computers" (panel), "Devices" (page key), "Paired computers" vs "trusted" in code; "Transfer" (nav) vs "Transfers" (workspace).
3. Send step 2 lists only online paired devices; offline paired ones are only counted ("N other computers aren't paired or online") — can't tell which.
4. Waiting-for-approval has no timeout text and only Cancel.
5. Conflict dialog is modal with only "Continue" — user cannot cancel the transfer from it.
6. Pair dialog 6-digit code expires; after expiry the only way forward is Cancel and restart.
7. "Send files" in paired cards is hidden for offline devices without explanation; **Forget** sits next to the primary action.
8. Retry buttons jump to Send tab, but Incoming/Outgoing rows have no direct feedback that a retry started other than the tab change.
9. History filter chips only filter the loaded page (50), not all transfers, and the pager says "Page N" without total.
10. Two "History" views: Transfers → History tab and the History page "Transfers" chip, both listing finished transfers with different row designs and actions.
11. Accept error shows raw code in parentheses "(E_DISK_FULL)" — jargon for end users; same for PairDialog and Conflict errors.

---

## 7. Cross-cutting issues for this part
1. Three screens in this brief (Duplicates, Rules, Devices) have weak or no navigation entry — verify by clicking through; if confirmed, add tabs/links (e.g. Organize → "Rules", Clean up → "Duplicates", Transfer → "Computers").
2. "Undo" is spread over: PlanStatus **Undo…** (jumps to History + confirm), History **Undo** (confirm), junk **Undo** (no confirm), Apps dialog **Undo** (no confirm), toast "Undo" (clean-up). Different wording and confirmations.
3. Where removed files go differs per feature: Trash/Recycle Bin (duplicates default, apps default), `FilePorter Review/` inside scanned folder (duplicates), review folder on Desktop (apps/junk), set-aside holding folder (junk). The same phrase "review folder" means different places.
4. Platform behaviour: Undo from Trash is automatic only on macOS; Apps listing is macOS-only. Windows users get weaker undo and no Apps feature without clear in-UI explanation up front.
5. Error copy: `E_INTERNAL` mapped to "Something unexpected went wrong." in most places, but pair/conflict/accept dialogs print "(CODE)" to the user.

---

