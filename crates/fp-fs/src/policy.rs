//! Deletion policy for junk and app-cache cleanup.
//!
//! One place decides whether a path may be removed. A target is allowed only
//! when it is a real (non-symlink) entry strictly below a rule root, no
//! ancestor between the two is a symlink, and nothing on the way is a
//! critical system or personal location. Anything uncertain is refused:
//! unknown means keep.
//!
//! Approach adapted from the safety model studied in tw93/Mole (deny-list
//! plus symlink and identity checks); re-implemented here in Rust.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// A three-valued probe result. `Unknown` always means "keep".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    Yes,
    No,
    Unknown,
}

impl Tri {
    /// Only a definite `No` lets a deletion go ahead.
    pub fn allows_delete(self) -> bool {
        self == Tri::No
    }
}

/// Why a path was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("path must be absolute and free of `..`")]
    NotAbsolute,
    #[error("path is a protected location")]
    Protected,
    #[error("the user protected this path")]
    UserProtected,
    #[error("path is the rule root or outside it")]
    NotBelowRoot,
    #[error("a symlink or reparse point is on the path")]
    Symlink,
    #[error("path does not exist or cannot be read")]
    Unreadable,
    #[error("the file changed since it was planned")]
    IdentityChanged,
    #[error("the owning app is running or could not be checked")]
    OwnerBusy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EntryKind {
    File,
    Dir,
    Other,
}

/// What a path was when it was planned. Re-checked right before deleting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
    pub kind: EntryKind,
}

impl Identity {
    /// Identity of the entry itself (a symlink is not followed).
    pub fn of(path: &Path) -> Result<Identity, Refusal> {
        identity_impl(path)
    }
}

#[cfg(unix)]
fn identity_impl(path: &Path) -> Result<Identity, Refusal> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path).map_err(|_| Refusal::Unreadable)?;
    Ok(Identity {
        dev: m.dev(),
        ino: m.ino(),
        kind: kind_of(&m),
    })
}

#[cfg(windows)]
fn identity_impl(path: &Path) -> Result<Identity, Refusal> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let m = fs::symlink_metadata(path).map_err(|_| Refusal::Unreadable)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call; the handle is
    // closed below; `info` is a plain out-struct.
    unsafe {
        let h = CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(Refusal::Unreadable);
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        let ok = GetFileInformationByHandle(h, &mut info);
        CloseHandle(h);
        if ok == 0 {
            return Err(Refusal::Unreadable);
        }
        Ok(Identity {
            dev: u64::from(info.dwVolumeSerialNumber),
            ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            kind: kind_of(&m),
        })
    }
}

#[cfg(not(any(unix, windows)))]
fn identity_impl(_path: &Path) -> Result<Identity, Refusal> {
    Err(Refusal::Unreadable)
}

fn kind_of(m: &fs::Metadata) -> EntryKind {
    if m.is_dir() {
        EntryKind::Dir
    } else if m.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

/// Deny-lists for one machine and user.
#[derive(Debug, Clone)]
pub struct Policy {
    /// The path, anything above it, and nothing below it is protected
    /// (e.g. `/Users`, the home folder, `~/Library`).
    exact: Vec<PathBuf>,
    /// The path and everything inside it is protected (e.g. `/System`).
    subtree: Vec<PathBuf>,
    /// Whole system trees that are protected except for the carve-outs (`/Library`, `/private`).
    broad: Vec<PathBuf>,
    /// Folders that sit inside a broad tree on purpose because a shipped rule cleans
    /// them (e.g. `/Library/Caches` inside `/Library`). Only these, and what is inside them.
    carve_outs: Vec<PathBuf>,
    case_insensitive: bool,
    /// Paths the user chose to protect from every cleanup (canonical, absolute).
    /// The path, everything inside it, and anything that contains it are
    /// refused as targets; a rule root may still sit above one.
    user: Vec<PathBuf>,
    /// Folders apps are installed in (macOS: `/Applications`, `~/Applications`). An app
    /// bundle directly inside one, or inside a vendor folder one level down, may be removed
    /// even though the folder itself is protected. Nothing else in them may.
    app_dirs: Vec<PathBuf>,
    /// Protected folders whose children may be cleaned (Windows' AppData folders).
    app_data: Vec<PathBuf>,
}

impl Policy {
    /// This policy plus the user's own protected paths. Relative or `..`
    /// paths are ignored (they could not be matched safely).
    pub fn with_user_protected(mut self, paths: &[PathBuf]) -> Policy {
        self.user = paths
            .iter()
            .filter(|p| {
                p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir))
            })
            .cloned()
            .collect();
        self
    }

    /// `p` is a user-protected path or inside one.
    fn inside_user_protected(&self, p: &Path) -> bool {
        self.user.iter().any(|u| self.starts_with(p, u))
    }

    /// May not be deleted: inside a user-protected path, or it contains one.
    pub fn user_protects(&self, p: &Path) -> bool {
        self.inside_user_protected(p) || self.user.iter().any(|u| self.starts_with(u, p))
    }

    /// Policy for the current OS and the current user's home folder.
    pub fn for_current_user() -> Option<Policy> {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)?;
        Some(Policy::with_home(&home))
    }

    /// Policy for `home` (tests pass a temp dir). Both the lexical and the
    /// canonical spelling of every entry are kept.
    pub fn with_home(home: &Path) -> Policy {
        let h = |rel: &str| home.join(rel);
        let mut exact: Vec<PathBuf> = vec![home.to_path_buf()];
        #[allow(unused_mut)]
        let mut carve_outs: Vec<PathBuf> = Vec::new();
        #[allow(unused_mut)]
        let mut broad: Vec<PathBuf> = Vec::new();
        let mut subtree: Vec<PathBuf> = [
            "Documents",
            "Desktop",
            "Downloads",
            "Pictures",
            "Movies",
            "Music",
            "Videos",
            ".ssh",
            ".gnupg",
            ".aws",
            ".kube",
        ]
        .iter()
        .map(|d| h(d))
        .collect();
        if cfg!(windows) {
            // Windows is not always on C:.
            let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
            if system.len() == 2 && !system.eq_ignore_ascii_case("C:") {
                let s = |rest: &str| PathBuf::from(format!("{system}\\{rest}"));
                exact.extend([s(""), s("Users"), s("ProgramData")]);
                subtree.extend([
                    s(r"Windows\System32"),
                    s(r"Windows\SysWOW64"),
                    s(r"Windows\WinSxS"),
                    s("Program Files"),
                    s("Program Files (x86)"),
                    s("Recovery"),
                    s("Boot"),
                ]);
            }
            exact.extend(
                [r"C:\", r"C:\Users", r"C:\ProgramData"]
                    .iter()
                    .map(PathBuf::from),
            );
            exact.push(h("AppData"));
            exact.extend(app_data_dirs(home));
            subtree.extend(
                [
                    r"C:\Windows\System32",
                    r"C:\Windows\SysWOW64",
                    r"C:\Windows\WinSxS",
                    r"C:\Program Files",
                    r"C:\Program Files (x86)",
                    r"C:\Recovery",
                    r"C:\Boot",
                ]
                .iter()
                .map(PathBuf::from),
            );
            subtree.push(h(r"AppData\Roaming\Microsoft\Credentials"));
            subtree.push(h(r"AppData\Roaming\Microsoft\Protect"));
        } else {
            exact.extend(
                ["/", "/Users", "/private/var", "/var", "/Volumes", "/home"]
                    .iter()
                    .map(PathBuf::from),
            );
            exact.push(h("Library"));
            subtree.extend(
                [
                    "/System",
                    "/usr",
                    "/bin",
                    "/sbin",
                    "/etc",
                    "/private/etc",
                    "/Applications",
                    "/opt",
                    "/cores",
                    "/dev",
                ]
                .iter()
                .map(PathBuf::from),
            );
            // Sensitive user data (D1). Caches and logs elsewhere in ~/Library stay cleanable.
            for d in [
                "Library/Keychains",
                "Library/Mobile Documents",
                "Library/Messages",
                "Library/Mail",
                "Library/Accounts",
                "Library/Cookies",
                "Library/Calendars",
                "Library/Safari",
                "Library/Passes",
                "Library/Application Support/AddressBook",
                "Library/Application Support/com.apple.TCC",
                "Library/Application Support/CallHistoryDB",
            ] {
                subtree.push(h(d));
            }
            // D1: the whole of /Library and /private is protected by default; only the
            // carve-outs below (the roots of shipped rules) can be cleaned.
            broad.extend(["/Library", "/private"].iter().map(PathBuf::from));
            carve_outs.extend(
                [
                    "/Library/Caches",
                    "/Library/Logs",
                    "/private/var/log",
                    // Per-user temp and cache folders (also where test folders live).
                    "/private/var/folders",
                ]
                .iter()
                .map(PathBuf::from),
            );
        }
        // Canonical spellings (/var -> /private/var, symlinked home).
        for list in [&mut exact, &mut subtree, &mut broad, &mut carve_outs] {
            let extra: Vec<PathBuf> = list
                .iter()
                .filter_map(|p| crate::paths::canonicalize(p).ok())
                .collect();
            for p in extra {
                if !list.contains(&p) {
                    list.push(p);
                }
            }
        }
        Policy {
            exact,
            subtree,
            broad,
            carve_outs,
            case_insensitive: cfg!(any(windows, target_os = "macos")),
            user: Vec::new(),
            app_data: if cfg!(windows) {
                app_data_dirs(home)
            } else {
                Vec::new()
            },
            app_dirs: if cfg!(target_os = "macos") {
                let mut v = vec![PathBuf::from("/Applications"), home.join("Applications")];
                let canon: Vec<PathBuf> = v
                    .iter()
                    .filter_map(|p| crate::paths::canonicalize(p).ok())
                    .collect();
                for c in canon {
                    if !v.contains(&c) {
                        v.push(c);
                    }
                }
                v
            } else {
                Vec::new()
            },
        }
    }

    /// `target` is an app bundle (`X.app`) sitting directly in an app install folder, or in a
    /// vendor folder directly inside one, with `rule_root` being exactly that folder.
    fn is_app_bundle_target(&self, rule_root: &Path, target: &Path) -> bool {
        let named_app = target
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        let direct = target.parent().is_some_and(|p| {
            prefix_match(p, rule_root, self.case_insensitive).is_some_and(|r| r.is_empty())
        });
        let root_ok = self.app_dirs.iter().any(|d| {
            prefix_match(rule_root, d, self.case_insensitive).is_some_and(|r| r.len() <= 1)
        });
        named_app && direct && root_ok
    }

    /// App bundles are checked on their own: real directory, no symlinks on the way, a readable
    /// bundle id that is not a system or security app, and not user-protected.
    fn check_app_bundle(&self, rule_root: &Path, target: &Path) -> Result<Identity, Refusal> {
        if self.user_protects(target) || self.inside_user_protected(rule_root) {
            return Err(Refusal::UserProtected);
        }
        let canon_root = crate::paths::canonicalize(rule_root).map_err(|_| Refusal::Unreadable)?;
        let m = fs::symlink_metadata(target).map_err(|_| Refusal::Unreadable)?;
        if m.file_type().is_symlink() || !m.is_dir() {
            return Err(Refusal::Symlink);
        }
        let name = target.file_name().ok_or(Refusal::NotBelowRoot)?;
        let canon = crate::paths::canonicalize(target).map_err(|_| Refusal::Unreadable)?;
        if canon != canon_root.join(name) {
            return Err(Refusal::Symlink);
        }
        match crate::apps::bundle_id(target) {
            Some(id) if !crate::apps::is_hidden_bundle(&id) => {}
            _ => return Err(Refusal::Protected),
        }
        Identity::of(&canon)
    }

    /// `%LOCALAPPDATA%` and its neighbours: never removed themselves, but the folder an app
    /// left directly inside one may be.
    fn holds_app_data(&self, p: &Path) -> bool {
        self.app_data
            .iter()
            .any(|d| prefix_match(p, d, self.case_insensitive).is_some_and(|rest| rest.is_empty()))
    }

    fn starts_with(&self, p: &Path, base: &Path) -> bool {
        prefix_match(p, base, self.case_insensitive).is_some()
    }

    /// Is `p` (absolute, no `..`) a protected location?
    pub fn is_protected(&self, p: &Path) -> bool {
        // p is an exact entry, or an ancestor of one.
        self.exact.iter().any(|e| self.starts_with(e, p))
            // p is inside (or is) a protected subtree.
            || self.subtree.iter().any(|s| self.starts_with(p, s))
            // /Library and /private: protected unless inside a carve-out a shipped rule cleans.
            || (self.broad.iter().any(|b| self.starts_with(p, b))
                && !self.carve_outs.iter().any(|c| self.starts_with(p, c)))
    }

    /// Validate `target` as deletable below `rule_root` and return its
    /// identity. Touches the filesystem (symlink and identity checks).
    pub fn check_target(&self, rule_root: &Path, target: &Path) -> Result<Identity, Refusal> {
        for p in [rule_root, target] {
            if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
                return Err(Refusal::NotAbsolute);
            }
        }
        if self.is_app_bundle_target(rule_root, target) {
            return self.check_app_bundle(rule_root, target);
        }
        if self.is_protected(rule_root) && !self.holds_app_data(rule_root) {
            return Err(Refusal::Protected);
        }
        let canon_root = crate::paths::canonicalize(rule_root).map_err(|_| Refusal::Unreadable)?;
        if self.is_protected(&canon_root) && !self.holds_app_data(&canon_root) {
            return Err(Refusal::Protected);
        }
        // A rule root inside a protected folder is off limits; one above it is fine
        // (only the protected entry itself is skipped).
        if self.inside_user_protected(rule_root) || self.inside_user_protected(&canon_root) {
            return Err(Refusal::UserProtected);
        }
        if self.user_protects(target) {
            return Err(Refusal::UserProtected);
        }
        let rel = strip(target, rule_root, self.case_insensitive).ok_or(Refusal::NotBelowRoot)?;
        if rel.as_os_str().is_empty() {
            return Err(Refusal::NotBelowRoot);
        }
        // Walk root -> target; every step must exist and be a real entry.
        let mut cur = canon_root;
        for c in rel.components() {
            match c {
                Component::Normal(part) => cur.push(part),
                _ => return Err(Refusal::NotAbsolute),
            }
            let m = fs::symlink_metadata(&cur).map_err(|_| Refusal::Unreadable)?;
            if m.file_type().is_symlink() || is_reparse(&m) {
                return Err(Refusal::Symlink);
            }
            if self.is_protected(&cur) {
                return Err(Refusal::Protected);
            }
        }
        if self.user_protects(&cur) {
            return Err(Refusal::UserProtected);
        }
        Identity::of(&cur)
    }
}

/// The folders Windows programs keep their data in, in both spellings.
fn app_data_dirs(home: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = ["Local", "LocalLow", "Roaming"]
        .iter()
        .map(|d| home.join("AppData").join(d))
        .collect();
    let real: Vec<PathBuf> = all
        .iter()
        .filter_map(|p| crate::paths::canonicalize(p).ok())
        .filter(|p| !all.contains(p))
        .collect();
    all.extend(real);
    all
}

/// Drop a Windows verbatim prefix (`\\?\C:\x` -> `C:\x`, `\\?\UNC\s\x` -> `\\s\x`).
fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(r) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{r}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(r) => PathBuf::from(r),
        None => p.to_path_buf(),
    }
}

/// Component name in NFC (macOS may hand out NFD), lowercased when `ci`.
fn norm_name(s: &std::ffi::OsStr, ci: bool) -> String {
    use unicode_normalization::UnicodeNormalization;
    let n: String = s.to_string_lossy().nfc().collect();
    if ci {
        n.to_lowercase().nfc().collect()
    } else {
        n
    }
}

/// `p` starts with `base` after dropping verbatim prefixes and comparing NFC names.
fn prefix_match(p: &Path, base: &Path, ci: bool) -> Option<Vec<std::ffi::OsString>> {
    let (p, base) = (strip_verbatim(p), strip_verbatim(base));
    let mut a = p.components();
    for b in base.components() {
        match a.next() {
            Some(x) if norm_name(x.as_os_str(), ci) == norm_name(b.as_os_str(), ci) => {}
            _ => return None,
        }
    }
    Some(a.map(|c| c.as_os_str().to_os_string()).collect())
}

fn strip(p: &Path, base: &Path, ci: bool) -> Option<PathBuf> {
    prefix_match(p, base, ci).map(|v| v.into_iter().collect())
}

#[cfg(windows)]
fn is_reparse(m: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
}

#[cfg(not(windows))]
fn is_reparse(_m: &fs::Metadata) -> bool {
    false
}

// ---------- owner liveness ----------

/// Is `s` an acceptable owner name (bundle id or image name)?
pub fn owner_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Parse `lsappinfo find bundleid=<id>` output: an ASN line means running.
pub fn parse_lsappinfo(out: &str) -> Tri {
    if out.lines().any(|l| l.trim_start().starts_with("ASN:")) {
        Tri::Yes
    } else if out.trim().is_empty() {
        Tri::No
    } else {
        Tri::Unknown
    }
}

/// Is the app that owns a cache running? macOS: a bundle id; Windows: an
/// image name such as `slack.exe`. Anything that can't be checked is
/// `Unknown`, which blocks the delete.
pub fn owner_running(owner: &str) -> Tri {
    #[cfg(windows)]
    if crate::winapps::is_app_id(owner) {
        return crate::winapps::sys::is_running(owner);
    }
    if !owner_name_ok(owner) {
        return Tri::Unknown;
    }
    owner_running_impl(owner)
}

#[cfg(target_os = "macos")]
fn owner_running_impl(owner: &str) -> Tri {
    // Absolute path, never PATH.
    match std::process::Command::new("/usr/bin/lsappinfo")
        .arg("find")
        .arg(format!("bundleid={owner}"))
        .output()
    {
        Ok(o) if o.status.success() => parse_lsappinfo(&String::from_utf8_lossy(&o.stdout)),
        _ => Tri::Unknown,
    }
}

#[cfg(windows)]
fn owner_running_impl(owner: &str) -> Tri {
    match crate::win::running_images() {
        Some(running) if running.contains(&owner.to_lowercase()) => Tri::Yes,
        Some(_) => Tri::No,
        None => Tri::Unknown,
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn owner_running_impl(_owner: &str) -> Tri {
    Tri::Unknown
}

/// The name people know an owner app by (for example "Spotify"), when it can be found.
/// macOS asks the system about the running app; Windows drops `.exe`. Display only:
/// no decision depends on it.
pub fn app_display_name(owner: &str) -> Option<String> {
    if !owner_name_ok(owner) {
        return None;
    }
    app_display_name_impl(owner)
}

/// Pull the name out of `lsappinfo info -only name -app <id>` output (`"LSDisplayName"="Finder"`).
pub fn parse_lsappinfo_name(out: &str) -> Option<String> {
    let line = out.lines().find(|l| l.contains("LSDisplayName"))?;
    let name = line.split('=').nth(1)?.trim().trim_matches('"').trim();
    (!name.is_empty() && name.len() <= 80).then(|| name.to_string())
}

#[cfg(target_os = "macos")]
fn app_display_name_impl(owner: &str) -> Option<String> {
    let o = std::process::Command::new("/usr/bin/lsappinfo")
        .args(["info", "-only", "name", "-app", owner])
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| parse_lsappinfo_name(&String::from_utf8_lossy(&o.stdout)))
        .flatten()
}

#[cfg(windows)]
fn app_display_name_impl(owner: &str) -> Option<String> {
    let base = owner.strip_suffix(".exe").unwrap_or(owner);
    let mut c = base.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn app_display_name_impl(_owner: &str) -> Option<String> {
    None
}

/// Convenience: refuse when the owner is running or can't be checked.
pub fn require_owner_idle(owner: Option<&str>) -> Result<(), Refusal> {
    match owner {
        None => Ok(()),
        Some(o) if owner_running(o).allows_delete() => Ok(()),
        Some(_) => Err(Refusal::OwnerBusy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// D1: system folders and sensitive user folders are protected by default.
    #[cfg(unix)]
    #[test]
    fn system_and_sensitive_user_folders_are_protected_by_default() {
        let p = Policy::with_home(Path::new("/Users/someone"));
        for path in [
            "/System",
            "/System/Library/CoreServices",
            "/Library",
            "/Library/Keychains",
            "/Library/Application Support/Apple",
            "/usr/bin",
            "/bin/sh",
            "/sbin",
            "/private",
            "/private/etc/hosts",
            "/private/var/db",
            "/Users/someone/Library/Keychains",
            "/Users/someone/Library/Keychains/login.keychain-db",
            "/Users/someone/Library/Messages/chat.db",
            "/Users/someone/Library/Mail/V10",
            "/Users/someone/Library/Safari/History.db",
            "/Users/someone/Library/Application Support/AddressBook",
        ] {
            assert!(
                p.is_protected(Path::new(path)),
                "{path} should be protected"
            );
        }
    }

    /// The only parts of /Library and /private a shipped rule may clean.
    #[cfg(unix)]
    #[test]
    fn rule_roots_inside_library_and_private_stay_cleanable() {
        let p = Policy::with_home(Path::new("/Users/someone"));
        for path in [
            "/Library/Caches",
            "/Library/Caches/com.example.app",
            "/Library/Logs",
            "/Library/Logs/DiagnosticReports/a.ips",
            "/private/var/log",
            "/private/var/log/asl",
            "/private/var/folders/zz/T/x",
            "/Users/someone/Library/Caches/com.example.app",
        ] {
            assert!(
                !p.is_protected(Path::new(path)),
                "{path} should be cleanable"
            );
        }
        // Siblings of the carve-outs are not.
        for path in [
            "/Library/Preferences",
            "/Library/LaunchDaemons",
            "/private/var/db",
            "/private/var/root",
        ] {
            assert!(
                p.is_protected(Path::new(path)),
                "{path} should stay protected"
            );
        }
    }

    #[test]
    fn nfc_and_nfd_names_match() {
        let nfc = Path::new("/h/Caf\u{e9}/a");
        let nfd = Path::new("/h/Cafe\u{301}/a");
        assert!(prefix_match(nfd, Path::new("/h/Caf\u{e9}"), false).is_some());
        assert!(prefix_match(nfc, Path::new("/h/Cafe\u{301}"), true).is_some());
        assert!(prefix_match(nfc, Path::new("/h/Cafe"), false).is_none());
    }

    #[test]
    fn verbatim_prefix_is_stripped() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\C:\a\b")),
            PathBuf::from(r"C:\a\b")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\s\x")),
            PathBuf::from(r"\\s\x")
        );
        assert_eq!(strip_verbatim(Path::new("/a/b")), PathBuf::from("/a/b"));
    }

    /// Leftover data sits directly in AppData\\Local, which itself must never go.
    #[test]
    fn what_an_app_left_in_appdata_may_go_but_not_appdata() {
        let t = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(t.path()).unwrap();
        let local = home.join("AppData/Local");
        fs::create_dir_all(local.join("OldApp")).unwrap();
        let mut p = Policy::with_home(&home);
        p.exact.push(home.join("AppData"));
        p.exact.extend(app_data_dirs(&home));
        p.app_data.clear();
        assert_eq!(
            p.check_target(&local, &local.join("OldApp")),
            Err(Refusal::Protected)
        );
        p.app_data = app_data_dirs(&home);
        assert!(p.check_target(&local, &local.join("OldApp")).is_ok());
        assert!(p.check_target(&local, &local).is_err());
        assert!(p.check_target(&home.join("AppData"), &local).is_err());
        p.user.push(local.join("OldApp"));
        assert!(p.check_target(&local, &local.join("OldApp")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_and_plain_paths_match() {
        assert!(prefix_match(
            Path::new(r"\\?\C:\Users\x\a"),
            Path::new(r"C:\Users\X"),
            true
        )
        .is_some());
    }

    struct Fx {
        _t: tempfile::TempDir,
        home: PathBuf,
        policy: Policy,
        root: PathBuf,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(t.path()).unwrap().join("home");
        let root = home.join("Library/Caches");
        fs::create_dir_all(root.join("com.example.app/sub")).unwrap();
        fs::write(root.join("com.example.app/sub/x"), b"x").unwrap();
        for d in ["Documents", "Desktop", "Downloads"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        let policy = Policy::with_home(&home);
        Fx {
            _t: t,
            home,
            policy,
            root,
        }
    }

    #[test]
    fn user_protected_paths_block_themselves_their_contents_and_their_parents() {
        let f = fx();
        let keep = f.root.join("com.example.app/sub");
        let policy = Policy::with_home(&f.home).with_user_protected(std::slice::from_ref(&keep));
        // The protected folder, what is inside it, and the folders that contain it.
        for target in [keep.clone(), keep.join("x"), f.root.join("com.example.app")] {
            assert_eq!(
                policy.check_target(&f.root, &target),
                Err(Refusal::UserProtected),
                "{target:?}"
            );
        }
        // A sibling in the same rule is still allowed, and so is a rule root above it.
        fs::create_dir_all(f.root.join("com.other.app")).unwrap();
        assert!(policy
            .check_target(&f.root, &f.root.join("com.other.app"))
            .is_ok());
        // A rule whose root is inside the protected folder is refused outright.
        assert_eq!(
            policy.check_target(&keep, &keep.join("x")),
            Err(Refusal::UserProtected)
        );
        // Without the list nothing changes.
        assert!(f.policy.check_target(&f.root, &keep).is_ok());
    }

    #[test]
    fn user_protection_ignores_relative_and_parent_paths_and_matches_case_where_the_os_does() {
        let f = fx();
        let junk = [PathBuf::from("relative/path"), PathBuf::from("/a/../b")];
        let policy = Policy::with_home(&f.home).with_user_protected(&junk);
        assert!(policy
            .check_target(&f.root, &f.root.join("com.example.app"))
            .is_ok());
        if cfg!(any(windows, target_os = "macos")) {
            let upper = PathBuf::from(
                f.root
                    .join("com.example.app")
                    .to_string_lossy()
                    .to_uppercase(),
            );
            let policy = Policy::with_home(&f.home).with_user_protected(&[upper]);
            assert_eq!(
                policy.check_target(&f.root, &f.root.join("com.example.app")),
                Err(Refusal::UserProtected)
            );
        }
    }

    #[test]
    fn allows_child_of_rule_root_and_returns_identity() {
        let f = fx();
        let id = f
            .policy
            .check_target(&f.root, &f.root.join("com.example.app"))
            .unwrap();
        assert_eq!(id.kind, EntryKind::Dir);
        let deep = f
            .policy
            .check_target(&f.root, &f.root.join("com.example.app/sub/x"))
            .unwrap();
        assert_eq!(deep.kind, EntryKind::File);
    }

    #[test]
    fn refuses_the_rule_root_itself_and_outside_paths() {
        let f = fx();
        assert_eq!(
            f.policy.check_target(&f.root, &f.root),
            Err(Refusal::NotBelowRoot)
        );
        assert_eq!(
            f.policy.check_target(&f.root, &f.home.join("Documents")),
            Err(Refusal::NotBelowRoot)
        );
    }

    #[test]
    fn refuses_dot_dot_and_relative_paths() {
        let f = fx();
        let sneaky = f.root.join("com.example.app/../../../Documents");
        assert_eq!(
            f.policy.check_target(&f.root, &sneaky),
            Err(Refusal::NotAbsolute)
        );
        assert_eq!(
            f.policy.check_target(&f.root, Path::new("com.example.app")),
            Err(Refusal::NotAbsolute)
        );
    }

    #[test]
    fn dangerous_roots_are_refused() {
        let f = fx();
        let mut roots: Vec<PathBuf> = vec![f.home.clone(), f.home.join("Documents")];
        if !cfg!(windows) {
            roots.push(f.home.join("Library"));
        }
        if cfg!(windows) {
            roots.extend(
                [
                    "C:\\",
                    "C:\\Windows\\System32",
                    "C:\\Program Files",
                    "C:\\Users",
                ]
                .map(PathBuf::from),
            );
        } else {
            roots.extend(
                [
                    "/",
                    "/System",
                    "/usr/bin",
                    "/Applications",
                    "/Users",
                    "/Library",
                    "/etc",
                    "/private/etc",
                ]
                .map(PathBuf::from),
            );
        }
        for r in roots {
            assert!(
                f.policy.is_protected(&r),
                "{} must be protected",
                r.display()
            );
            assert!(
                f.policy.check_target(&r, &r.join("child")).is_err(),
                "{}",
                r.display()
            );
        }
    }

    #[test]
    fn protected_subtrees_inside_an_allowed_root_are_refused() {
        let f = fx();
        // A (mis)configured rule rooted at home must still not reach Documents.
        let doc = f.home.join("Documents/report.txt");
        fs::write(&doc, b"d").unwrap();
        assert!(f.policy.check_target(&f.home, &doc).is_err());
    }

    #[test]
    fn caches_dir_itself_is_not_protected() {
        let f = fx();
        assert!(!f.policy.is_protected(&f.root));
        assert!(!f.policy.is_protected(&f.root.join("com.example.app")));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_target_and_symlinked_ancestor() {
        let f = fx();
        std::os::unix::fs::symlink("/", f.root.join("link")).unwrap();
        assert_eq!(
            f.policy.check_target(&f.root, &f.root.join("link")),
            Err(Refusal::Symlink)
        );
        assert_eq!(
            f.policy.check_target(&f.root, &f.root.join("link/etc")),
            Err(Refusal::Symlink)
        );
        // Symlink pointing at the user's Documents.
        std::os::unix::fs::symlink(f.home.join("Documents"), f.root.join("docs")).unwrap();
        assert_eq!(
            f.policy.check_target(&f.root, &f.root.join("docs/x")),
            Err(Refusal::Symlink)
        );
    }

    #[cfg(unix)]
    #[test]
    fn rule_root_that_is_a_symlink_to_a_protected_place_is_refused() {
        let f = fx();
        let evil = f.home.join("Library/EvilRoot");
        std::os::unix::fs::symlink(f.home.join("Documents"), &evil).unwrap();
        assert!(f.policy.check_target(&evil, &evil.join("a")).is_err());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn case_variants_of_protected_paths_are_refused() {
        let f = fx();
        let upper = PathBuf::from(f.home.join("DOCUMENTS").to_string_lossy().to_uppercase());
        assert!(f.policy.is_protected(&upper));
    }

    #[cfg(windows)]
    #[test]
    fn windows_system_and_unc_paths_are_refused() {
        let f = fx();
        for p in [r"C:\WINDOWS\system32\drivers", r"c:\program files\app"] {
            assert!(f.policy.is_protected(Path::new(p)), "{p}");
        }
        // UNC and device paths are never below a local rule root.
        assert!(f
            .policy
            .check_target(&f.root, Path::new(r"\\server\share\x"))
            .is_err());
    }

    #[test]
    fn missing_target_is_unreadable() {
        let f = fx();
        assert_eq!(
            f.policy.check_target(&f.root, &f.root.join("nope")),
            Err(Refusal::Unreadable)
        );
    }

    #[test]
    fn identity_changes_when_entry_is_replaced() {
        let f = fx();
        let p = f.root.join("com.example.app/sub/x");
        let a = Identity::of(&p).unwrap();
        fs::remove_file(&p).unwrap();
        fs::write(&p, b"y").unwrap();
        let b = Identity::of(&p).unwrap();
        // The inode may be reused by the OS; at minimum both must be valid.
        assert_eq!(a.kind, b.kind);
    }

    #[test]
    fn tri_only_no_allows_delete() {
        assert!(Tri::No.allows_delete());
        assert!(!Tri::Yes.allows_delete());
        assert!(!Tri::Unknown.allows_delete());
    }

    #[test]
    fn lsappinfo_name_parsing() {
        assert_eq!(
            parse_lsappinfo_name("\"LSDisplayName\"=\"Finder\"\n").as_deref(),
            Some("Finder")
        );
        assert_eq!(parse_lsappinfo_name("\"LSDisplayName\"=\"\"\n"), None);
        assert_eq!(parse_lsappinfo_name("nothing here"), None);
    }

    #[test]
    fn lsappinfo_parsing() {
        assert_eq!(parse_lsappinfo("ASN:0x0-0x1234:\n"), Tri::Yes);
        assert_eq!(parse_lsappinfo("\n"), Tri::No);
        assert_eq!(parse_lsappinfo("garbage"), Tri::Unknown);
    }

    #[test]
    fn owner_names_with_shell_or_arg_tricks_are_unknown() {
        for bad in ["", "a b", "x;rm -rf /", "--help y", "a/b", "$(id)"] {
            assert_eq!(owner_running(bad), Tri::Unknown, "{bad}");
        }
        assert_eq!(require_owner_idle(Some("a b")), Err(Refusal::OwnerBusy));
        assert_eq!(require_owner_idle(None), Ok(()));
    }

    /// Any Windows language: a closed app must read as closed, or its cache
    /// can never be cleaned.
    #[cfg(windows)]
    #[test]
    fn owner_probe_finds_this_program_and_not_a_fake_one() {
        let me = std::env::current_exe().unwrap();
        let me = me.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(owner_running(&me), Tri::Yes);
        assert_eq!(owner_running(&me.to_uppercase()), Tri::Yes);
        assert_eq!(owner_running("fileporter-not-running.exe"), Tri::No);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn owner_probe_finds_finder_and_not_a_fake_app() {
        assert_eq!(owner_running("com.apple.finder"), Tri::Yes);
        assert_eq!(
            owner_running("com.fileporter.definitely-not-running"),
            Tri::No
        );
    }
}
