//! Leftover app data: folders and files that belong to an app that is no
//! longer installed. Detection only; cleanup is review-only and goes through
//! the junk plan/apply pipeline (Trash, journaled, never auto-selected).
//!
//! macOS: per-app data is named after the bundle id (`com.vendor.App`). A
//! leftover must be reverse-DNS named, match no installed app or vendor, not
//! be on the protected list, be stale (30 days by default) and carry a proof
//! of ownership (container metadata for Containers; a missing executable for
//! launch agents). Anything uncertain is kept.
//! Windows: folders in AppData matched by name against installed products
//! and running programs; conservative and heuristic, so older (90 days).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::junk_scan::measure_path;

const PROTECTED: &str = include_str!("../rules/protected_apps.toml");

#[derive(Debug, Deserialize)]
struct Protected {
    bundle_prefixes: Vec<String>,
    name_fragments: Vec<String>,
}

fn protected() -> &'static Protected {
    static P: OnceLock<Protected> = OnceLock::new();
    P.get_or_init(|| toml::from_str(PROTECTED).expect("protected_apps.toml is valid"))
}

pub fn is_protected_bundle(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    protected()
        .bundle_prefixes
        .iter()
        .any(|p| id.starts_with(p.as_str()))
}

/// Name parts of the apps on the protected list.
pub fn protected_fragments() -> &'static [String] {
    &protected().name_fragments
}

pub fn is_protected_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    protected()
        .name_fragments
        .iter()
        .any(|f| n.contains(f.as_str()))
}

/// Installed apps (lower-case bundle ids).
#[derive(Debug, Clone, Default)]
pub struct Inventory {
    ids: HashSet<String>,
}

impl Inventory {
    pub fn from_ids<I: IntoIterator<Item = S>, S: AsRef<str>>(ids: I) -> Inventory {
        Inventory {
            ids: ids
                .into_iter()
                .map(|s| s.as_ref().to_ascii_lowercase())
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Is `id` an installed app, a helper of one, or from a vendor with an
    /// installed app (same first two segments)? All of those are kept.
    pub fn owns(&self, id: &str) -> bool {
        let id = id.to_ascii_lowercase();
        let vendor = vendor_of(&id);
        self.ids.iter().any(|i| {
            *i == id
                || id.starts_with(&format!("{i}."))
                || i.starts_with(&format!("{id}."))
                || (vendor.is_some() && vendor_of(i) == vendor)
        })
    }
}

fn vendor_of(id: &str) -> Option<String> {
    let mut it = id.split('.');
    Some(format!("{}.{}", it.next()?, it.next()?))
}

const TLDS: &[&str] = &[
    "com", "org", "net", "io", "dev", "app", "co", "me", "ai", "us", "uk", "de", "fr", "nl", "se",
    "jp", "cn", "in", "ca", "au", "ch", "edu", "gov", "tv", "xyz", "so", "sh", "cc", "it", "es",
    "ru", "pl",
];

/// Reverse-DNS shaped: `tld.vendor.product[...]` with a real top-level
/// domain, at least three segments and no empty segments. Names like
/// `zoom.us` or `warp.log` are not bundle ids.
pub fn looks_like_bundle_id(s: &str) -> bool {
    let segs: Vec<&str> = s.split('.').collect();
    segs.len() >= 3
        && TLDS.contains(&segs[0])
        && segs.iter().all(|x| {
            !x.is_empty()
                && x.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

/// Bundle id named by a Library entry, if any: strips `.savedState`,
/// `.plist`, a `group.` prefix and a 10-character team-id prefix.
pub fn normalize_owner(name: &str) -> Option<String> {
    let mut n = name;
    for suffix in [".savedState", ".plist", ".binarycookies"] {
        n = n.strip_suffix(suffix).unwrap_or(n);
    }
    n = n.strip_prefix("group.").unwrap_or(n);
    if let Some((team, rest)) = n.split_once('.') {
        if team.len() == 10
            && team
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            n = rest;
        }
    }
    looks_like_bundle_id(n).then(|| n.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Caches,
    Logs,
    ApplicationSupport,
    SavedState,
    Container,
    GroupContainer,
    HttpStorage,
    WebKit,
    Preferences,
    LaunchAgent,
    /// Windows AppData folder.
    AppData,
}

#[derive(Debug, Clone)]
pub struct Location {
    pub path: PathBuf,
    /// The folder the entry sits in (the plan's rule root).
    pub root: PathBuf,
    pub kind: Kind,
    pub bytes: u64,
    pub newest_modified: Option<SystemTime>,
    pub partial: bool,
}

#[derive(Debug, Clone)]
pub struct OrphanApp {
    /// Bundle id (macOS) or folder name (Windows).
    pub id: String,
    pub locations: Vec<Location>,
    pub bytes: u64,
    pub newest_modified: Option<SystemTime>,
    pub evidence: Vec<String>,
}

pub const MAC_MIN_AGE_DAYS: u32 = 30;
pub const WIN_MIN_AGE_DAYS: u32 = 90;

fn mac_dirs(home: &Path) -> Vec<(PathBuf, Kind)> {
    let lib = home.join("Library");
    vec![
        (lib.join("Caches"), Kind::Caches),
        (lib.join("Logs"), Kind::Logs),
        (lib.join("Application Support"), Kind::ApplicationSupport),
        (lib.join("Saved Application State"), Kind::SavedState),
        (lib.join("Containers"), Kind::Container),
        (lib.join("Group Containers"), Kind::GroupContainer),
        (lib.join("HTTPStorages"), Kind::HttpStorage),
        (lib.join("WebKit"), Kind::WebKit),
        (lib.join("Preferences"), Kind::Preferences),
        (lib.join("LaunchAgents"), Kind::LaunchAgent),
    ]
}

/// Proof that a Containers entry belongs to the app it is named after.
#[cfg(target_os = "macos")]
fn container_proves_owner(path: &Path, id: &str) -> bool {
    let meta = path.join(".com.apple.containermanager.metadata.plist");
    plist::Value::from_file(meta)
        .ok()
        .and_then(|v| v.into_dictionary())
        .and_then(|d| {
            d.get("MCMMetadataIdentifier")
                .and_then(|v| v.as_string().map(str::to_owned))
        })
        .is_some_and(|m| m.eq_ignore_ascii_case(id))
}

#[cfg(not(target_os = "macos"))]
fn container_proves_owner(_path: &Path, _id: &str) -> bool {
    false
}

/// A launch agent is a leftover only when the program it runs is gone.
#[cfg(target_os = "macos")]
fn launch_agent_program_missing(path: &Path) -> bool {
    let Some(d) = plist::Value::from_file(path)
        .ok()
        .and_then(|v| v.into_dictionary())
    else {
        return false;
    };
    let program = d
        .get("Program")
        .and_then(|v| v.as_string().map(str::to_owned))
        .or_else(|| {
            d.get("ProgramArguments")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_string().map(str::to_owned))
        });
    // No readable program: unknown, keep.
    program.is_some_and(|p| Path::new(&p).is_absolute() && std::fs::symlink_metadata(&p).is_err())
}

#[cfg(not(target_os = "macos"))]
fn launch_agent_program_missing(_path: &Path) -> bool {
    false
}

/// Find leftovers in the macOS Library folders of `home`.
pub fn detect_macos(
    home: &Path,
    inv: &Inventory,
    now: SystemTime,
    min_age_days: u32,
    cancel: &AtomicBool,
) -> Vec<OrphanApp> {
    let min_age = Duration::from_secs(u64::from(min_age_days) * 86_400);
    let mut by_id: BTreeMap<String, OrphanApp> = BTreeMap::new();
    for (dir, kind) in mac_dirs(home) {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<_> = rd.filter_map(Result::ok).map(|e| e.file_name()).collect();
        names.sort();
        for name in names {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return finish(by_id);
            }
            let name_s = name.to_string_lossy().into_owned();
            let Some(id) = normalize_owner(&name_s) else {
                continue;
            };
            if inv.owns(&id) || is_protected_bundle(&id) {
                continue;
            }
            let path = dir.join(&name);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            // Per-kind proof of ownership.
            let mut proof = Vec::new();
            match kind {
                Kind::Container if !container_proves_owner(&path, &id) => continue,
                Kind::Container => proof.push("Container metadata names this app".to_string()),
                Kind::LaunchAgent if !launch_agent_program_missing(&path) => continue,
                Kind::LaunchAgent => {
                    proof.push("Launch agent points at a program that no longer exists".to_string())
                }
                // Preferences plists alone are too weak: only with another trace.
                _ => {}
            }
            let m = measure_path(&path, cancel);
            let stale = m
                .newest_modified
                .is_none_or(|n| now.duration_since(n).is_ok_and(|age| age >= min_age));
            if !stale || m.cancelled {
                continue;
            }
            let app = by_id.entry(id.clone()).or_insert_with(|| OrphanApp {
                id: id.clone(),
                locations: Vec::new(),
                bytes: 0,
                newest_modified: None,
                evidence: Vec::new(),
            });
            app.bytes = app.bytes.saturating_add(m.bytes);
            app.newest_modified = match (app.newest_modified, m.newest_modified) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            for p in proof {
                if !app.evidence.contains(&p) {
                    app.evidence.push(p);
                }
            }
            app.locations.push(Location {
                path,
                root: dir.clone(),
                kind,
                bytes: m.bytes,
                newest_modified: m.newest_modified,
                partial: m.partial,
            });
        }
    }
    finish(by_id)
}

fn finish(by_id: BTreeMap<String, OrphanApp>) -> Vec<OrphanApp> {
    let mut apps: Vec<OrphanApp> = by_id
        .into_values()
        // Preferences, saved state and Application Support alone are not
        // enough: a CLI tool or library can leave exactly those (and an
        // Application Support folder may hold credentials). Require a trace
        // an app's own run leaves: caches, logs, a container, web data or a
        // launch agent. Empty leftovers are not worth listing.
        .filter(|a| {
            a.bytes > 0
                && a.locations.iter().any(|l| {
                    matches!(
                        l.kind,
                        Kind::Caches | Kind::Logs | Kind::Container | Kind::GroupContainer | Kind::WebKit | Kind::LaunchAgent
                    )
                })
        })
        .map(|mut a| {
            a.evidence.push(format!(
                "Not installed, from no installed vendor, and untouched for {MAC_MIN_AGE_DAYS}+ days"
            ));
            if looks_like_library_cache(&a.id) {
                a.evidence.push(LIBRARY_CACHE_NOTE.to_string());
            }
            a
        })
        .collect();
    apps.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(&b.id)));
    apps
}

/// Reverse-DNS cache folders that belong to code libraries and command-line tools, not to an
/// app a person uninstalled (D6). Matched case-insensitively against the whole id.
const LIBRARY_CACHE_PARTS: &[&str] = &[
    "onevcat.kingfisher",
    "hackemist",
    "sdwebimage",
    "sdimagecache",
    "alamofire",
    "vercel.cli",
    "imagecache",
    "urlcache",
    "networkcache",
    "org.swift.swiftpm",
    "io.sentry",
    "com.crashlytics",
];

/// Shown with a leftover that looks like a library cache.
pub const LIBRARY_CACHE_NOTE: &str =
    "Looks like a library cache, not an app. Usually rebuilt when needed; check before removing.";

/// Does `id` look like a library or tool cache rather than a leftover app?
pub fn looks_like_library_cache(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    LIBRARY_CACHE_PARTS.iter().any(|p| id.contains(p))
}

/// Installed macOS apps: bundle ids of `.app` bundles found (to three levels)
/// in the usual application folders and their `Contents/Library` helpers.
#[cfg(target_os = "macos")]
pub fn installed_inventory_macos(home: &Path) -> Inventory {
    fn read_id(app: &Path) -> Option<String> {
        plist::Value::from_file(app.join("Contents/Info.plist"))
            .ok()?
            .into_dictionary()?
            .get("CFBundleIdentifier")?
            .as_string()
            .map(str::to_owned)
    }
    fn walk(dir: &Path, depth: u8, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "app") {
                out.extend(read_id(&p));
                // Login items and helpers carry their own ids.
                walk(&p.join("Contents/Library/LoginItems"), 0, out);
                walk(&p.join("Contents/Applications"), 0, out);
            } else if depth > 0 && e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&p, depth - 1, out);
            }
        }
    }
    let mut ids = Vec::new();
    for dir in [
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/Library/Application Support"),
        home.join("Applications"),
    ] {
        walk(&dir, 2, &mut ids);
    }
    Inventory::from_ids(ids)
}

/// Answer of a second, independent "is this app installed?" check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// The check found an app with this bundle id.
    Found,
    NotFound,
    /// The check could not be run (Spotlight off, tool missing, timed out).
    Unavailable,
}

/// `mdfind` prints one path per match.
pub fn parse_mdfind(out: &str) -> Seen {
    if out.lines().any(|l| !l.trim().is_empty()) {
        Seen::Found
    } else {
        Seen::NotFound
    }
}

/// Ask Spotlight whether an app with this bundle id exists anywhere it has indexed
/// (external drives, Downloads, Setapp and other places the folder scan does not read).
#[cfg(target_os = "macos")]
pub fn spotlight_bundle(id: &str) -> Seen {
    use std::io::Read;
    use std::process::{Command, Stdio};
    if !crate::policy::owner_name_ok(id) {
        return Seen::Unavailable;
    }
    // Absolute path, never PATH; the id is limited to letters, digits and . - _
    let Ok(mut child) = Command::new("/usr/bin/mdfind")
        .arg(format!("kMDItemCFBundleIdentifier == \"{id}\"c"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Seen::Unavailable;
    };
    let Some(mut out) = child.stdout.take() else {
        return Seen::Unavailable;
    };
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = out.by_ref().take(1 << 20).read_to_string(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => {
                return reader
                    .join()
                    .map_or(Seen::Unavailable, |o| parse_mdfind(&o));
            }
            Ok(Some(_)) | Err(_) => return Seen::Unavailable,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Seen::Unavailable;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn spotlight_bundle(_id: &str) -> Seen {
    Seen::Unavailable
}

/// An app that is always installed on a Mac. If Spotlight cannot find it, Spotlight is off
/// or not indexed here, and an empty answer for any other app means nothing.
const SPOTLIGHT_CANARY: &str = "com.apple.finder";

/// Stop asking after this many failed lookups in a row.
const MAX_CONSECUTIVE_FAILURES: u32 = 2;

/// Second check for leftover candidates (D5). An app the second check can see is not
/// a leftover and is dropped. "Not found" is recorded as extra evidence only when the check
/// is known to work (it finds [`SPOTLIGHT_CANARY`]). If it cannot run, the folder scan
/// stands, and the candidate says so.
pub fn second_check(
    apps: Vec<OrphanApp>,
    probe: &dyn Fn(&str) -> Seen,
    cancel: &AtomicBool,
) -> Vec<OrphanApp> {
    let mut working: Option<bool> = None;
    let mut failures = 0u32;
    let mut out = Vec::with_capacity(apps.len());
    for mut a in apps {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) || failures >= MAX_CONSECUTIVE_FAILURES
        {
            a.evidence.push(UNASKED.to_string());
            out.push(a);
            continue;
        }
        if working.is_none() {
            working = Some(probe(SPOTLIGHT_CANARY) == Seen::Found);
        }
        if working == Some(false) {
            a.evidence.push(UNASKED.to_string());
            out.push(a);
            continue;
        }
        match probe(&a.id) {
            Seen::Found => continue,
            Seen::NotFound => {
                failures = 0;
                a.evidence
                    .push("Spotlight also finds no installed app with this id".to_string());
            }
            Seen::Unavailable => {
                failures += 1;
                a.evidence.push(UNASKED.to_string());
            }
        }
        out.push(a);
    }
    out
}

const UNASKED: &str = "Spotlight could not be asked, so only the application folders were checked";

// ---------------- Windows ----------------

/// Normalised names of installed products and running programs.
#[derive(Debug, Clone, Default)]
pub struct WinInventory {
    names: HashSet<String>,
    products: u32,
}

/// Lower-case letters and digits only.
pub fn win_normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl WinInventory {
    pub fn from_names<I: IntoIterator<Item = S>, S: AsRef<str>>(names: I) -> WinInventory {
        WinInventory {
            products: 0,
            names: names
                .into_iter()
                .map(|n| win_normalize(n.as_ref()))
                .filter(|n| n.len() >= 3)
                .collect(),
        }
    }

    /// How many installed products were read (running programs don't count).
    pub fn products(&self) -> u32 {
        self.products
    }

    /// Does an installed product or running program plausibly own `folder`?
    pub fn knows(&self, folder: &str) -> bool {
        let f = win_normalize(folder);
        if f.len() < 3 {
            return true; // too short to judge: keep
        }
        self.names
            .iter()
            .any(|n| *n == f || (f.len() >= 5 && (n.contains(&f) || f.contains(n.as_str()))))
    }
}

/// Find leftover folders in `%APPDATA%` and `%LOCALAPPDATA%`.
pub fn detect_windows(
    roots: &[PathBuf],
    inv: &WinInventory,
    now: SystemTime,
    min_age_days: u32,
    cancel: &AtomicBool,
) -> Vec<OrphanApp> {
    let min_age = Duration::from_secs(u64::from(min_age_days) * 86_400);
    let mut out = Vec::new();
    for root in roots {
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        let mut names: Vec<_> = rd.filter_map(Result::ok).map(|e| e.file_name()).collect();
        names.sort();
        for name in names {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return out;
            }
            let name_s = name.to_string_lossy().into_owned();
            if is_protected_name(&name_s) || inv.knows(&name_s) {
                continue;
            }
            let path = root.join(&name);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            let m = measure_path(&path, cancel);
            let stale = m
                .newest_modified
                .is_none_or(|n| now.duration_since(n).is_ok_and(|age| age >= min_age));
            if !stale || m.cancelled || m.bytes == 0 {
                continue;
            }
            out.push(OrphanApp {
                id: name_s.clone(),
                bytes: m.bytes,
                newest_modified: m.newest_modified,
                evidence: vec![format!(
                    "No installed product or running program matches this folder, and it is untouched for {WIN_MIN_AGE_DAYS}+ days (name match only)"
                )],
                locations: vec![Location {
                    path,
                    root: root.clone(),
                    kind: Kind::AppData,
                    bytes: m.bytes,
                    newest_modified: m.newest_modified,
                    partial: m.partial,
                }],
            });
        }
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(&b.id)));
    out
}

/// Installed products (registry Uninstall keys) and running programs.
#[cfg(windows)]
pub fn installed_inventory_windows() -> WinInventory {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }
    fn read_string(key: HKEY, name: &str) -> Option<String> {
        let n = wide(name);
        let mut ty = 0u32;
        let mut len = 0u32;
        // SAFETY: valid key and NUL-terminated name; sizes are queried first.
        unsafe {
            if RegQueryValueExW(
                key,
                n.as_ptr(),
                std::ptr::null(),
                &mut ty,
                std::ptr::null_mut(),
                &mut len,
            ) != 0
                || ty != REG_SZ
                || len < 2
            {
                return None;
            }
            let mut buf = vec![0u16; (len as usize).div_ceil(2)];
            let mut len2 = len;
            if RegQueryValueExW(
                key,
                n.as_ptr(),
                std::ptr::null(),
                &mut ty,
                buf.as_mut_ptr().cast(),
                &mut len2,
            ) != 0
            {
                return None;
            }
            while buf.last() == Some(&0) {
                buf.pop();
            }
            Some(OsString::from_wide(&buf).to_string_lossy().into_owned())
        }
    }

    let mut names: Vec<String> = Vec::new();
    for (hive, path) in [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ] {
        let p = wide(path);
        let mut root: HKEY = std::ptr::null_mut();
        // SAFETY: out-pointer is valid; the key is closed below.
        unsafe {
            if RegOpenKeyExW(hive, p.as_ptr(), 0, KEY_READ, &mut root) != 0 {
                continue;
            }
            let mut i = 0u32;
            loop {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(
                    root,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) != 0
                {
                    break;
                }
                i += 1;
                let sub = String::from_utf16_lossy(&name[..len as usize]);
                let sp = wide(&sub);
                let mut k: HKEY = std::ptr::null_mut();
                if RegOpenKeyExW(root, sp.as_ptr(), 0, KEY_READ, &mut k) == 0 {
                    for field in ["DisplayName", "Publisher"] {
                        names.extend(read_string(k, field));
                    }
                    if let Some(loc) = read_string(k, "InstallLocation") {
                        if let Some(leaf) = Path::new(loc.trim_end_matches('\\')).file_name() {
                            names.push(leaf.to_string_lossy().into_owned());
                        }
                    }
                    RegCloseKey(k);
                }
            }
            RegCloseKey(root);
        }
    }
    // Store apps keep some of their data next to that of other programs.
    let (apps, hidden) = crate::winapps::sys::list();
    let products = u32::try_from(apps.len())
        .unwrap_or(u32::MAX)
        .saturating_add(hidden);
    names.extend(apps.into_iter().map(|a| a.name));
    names.extend(
        crate::win::running_images()
            .unwrap_or_default()
            .iter()
            .map(|image| image.trim_end_matches(".exe").to_string()),
    );
    WinInventory {
        products,
        ..WinInventory::from_names(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn old(p: &Path, days: u64) {
        let t = SystemTime::now() - Duration::from_secs(days * 86_400);
        for e in walkdir::WalkDir::new(p).into_iter().filter_map(Result::ok) {
            if e.file_type().is_file() {
                let f = fs::File::options().write(true).open(e.path()).unwrap();
                f.set_modified(t).unwrap();
            } else if cfg!(unix) {
                // Directory mtimes count as activity too.
                fs::File::open(e.path()).unwrap().set_modified(t).unwrap();
            }
        }
    }

    fn home() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let h = crate::paths::canonicalize(t.path()).unwrap();
        (t, h)
    }

    fn put(home: &Path, rel: &str, bytes: usize, age_days: u64) -> PathBuf {
        let p = home.join(rel);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("data"), vec![1u8; bytes]).unwrap();
        old(&p, age_days);
        p
    }

    fn run(home: &Path, installed: &[&str]) -> Vec<OrphanApp> {
        detect_macos(
            home,
            &Inventory::from_ids(installed),
            SystemTime::now(),
            30,
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn bundle_id_shapes_and_normalisation() {
        assert!(looks_like_bundle_id("com.vendor.App"));
        assert!(looks_like_bundle_id("io.github.thing"));
        for bad in [
            "Google",
            "pip",
            "com",
            "com..x",
            "Com.Vendor",
            "com.vendor",
            "zoom.us",
            "warp.log",
            "dev.warp",
            "toolong.vendor.x",
            "a b.c.d",
        ] {
            assert!(!looks_like_bundle_id(bad), "{bad}");
        }
        assert_eq!(
            normalize_owner("com.vendor.App.savedState").as_deref(),
            Some("com.vendor.App")
        );
        assert_eq!(
            normalize_owner("com.vendor.App.plist").as_deref(),
            Some("com.vendor.App")
        );
        assert_eq!(
            normalize_owner("group.com.vendor.App").as_deref(),
            Some("com.vendor.App")
        );
        assert_eq!(
            normalize_owner("UBF8T346G9.com.vendor.App").as_deref(),
            Some("com.vendor.App")
        );
        assert_eq!(normalize_owner("Homebrew"), None);
    }

    #[test]
    fn inventory_matching_keeps_helpers_and_same_vendor() {
        let inv = Inventory::from_ids(["com.vendor.App"]);
        assert!(inv.owns("com.vendor.App"));
        assert!(inv.owns("COM.VENDOR.APP.helper"));
        assert!(inv.owns("com.vendor.x"));
        assert!(inv.owns("com.vendor.OtherThing"), "same vendor is kept");
        assert!(!inv.owns("com.other.App"));
        assert!(!inv.owns("com.vendorx.App"));
    }

    #[test]
    fn protected_lists() {
        assert!(is_protected_bundle("com.apple.Safari"));
        assert!(is_protected_bundle("com.1password.1password"));
        assert!(!is_protected_bundle("com.random.tool"));
        assert!(is_protected_name("Dropbox"));
        assert!(!is_protected_name("SomeOldGame"));
    }

    #[cfg(unix)]
    #[test]
    fn finds_stale_uninstalled_app_data_only() {
        let (_t, h) = home();
        put(&h, "Library/Caches/com.gone.Tool", 5000, 90);
        put(&h, "Library/Application Support/com.gone.Tool", 9000, 90);
        put(&h, "Library/Caches/com.installed.App", 4000, 90);
        put(&h, "Library/Caches/com.recent.Tool", 4000, 2);
        put(&h, "Library/Caches/com.apple.thing", 4000, 90);
        put(&h, "Library/Caches/com.1password.vault", 4000, 90);
        put(&h, "Library/Caches/Homebrew", 4000, 90);
        let apps = run(&h, &["com.installed.App"]);
        let ids: Vec<_> = apps.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["com.gone.Tool"]);
        let a = &apps[0];
        assert_eq!(a.locations.len(), 2);
        assert!(a.bytes >= 4000);
        assert!(a.evidence.iter().any(|e| e.contains("Not installed")));
    }

    #[test]
    fn a_lone_preferences_saved_state_or_app_support_entry_is_not_enough() {
        let (_t, h) = home();
        let prefs = h.join("Library/Preferences");
        fs::create_dir_all(&prefs).unwrap();
        fs::write(prefs.join("com.gone.Tool.plist"), b"x").unwrap();
        old(&prefs, 90);
        put(
            &h,
            "Library/Saved Application State/com.gone.Tool.savedState",
            100,
            90,
        );
        put(&h, "Library/Application Support/com.gone.Tool", 5000, 90);
        assert!(run(&h, &[]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_never_candidates() {
        let (_t, h) = home();
        fs::create_dir_all(h.join("Library/Caches")).unwrap();
        let real = put(&h, "elsewhere", 100, 90);
        std::os::unix::fs::symlink(&real, h.join("Library/Caches/com.gone.Tool")).unwrap();
        assert!(run(&h, &[]).is_empty());
    }

    #[test]
    fn containers_need_matching_metadata_which_is_unavailable_here() {
        // Without the macOS metadata plist there is no ownership proof.
        let (_t, h) = home();
        put(&h, "Library/Containers/com.gone.Tool", 5000, 90);
        assert!(run(&h, &[]).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[cfg(unix)]
    #[test]
    fn container_with_matching_metadata_is_proven_and_mismatch_is_not() {
        let (_t, h) = home();
        for (name, claimed) in [
            ("com.gone.Tool", "com.gone.Tool"),
            ("com.gone.Other", "com.someone.Else"),
        ] {
            let c = put(&h, &format!("Library/Containers/{name}"), 5000, 90);
            let mut d = plist::Dictionary::new();
            d.insert(
                "MCMMetadataIdentifier".into(),
                plist::Value::String(claimed.into()),
            );
            plist::Value::Dictionary(d)
                .to_file_xml(c.join(".com.apple.containermanager.metadata.plist"))
                .unwrap();
            old(&c, 90);
            let f = fs::File::options()
                .write(true)
                .open(c.join(".com.apple.containermanager.metadata.plist"))
                .unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(90 * 86_400))
                .unwrap();
        }
        let ids: Vec<_> = run(&h, &[]).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["com.gone.Tool"]);
    }

    #[cfg(target_os = "macos")]
    #[cfg(unix)]
    #[test]
    fn launch_agent_is_a_leftover_only_when_its_program_is_gone() {
        let (_t, h) = home();
        let dir = h.join("Library/LaunchAgents");
        fs::create_dir_all(&dir).unwrap();
        let exists = h.join("realprog");
        fs::write(&exists, b"#!/bin/sh").unwrap();
        for (id, prog) in [
            ("com.gone.Agent", "/nonexistent/prog"),
            ("com.live.Agent", exists.to_str().unwrap()),
        ] {
            let mut d = plist::Dictionary::new();
            d.insert("Label".into(), plist::Value::String(id.into()));
            d.insert("Program".into(), plist::Value::String(prog.into()));
            plist::Value::Dictionary(d)
                .to_file_xml(dir.join(format!("{id}.plist")))
                .unwrap();
        }
        old(&dir, 90);
        // A launch agent alone counts as evidence (kind is not weak).
        let ids: Vec<_> = run(&h, &[]).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["com.gone.Agent"]);
    }

    #[test]
    fn cancel_stops_detection() {
        let (_t, h) = home();
        put(&h, "Library/Caches/com.gone.Tool", 5000, 90);
        let apps = detect_macos(
            &h,
            &Inventory::default(),
            SystemTime::now(),
            30,
            &AtomicBool::new(true),
        );
        assert!(apps.is_empty());
    }

    #[test]
    fn library_caches_are_labelled_and_real_apps_are_not() {
        assert!(looks_like_library_cache(
            "com.onevcat.Kingfisher.ImageCache.default"
        ));
        assert!(looks_like_library_cache("com.hackemist.SDImageCache"));
        assert!(looks_like_library_cache("com.vercel.cli"));
        assert!(!looks_like_library_cache("com.tinyspeck.slackmacgap"));
        assert!(!looks_like_library_cache("org.mozilla.firefox"));
    }

    // `old` can only age folders on Unix, and macOS leftovers are only looked for on a Mac.
    #[cfg(unix)]
    #[test]
    fn leftover_results_carry_the_library_cache_label() {
        let (_t, h) = home();
        put(
            &h,
            "Library/Caches/com.onevcat.Kingfisher.ImageCache.default",
            100,
            90,
        );
        put(&h, "Library/Caches/com.gone.realapp", 100, 90);
        let apps = run(&h, &["com.keep.me"]);
        let k = apps
            .iter()
            .find(|a| a.id.to_ascii_lowercase().contains("kingfisher"))
            .expect("kingfisher listed");
        assert!(k.evidence.iter().any(|e| e == LIBRARY_CACHE_NOTE));
        let r = apps
            .iter()
            .find(|a| a.id == "com.gone.realapp")
            .expect("real app listed");
        assert!(!r.evidence.iter().any(|e| e == LIBRARY_CACHE_NOTE));
    }

    #[test]
    fn leftover_detection_never_looks_in_mail_or_messages_stores() {
        let h = Path::new("/home/x");
        for (dir, _) in mac_dirs(h) {
            let d = dir.to_string_lossy().to_lowercase();
            assert!(
                !d.contains("/library/messages") && !d.ends_with("/library/mail"),
                "{d}"
            );
            assert!(
                !d.contains("mobilesms") && !d.contains("group.com.apple.mail"),
                "{d}"
            );
        }
    }

    #[test]
    fn mdfind_output_parsing() {
        assert_eq!(parse_mdfind("/Applications/Foo.app\n"), Seen::Found);
        assert_eq!(parse_mdfind(""), Seen::NotFound);
        assert_eq!(parse_mdfind("\n  \n"), Seen::NotFound);
    }

    fn orphan(id: &str) -> OrphanApp {
        OrphanApp {
            id: id.into(),
            locations: vec![],
            bytes: 1,
            newest_modified: None,
            evidence: vec![],
        }
    }

    #[test]
    fn second_check_drops_apps_spotlight_can_see_and_notes_the_rest() {
        let cancel = AtomicBool::new(false);
        let probe = |id: &str| match id {
            "com.apple.finder" | "com.on.external.drive" => Seen::Found,
            _ => Seen::NotFound,
        };
        let out = second_check(
            vec![orphan("com.gone.app"), orphan("com.on.external.drive")],
            &probe,
            &cancel,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "com.gone.app");
        assert!(out[0]
            .evidence
            .iter()
            .any(|e| e.contains("Spotlight also finds no")));
    }

    #[test]
    fn second_check_unavailable_keeps_the_folder_scan_result_and_stops_asking_after_repeated_failures(
    ) {
        let cancel = AtomicBool::new(false);
        let calls = std::cell::Cell::new(0);
        let probe = |id: &str| {
            calls.set(calls.get() + 1);
            if id == "com.apple.finder" {
                Seen::Found
            } else {
                Seen::Unavailable
            }
        };
        let apps = ["a.b", "c.d", "e.f", "g.h", "i.j"].map(orphan).to_vec();
        let out = second_check(apps, &probe, &cancel);
        assert_eq!(out.len(), 5);
        assert_eq!(
            calls.get(),
            1 + 2,
            "the canary plus two failed lookups, then it gives up"
        );
        assert!(out
            .iter()
            .all(|a| a.evidence.iter().any(|e| e.contains("could not be asked"))));
    }

    #[test]
    fn a_single_slow_lookup_does_not_switch_the_check_off() {
        let cancel = AtomicBool::new(false);
        let probe = |id: &str| match id {
            "com.apple.finder" => Seen::Found,
            "slow.one" => Seen::Unavailable,
            _ => Seen::NotFound,
        };
        let out = second_check(
            vec![orphan("slow.one"), orphan("fine.two"), orphan("fine.three")],
            &probe,
            &cancel,
        );
        assert!(out[0]
            .evidence
            .iter()
            .any(|e| e.contains("could not be asked")));
        assert!(out[1].evidence.iter().any(|e| e.contains("also finds no")));
        assert!(out[2].evidence.iter().any(|e| e.contains("also finds no")));
    }

    #[test]
    fn spotlight_that_is_off_never_claims_a_second_confirmation() {
        // Spotlight answers "nothing" for everything, even the app that is always installed.
        let cancel = AtomicBool::new(false);
        let probe = |_: &str| Seen::NotFound;
        let out = second_check(vec![orphan("com.gone.app")], &probe, &cancel);
        assert_eq!(out.len(), 1);
        assert!(!out[0].evidence.iter().any(|e| e.contains("also finds no")));
        assert!(out[0]
            .evidence
            .iter()
            .any(|e| e.contains("could not be asked")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_spotlight_knows_finder_and_not_a_made_up_id() {
        match spotlight_bundle("com.apple.finder") {
            Seen::Found => assert_eq!(
                spotlight_bundle("com.fileporter.definitely-not-installed-xyz"),
                Seen::NotFound
            ),
            Seen::Unavailable => eprintln!("Spotlight unavailable here; skipped"),
            Seen::NotFound => eprintln!("Spotlight index empty here; skipped"),
        }
        assert_eq!(spotlight_bundle("bad id; rm -rf /"), Seen::Unavailable);
    }

    #[test]
    fn windows_name_matching_is_conservative() {
        let inv =
            WinInventory::from_names(["Mozilla Firefox", "Slack Technologies", "slack", "7-Zip"]);
        assert!(inv.knows("Mozilla"));
        assert!(inv.knows("Slack"));
        assert!(inv.knows("7-Zip"));
        assert!(inv.knows("ab"), "too short to judge: keep");
        assert!(!inv.knows("OldGameStudio"));
    }

    #[cfg(unix)]
    #[test]
    fn windows_detection_uses_age_inventory_and_protect_list() {
        let (_t, h) = home();
        let roots = vec![h.join("Roaming"), h.join("Local")];
        put(&h, "Roaming/OldGameStudio", 4000, 200);
        put(&h, "Roaming/Slack", 4000, 200);
        put(&h, "Local/RecentThing", 4000, 5);
        put(&h, "Local/Dropbox", 4000, 200);
        put(&h, "Local/Microsoft", 4000, 200);
        let inv = WinInventory::from_names(["Slack"]);
        let apps = detect_windows(&roots, &inv, SystemTime::now(), 90, &AtomicBool::new(false));
        let ids: Vec<_> = apps.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["OldGameStudio"]);
        assert_eq!(apps[0].locations[0].kind, Kind::AppData);
    }

    /// Manual check against the real Mac: `cargo test -p fp-fs
    /// real_machine_orphans -- --ignored --nocapture`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "reads the real user profile"]
    fn real_machine_orphans() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        let inv = installed_inventory_macos(&home);
        println!("installed apps found: {}", inv.len());
        let apps = detect_macos(
            &home,
            &inv,
            SystemTime::now(),
            MAC_MIN_AGE_DAYS,
            &AtomicBool::new(false),
        );
        for a in apps.iter().take(25) {
            println!(
                "{:<48} {:>12} bytes, {} location(s): {}",
                a.id,
                a.bytes,
                a.locations.len(),
                a.locations
                    .iter()
                    .map(|l| format!("{:?}", l.kind))
                    .collect::<Vec<_>>()
                    .join(",")
            );
        }
        println!("total orphan apps: {}", apps.len());
    }
}
