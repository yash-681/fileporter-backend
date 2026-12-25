# FilePorter: elements the new design must hold

Written for: the designer making the new design sheet (and for you, to check it against).

This lists what each screen shows and which controls it needs, so you can give each its space. It is read from the code, not from a running app. Sizes are today's values, so use them as a guide. For what each button does, see [app-flow.md](app-flow.md).

**Scope.** Desktop app only (macOS, Windows). Items marked *prototype* exist only in the browser mock and need no space.

---

## 0. What to decide first

These screens exist in code but have no visible way in today. The new design must give each one a home.

| Screen | Today | Suggested home |
|---|---|---|
| Duplicates (3 tabs) | Redirects to a simpler view inside Organize | Tab inside Organize |
| Rules | No link anywhere | Tab inside Organize |
| Storage / space insights | Dev builds only | Tab inside Organize, or its own page |
| Nearby Devices | Reached only from Send step 2 | Fifth tab in Transfer |
| Suggestions (lightbulb popup) | Floating button | Keep, or fold into Clean |
| Startup items | *Prototype only* | Leave out for now |

**Two settings models need a clear cue.** Some settings save instantly (folder access, protected paths, junk reminder, file view size). The rest need **Save changes**. The design should show which is which.

---

## 1. App frame (always on screen)

| Element | Contents | Size today |
|---|---|---|
| Window | Default 1440×900, minimum 1100×700. Dark themes only | – |
| Top bar | Logo + "FilePorter" · 5 tabs: **Clean · Apps · Organize · Transfer · History** · one **Settings** icon | 56 px tall |
| Transfer badge | Number of waiting incoming requests plus new nearby devices; shown only if above 0 | 18 px pill |
| Update banner (optional) | "FilePorter 0.2.3 is available (you have 0.2.2)", release notes, **Restart to update**, **Later** | 1–3 lines, under the top bar |
| Page heading | Title + one-line subtitle. Clean and Apps draw their own | ~90 px for Organize |
| Content area | Scrolls. Padding 20/26 px, 90 px extra at the bottom | – |
| Toasts | Bottom-right, up to ~3 stacked, one line title, optional detail and an **Undo** link, 5–8 s | 280–380 px wide |
| Suggestions button | Round 44 px lightbulb with a count badge, bottom-right | Must not collide with toasts |
| Dialogs | Dim backdrop, one at a time | 480 px (unsaved), 520 px (standard), 720 px (wide) |

**Dialogs the shell needs:** Save your changes? · Clean-up (see §3) · Remove apps (§4) · Undo confirm (§7) · Pair a computer (§6) · File already exists (§6) · Cancel this transfer? · Rule delete confirm.

---

## 2. Shared building blocks

Design these once and reuse them everywhere.

| Block | Variants / rules |
|---|---|
| Buttons | Primary (one per screen), secondary, danger (red, e.g. Move to Trash), text link, small, icon-only. Disabled state should **say why** (tooltip or line) |
| Status colour | Green = done · amber = warning/partial/skipped · red = failed/danger · blue = info · grey = neutral/undone · accent = primary action |
| Pills / chips | 11 transfer states (Queued, Connecting, Waiting for approval, Transferring, Verifying, Paused, Reconnecting…, Completed, Failed, Cancelled, Declined) · 8 history states (In progress, Done, Partly done, Failed, Cancelled, Undone, Completed, Declined) · file flags (Large, Cloud file, Link, Keep, Duplicate, To organise, Review first) |
| Evidence dot | **Filled** = FilePorter has proof (identical copy, temporary). **Hollow** = a hint, you decide. Needs a legend |
| Tri-state checkbox | Category rows and "select all" |
| File row | Checkbox · icon or thumbnail · name (truncates) · path (truncates) · size · date · optional flag/reason. Three densities: **Small** (list) · **Medium** · **Large** (cards) |
| Progress | Bar, determinate and indeterminate; text such as "340 of 842 files · 40%" |
| Selection bar | Sticky bottom bar: "23 items selected · 1.2 GB" + Clear + primary action |
| Banners | Info, warning, error, success; icon + text + optional small button; dismissible |
| Empty / error / loading | Each screen needs all three. Skeleton rows for loading |
| Switch, radio cards, segmented control, select, number input, textarea, search box | Used heavily in Settings |
| Tooltip / info popover | Long explanations (e.g. why an app is blocked) |
| Group card | Collapsible, with header meta and a ⋯ menu (Duplicates, Rules) |
| Key-cap | Shortcut display |

**Text rules to keep:** sizes use decimal units (KB, MB, GB) with one decimal under 10; "Trash" becomes "Recycle Bin" on Windows; "Finder" becomes "File Explorer".

**File-type colours** (7): Documents, Images, Videos, Audio, Archives, Code, Other. Used in bars, chips and the type filter.

---

## 3. Clean (tab 1)

### 3a. Clean landing
**Purpose:** one focal screen. Animation, total reclaimable space, one button.

| Region | Contents |
|---|---|
| Hero (top, ~45% height, max 480 px) | Animated scene tinted with the accent. No text inside |
| Headline | **"14.6 GB found"** (30 px) |
| Sub line | "1,284 items in 7 categories" · link **Scan again** |
| Primary button | **Review results** |
| Breakdown line | Up to 3 links: "9.8 GB large files · 3.1 GB duplicates · 1.7 GB unnecessary files". Each opens Review on that group |
| Notes (optional) | "Couldn't scan Documents, Downloads. The results below don't include them." |
| Tidy block (optional) | "About 2.4 GB of rebuildable junk has piled up. Review it" · **Optimize** with its steps and summary · **Free up space now** link and its result line · "3 junk locations may be out of date" |
| Footer, one line | "Macintosh HD · 292 GB available of 994 GB · Last scanned 2 hours ago · Junk measured 5 minutes ago · Updating…" + **Cancel** |

**States (headline and button change):** loading (skeleton) · scanning ("Scanning your computer…", folder, file count, optional progress bar, **Stop scanning**) · never scanned ("Find space you can free up", **Choose what to scan**) · nothing found ("Your computer has room to breathe") · error ("We couldn't finish the scan", **Try again**, **Check access in Settings**) · preparing ("Preparing your review…", rotating caption).

### 3b. Ready to clean (review)
**Purpose:** list everything found, grouped by why it can go. Select, then Clean up.

| Region | Contents |
|---|---|
| Header | "Ready to clean" · "1.2 GB selected of 14.6 GB found." · close **X** |
| Banners | Up to 3 recent junk notices with **Undo** and **Delete now** · warnings · "haven't been checked for identical copies" + **Scan again** |
| Category list (primary) | Up to 9 accordion rows (below) |
| Footer hint | Legend for the filled and hollow dot |
| Selection bar (sticky) | "23 items selected · 1.2 GB would be freed" · **Clear selection** · **Clean up · 1.2 GB** |
| Details drawer (right, 320 px) | Preview, name, kind, Location, Measured, Modified/Last used, What happens, Note (with tag chips), "Why it can go / Why it's listed", **Select for clean up**, **Show in Finder**, **Not now** |

Plan about 1180 px wide when the drawer is open (860 px list + 320 px drawer).

**Category row:** checkbox · icon · title and "x/y selected" · one-line description · size ("412 MB / 1.1 GB" when partly selected) · chevron.

| # | Category | Preselected |
|---|---|---|
| 1 | Duplicate files | Yes |
| 2 | Temporary files | Yes |
| 3 | Developer files | Cache/build only |
| 4 | System junk | Yes |
| 5 | Leftovers from removed apps | No |
| 6 | System-wide junk (asks for password, can't be undone) | No |
| 7 | Installers | No |
| 8 | Large files (over 500 MB) | No |
| 9 | Old files (over a year) | No |

**File row** (46 px, one line): checkbox · icon · name + folder · evidence dot + reason · size · when · "Not now" eye icon. Shows 60 at a time ("Show 60 more of 1,240"). Counts run from 5 up to thousands.

**States:** skeleton (5 rows) · scanning · error · never scanned · empty ("You're all clear").

### 3c. Clean-up dialog (480 px)
Top to bottom:
1. Title "Clean up 23 items?"
2. Lead "**1.2 GB will be freed.** Nothing is deleted permanently yet."
3. "What will be cleaned up" list, up to 40 rows (icon, name, size), then "and 212 more items". Junk shows as groups ("Browser caches · 14 items")
4. Checking status (spinner) while the preview builds
5. Notices: not proven unnecessary · open app blocking (with an **i** panel listing app, location, size) · tool will run, can't undo · system-wide junk needs password · items changed since scan · online-only files left out · name clash + "Replace" checkbox · preview expired + **Preview again** · error + **Try again**
6. **Three method cards:** Move to the Trash · Move to a review folder · Zip into an archive (disabled for junk-only, with a reason)
7. Zip name field (zip only)
8. Footer: **Cancel** · main button ("Move 23 items to the Trash · 1.2 GB", red for Trash)

**After the first click:** an amber box "Please confirm" with a sentence naming the exact result, then **Go back** and **Yes, clean up · 1.2 GB**.
**Running:** "Cleaning up · step 2 of 3 · 340 of 1,200", progress bar, **Stop**.
**Result:** done = dialog closes and a toast ("Cleaned up 23 items · 1.2 GB", **Undo**). Partly done, Couldn't clean up and Stopped = result view with counts, notes, **Open History**, **Close**.

---

## 4. Apps (tab 2)

**Purpose:** remove apps together with their leftover files. macOS only for now. Windows is a to-do.

| Region | Contents |
|---|---|
| Header | "Apps" · "Uninstall apps you no longer use, along with the files they leave behind." |
| Tools row | Search (about half the width) · Sort select (App size, Name, Last used, Installed) · direction button |
| Section head | "Installed apps · 142 apps · 38.20 GB" · hint "Removing an app also finds its leftover files" |
| List (primary, scrolls, 30–200 rows) | App rows |
| Selection bar (sticky) | Up to 4 stacked icons + "+N" · "3 apps · 4.6 GB" · **Also remove data / Keep data** · **Clear selection** · **Remove 3** |
| Footer note | "N system apps are not shown." |

**App row:** icon (40 px, real PNG, letter tile fallback) · name · meta "14.2.1 · 1.84 GB · last used 3 weeks ago" (adds "· open now" when running) · when selected "Removes 2.1 GB · 340 MB more to review" · chevron · checkbox.
**Expanded:** "Files that would be removed". Each file row has a checkbox (when selected), kind (Caches, Preferences, Application Support, Logs, Containers), path, **Review first** badge (amber, not pre-ticked), and size.

**Remove dialog (3 phases):**
- **Confirm:** "Remove 3 apps?" · per-app list (icon, name, "5 items", size) · note about kept or removed settings data · "Move them to" select (Trash or a review folder on the Desktop) · status lines (checking, error, nothing removable, files in use by open apps) · **Cancel** · red **Move 3 to Trash · 4.6 GB**
- **Working:** "Removing 3 apps…" with a spinner (no cancel)
- **Result:** "Removed 3 apps" · size moved · per-app red notes ("Slack is open…") · **Undo** · **Done**

**States:** loading (5 skeleton rows, takes up to ~17 s on first load) · error · unsupported OS · empty · no search match.

---

## 5. Organize (tab 3)

Header: breadcrumb "FilePorter › Clean up", title "Clean up", subtitle "Find duplicates, large files and files to organise. Nothing changes until you approve it."

### 5a. Scope gate (first screen)
- Title "What do you want to clean up?" with two large cards: **Entire computer** and **A folder**
- After choosing, a slim scope bar: **← Clean up** · scope menu (Entire computer or folder name; popover lists authorised folders, **Choose another folder…**, **Start over**) · folder path trail, or a **Location** select ("Desktop · 12,431 files")
- Body states: checking access · folder no longer authorised (**Choose again**) · nothing indexed · none authorised · indexing (folder, counts, progress bar, **Cancel**) · failed or cancelled (**Index {folder}**)

### 5b. Scan / files tab
| Region | Contents |
|---|---|
| Folder bar | "Scanned 5 min ago · 12,431 files · 38.20 GB" · status mark (Out of date, Last scan failed…) · search · Sort (Name, Type, Size, Date modified, Location, Largest first) · **Filters** (+count) · View size (Small, Medium, Large) · **Rescan** |
| Filter panel (collapsible) | File size min/max · Date after/before · Include hidden files · **Reset**, **Done** |
| Chip row | **All files · To organise · Duplicates · Large** (each with a count) · Type select (7 kinds) |
| Context banner | Only when a chip is on: title, count and size, destination folders for To organise, **Apply changes**, **Clear filter** |
| File list (primary, 70–80% of height) | Table: checkbox · Name · Location · Size · Modified · Flags (or "Moves to") · ⓘ. Large view uses cards. 50 rows per page |
| Selection bar | "14 selected · 186 MB" · action select (Trash / review folder / zip) · archive name · **Preview…** · **Clear** |
| Detail card | Preview, type, size, created, modified, location, permissions |
| Notices | Error with code chip, stale scan, skipped locations (cloud, protected) |

**Empty states:** No files match · No large files · No duplicate files · Nothing to organise · Empty folder · All protected.

### 5c. Plan card (shared by every Organize screen)
Title (e.g. "Move 842 files into category folders") · facts (count, size, destination, "2 name conflicts", "Valid for 9 min") · note ("Will move to Trash. Nothing has changed yet.") · rows (thumbnail, name, source path, destination, conflict badge, size; 50 per page) · replace-confirm checkbox · **Cancel** and primary or red action.
**Status strip:** checking · running (phase, "340 of 842 files", %, **Cancel**) · done (**Undo…**, **History**) · partly done · cancelled · failed (**Try again**) · stale/expired errors with **Preview again**.

### 5d. Duplicates (3 tabs)
Tab strip + ⓘ About popover. All three tabs share a **recovery summary card** (big figure "1.84 GB — Potential space recovery", a meter, stats line, actions).
- **Duplicate files:** toolbar (Look in · Copy to keep · Filters popover · View size · **Check for duplicates**) · progress strip · hidden-groups row · group cards ("3 copies · 12.4 MB each · keeping 1 · 24.8 MB reclaimable", status mark, details table with content hash, item rows with Remove/Keep) · actions **Select extra copies**, **Clear selection**, **Review for Trash…**, **Move to folder…**
- **Rebuildable folders:** flat list (name, project, "Rebuild with `npm install`", size, file count, ⓘ) · amber reinstall note · **Review N for removal…**
- **Duplicate folders:** set cards (name, "2 copies · 340 MB and 1,200 files each", reclaimable) · **Review N for removal…** · **Show more sets**

### 5e. Rules
- Banners: run progress (**Skip this folder**, **Stop**) · suggestions (**Review**, **Apply**) · delete confirm
- Toolbar: **＋ New rule** · "3 of 5 enabled · earlier rules win…" · "If a name exists: Keep both" · **Change in Settings**
- Table (1–20 rows, drag to reorder): toggle · name + conditions · action · runs (Manually, When files change, Daily at 09:00) · last run · status pill · **Run** · ⋯ menu (Edit, Move up/down, Enable/Disable, Delete…)
- Editor panel, 4 steps: **Name** → **Which files** (name contains / starts with / extension / older than / larger than; match all or any) → **What to do** (Move to, Copy to, Rename using pattern; destination folder) → **When to run**. **Cancel**, **Save rule**
- Empty: "No rules yet" + **Create your first rule**

### 5f. Storage (space insights)
- **Storage card (≈55% of the page):** two columns, ~40/60.
  - Left, "Local volumes": name, mount path, Total, Free, Available to you, Available for important use, Purgeable, APFS snapshots, Purgeable snapshots. There is no free/used bar today, so add one.
  - Right, "Indexed files": location tabs or select · "38.2 GB · 12,431 files" · stacked colour bar by file type with hover tooltip · legend of 7 types (size, count) · coverage line and **Index remaining locations**
- **Savings card:** lifetime space freed, duplicates removed, files organised, optional 8-week chart (Duplicates removed, Files cleaned up, Files organised) (~120 px tall)
- **Known storage locations:** rows (User caches, Xcode DerivedData, Simulator caches…) with "At least 4.2 GB · partial" and **Preview cleanup**

---

## 6. Transfer (tab 4)

**Tab bar:** **Send · Incoming (count) · Outgoing · History** (plus Devices, see §0).

### Send (6-step wizard)
Stepper: Choose files · Choose device · Receiver approval · Transfer · Verify · Done.
1. **What do you want to send?** Two tiles (**Choose files**, **Choose a folder**); once chosen: "24 items · 1.8 GB", file list, **Next: choose a computer →**
2. **Send to:** radio list of paired, online computers (OS icon, online dot, name, OS, "Paired · online"); empty state with **Nearby Devices**; **Back** · **Send to Studio iMac**
3. **Live panel:** status pill · heading · % · route "This computer → Studio iMac" · progress bar · "1.1 GB of 1.8 GB · 14 of 24 files · 48 MB/s · about 3 min left" · current file · paused / resume-error notes · **Resume**, **Retry from start**, **Cancel**
4. **Done banner:** sent / declined / cancelled / failed · **Send again**, **New transfer**, **View transfers**

### Incoming
Request card per sender: "Studio iMac wants to send 24 files" · "1.8 GB · Studio iMac → This computer" · file list · **Save to** select · **Decline** · **Accept**. Below: "Arriving now" rows. Empty: "No incoming requests".

### Outgoing / History
- **Row:** file icon · title + status pill (+ **Verified**) · "This computer → Studio iMac · 48 files · 1.8 GB · time" · actions (**Resume**, **Retry**, **Cancel**) · progress strip · expandable file list (100 per page).
- **History tab:** search + filter (All, Completed, Failed, Declined, Cancelled), 50 per page.

### Devices (Nearby Devices)
Two columns (~62/38): **Nearby computers** (radar, "Searching for devices…", **Search again**, device cards with OS icon, name, status pill, Details, **Pair**) · side: **Add a computer manually** (host, port, **Add device**) and **This computer** (name, address, **Copy**). Full-width **Paired computers**: cards (name, OS, last seen, **Online/Offline**, Details, **Forget**, **Send files**) and "2 of 3 online".

### Dialogs
**Pair:** "Pair with {device}", a 6-digit code in large mono type, "Code expires in 42 seconds", **Decline/Cancel**, **Codes match**.
**File already exists:** file name, incoming and existing sizes, action select (Keep both / Replace / Skip), confirm checkboxes, **Continue**.

---

## 7. History (tab 5)

| Region | Contents |
|---|---|
| Header | "History" + retention line ("Kept for 90 days; older entries stay listed but can't be undone.") |
| Notice (dismissible) | "Undo stopped", "Partly undone", "Couldn't undo"… |
| Tools row | Search (~40%) · chips **All · Clean up · Organize · Transfers · Scans** |
| List | Grouped by day (Today, Yesterday, "Monday 8 December"). Row ≈ 52–56 px: type icon · title + detail ("23 files · 1.2 GB moved to the Trash · 2 failed") · time · chevron · right end = **Undo**, progress + **Stop**, "Can't undo" (with reason), or a status label |
| Expanded row | Reason line · chips "23 done · 2 skipped · 3 failed" · select-to-put-back bar (**Put back selected**) · file list (thumbnail, name, from → to path, size, status), 100 per page |
| List footer | **Show older activity** |
| Page footer | **Junk clean-ups** list (kind, items, status, time, "1.4 GB set aside · 220 MB freed · undo until 1/1/2027", **Undo**) with the **Optimize** control · **Clear old undo details** (collapsed: "Older than [90] days", **Clear**) |
| Undo dialog (440 px) | "Undo "Cleaned up 23 items"?" · **Keep it** · **Undo** |

**States:** loading (skeleton) · error ("Couldn't load your history") · empty ("No history yet") · no match ("No matching activity", **Clear filters**).

---

## 8. Settings (gear icon)

The new sheet shows a settings layout that does not match ours. Ours has **6 sections** in a left list (arrow keys move through them), with a heading "Settings". A bar appears at the bottom only when something is unsaved.

**Bottom bar:** "You have unsaved changes" (+ problem text) · **Discard** · **Save changes**. Leaving with unsaved changes opens "Save your changes?" (**Cancel**, **Discard changes**, **Save changes**).

### 8.1 General
| Item | Control |
|---|---|
| Computer name | Text, max 63. Error "Enter a name for this computer." |
| When a file name already exists | Select: Keep both · Skip the file · Replace (asks first) |
| Keep undo history for | Select: 30 days · 90 days · 6 months · 1 year · Forever |
| What FilePorter has done for you | Read-only lifetime stats |
| At a glance | Read-only: **Manage** link, last scan, paired computers (n online), free space for up to 3 folders |

### 8.2 Folder access *(applies immediately)*
| Item | Control |
|---|---|
| Intro note | "FilePorter can only look at folders you've allowed… Removing access never deletes or moves any files." |
| Allowed folders | Rows: name, path, pill **Allowed / Not reachable**, **Remove access** (disabled while scanning) |
| Missing standard folders | Rows (Desktop, Documents…) with **Allow access** |
| Add a folder | **Add a folder…** |
| Protected files and folders | List (icon, path, added date or "Not found") + **Remove** · **Add folder** · **Add file** · text box "Drop a file or folder here, or paste its full path" + **Protect** · drag-and-drop onto the list · notes ("Applies to junk, leftover-app and system cleanups", "list is full") |
| Reminders | Switch **Remind me when junk piles up** (off by default) |
| Computer permissions | **Allow home folder…** (shows "Allowed"); **Full Disk Access** (macOS) / **Controlled folder access** (Windows) as status text. Add an **Open System Settings** button, which does not exist today |

### 8.3 Appearance
| Item | Control |
|---|---|
| Theme | 7 preview cards, 5 swatches each: Graphite Dark (default) · Midnight Blue · Aurora Purple · Emerald Dark · Cyber Cyan · Vice City – Neon Nights · Crimson Noir – Red Edition. Applied app-wide on Save |
| Show file locations as | Friendly labels (Downloads › Work) · Shortened path · Full path |
| File view size | Small · Medium · Large (instant) |

### 8.4 Scanning & exclusions
| Item | Control |
|---|---|
| Watch folders for changes | Switch |
| Remove duplicates by | Select: Moving to the Trash · Moving to a review folder |
| Dismissed suggestions | **Show them again** (instant), with result message |
| Never check these folders | Textarea, one per line |
| Never check these names | Textarea, wildcards allowed |
| File categories (collapsed) | One text field per category (Documents, Images, …; comma-separated extensions) + **Reset to built-in categories** |

### 8.5 Transfers
| Item | Control |
|---|---|
| Visible to nearby computers | Switch |
| Stay awake during transfers | Switch (only if the system supports it) |
| Upload speed limit | Number, MB/s, blank = none |
| Save received files to | Select: Downloads (default) + granted folders |

### 8.6 About
| Item | Control |
|---|---|
| Version, build, OS | Read-only |
| Updates | **Check for updates** (pill "Up to date") · when found: "Version X is available" + **Restart to update** |
| Keyboard shortcuts | Read-only list: ⌘/Ctrl+O choose folder · +F search · +Z undo latest · +Delete clean/remove selection · Esc |
| Copy diagnostics | Button + result message |
| Connection and system details (collapsed) | Contract, protocol, database ready, command count, "Removed files go to", "Show files in", feature list |

**Not in the app (don't design them):** reset all settings, export data, clear app cache, privacy or telemetry switches, language, launch at login. Tell me if you want any of these added.

**Settings building blocks:** group (heading + hint + rows) · row (title and hint on the left, control on the right, optional inline error) · switch (40×24) · segmented control · radio theme cards · status text (ok/warn/err/mute) · collapsed "Advanced" group.

---

## 9. Design tokens to keep or restyle

- **7 dark themes**, no light theme. Switched by one attribute on the page root.
- **Colour roles:** background, window, surface (3 levels), sunken, raised, line (2 levels), ink (3 levels), accent (+ on-accent, background, dim), status pairs (ok, warn, err, info), 8 file-type colours.
- **Shape:** card radius 10 px, control radius 8 px, dialog radius 14 px, primary button fully round, chips 20 px, card padding 16 px, list row height 46 px.
- **Type:** system font stack, root 14 px; common sizes 11 (pills), 12, 13 (default), 14, 17 (dialog title), 20 (page title), 26 (dashboard value), 30 (large figures, pairing code). Weights 400–700.
- **Motion:** page change 220–240 ms, hover 150 ms; everything off when reduced motion is requested.
- **Icons:** line icons (Lucide), 13–18 px, stroke ~1.8.
