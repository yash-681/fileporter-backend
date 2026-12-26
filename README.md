# FilePorter backend

Rust core and Tauri v2 command layer for FilePorter, a local-first desktop app for macOS and Windows that organises files safely and sends files between nearby computers.

- Plan: [docs/IMPLEMENTATION_PLAN.md](docs/IMPLEMENTATION_PLAN.md)
- Contract with the UI: [docs/contracts](docs/contracts) · fixtures in [fixtures](fixtures) · generated TS types in [bindings](bindings)

## How FilePorter is put together

| Repository | What it holds | Who can see it |
|---|---|---|
| `yash-681/fileporter-backend` | Rust core and the desktop app; builds every version | Private |
| `yash-681/fileporter-frontend` | The interface (React), branch `production` | Public |
| `yash-681/fileporter-website` | The website, download buttons, install commands, statistics | Private |
| [`yash-681/fileporter-releases`](https://github.com/yash-681/fileporter-releases) | Only the installers and update files of every version, no code | Public |

**Why a separate releases repository:** people download FilePorter, and installed copies look for updates, without signing in to GitHub. That needs a public place, while the code can stay private.

**How a version gets out:**

1. Raise the version in the backend (`Cargo.toml`, `Cargo.lock`, `src-tauri/tauri.conf.json`), and push `production` in both the frontend and the backend.
2. Push a tag such as `v0.4.0` in the backend. GitHub builds and signs the Mac and Windows installers and puts them in a release there.
3. In the backend, run `scripts/publish-release.sh v0.4.0`. It copies that release to `fileporter-releases` and makes it the latest. **Only now can anybody get it.**
4. The website's buttons, the install commands and the update check in the app all read the latest release in `fileporter-releases`, so nothing else has to be changed.

Versions up to 0.3.0 look for updates in `fileporter-backend`. Once that is private they no longer find any, so those people install the new version once from [fileporter.pages.dev](https://fileporter.pages.dev).

## Layout

| Path | What |
|---|---|
| `crates/fp-core` | DTOs, `AppError` + error codes, IDs, event names. No IO. Source of the TS bindings. |
| `crates/fp-store` | SQLite database (bundled), migrations, repositories |
| `crates/fp-fs` | Filesystem: scan, metadata, hashing, file ops, trash *(M2–4)* |
| `crates/fp-organize` | Plans, executor, journal, undo, rules *(M3–5)* |
| `crates/fp-net` | Discovery, pairing, transfer *(M6–7)* |
| `src-tauri` | Tauri app: commands, events, job registry, logging |
| `ui-dev` | Temporary front end for local testing: the clickable prototype wired to the backend, plus a raw command harness. Replaced by Developer 2's UI. |

## Prerequisites

- Rust stable (see `rust-toolchain.toml`), installed with [rustup](https://rustup.rs)
- macOS: Xcode Command Line Tools. Windows: Microsoft C++ Build Tools and WebView2 (preinstalled on Windows 11).
- Tauri CLI for running the app: `cargo install tauri-cli --version "^2" --locked`

## Local testing with the prototype

Until Developer 2's UI exists, the app loads the clickable prototype from `ui-dev/`:

| File | Role |
|---|---|
| `ui-dev/index.html` | Prototype markup and styles (from `FilePorter_Prototype.html`) |
| `ui-dev/prototype.js` | Prototype script, **unchanged** from the original |
| `ui-dev/live.js` | Adapter that runs after it and replaces mock functions with backend calls for what exists so far |
| `ui-dev/harness.html` | Raw command/event harness (linked from the top bar as "Backend harness") |

Each screen's header says whether it's **Live backend**, **Partly live** or **Sample data**, and the screen notes panel explains what's wired. Today, scanning (folder picker, progress, cancel, results, search, sort, filter), category counts, path display mode, folder access, device name, platform capabilities and **sharing** (Nearby Devices, Send Files, Transfers & Inbox) are live. Applying changes, duplicates, rules and history still use sample data, and any "apply" button says so instead of pretending to change files.

### Testing sharing on one computer

Run a second, independent instance (its own identity, database and logs) next to the normal one:

```bash
cargo run -p fileporter
```

```bash
FILEPORTER_DATA_DIR=/tmp/fileporter-2 FILEPORTER_PORT=47801 ./target/debug/fileporter
```

Rename the second one in Settings so the two are easy to tell apart. Each finds the other in Nearby Devices within a few seconds. Pair (approve the code in **both** windows), then send from Send Files and accept in the other window's Transfers & Inbox. Received files go to Downloads unless you pick a granted folder. Between two real computers, the same steps work on the same network; if macOS asks whether FilePorter may accept incoming connections, allow it. If discovery is blocked, use "Add a computer by address" with the IP shown on the other computer.

To refresh the prototype after Developer 2 updates it, re-extract its `<script>` into `prototype.js` and its markup into `index.html` (keeping the two `<script src>` tags). `live.js` overrides prototype functions by name, so renamed functions need matching changes there. Opened in a normal browser, the page stays a pure mock.

> **Temporary CSP relaxation.** The prototype uses inline `onclick` handlers, so `tauri.conf.json` currently allows `'unsafe-inline'` scripts and sets `dangerousDisableAssetCspModification`. Restore the strict policy (`script-src 'self'`, no asset-CSP override) when Developer 2's UI replaces `ui-dev`. Don't ship a release build with the prototype.

## Common tasks

```bash
cargo test --workspace          # unit + contract tests; regenerates bindings/*.ts
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p fileporter         # build and run the app with the ui-dev prototype
cargo tauri dev                 # same, via the Tauri CLI (if installed)
```

Logs: the OS app log directory (`~/Library/Logs/com.fileporter.desktop/` on macOS, `%LOCALAPPDATA%\com.fileporter.desktop\logs\` on Windows). Set `FILEPORTER_LOG=debug` for more detail.
Database: `fileporter.db` in the app data directory.
