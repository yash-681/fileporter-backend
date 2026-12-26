//! End-to-end test hooks. Compiled only with `--features e2e`, which release
//! bundles never use (see `docs/production.md`).
//!
//! The runner (`e2e/run.mjs`) starts the app with:
//! - `FILEPORTER_E2E_SCRIPT`: a click-through script, injected into the page
//!   once it has loaded. It drives the real interface (real clicks, real
//!   backend) and reports with the `e2e://report` event.
//! - `FILEPORTER_E2E_CONFIG`: JSON handed to the script as `window.__FP_E2E__`.
//! - `FILEPORTER_E2E_REPORT`: where the report is written; the app then quits.
//! - `FILEPORTER_E2E_PICK`: what the native folder/file pickers return, so the
//!   flows behind them can be clicked without a dialog.
//! - `FILEPORTER_E2E_SHOTS`: a folder for window screenshots (`e2e://shot`).
//! - `FILEPORTER_E2E_DOWNLOADS`: where received files go (not the real
//!   Downloads).

use std::path::PathBuf;
use tauri::{Listener, Manager, Runtime};

/// The folder the pickers return instead of opening a dialog.
pub fn pick() -> Option<PathBuf> {
    std::env::var_os("FILEPORTER_E2E_PICK").map(PathBuf::from)
}

/// `FILEPORTER_E2E_HOLD_SHARING`: sharing waits this many milliseconds before
/// it starts, like macOS does while its Keychain question is open.
pub fn hold_sharing() {
    let hold = std::env::var("FILEPORTER_E2E_HOLD_SHARING")
        .ok()
        .and_then(|ms| ms.parse().ok());
    if let Some(ms) = hold {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// `FILEPORTER_E2E_FULL_DISK`: a file that holds `granted` or `restricted`,
/// read on every check, so a test can play turning Full Disk Access on.
#[cfg(target_os = "macos")]
pub fn full_disk_access() -> Option<fp_core::dto::FullDiskAccessStatus> {
    use fp_core::dto::FullDiskAccessStatus::{Granted, Restricted};
    let path = std::env::var_os("FILEPORTER_E2E_FULL_DISK")?;
    let granted = std::fs::read_to_string(path).is_ok_and(|s| s.trim() == "granted");
    Some(if granted { Granted } else { Restricted })
}

/// "Show in Finder/Explorer" only records the call, so a test run never
/// opens file-manager windows.
pub fn reveal_disabled() -> bool {
    std::env::var_os("FILEPORTER_E2E_SCRIPT").is_some()
}

/// Inject the script on every finished page load.
pub fn install<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    let Some(path) = std::env::var_os("FILEPORTER_E2E_SCRIPT") else {
        return builder;
    };
    let script = std::fs::read_to_string(&path).expect("FILEPORTER_E2E_SCRIPT is readable");
    let config = std::env::var("FILEPORTER_E2E_CONFIG").unwrap_or_else(|_| "{}".into());
    let full = format!("window.__FP_E2E__ = {config};\n{script}");
    builder.on_page_load(move |webview, payload| {
        if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            if let Err(e) = webview.eval(&full) {
                eprintln!("[e2e] could not inject the script: {e}");
            }
        }
    })
}

/// Listen for the script's log, screenshot and report events.
/// Backend commands the interface called, and how often.
static CALLS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

pub fn record(cmd: &str) {
    if cmd.starts_with("plugin:") {
        return;
    }
    if let Ok(mut m) = CALLS.lock() {
        *m.entry(cmd.to_string()).or_default() += 1;
    }
}

pub fn listen<R: Runtime>(app: &tauri::App<R>) {
    app.listen_any("e2e://log", |ev| eprintln!("[e2e] {}", ev.payload()));
    // macOS stops painting a web view whose window is covered by other
    // windows, which leaves stale screenshots. Test builds keep painting.
    // (A WebKit testing switch: never used in release builds.)
    #[cfg(target_os = "macos")]
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.with_webview(|wv| {
            let view = wv.inner() as *const objc2::runtime::AnyObject;
            // SAFETY: `view` is the live WKWebView; the selector exists on
            // WKWebView and is checked with respondsToSelector first.
            unsafe {
                let sel = objc2::sel!(_setWindowOcclusionDetectionEnabled:);
                let ok: bool = objc2::msg_send![&*view, respondsToSelector: sel];
                if ok {
                    let _: () =
                        objc2::msg_send![&*view, _setWindowOcclusionDetectionEnabled: false];
                }
            }
        });
    }
    if let Some(dir) = std::env::var_os("FILEPORTER_E2E_SHOTS").map(PathBuf::from) {
        let handle = app.handle().clone();
        app.listen_any("e2e://shot", move |ev| {
            let name: String = serde_json::from_str(ev.payload()).unwrap_or_default();
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if let Some(w) = handle.get_webview_window("main") {
                shot(&w, &dir.join(format!("{safe}.jpg")));
            }
        });
    }
    let Some(out) = std::env::var_os("FILEPORTER_E2E_REPORT").map(PathBuf::from) else {
        return;
    };
    let handle = app.handle().clone();
    app.listen_any("e2e://report", move |ev| {
        let mut report: serde_json::Value =
            serde_json::from_str(ev.payload()).unwrap_or(serde_json::Value::Null);
        if let (Some(obj), Ok(calls)) = (report.as_object_mut(), CALLS.lock()) {
            let list: Vec<_> = calls
                .iter()
                .map(|(cmd, n)| serde_json::json!({ "cmd": cmd, "count": n }))
                .collect();
            obj.insert("commands".into(), list.into());
        }
        if let Err(e) = std::fs::write(&out, report.to_string()) {
            eprintln!("[e2e] could not write the report: {e}");
        }
        handle.exit(0);
    });
}

/// Capture the window's area of the screen.
fn shot<R: Runtime>(w: &tauri::WebviewWindow<R>, file: &std::path::Path) {
    let (Ok(pos), Ok(size), Ok(scale)) = (w.inner_position(), w.inner_size(), w.scale_factor())
    else {
        return;
    };
    #[cfg(target_os = "macos")]
    let status = {
        let _ = (pos, size, scale);
        // Capture the window itself (by its window-server id), so other
        // windows on top don't end up in the picture.
        let id: isize = match w.ns_window() {
            // SAFETY: ns_window is the live NSWindow of this window.
            Ok(p) => unsafe {
                objc2::msg_send![&*(p as *const objc2::runtime::AnyObject), windowNumber]
            },
            Err(_) => 0,
        };
        let st = std::process::Command::new("screencapture")
            .args(["-x", "-o", "-t", "jpg", &format!("-l{id}")])
            .arg(file)
            .status();
        // Retina captures are large: shrink for the report.
        let _ = std::process::Command::new("sips")
            .args(["-Z", "1400", "-s", "formatOptions", "70"])
            .arg(file)
            .stdout(std::process::Stdio::null())
            .status();
        st
    };
    #[cfg(windows)]
    let status = {
        let _ = scale;
        let ps = format!(
            "Add-Type -AssemblyName System.Drawing; \
             $b = New-Object System.Drawing.Bitmap {w}, {h}; \
             $g = [System.Drawing.Graphics]::FromImage($b); \
             $g.CopyFromScreen({x}, {y}, 0, 0, $b.Size); \
             $b.Save('{f}', [System.Drawing.Imaging.ImageFormat]::Jpeg)",
            w = size.width,
            h = size.height,
            x = pos.x,
            y = pos.y,
            f = file.display().to_string().replace('\'', "''")
        );
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .status()
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let status: std::io::Result<std::process::ExitStatus> = {
        let _ = (pos, size, scale, file);
        Err(std::io::Error::other("screenshots are not supported here"))
    };
    if !matches!(status, Ok(s) if s.success()) {
        eprintln!("[e2e] screenshot failed: {}", file.display());
    }
}
