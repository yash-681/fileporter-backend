//! Platform facts and capability flags. Real Windows/macOS adapters grow here
//! (and in `fp-fs`) during Milestone 8.

use std::path::{Path, PathBuf};

use fp_core::dto::{
    Capabilities, ComputerAccessStatus, FullDiskAccessStatus, Os, PrivacySettingsPane,
    ProposedLocation,
};
#[cfg(target_os = "macos")]
use fp_core::dto::{FolderAccessStatus, ProtectedFolderAccess};
#[cfg(not(target_os = "macos"))]
use fp_core::ErrorCode;
use fp_core::{AppError, AppResult};

pub fn os_version() -> String {
    let info = os_info::get();
    os_text(
        &info.os_type().to_string(),
        info.edition(),
        &info.version().to_string(),
    )
}

/// Windows 11 still reports itself as version 10.0, so its product name goes
/// first there ("Windows 11 Pro (10.0.22631)").
fn os_text(name: &str, edition: Option<&str>, version: &str) -> String {
    match edition {
        Some(edition) if edition.starts_with("Windows") => format!("{edition} ({version})"),
        _ => format!("{name} {version}"),
    }
}

/// Default device name shown to other computers: the OS host name, without a
/// `.local` suffix.
pub fn device_name() -> String {
    let raw = gethostname::gethostname().to_string_lossy().into_owned();
    let name = raw.trim_end_matches(".local").trim();
    if name.is_empty() {
        "FilePorter device".to_string()
    } else {
        name.to_string()
    }
}

pub fn capabilities() -> Capabilities {
    let os = Os::current();
    Capabilities {
        os,
        trash: true,
        // macOS says where a trashed file landed and the Recycle Bin's own notes
        // tell it on Windows (fp_fs::trash, fp_fs::recycle); the Linux trash
        // doesn't, so undo there tells the user to restore by hand.
        trash_undo: matches!(os, Os::Macos | Os::Windows),
        lan_discovery: true,
        folder_monitoring: true,
        resumable_transfers: true,
        keep_awake: fp_net::awake::supported(),
        long_paths: true,
        trash_label: fp_core::text::BIN.to_string(),
        file_manager_label: match os {
            Os::Macos => "Finder",
            Os::Windows => "File Explorer",
            Os::Linux => "Files",
        }
        .to_string(),
    }
}

/// Check common macOS protected folders without reading their contents.
/// Full Disk Access is inferred only from existing locations that are
/// protected by macOS; it remains unknown when none can be probed.
pub fn computer_access_status() -> AppResult<ComputerAccessStatus> {
    #[cfg(not(target_os = "macos"))]
    {
        Ok(ComputerAccessStatus {
            full_disk_access: FullDiskAccessStatus::NotApplicable,
            protected_folders: Vec::new(),
        })
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| {
                AppError::internal("FilePorter couldn't locate the current user's home folder.")
            })?;
        Ok(computer_access_status_for_home(&home))
    }
}

/// Whether macOS lets FilePorter read everything the user can. Only looks at
/// places that macOS refuses silently: unlike Desktop or Downloads, reading
/// them never shows a question.
pub fn full_disk_access() -> FullDiskAccessStatus {
    #[cfg(not(target_os = "macos"))]
    {
        FullDiskAccessStatus::NotApplicable
    }
    #[cfg(target_os = "macos")]
    {
        #[cfg(feature = "e2e")]
        if let Some(status) = crate::e2e::full_disk_access() {
            return status;
        }
        let Some(home) = dirs::home_dir() else {
            return FullDiskAccessStatus::Unknown;
        };
        // The first exists on every Mac; the others back it up.
        let probes = [
            "Library/Application Support/com.apple.TCC",
            "Library/Safari",
            "Library/Mail",
        ]
        .map(|path| probe_folder(&home.join(path)));
        full_disk_access_status(&probes)
    }
}

#[cfg(target_os = "macos")]
fn computer_access_status_for_home(home: &std::path::Path) -> ComputerAccessStatus {
    let protected_folders = [
        "Desktop",
        "Documents",
        "Downloads",
        "Pictures",
        "Movies",
        "Music",
    ]
    .into_iter()
    .map(|name| ProtectedFolderAccess {
        path: name.to_string(),
        status: probe_folder(&home.join(name)),
    })
    .collect();

    let probes = [
        "Library/Mail",
        "Library/Messages",
        "Library/Safari",
        "Library/Calendars",
    ]
    .into_iter()
    .map(|path| probe_folder(&home.join(path)))
    .collect::<Vec<_>>();
    let full_disk_access = full_disk_access_status(&probes);

    ComputerAccessStatus {
        full_disk_access,
        protected_folders,
    }
}

#[cfg(target_os = "macos")]
fn full_disk_access_status(probes: &[FolderAccessStatus]) -> FullDiskAccessStatus {
    let existing = probes
        .iter()
        .filter(|status| **status != FolderAccessStatus::Unavailable)
        .collect::<Vec<_>>();
    if existing.is_empty() {
        FullDiskAccessStatus::Unknown
    } else if existing
        .iter()
        .all(|status| **status == FolderAccessStatus::Accessible)
    {
        FullDiskAccessStatus::Granted
    } else if existing
        .iter()
        .any(|status| **status == FolderAccessStatus::Restricted)
    {
        FullDiskAccessStatus::Restricted
    } else {
        FullDiskAccessStatus::Unknown
    }
}

#[cfg(target_os = "macos")]
fn probe_folder(path: &std::path::Path) -> FolderAccessStatus {
    match std::fs::read_dir(path) {
        Ok(mut entries) => match entries.next() {
            Some(Err(error)) => folder_access_error(&error),
            Some(Ok(_)) | None => FolderAccessStatus::Accessible,
        },
        Err(error) => folder_access_error(&error),
    }
}

#[cfg(target_os = "macos")]
fn folder_access_error(error: &std::io::Error) -> FolderAccessStatus {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => FolderAccessStatus::Restricted,
        std::io::ErrorKind::NotFound => FolderAccessStatus::Unavailable,
        _ => FolderAccessStatus::Error,
    }
}

pub fn open_privacy_settings(pane: PrivacySettingsPane) -> AppResult<()> {
    #[cfg(target_os = "macos")]
    {
        let url = match pane {
            PrivacySettingsPane::FilesAndFolders => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders"
            }

            PrivacySettingsPane::FullDiskAccess => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
            }
        };
        let status = std::process::Command::new("open")
            .arg(url)
            .status()
            .map_err(|error| AppError::from_io(&error))?;
        if status.success() {
            return Ok(());
        }
        Err(AppError::internal(
            "macOS couldn't open the requested Privacy & Security settings pane.",
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pane;
        Err(AppError::new(
            ErrorCode::InvalidInput,
            "Privacy & Security deep links are only available on macOS.",
        ))
    }
}

// ---------------------------------------------------- batch folder access

/// The standard locations `computer_access_propose`/`computer_access_grant`
/// know about by a stable id: real OS "known folder" lookups (`dirs`),
/// resolved fresh on every call so a user who moved e.g. Documents
/// elsewhere, or a drive that reconnects, is picked up without caching.
fn named_locations() -> [(&'static str, &'static str, Option<PathBuf>); 7] {
    [
        ("home", "Home", dirs::home_dir()),
        ("desktop", "Desktop", dirs::desktop_dir()),
        ("documents", "Documents", dirs::document_dir()),
        ("downloads", "Downloads", dirs::download_dir()),
        ("pictures", "Pictures", dirs::picture_dir()),
        ("videos", "Videos", dirs::video_dir()),
        ("music", "Music", dirs::audio_dir()),
    ]
}

/// Candidate standard locations not already granted, from real `named`
/// entries (id, label, resolved path or `None` if this OS/account has none)
/// plus `home`'s other direct, visible subfolders. Pure and parameterised so
/// tests can supply a fake home instead of the real machine's.
fn propose_from(
    named: &[(&str, &str, Option<PathBuf>)],
    home: Option<&Path>,
    granted: &[PathBuf],
) -> Vec<ProposedLocation> {
    let is_granted = |p: &Path| granted.iter().any(|g| g == p);
    let mut known = Vec::new();
    let mut out = Vec::new();
    for (id, label, path) in named {
        let Some(path) = path else { continue };
        if !path.is_dir() {
            continue;
        }
        let canonical = fp_fs::paths::canonicalize(path).unwrap_or_else(|_| path.clone());
        known.push(canonical.clone());
        if is_granted(&canonical) {
            continue;
        }
        out.push(ProposedLocation {
            id: (*id).to_string(),
            display_name: (*label).to_string(),
            path: canonical.to_string_lossy().into_owned(),
        });
    }
    if let Some(home) = home {
        if let Ok(entries) = std::fs::read_dir(home) {
            let mut others: Vec<_> = entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                .collect();
            others.sort_by_key(|entry| entry.file_name());
            for entry in others {
                let path = entry.path();
                let canonical = fp_fs::paths::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if known.contains(&canonical) || is_granted(&canonical) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                out.push(ProposedLocation {
                    id: format!("other:{name}"),
                    display_name: name,
                    path: canonical.to_string_lossy().into_owned(),
                });
            }
        }
    }
    out
}

pub fn computer_access_propose(granted: &[PathBuf]) -> Vec<ProposedLocation> {
    propose_from(&named_locations(), dirs::home_dir().as_deref(), granted)
}

/// Reject a path component that could escape `home` (`..`, a separator, or
/// empty) before it's ever joined onto a real path.
fn safe_child_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

/// An id from `computer_access_propose` back to its path, resolved fresh
/// (not cached), so a folder renamed or removed since is simply `missing`.
/// Pure and parameterised the same way as [`propose_from`].
fn resolve_from(
    named: &[(&str, &str, Option<PathBuf>)],
    home: Option<&Path>,
    id: &str,
) -> Option<PathBuf> {
    if let Some(name) = id.strip_prefix("other:") {
        if !safe_child_name(name) {
            return None;
        }
        return Some(home?.join(name));
    }
    named
        .iter()
        .find(|(key, _, _)| *key == id)
        .and_then(|(_, _, path)| path.clone())
}

pub fn resolve_standard_location(id: &str) -> Option<PathBuf> {
    resolve_from(&named_locations(), dirs::home_dir().as_deref(), id)
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use super::*;
    use super::{named_locations, propose_from, resolve_from};
    use std::path::PathBuf;

    #[test]
    fn windows_11_is_not_called_windows_10() {
        assert_eq!(
            super::os_text("Windows", Some("Windows 11 Pro"), "10.0.22631"),
            "Windows 11 Pro (10.0.22631)"
        );
        assert_eq!(
            super::os_text("Windows", None, "10.0.19045"),
            "Windows 10.0.19045"
        );
        assert_eq!(super::os_text("Mac OS", None, "15.2.0"), "Mac OS 15.2.0");
    }

    #[test]
    fn trash_undo_only_where_trash_reports_the_location() {
        assert_eq!(
            super::capabilities().trash_undo,
            cfg!(any(target_os = "macos", windows))
        );
    }

    fn fake_named(
        desktop: PathBuf,
        documents: PathBuf,
    ) -> [(&'static str, &'static str, Option<PathBuf>); 2] {
        [
            ("desktop", "Desktop", Some(desktop)),
            ("documents", "Documents", Some(documents)),
        ]
    }

    /// `home`'s known subfolders are proposed, plus an unrelated visible
    /// subfolder as `other:<name>`; a missing one, a hidden one and an
    /// already-granted one are all left out.
    #[test]
    fn proposes_known_and_other_folders_but_not_granted_or_hidden_ones() {
        let home = tempfile::tempdir().unwrap();
        let desktop = home.path().join("Desktop");
        let documents = home.path().join("Documents");
        std::fs::create_dir(&desktop).unwrap();
        // Documents doesn't exist: left out entirely, not reported `missing` here.
        std::fs::create_dir(home.path().join("Projects")).unwrap();
        std::fs::create_dir(home.path().join(".config")).unwrap();

        let out = propose_from(
            &fake_named(desktop.clone(), documents.clone()),
            Some(home.path()),
            &[],
        );
        let ids: Vec<&str> = out.iter().map(|l| l.id.as_str()).collect();
        assert!(ids.contains(&"desktop"));
        assert!(
            !ids.contains(&"documents"),
            "a folder that doesn't exist isn't proposed"
        );
        assert!(ids.contains(&"other:Projects"));
        assert!(
            !ids.iter().any(|id| id.contains("config")),
            "hidden folders aren't proposed"
        );

        let desktop_canonical = fp_fs::paths::canonicalize(&desktop).unwrap();
        let out = propose_from(
            &fake_named(desktop.clone(), documents),
            Some(home.path()),
            &[desktop_canonical],
        );
        assert!(
            !out.iter().any(|l| l.id == "desktop"),
            "an already-granted location isn't proposed again"
        );
    }

    #[test]
    fn resolves_known_ids_and_safe_other_ids_but_not_escaping_ones() {
        let home = tempfile::tempdir().unwrap();
        let desktop = home.path().join("Desktop");
        let documents = home.path().join("Documents");
        let named = fake_named(desktop.clone(), documents.clone());

        assert_eq!(
            resolve_from(&named, Some(home.path()), "desktop"),
            Some(desktop)
        );
        assert_eq!(
            resolve_from(&named, Some(home.path()), "documents"),
            Some(documents)
        );
        assert_eq!(
            resolve_from(&named, Some(home.path()), "other:Projects"),
            Some(home.path().join("Projects"))
        );
        assert_eq!(resolve_from(&named, Some(home.path()), "unknown-id"), None);
        assert_eq!(resolve_from(&named, Some(home.path()), "other:.."), None);
        assert_eq!(resolve_from(&named, Some(home.path()), "other:a/b"), None);
        assert_eq!(resolve_from(&named, Some(home.path()), "other:a\\b"), None);
        assert_eq!(resolve_from(&named, Some(home.path()), "other:"), None);
    }

    /// The real, unparameterised entry points at least run without
    /// panicking and return a stable set of ids on this machine.
    #[test]
    fn named_locations_has_the_seven_fixed_ids() {
        let ids: Vec<&str> = named_locations().iter().map(|(id, _, _)| *id).collect();
        assert_eq!(
            ids,
            [
                "home",
                "desktop",
                "documents",
                "downloads",
                "pictures",
                "videos",
                "music"
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn probes_report_accessible_and_unavailable_folders() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("Desktop")).unwrap();
        std::fs::create_dir_all(home.path().join("Library/Safari")).unwrap();

        let status = computer_access_status_for_home(home.path());
        assert_eq!(
            status
                .protected_folders
                .iter()
                .find(|folder| folder.path == "Desktop")
                .unwrap()
                .status,
            FolderAccessStatus::Accessible
        );
        assert_eq!(
            status
                .protected_folders
                .iter()
                .find(|folder| folder.path == "Documents")
                .unwrap()
                .status,
            FolderAccessStatus::Unavailable
        );
        assert_eq!(status.full_disk_access, FullDiskAccessStatus::Granted);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unavailable_privacy_probes_leave_full_disk_access_unknown() {
        assert_eq!(
            full_disk_access_status(&[
                FolderAccessStatus::Unavailable,
                FolderAccessStatus::Unavailable,
            ]),
            FullDiskAccessStatus::Unknown
        );
        assert_eq!(
            full_disk_access_status(&[
                FolderAccessStatus::Accessible,
                FolderAccessStatus::Restricted,
            ]),
            FullDiskAccessStatus::Restricted
        );
    }
}
