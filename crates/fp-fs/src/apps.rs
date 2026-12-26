//! Installed apps and the files they leave behind (macOS and Windows).
//!
//! This module only *finds* things: nothing here deletes. Removal goes through the junk plan,
//! policy and sink like every other clean-up. How Windows does it is in [`crate::winapps`];
//! on other platforms listing reports "unsupported".

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use crate::junk_scan::measure_path;
use crate::orphans::is_protected_bundle;

/// FilePorter's own bundle id: it never offers to remove itself.
pub const SELF_BUNDLE: &str = "com.fileporter.desktop";

/// Apple apps a user may remove. Every other `com.apple.*` app is part of the system.
const REMOVABLE_APPLE: &[&str] = &[
    "com.apple.iwork.",
    "com.apple.garageband",
    "com.apple.imovie",
    "com.apple.dt.xcode",
    "com.apple.finalcut",
    "com.apple.logic",
    "com.apple.motionapp",
    "com.apple.compressor",
    "com.apple.mainstage",
    "com.apple.testflight",
];

/// An app found on disk, not yet measured.
#[derive(Debug, Clone)]
pub struct AppBundle {
    pub id: String,
    pub name: String,
    pub version: String,
    pub path: PathBuf,
    /// The folder that holds it (`/Applications`, `~/Applications`, a vendor folder).
    pub root: PathBuf,
    pub installed: Option<SystemTime>,
    /// Windows: how it is registered and removed.
    pub win: Option<Box<crate::winapps::WinApp>>,
}

/// Can installed apps be listed and removed on this system?
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// The apps of this computer the user can remove, and how many were left out on purpose.
pub fn discover(env: &crate::junk_rules::RuleEnv) -> (Vec<AppBundle>, u32) {
    #[cfg(windows)]
    {
        let _ = env;
        let (apps, hidden) = crate::winapps::sys::list();
        (apps.into_iter().map(AppBundle::from).collect(), hidden)
    }
    #[cfg(not(windows))]
    discover_macos(&env.home)
}

impl From<crate::winapps::WinApp> for AppBundle {
    fn from(app: crate::winapps::WinApp) -> AppBundle {
        let path = app.dir.clone().map(PathBuf::from).unwrap_or_default();
        AppBundle {
            id: app.id.clone(),
            name: app.name.clone(),
            version: app.version.clone(),
            root: path.parent().map(Path::to_path_buf).unwrap_or_default(),
            path,
            installed: app.installed,
            win: Some(Box::new(app)),
        }
    }
}

impl AppBundle {
    /// The app itself first, then what it keeps elsewhere.
    pub fn related(&self, env: &crate::junk_rules::RuleEnv) -> Vec<Related> {
        match &self.win {
            Some(app) => crate::winapps::related(env, app),
            None => related_macos(&env.home, self),
        }
    }

    /// The system asks for permission or a password before this app goes.
    pub fn needs_admin(&self) -> bool {
        self.win
            .as_ref()
            .map_or_else(|| needs_admin(&self.path), |app| app.admin)
    }

    pub fn icon_png(&self, px: u32) -> Option<Vec<u8>> {
        #[cfg(windows)]
        {
            crate::winapps::sys::icon_png(self.win.as_deref()?, px)
        }
        #[cfg(not(windows))]
        icon_png(&self.path, px)
    }
}

/// When each app was last opened. Where nobody noted that, the newest of its saved window
/// state and settings is a fair stand-in.
pub fn last_opened(
    env: &crate::junk_rules::RuleEnv,
    apps: &[AppBundle],
) -> Vec<Option<SystemTime>> {
    #[cfg(windows)]
    {
        let all: Vec<&crate::winapps::WinApp> =
            apps.iter().filter_map(|a| a.win.as_deref()).collect();
        crate::winapps::sys::last_used(&all)
            .into_iter()
            .zip(apps)
            .map(|(used, app)| {
                used.or_else(|| {
                    app.related(env)
                        .iter()
                        .skip(1)
                        .filter_map(|r| std::fs::metadata(&r.path).ok()?.modified().ok())
                        .max()
                })
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        let paths: Vec<PathBuf> = apps.iter().map(|a| a.path.clone()).collect();
        last_used(&paths)
            .into_iter()
            .zip(apps)
            .map(|(used, app)| used.or_else(|| last_activity_macos(&env.home, &app.id)))
            .collect()
    }
}

/// One thing that belongs to an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Related {
    pub kind: &'static str,
    pub path: PathBuf,
    pub root: PathBuf,
    /// Safe to remove with the app. False: settings or sign-in data the user should review.
    pub ready: bool,
}

/// Is this bundle one we leave out of the list (system, security tools, FilePorter itself)?
pub fn is_hidden_bundle(id: &str) -> bool {
    let low = id.to_ascii_lowercase();
    if low == SELF_BUNDLE {
        return true;
    }
    if low.starts_with("com.apple.") {
        return !REMOVABLE_APPLE.iter().any(|p| low.starts_with(p));
    }
    is_protected_bundle(id)
}

struct Info {
    id: String,
    name: Option<String>,
    version: Option<String>,
}

/// The app's icon as a PNG of at most `px` pixels, if it has one we can read.
/// macOS only: the `.icns` named by the bundle is converted with the built-in `sips`.
#[cfg(target_os = "macos")]
pub fn icon_png(app: &Path, px: u32) -> Option<Vec<u8>> {
    let res = app.join("Contents/Resources");
    let named = plist::Value::from_file(app.join("Contents/Info.plist"))
        .ok()?
        .into_dictionary()?
        .get("CFBundleIconFile")
        .and_then(|v| v.as_string())
        .map(str::to_owned)
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\']))
        .map(|n| {
            if n.to_lowercase().ends_with(".icns") {
                n
            } else {
                format!("{n}.icns")
            }
        });
    let icns = named
        .map(|n| res.join(n))
        .filter(|p| p.is_file())
        .or_else(|| {
            // Fallback: an icns called AppIcon*, then the first one.
            let mut all: Vec<PathBuf> = std::fs::read_dir(&res)
                .ok()?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "icns") && p.is_file())
                .collect();
            all.sort();
            all.iter()
                .find(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("AppIcon"))
                })
                .or(all.first())
                .cloned()
        })?;
    let dir = tempfile::tempdir().ok()?;
    let out = dir.path().join("icon.png");
    let ok = std::process::Command::new("/usr/bin/sips")
        .args(["-s", "format", "png", "-Z", &px.to_string()])
        .arg(&icns)
        .arg("--out")
        .arg(&out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return None;
    }
    let bytes = std::fs::read(&out).ok()?;
    (bytes.starts_with(b"\x89PNG") && bytes.len() < 200_000).then_some(bytes)
}

#[cfg(not(target_os = "macos"))]
pub fn icon_png(_app: &Path, _px: u32) -> Option<Vec<u8>> {
    None
}

/// Bundle id of an app, if it is a readable app bundle.
pub fn bundle_id(app: &Path) -> Option<String> {
    read_info(app).map(|i| i.id)
}

#[cfg(not(target_os = "macos"))]
fn read_info(_app: &Path) -> Option<Info> {
    None
}

#[cfg(target_os = "macos")]
fn read_info(app: &Path) -> Option<Info> {
    let d = plist::Value::from_file(app.join("Contents/Info.plist"))
        .ok()?
        .into_dictionary()?;
    let s = |k: &str| d.get(k).and_then(|v| v.as_string()).map(str::to_owned);
    Some(Info {
        id: s("CFBundleIdentifier")?,
        name: s("CFBundleDisplayName").or_else(|| s("CFBundleName")),
        version: s("CFBundleShortVersionString").or_else(|| s("CFBundleVersion")),
    })
}

/// Apps in `/Applications` (one folder level down too, for vendor folders) and `~/Applications`.
/// Returns the visible apps and how many were left out on purpose.
pub fn discover_macos(home: &Path) -> (Vec<AppBundle>, u32) {
    discover_in(&[PathBuf::from("/Applications"), home.join("Applications")])
}

pub fn discover_in(dirs: &[PathBuf]) -> (Vec<AppBundle>, u32) {
    let mut out: Vec<AppBundle> = Vec::new();
    let mut hidden = 0u32;
    for dir in dirs {
        let mut visit = |root: &Path, p: PathBuf| {
            let Some(info) = read_info(&p) else { return };
            if is_hidden_bundle(&info.id) {
                hidden += 1;
                return;
            }
            if out.iter().any(|a| a.id == info.id) {
                return;
            }
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.push(AppBundle {
                installed: std::fs::metadata(&p).ok().and_then(|m| m.created().ok()),
                id: info.id,
                name: info.name.filter(|n| !n.trim().is_empty()).unwrap_or(stem),
                version: info.version.unwrap_or_default(),
                win: None,
                root: root.to_path_buf(),
                path: p,
            });
        };
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            let Ok(t) = e.file_type() else { continue };
            // Symlinked apps (system cryptex links) are not ours to remove.
            if t.is_symlink() {
                continue;
            }
            if p.extension().is_some_and(|x| x == "app") {
                visit(dir, p);
            } else if t.is_dir() {
                // Vendor folders such as /Applications/Adobe Photoshop/…
                if let Ok(inner) = std::fs::read_dir(&p) {
                    for i in inner.filter_map(Result::ok) {
                        let ip = i.path();
                        let real = i.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink());
                        if real && ip.extension().is_some_and(|x| x == "app") {
                            visit(&p, ip);
                        }
                    }
                }
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    (out, hidden)
}

/// "Last opened" per app, from Spotlight (one call for all). Missing entries are unknown.
#[cfg(target_os = "macos")]
pub fn last_used(paths: &[PathBuf]) -> Vec<Option<SystemTime>> {
    if paths.is_empty() {
        return Vec::new();
    }
    let out = std::process::Command::new("/usr/bin/mdls")
        .args(["-name", "kMDItemLastUsedDate", "-raw"])
        .args(paths)
        .stdin(std::process::Stdio::null())
        .output();
    let Ok(out) = out else {
        return vec![None; paths.len()];
    };
    parse_mdls_dates(&String::from_utf8_lossy(&out.stdout), paths.len())
}

#[cfg(not(target_os = "macos"))]
pub fn last_used(paths: &[PathBuf]) -> Vec<Option<SystemTime>> {
    vec![None; paths.len()]
}

/// `mdls -raw` prints one value per file, separated by NUL; a missing value is `(null)`.
pub fn parse_mdls_dates(out: &str, n: usize) -> Vec<Option<SystemTime>> {
    let mut v: Vec<Option<SystemTime>> = out.split('\0').map(parse_mdls_date).collect();
    v.resize(n, None);
    v
}

fn parse_mdls_date(s: &str) -> Option<SystemTime> {
    // "2026-06-07 09:26:42 +0000"
    let s = s.trim();
    let (date, rest) = s.split_once(' ')?;
    let (time, zone) = rest.split_once(' ').unwrap_or((rest, "+0000"));
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|x| x.parse::<i64>().ok());
    let (h, mi, sec) = (t.next()??, t.next()??, t.next()??);
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    let z = zone.trim_start_matches(['+', '-']);
    let off = if z.len() == 4 {
        sign * (z[..2].parse::<i64>().ok()? * 3600 + z[2..].parse::<i64>().ok()? * 60)
    } else {
        0
    };
    let secs = days_from_civil(y, m, day) * 86_400 + h * 3600 + mi * 60 + sec - off;
    at_second(secs)
}

/// Days since 1970 (Howard Hinnant).
fn days_from_civil(y: i64, m: i64, day: i64) -> i64 {
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn at_second(secs: i64) -> Option<SystemTime> {
    u64::try_from(secs)
        .ok()
        .map(|s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s))
}

/// The start of a day.
pub fn civil(y: i64, m: i64, day: i64) -> Option<SystemTime> {
    at_second(days_from_civil(y, m, day) * 86_400)
}

/// When the app last did something, if Spotlight does not know when it was opened: the newest of its
/// saved window state and preferences file. Approximate, so the list only uses it as a fallback.
pub fn last_activity_macos(home: &Path, id: &str) -> Option<SystemTime> {
    let lib = home.join("Library");
    [
        lib.join("Saved Application State")
            .join(format!("{id}.savedState")),
        lib.join("Preferences").join(format!("{id}.plist")),
    ]
    .iter()
    .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
    .max()
}

/// Whole days between `then` and `now` (0 when `then` is in the future).
pub fn days_between(then: SystemTime, now: SystemTime) -> u32 {
    let d = now.duration_since(then).map_or(0, |d| d.as_secs() / 86_400);
    u32::try_from(d).unwrap_or(u32::MAX)
}

/// A name is specific enough to match a folder by it (so "Code" never claims other apps' data).
fn name_ok(name: &str) -> bool {
    name.chars().count() >= 4
        && !name.contains(['/', '\\'])
        && !name.starts_with('.')
        && name != ".."
}

/// What belongs to `app`: the app itself first, then whatever exists in the user's Library.
pub fn related_macos(home: &Path, app: &AppBundle) -> Vec<Related> {
    let lib = home.join("Library");
    let mut out = vec![Related {
        kind: "Application",
        path: app.path.clone(),
        root: app.root.clone(),
        ready: true,
    }];
    let id = app.id.as_str();
    // (folder, entry name, label, ready)
    let mut want: Vec<(PathBuf, String, &'static str, bool)> = vec![
        (lib.join("Caches"), id.into(), "Temporary cache", true),
        (lib.join("HTTPStorages"), id.into(), "Web storage", true),
        (
            lib.join("HTTPStorages"),
            format!("{id}.binarycookies"),
            "Web storage",
            true,
        ),
        (
            lib.join("Cookies"),
            format!("{id}.binarycookies"),
            "Cookies",
            true,
        ),
        (
            lib.join("Saved Application State"),
            format!("{id}.savedState"),
            "Saved window state",
            true,
        ),
        (
            lib.join("Preferences"),
            format!("{id}.plist"),
            "Preferences",
            true,
        ),
        (lib.join("Logs"), id.into(), "Logs", true),
        (lib.join("WebKit"), id.into(), "Web data", true),
        (
            lib.join("LaunchAgents"),
            format!("{id}.plist"),
            "Opens at login",
            true,
        ),
        (
            lib.join("Application Support"),
            id.into(),
            "Settings and local data",
            false,
        ),
        (
            lib.join("Containers"),
            id.into(),
            "Settings and local data",
            false,
        ),
        (lib.join("Application Scripts"), id.into(), "Scripts", false),
    ];
    if name_ok(&app.name) {
        want.push((
            lib.join("Application Support"),
            app.name.clone(),
            "Settings and local data",
            false,
        ));
        want.push((lib.join("Logs"), app.name.clone(), "Logs", false));
        want.push((
            lib.join("Caches"),
            app.name.clone(),
            "Temporary cache",
            false,
        ));
    }
    for (dir, name, kind, ready) in want {
        let p = dir.join(&name);
        // Real entries only: a symlink here could point anywhere.
        if std::fs::symlink_metadata(&p).is_ok_and(|m| !m.file_type().is_symlink())
            && !out.iter().any(|r| r.path == p)
        {
            out.push(Related {
                kind,
                path: p,
                root: dir,
                ready,
            });
        }
    }
    // Group containers are named "<team>.<group.bundle.id>".
    let gc = lib.join("Group Containers");
    if let Ok(rd) = std::fs::read_dir(&gc) {
        for e in rd.filter_map(Result::ok) {
            let n = e.file_name().to_string_lossy().into_owned();
            let own = n == id || n.ends_with(&format!(".{id}"));
            if own && e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
                out.push(Related {
                    kind: "Sign-in and shared data",
                    path: e.path(),
                    root: gc.clone(),
                    ready: false,
                });
            }
        }
    }
    out
}

/// macOS doesn't let this user move the app without an administrator password: the app or
/// the folder it is in belongs to the system.
#[cfg(unix)]
pub fn needs_admin(app: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let writable = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            // SAFETY: `c` is a valid NUL-terminated string for the whole call.
            .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0)
    };
    !writable(app) || !app.parent().is_some_and(writable)
}
#[cfg(not(unix))]
pub fn needs_admin(_app: &Path) -> bool {
    false
}

/// Changes whenever the app is updated or replaced: an update always writes a new
/// `Info.plist` or signature. `None` when the app can't be read.
pub fn bundle_fingerprint(app: &Path) -> Option<String> {
    use std::fmt::Write;
    let nanos = |t: std::io::Result<SystemTime>| {
        t.ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos())
    };
    let mut out = String::new();
    for part in [
        "",
        "Contents",
        "Contents/Info.plist",
        "Contents/MacOS",
        "Contents/_CodeSignature",
        "Contents/Frameworks",
        "Contents/Resources",
    ] {
        let at = if part.is_empty() {
            app.to_path_buf()
        } else {
            app.join(part)
        };
        match std::fs::symlink_metadata(at) {
            Ok(m) => {
                #[cfg(unix)]
                let id = std::os::unix::fs::MetadataExt::ino(&m);
                #[cfg(not(unix))]
                let id = 0u64;
                let _ = write!(out, "{id}:{}:{};", m.len(), nanos(m.modified()));
            }
            Err(_) if part.is_empty() => return None,
            Err(_) => out.push_str("-;"),
        }
    }
    Some(out)
}

/// Changes when a Windows program is updated: its folder's own entries, with their sizes and
/// times. `None` when the folder can't be read.
pub fn folder_fingerprint(dir: &Path) -> Option<String> {
    let mut parts: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| {
            let m = e.metadata().ok();
            let at = m
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            let len = m.map_or(0, |m| m.len());
            format!("{}:{len}:{at}", e.file_name().to_string_lossy())
        })
        .collect();
    parts.sort();
    Some(
        blake3::hash(parts.join("\n").as_bytes())
            .to_hex()
            .to_string(),
    )
}

/// Size of each path, measured in parallel (apps are big; this is the slow part).
pub fn measure_all(paths: &[PathBuf], cancel: &AtomicBool) -> Vec<u64> {
    measure_each(paths, cancel)
        .into_iter()
        .map(|(bytes, _)| bytes)
        .collect()
}

/// Like [`measure_all`], and whether each size is the whole of it (nothing unreadable, not cut short).
pub fn measure_each(paths: &[PathBuf], cancel: &AtomicBool) -> Vec<(u64, bool)> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let whole: Vec<AtomicBool> = paths.iter().map(|_| AtomicBool::new(false)).collect();
    let sizes: Vec<std::sync::atomic::AtomicU64> = paths
        .iter()
        .map(|_| std::sync::atomic::AtomicU64::new(0))
        .collect();
    let workers = paths.len().clamp(1, 8);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(p) = paths.get(i) else { break };
                let m = measure_path(p, cancel);
                sizes[i].store(m.bytes, std::sync::atomic::Ordering::Relaxed);
                whole[i].store(
                    !m.partial && !m.cancelled,
                    std::sync::atomic::Ordering::Relaxed,
                );
            });
        }
    });
    sizes
        .iter()
        .zip(&whole)
        .map(|(a, w)| {
            (
                a.load(std::sync::atomic::Ordering::Relaxed),
                w.load(std::sync::atomic::Ordering::Relaxed),
            )
        })
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::fs;

    fn make_app(dir: &Path, folder: &str, id: &str, name: &str) -> PathBuf {
        let app = dir.join(folder);
        fs::create_dir_all(app.join("Contents")).unwrap();
        let mut d = plist::Dictionary::new();
        d.insert("CFBundleIdentifier".into(), id.into());
        d.insert("CFBundleName".into(), name.into());
        d.insert("CFBundleShortVersionString".into(), "1.2".into());
        plist::Value::Dictionary(d)
            .to_file_xml(app.join("Contents/Info.plist"))
            .unwrap();
        fs::write(app.join("Contents/blob"), vec![0u8; 4096]).unwrap();
        app
    }

    #[test]
    fn finds_apps_hides_system_and_self() {
        let t = tempfile::tempdir().unwrap();
        make_app(t.path(), "Spotify.app", "com.spotify.client", "Spotify");
        make_app(t.path(), "Safari.app", "com.apple.Safari", "Safari");
        make_app(
            t.path(),
            "Keynote.app",
            "com.apple.iWork.Keynote",
            "Keynote",
        );
        make_app(t.path(), "FilePorter.app", SELF_BUNDLE, "FilePorter");
        make_app(
            t.path(),
            "1Password.app",
            "com.1password.1password",
            "1Password",
        );
        fs::create_dir_all(t.path().join("Adobe")).unwrap();
        make_app(
            &t.path().join("Adobe"),
            "Photoshop.app",
            "com.adobe.photoshop",
            "Photoshop",
        );
        fs::create_dir_all(t.path().join("Broken.app")).unwrap();
        let (apps, hidden) = discover_in(&[t.path().to_path_buf()]);
        let ids: Vec<_> = apps.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "com.apple.iWork.Keynote",
                "com.adobe.photoshop",
                "com.spotify.client"
            ]
        );
        assert_eq!(hidden, 3, "Safari, FilePorter and 1Password are left out");
        let ps = apps.iter().find(|a| a.id == "com.adobe.photoshop").unwrap();
        assert_eq!(ps.root, t.path().join("Adobe"));
        assert_eq!(ps.version, "1.2");
    }

    #[test]
    fn symlinked_apps_are_skipped() {
        let t = tempfile::tempdir().unwrap();
        let real = tempfile::tempdir().unwrap();
        let app = make_app(real.path(), "Linked.app", "com.example.linked", "Linked");
        std::os::unix::fs::symlink(&app, t.path().join("Linked.app")).unwrap();
        let (apps, _) = discover_in(&[t.path().to_path_buf()]);
        assert!(apps.is_empty());
    }

    #[test]
    fn related_finds_existing_library_items_and_marks_data_for_review() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let apps = t.path().join("Applications");
        let p = make_app(&apps, "Spotify.app", "com.spotify.client", "Spotify");
        let lib = home.join("Library");
        for d in [
            "Caches/com.spotify.client",
            "Application Support/Spotify",
            "Containers/com.spotify.client",
            "Group Containers/ABC123.com.spotify.client",
            "Saved Application State/com.spotify.client.savedState",
            "Caches/com.other.app",
        ] {
            fs::create_dir_all(lib.join(d)).unwrap();
        }
        fs::create_dir_all(lib.join("Preferences")).unwrap();
        fs::write(lib.join("Preferences/com.spotify.client.plist"), b"x").unwrap();
        let (found, _) = discover_in(&[apps]);
        assert_eq!(found[0].path, p);
        let rel = related_macos(&home, &found[0]);
        assert_eq!(rel[0].kind, "Application");
        let kinds: Vec<_> = rel.iter().map(|r| (r.kind, r.ready)).collect();
        assert!(kinds.contains(&("Temporary cache", true)));
        assert!(kinds.contains(&("Preferences", true)));
        assert!(kinds.contains(&("Saved window state", true)));
        assert!(kinds.contains(&("Settings and local data", false)));
        assert!(kinds.contains(&("Sign-in and shared data", false)));
        assert!(rel.iter().all(|r| !r.path.ends_with("com.other.app")));
        // Nothing is listed twice.
        let mut paths: Vec<_> = rel.iter().map(|r| r.path.clone()).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), rel.len());
    }

    #[test]
    fn short_or_odd_names_never_match_by_name() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let apps = t.path().join("Applications");
        make_app(&apps, "Zed.app", "com.example.zed", "Zed");
        fs::create_dir_all(home.join("Library/Application Support/Zed")).unwrap();
        let (found, _) = discover_in(std::slice::from_ref(&apps));
        let rel = related_macos(&home, &found[0]);
        assert_eq!(
            rel.len(),
            1,
            "a 3-letter name only matches by bundle id: {rel:?}"
        );
        // A longer name can match, but only as something to review, never pre-selected.
        make_app(&apps, "Codex.app", "com.example.codex", "Codex");
        fs::create_dir_all(home.join("Library/Application Support/Codex")).unwrap();
        fs::create_dir_all(home.join("Library/Caches/Codex")).unwrap();
        let (found, _) = discover_in(&[apps]);
        let cx = found.iter().find(|a| a.id == "com.example.codex").unwrap();
        let rel = related_macos(&home, cx);
        assert_eq!(rel.len(), 3);
        assert!(rel[1..].iter().all(|r| !r.ready), "{rel:?}");
        assert!(!name_ok("abc"));
        assert!(!name_ok("../etc"));
    }

    #[test]
    fn symlinks_in_library_are_not_followed() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let apps = t.path().join("Applications");
        make_app(&apps, "Spotify.app", "com.spotify.client", "Spotify");
        fs::create_dir_all(home.join("Library/Caches")).unwrap();
        let elsewhere = t.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join("Library/Caches/com.spotify.client"))
            .unwrap();
        let (found, _) = discover_in(&[apps]);
        assert_eq!(related_macos(&home, &found[0]).len(), 1);
    }

    #[test]
    fn mdls_dates_parse_and_missing_is_unknown() {
        let v = parse_mdls_dates("2026-06-07 09:26:42 +0000\0(null)\0", 3);
        assert_eq!(v.len(), 3);
        let t = v[0]
            .unwrap()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(t, 1_780_824_402, "2026-06-07T09:26:42Z");
        assert!(v[1].is_none() && v[2].is_none());
        let z = parse_mdls_date("2026-06-07 09:26:42 +0530").unwrap();
        assert_eq!(
            z.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(),
            t - 19_800
        );
    }

    #[test]
    fn policy_allows_only_real_app_bundles_in_app_folders() {
        use crate::policy::{Policy, Refusal};
        let t = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(t.path()).unwrap().join("home");
        let apps = home.join("Applications");
        let ok = make_app(&apps, "Fine.app", "com.fine.app", "Fine");
        let safari = make_app(&apps, "Safari.app", "com.apple.Safari", "Safari");
        let selfapp = make_app(&apps, "FilePorter.app", SELF_BUNDLE, "FilePorter");
        let noplist = apps.join("Empty.app");
        fs::create_dir_all(&noplist).unwrap();
        fs::write(apps.join("notes.txt"), b"x").unwrap();
        fs::create_dir_all(apps.join("Vendor")).unwrap();
        let vendor = make_app(&apps.join("Vendor"), "Tool.app", "com.vendor.tool", "Tool");
        fs::create_dir_all(apps.join("Vendor/Deep")).unwrap();
        let deep = make_app(
            &apps.join("Vendor/Deep"),
            "Deep.app",
            "com.vendor.deep",
            "Deep",
        );
        let p = Policy::with_home(&home);
        assert!(p.check_target(&apps, &ok).is_ok());
        assert!(p.check_target(&apps.join("Vendor"), &vendor).is_ok());
        assert_eq!(
            p.check_target(&apps, &safari),
            Err(Refusal::Protected),
            "system apps stay"
        );
        assert_eq!(
            p.check_target(&apps, &selfapp),
            Err(Refusal::Protected),
            "never itself"
        );
        assert_eq!(
            p.check_target(&apps, &noplist),
            Err(Refusal::Protected),
            "not a real bundle"
        );
        // ~/Applications is the user's own folder, so ordinary rules apply there; the real
        // /Applications only ever gives up app bundles.
        assert!(
            p.check_target(
                Path::new("/Applications"),
                Path::new("/Applications/Utilities")
            )
            .is_err(),
            "only .app bundles"
        );
        let _ = &deep; // ~/Applications is the user's own folder; deeper levels only matter under /Applications
        assert!(
            p.check_target(
                Path::new("/Applications/Utilities/Sub"),
                Path::new("/Applications/Utilities/Sub/X.app")
            )
            .is_err(),
            "two folders down is out"
        );
        // The folder itself and a wrong root are refused.
        assert!(p.check_target(&home, &apps).is_err());
        assert!(p.check_target(&home.join("Library"), &ok).is_err());
        // A symlink named like an app is never followed.
        let link = apps.join("Link.app");
        std::os::unix::fs::symlink(&ok, &link).unwrap();
        assert!(p.check_target(&apps, &link).is_err());
        // What the user protects stays.
        let q = Policy::with_home(&home).with_user_protected(std::slice::from_ref(&ok));
        assert_eq!(q.check_target(&apps, &ok), Err(Refusal::UserProtected));
        // The real /Applications accepts a bundle only if it is a real, non-system app.
        let real = Policy::with_home(&home);
        assert!(real
            .check_target(
                Path::new("/Applications"),
                Path::new("/Applications/Safari.app")
            )
            .is_err());
        assert!(real
            .check_target(
                Path::new("/Applications"),
                Path::new("/Applications/Nope.app")
            )
            .is_err());
    }

    #[test]
    fn icon_is_converted_to_a_small_png_and_missing_icons_are_none() {
        let t = tempfile::tempdir().unwrap();
        let app = make_app(t.path(), "Pic.app", "com.pic.app", "Pic");
        assert!(icon_png(&app, 64).is_none(), "no icon file");
        let generic = Path::new("/System/Library/CoreServices/CoreTypes.bundle/Contents/Resources/GenericApplicationIcon.icns");
        if generic.is_file() {
            fs::create_dir_all(app.join("Contents/Resources")).unwrap();
            fs::copy(generic, app.join("Contents/Resources/AppIcon.icns")).unwrap();
            let png = icon_png(&app, 64).expect("png");
            assert!(png.starts_with(b"\x89PNG") && png.len() < 100_000);
        }
    }

    #[test]
    fn days_between_counts_whole_days() {
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10 * 86_400 + 5);
        assert_eq!(days_between(SystemTime::UNIX_EPOCH, now), 10);
        assert_eq!(days_between(now, SystemTime::UNIX_EPOCH), 0);
    }

    #[test]
    fn measures_in_parallel() {
        let t = tempfile::tempdir().unwrap();
        let a = make_app(t.path(), "A.app", "com.a.a", "AAAA");
        let b = make_app(t.path(), "B.app", "com.b.b", "BBBB");
        let sizes = measure_all(&[a, b], &AtomicBool::new(false));
        assert!(sizes.iter().all(|s| *s >= 4096));
    }
}
