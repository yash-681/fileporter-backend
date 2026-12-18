# FilePorter Backend: Implementation Plan

Owner: Developer 1 (Rust core, Tauri commands, filesystem, sharing, security)
Sources: *FileFlow Developer 1 – Backend & Core Plan* (docx) and *FilePorter_Prototype.html* (clickable UI with per-screen command notes).
The docx calls the product **FileFlow** and the prototype calls it **FilePorter**. This plan uses FilePorter, the name on the prototype and this repo.

---

## 0. Status (18 Dec 2026)

This is the **day-1 proposal**, written 12 Dec before a line of code existed. It's kept as-is below for the historical record of what was planned and why — command names, the data model and the technical-decision table have since evolved in the real code, sometimes a lot (e.g. Duplicates is now a filter on a unified "Clean up" screen, not its own `duplicates_*` command family as §4 proposed). **For the current, accurate state of the backend, use these instead of this document:**

- `docs/contracts/commands.md` + `docs/contracts/CHANGELOG.md` — the real, living command list and contract version (now `0.15.0`, not the "first pass" in §4 below).
- `docs/mole-integration.html` — the implementation-status tracker, including the 16 Dec frontend/backend handoff backlog (B-1…B-20) and what's still open.
- `docs/backend-architecture.html` — known bugs/perf issues found after the fact and their fix status.

**Milestones 0–8** (§8 below) are all done: contracts, foundation, scan, plan/apply/journal + undo, duplicates/categories, rules, discovery/pairing, the transfer engine, and cross-platform hardening (Unicode NFC/NFD, `\\?\` long paths, reserved names, case-only renames, single-instance lock, etc. — see `docs/backend-architecture.html` for the full bug list and fixes). Windows-specific code is compile-checked on every change (`scripts/check-windows.sh`, cross-compiled from macOS) but, absent real Windows hardware in this environment, has not been run there; that's flagged everywhere it matters rather than silently assumed.

**Milestone 9 (P1, "after P0 only")** is partial: resumable transfers and folder monitoring shipped already (ahead of this plan's original "later" framing). Still not built, and why:
- **Storage Analytics / computer-wide disk stats (B-5):** intentionally locked for the next release by product decision, independent of backend readiness — see `docs/frontend/handoff-2026-12-16.md`.
- **Persistent cross-folder index (B-6)** and **computer-wide Opportunities (B-12, which depends on B-6):** genuinely not started — a background indexing subsystem (incremental watcher-driven updates, reconciliation after missed events, `scope: allFolders` on every read command) is a real multi-week feature, not a small gap; deferred rather than rushed.
- PDF/PPT text extraction, "similar files", QR pairing: not started, not currently requested by the frontend backlog either.

**§11 "Decisions needed from you / Developer 2"**, resolved in practice by what was actually built:
1. Naming: prototype-style `domain_verb` (§4's proposal), not the docx names.
2. Repo: **not** a monorepo — three separate repos (`fileporter-backend`, `fileporter-frontend`, `fileporter-website`).
3. Default duplicate action: neither is hardcoded — the user picks Trash or "move to review folder" per action, each time.
4. Distribution: direct download (GitHub Releases), not sandboxed/Mac App Store. Not code-signed yet (planned if the app gains traction); a Microsoft Store listing is in progress for Windows. See `docs/launch-setup.html`.
5. Path display mode default: **Friendly**.
6. Undo window: **indefinite** — undo stays offered as long as the affected files are still exactly where the operation left them (same size + mtime), with no time-based expiry.

---

## 1. What we're building

A local-first desktop app for **macOS and Windows** that does two things:

1. **Organises files safely.** It scans a folder the user picks, then categorises by type, finds exact duplicates and applies folder rules. Every change follows preview → confirm → apply → history → undo.
2. **Moves files between nearby computers.** It discovers devices on the LAN, pairs them with a 6-digit code, and sends files over an encrypted channel. The receiver must approve, and the receiver checks every file's integrity.

None of this needs the cloud. The backend is a **Rust core behind Tauri v2 commands and events**. Developer 2 builds the UI against the contract we agree in `/docs/contracts`.

### Screens in the prototype and what they need from the backend (P0)

| Screen | Backend capability |
|---|---|
| Overview | `history_list(limit)`, trusted-device count, last scan summary |
| Scan & Organize | folder grant + scan with progress/cancel, file list (sort/filter/search) |
| Categories | category summary, `categorize_preview` → plan → apply → undo |
| Duplicates | duplicate groups (size prefilter + hash), trash or move-to-review, partial success (`E_FILE_IN_USE`) |
| Folder Rules | rule CRUD, rule preview (0..N matches), apply |
| History & Undo | operation journal, per-file detail, undo with safety check (`E_UNDO_UNAVAILABLE`) |
| Nearby Devices | discovery (trusted / new / unavailable), pairing with code comparison, incoming pair request, forget, firewall-blocked state |
| Send Files | 6-step wizard: choose → device → receiver approval → transfer → verify → done |
| Transfers & Inbox | incoming request, save location, conflict choice (keep both / replace / skip, apply-to-all), history |
| Settings | settings get/set, granted folders, device name/visibility, `platform_capabilities()` |

The prototype hides P1 screens (Storage, AI Suggestions, Document Search, QR Pairing). Leave them out of P0.

---

## 2. Technical decisions (proposed)

| Concern | Choice | Why |
|---|---|---|
| App shell | **Tauri v2** | Required by the plan. Its capability/permission system limits what the webview can call. |
| Async runtime | **tokio** (Tauri's own) | One runtime for FS jobs and networking |
| Cancellation | `tokio_util::sync::CancellationToken` in a registry keyed by `operationId` / `transferId` | Every long job can be cancelled the same way |
| DTOs / TS types | `serde` with `#[serde(rename_all = "camelCase")]` + **ts-rs** to generate `.ts` types | Rust is the single source of truth, so frontend types can't drift |
| Database | **SQLite via `rusqlite` (bundled)** + `rusqlite_migration`, used on a dedicated blocking thread/pool | No system dependency, same on both OSes, simple |
| Logging | `tracing` + `tracing-subscriber` + `tracing-appender` (rolling file in app log dir) | Paths/filenames redacted by default |
| Directory walk | `walkdir` (`follow_links(false)`) | Predictable; symlinks recorded, not followed |
| Content hash | **BLAKE3** (`blake3` crate, streaming) | Cryptographic and fast. Used for duplicates and transfer integrity. |
| Trash | `trash` crate, plus a macOS-specific path (see §6) | Native Recycle Bin / Trash |
| Discovery | **mDNS/DNS-SD** via `mdns-sd`, service `_fileporter._tcp` | Standard and serverless. Manual IP entry as fallback. |
| Transport | **TCP + TLS 1.3** via `tokio-rustls`, mutual auth with per-device self-signed certs (`rcgen`) | Established protocol, no custom crypto, simpler firewall story than QUIC |
| Pairing | Short-authentication-string comparison: 6-digit code derived from TLS **exported keying material** (RFC 5705) of the session | Matches the prototype's "compare the code on both screens" flow. Discovery alone is never trusted. |
| Identity key storage | `keyring` crate (macOS Keychain / Windows Credential Manager) | The private key never sits in a plain file |
| Wire messages | Length-prefixed frames, `serde` + `postcard`; raw byte chunks for file data | Small, versioned, easy to fuzz |
| Errors | `thiserror` in crates → one `AppError { code, message, retryable, details? }` at the command boundary | Matches the contract in the docx |
| Testing | `cargo test`, `tempfile`, `insta` (fixture snapshots), loopback transfer tests, `cargo-fuzz` for the frame decoder | — |
| CI | GitHub Actions matrix: macOS + Windows (+ Linux for fast lint/test) | Definition of done requires both OSes |

---

## 3. Repository layout

```
fileporter-backend/
├─ Cargo.toml                 # workspace
├─ crates/
│  ├─ fp-core/                # DTOs, AppError + codes, IDs, Category, settings types (no IO)
│  ├─ fp-store/               # SQLite: migrations, repos (scans, files, plans, journal, rules, devices, transfers, settings)
│  ├─ fp-fs/                  # path guard, scanner, metadata, categoriser, hasher, duplicate finder, file ops, trash, platform adapters
│  ├─ fp-organize/            # planner (categorise/rules/duplicates → Plan), executor, journal, undo
│  └─ fp-net/                 # identity, discovery, pairing, protocol, transfer engine
├─ src-tauri/                 # app crate: commands, event emitter, state, job registry, capabilities
├─ docs/
│  ├─ IMPLEMENTATION_PLAN.md
│  └─ contracts/              # commands.md, events.md, errors.md, CHANGELOG.md
├─ fixtures/                  # sample success/failure JSON for every command + event
└─ bindings/                  # generated TS types (ts-rs) for Developer 2
```

The core crates stay **Tauri-free**, so they can be unit-tested and reused for the P2 mobile apps. Only `src-tauri` knows about Tauri.

**Open question:** does Developer 2's UI live in this repo (`ui/`) or in a separate one? Tauri builds are simplest as a monorepo. I recommend a monorepo with `ui/` owned by Developer 2.

---

## 4. Contract (Step 0): reconcile before writing features

The docx and the prototype name things differently. These have to be settled with Developer 2 first:

| Area | Docx | Prototype | Proposal |
|---|---|---|---|
| Commands | `files_scan`, `files_move`, `sharing_pair`, `sharing_send` | `files_scan`, `operation_apply`, `pair_request`, `transfer_send` | `domain_verb` with the prototype's domains: `files_*`, `operation_*`, `rules_*`, `history_*`, `devices_*`, `pair_*`, `transfer_*`, `settings_*` |
| Events | `scan-progress`, `transfer-progress` | `scan://progress`, `transfer://progress` | `domain://name` (allowed by Tauri v2 and groups well) |
| Bulk file ops | direct `files_move` / `files_copy` | plan → `operation_apply(planId)` | **Plan/apply for everything that mutates.** No direct mutation command reaches the UI (meets the "preview before destructive action" rule). |

### Proposed P0 command list

```
app_ping()                                          → { version, os, protocolVersion }
platform_capabilities()                             → Capabilities
settings_get() / settings_set(patch)

folders_grant()        # opens native picker in backend → GrantedFolder
folders_list() / folders_revoke(folderId)

files_scan({ folderId, includeHidden })             → { scanId, operationId }
files_cancel(operationId)
files_list({ scanId, filter?, query?, sort?, cursor?, limit }) → Page<FileItem>
files_get_metadata(fileId)                          → FileDetail
files_reveal(fileId)                                # show in Finder/Explorer

categories_summary(scanId)                          → CategorySummary[]
categorize_preview({ scanId, destRoot?, conflictPolicy }) → Plan
duplicates_find(scanId)                             → { operationId }  (async; result via event)
duplicates_list(scanId)                             → DuplicateGroup[]
duplicates_preview({ fileIds, action: trash|moveToReview }) → Plan

rules_list() / rules_save(rule) / rules_delete(ruleId)
rules_preview({ ruleId, scanId })                   → Plan

operation_apply({ planId, confirmReplace? })        → { operationId }
operation_cancel(operationId)
history_list({ limit, cursor? })                    → Page<OperationSummary>
operation_detail(operationId)                       → OperationDetail (per-file outcomes)
operation_undo(operationId)                         → { operationId }  (undo is itself journaled)

devices_discover_start() / devices_discover_stop()
devices_list()                                      → Device[]
devices_add_manual({ host, port })                  # fallback when mDNS is blocked
devices_forget(deviceId)
pair_request(deviceId)                              → { pairingId, code }
pair_respond({ pairingId, accept })                 # incoming request + code match
pair_cancel(pairingId)

transfer_send({ deviceId, paths[] via picker token }) → { transferId }
transfer_cancel(transferId)
transfer_retry(transferId)
transfer_accept({ transferId, destFolderId }) / transfer_decline(transferId)
transfer_resolve_conflict({ transferId, itemId, choice: keepBoth|replace|skip, applyToAll })
transfers_list({ limit, cursor? })
```

### Events

```
scan://progress        { operationId, scanned, total?, currentDir? (redacted) }
scan://completed       { operationId, scanId, filesScanned, foldersScanned, elapsedMs }
op://progress          { operationId, phase, completed, total, currentItemId? }
op://completed         { operationId, status: completed|partial|cancelled|failed, summary }
device://found|lost|updated   { device }
pair://incoming        { pairingId, device, code }
pair://approved|rejected|timeout { pairingId, deviceId }
transfer://incoming    { transferId, from, items[], totalBytes }
transfer://state       { transferId, state: queued|connecting|awaitingApproval|transferring|verifying|completed|failed|cancelled|declined, error? }
transfer://progress    { transferId, deviceId, bytesSent, totalBytes, bytesPerSecond?, currentItem? }
transfer://conflict    { transferId, itemId, name, existing: { sizeBytes, modifiedAt } }
```

Progress events are throttled to about 10/s per job. Every event carries its `operationId` / `transferId`.

### Error codes (first pass)

| Code | Retryable | Source in prototype/docx |
|---|---|---|
| `E_PERMISSION_DENIED` | yes (after the user fixes OS permission) | Scan error state |
| `E_PATH_NOT_FOUND` | no | Scan |
| `E_PATH_NOT_ALLOWED` | no | Path guard (outside granted folders) |
| `E_FILE_IN_USE` | yes | Duplicates partial success |
| `E_DEST_UNAVAILABLE` | yes | Disconnected drive |
| `E_CONFLICT` | no (needs a user choice) | Collisions |
| `E_UNDO_UNAVAILABLE` | no | History: files changed since |
| `E_CANCELLED` | yes | All jobs |
| `E_DISK_FULL` | yes | Copy/transfer |
| `E_DISCOVERY_BLOCKED` | yes | Devices firewall state |
| `E_NOT_PAIRED` / `E_PAIRING_FAILED` | no / yes | Pairing |
| `E_PEER_DISCONNECTED` | yes | Transfer failed at 62% |
| `E_TRANSFER_DECLINED` | no | Receiver declined |
| `E_INTEGRITY_FAILED` | yes | Transfers history |
| `E_PROTOCOL_MISMATCH` | no | Version skew |
| `E_INTERNAL` | no | Fallback |

Messages are user-safe. Raw OS paths and OS error text go only in `details` (debug builds) and in the redacted log.

---

## 5. Data model (SQLite, P0)

```
granted_folders(id, path, display_name, granted_at, revoked_at)
scans(id, folder_id, started_at, finished_at, status, files, folders, bytes)
files(id, scan_id, rel_path, name, ext, size, created_at, modified_at, kind, is_symlink, is_placeholder, hash?, hash_at?)
plans(id, kind, created_at, expires_at, status, payload_json)       -- what the user previewed
operations(id, plan_id, kind, title, started_at, finished_at, status, undo_of?, undoable)
journal(id, operation_id, seq, action, src_path, dst_path, size, mtime, hash?, status, error_code?)  -- written BEFORE each mutation
rules(id, name, enabled, condition_json, action_json, order)
devices(id, name, os, fingerprint, trusted_at, last_seen, last_addr)
transfers(id, direction, device_id, state, total_bytes, created_at, finished_at, verified, error_code?)
transfer_items(id, transfer_id, rel_path, size, hash?, state)
settings(key, value_json)
```

The UI only sees opaque IDs (`fileId`, `planId`, …). Absolute paths stay in backend records and are shown according to the user's *path display mode* setting.

---

## 6. Safety design (non-negotiable rules)

- **Path guard.** Every path the backend touches must be canonicalised and sit inside a granted folder (or a transfer destination the user chose). The UI never sends raw paths for mutation. It sends IDs, and folders come from a picker that the backend opens.
- **Plan → apply.** The planner produces a concrete list of `(action, src, dst)`, collisions included, and stores it as a plan. `operation_apply` executes exactly that plan, and only if the files still match (size + mtime) what was previewed.
- **Journal first.** A journal row (`status=pending`) is written before each file mutation and updated after, so a crash leaves a recoverable record. On startup we reconcile pending rows.
- **Never silently overwrite.** Collision policies are `keepBoth` (default, adds a ` (2)` suffix), `skip`, and `replace`, which needs explicit `confirmReplace`. A replaced file goes to Trash, never gets deleted outright, so the replace can be undone.
- **Cross-volume move** = copy to a temp file in the destination → fsync → verify size (and hash for small files or on request) → atomic rename → remove the source.
- **Undo** is offered only if every affected file is still where we left it (same size + mtime). Otherwise the result is `E_UNDO_UNAVAILABLE` with the reason, as in the prototype's history entries. Undo is itself an operation in the journal.
- **Trash undo on macOS.** The `trash` crate can restore on Windows but not on macOS. On macOS, call `NSFileManager trashItemAtURL:resultingItemURL:` (via `objc2`) and journal the resulting URL so undo can move it back. Alternatively use the prototype's "move to review folder" action.
- **Symlinks** are recorded and never followed or hashed through. Walk depth is capped so loops can't hang a scan.
- **Cloud placeholders** (iCloud dataless files, OneDrive `RECALL_ON_DATA_ACCESS`) are flagged and **not hashed or read**, which would trigger downloads. They are excluded from duplicates by default.
- **Telemetry/logs** contain no file contents, filenames or absolute paths by default.

---

## 7. Sharing protocol design

1. **Identity.** On first run, generate an ECDSA P-256 / Ed25519 keypair and a self-signed cert (`rcgen`) and store the key in the OS keychain. `deviceId` = SHA-256 fingerprint of the cert.
2. **Discovery.** Advertise `_fileporter._tcp` with TXT `{ id, name, os, proto }`. Discovery output is a *hint* only. Devices go `new → trusted` only after pairing, and become `unavailable` after a missed-heartbeat timeout.
3. **Pairing.** Open TLS 1.3 with client auth. Both sides accept any cert *for this session only*. Derive `code = 6 digits from TLS exporter("fileporter-pair", 32 bytes)`. Both UIs show the code; each user confirms a match (`pair_respond`). When both accept, each side stores the peer fingerprint as trusted. A man-in-the-middle would produce different exporter values on the two sides, so the codes wouldn't match. There's a 60 s timeout and rate limiting on incoming requests.
4. **Sessions after pairing.** Mutual TLS with **pinned fingerprints**. An unknown cert is rejected with `E_NOT_PAIRED`.
5. **Transfer flow.**
   - Sender sends a `Offer { transferId, items[{itemId, relPath, size}], totalBytes }` (folder structure kept as relative paths).
   - Receiver UI gets `transfer://incoming`. The user accepts and picks a destination, or declines (`E_TRANSFER_DECLINED`).
   - For each item, the receiver checks for a conflict and asks the UI if there is one (`transfer://conflict`). Then it streams to `name.fporter-part` while computing BLAKE3, reads the sender's trailer hash, compares, fsyncs and renames atomically. On mismatch: delete the partial file and re-request once, then fail with `E_INTEGRITY_FAILED`.
   - Cancel or disconnect: files that fully arrived stay, the in-progress partial is deleted (prototype copy). Retry starts from the beginning; resume is P1.
6. **Receiver path sanitising.** Reject absolute paths, `..`, drive letters, NUL/control characters and Windows reserved names (`CON`, `NUL`, `COM1`…). Map invalid characters, enforce length limits, and keep every write inside the chosen destination.
7. **Protocol versioning.** `Hello { protoVersion, appVersion }` comes first. A mismatch gives `E_PROTOCOL_MISMATCH`.

---

## 8. Milestones (follows the docx's steps, vertical slices first)

Rough sizing assumes one developer full time. Each milestone ends in a PR to `develop` with tests, fixtures and contract docs updated.

| # | Milestone | Deliverables | Done when | Est. |
|---|---|---|---|---|
| **0** | Contracts | `/docs/contracts/{commands,events,errors}.md`, `fixtures/*.json` for every command/event (success + failure), naming conflicts in §4 settled with Developer 2 | Developer 2 signs off and can build every P0 screen on fixtures | 3–4 d |
| **1** | Foundation | Workspace + crates, Tauri v2 app, `app_ping`, `AppError`, tracing to file, SQLite + migrations in app data dir, job registry + cancellation, ts-rs bindings export, CI on macOS + Windows | UI calls `app_ping`; DB initialises on both OSes; CI green | 3–4 d |
| **2** | Scan slice ✅ *first end-to-end* | `folders_grant/list/revoke`, `files_scan` + `scan://progress/completed`, `files_cancel`, `files_list` (paging/sort/filter/search), metadata, categoriser, path guard, permission-denied mapping | Scan screen works end to end on both OSes, including the Idle / Permission / Scanning / Results / Empty / Error / Cancelled states | 1 wk |
| **3** | File ops + plan/apply/journal | Planner core, executor with collisions, copy/move/rename/trash, cross-volume move, journal, `operation_apply/cancel`, `op://progress`, `history_list`, `operation_detail` | Categorise preview → apply → history works; crash-mid-apply test recovers | 1.5 wk |
| **4** | Duplicates + categories | `categories_summary`, `categorize_preview`, size-prefilter → partial hash (first 64 KB) → full BLAKE3, `duplicates_find/list/preview`, keep-oldest suggestion, `E_FILE_IN_USE` partial | Duplicates screen incl. partial success; 0 false positives in tests | 1 wk |
| **5** | Rules + undo | Rule model (name contains / extension / older than / size → move / copy / rename), `rules_*`, `rules_preview`, `operation_undo` with safety check, macOS trash restore | Rules and History screens complete; undo-unavailable case covered | 1 wk |
| **6** | Discovery + pairing | Identity + keychain, mDNS advertise/browse, device list/events, manual add, TLS pairing with SAS code, trust store, forget, firewall/blocked detection | Two machines (Mac↔Win) pair; MITM-style test (wrong cert) fails the code match | 1.5 wk |
| **7** | Transfer engine | Protocol frames, offer/accept/decline, folder structure, streaming + BLAKE3 verify, conflicts, cancel, retry, transfer history, path sanitising, frame fuzzing | Send/Receive/Inbox screens complete; loopback + Mac↔Win tests incl. disconnect at 50% | 2 wk |
| **8** | Hardening | Unicode/NFC-NFD names, long paths (`\\?\`), removable + disconnected drives, iCloud/OneDrive placeholders, permission denial, `platform_capabilities`, settings, signed builds (notarised macOS, signed Windows MSI/NSIS) | Compatibility notes + test matrix recorded in `/docs` | 1.5 wk |
| **9** | P1 (after P0 only) | PDF/PPT text extraction, optional classification, similar files, storage analytics, QR pairing, resumable transfers, folder monitoring | — | later |

**Total P0 ≈ 11–13 weeks** for one backend developer, with something working that Developer 2 can integrate every 1–2 weeks.

---

## 9. Testing strategy

- **Unit:** categoriser, rule matching, planner collision naming, path guard (escape attempts), receiver path sanitiser, error mapping, SAS code derivation.
- **Integration (tempdir):** scan with Unicode / hidden / symlink loops / unreadable dirs; apply → undo round-trips; crash-recovery from pending journal rows; cross-volume move (using a second temp mount in CI where possible).
- **Contract:** every fixture in `fixtures/` deserialises into the Rust DTO and re-serialises identically (insta snapshots), so a DTO change breaks CI until the fixtures are updated.
- **Network:** two in-process nodes on loopback for pair/send/cancel/disconnect/integrity failure (corrupt a chunk on purpose); fuzz the frame decoder.
- **Manual matrix (per release):** macOS 14/15 + Windows 10/11, external drive, iCloud Drive + OneDrive folders, firewall on/off, Mac↔Win transfers both ways.

---

## 10. Working agreements (from the docx)

- Branches: `feature/backend-scan`, `feature/backend-ops`, `feature/backend-duplicates`, `feature/backend-transfer`, … → PR into `develop`; `main` stays stable.
- Contract changes get their own PR, and Developer 2 is notified before merge. Breaking changes need agreement from both developers plus updated fixtures and TS types.
- Definition of done: callable via Tauri, observable through events, cancellable where it applies, tested on both OSes (or limitation recorded), no destructive action without confirmation.

---

## 11. Decisions needed from you / Developer 2

1. **Naming:** prototype-style command/event names (§4 proposal) or the docx names?
2. **Repo:** monorepo with `ui/`, or a separate frontend repo?
3. **Default duplicate action:** Trash or "move to review folder"? This affects how much undo needs on macOS.
4. **Distribution:** direct download (not sandboxed) or Mac App Store (sandboxed, so security-scoped bookmarks are needed for granted folders)?
5. **Path display mode** default (friendly / shortened / full). The prototype leaves this open.
6. **Undo window:** keep undo available indefinitely while files are untouched, or expire it after N days?
