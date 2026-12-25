//! Read-only measurements of a fixed catalog of known storage paths.

#[cfg(unix)]
use std::collections::HashSet;
use std::path::PathBuf;

use fp_core::dto::{SpaceInsight, SpaceInsightSizeBasis, SpaceInsightStatus, SpaceInsightsSummary};
use walkdir::WalkDir;

struct Location {
    id: String,
    label: String,
    display_path: String,
    path: PathBuf,
}

pub fn measure() -> SpaceInsightsSummary {
    let measured_at = fp_core::time::now();
    let Some(locations) = catalog() else {
        return SpaceInsightsSummary {
            supported: false,
            measured_at,
            measured_bytes: 0,
            complete: false,
            items: Vec::new(),
        };
    };

    let mut measured_bytes = 0u64;
    let mut complete = true;
    let mut items = Vec::with_capacity(locations.len());
    for location in locations {
        let item = measure_location(location);
        if let Some(bytes) = item.bytes {
            measured_bytes = measured_bytes.saturating_add(bytes);
        }
        complete &= item.status == SpaceInsightStatus::Measured;
        items.push(item);
    }

    SpaceInsightsSummary {
        supported: true,
        measured_at,
        measured_bytes,
        complete,
        items,
    }
}

pub fn catalog_paths() -> Option<Vec<(String, PathBuf)>> {
    catalog().map(|locations| {
        locations
            .into_iter()
            .map(|location| (location.id, location.path))
            .collect()
    })
}

fn measure_location(location: Location) -> SpaceInsight {
    let base = |status, bytes, file_count, note| SpaceInsight {
        id: location.id.clone(),
        label: location.label.clone(),
        location: location.display_path.clone(),
        status,
        bytes,
        file_count,
        size_basis: size_basis(),
        note,
    };
    match std::fs::symlink_metadata(&location.path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return base(
                SpaceInsightStatus::Unavailable,
                None,
                0,
                Some("The known location is not a directory.".into()),
            )
        }
        Err(error) => {
            let note = match error.kind() {
                std::io::ErrorKind::NotFound => "The known location does not exist.",
                std::io::ErrorKind::PermissionDenied => "Access is restricted.",
                _ => "The known location could not be read.",
            };
            return base(SpaceInsightStatus::Unavailable, None, 0, Some(note.into()));
        }
    }

    let mut bytes = 0u64;
    let mut file_count = 0u32;
    let mut access_denied = false;
    let mut unreadable = false;
    let mut placeholder_skipped = false;
    let placeholder_directory_skipped = std::cell::Cell::new(false);
    #[cfg(unix)]
    let mut hard_links = HashSet::new();

    let walker = WalkDir::new(&location.path)
        .follow_links(false)
        .max_open(16)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 || !entry.file_type().is_dir() {
                return true;
            }
            match std::fs::symlink_metadata(entry.path()) {
                Ok(metadata) if crate::platform::attributes(&metadata).placeholder => {
                    placeholder_directory_skipped.set(true);
                    false
                }
                Ok(_) => true,
                Err(_) => true,
            }
        });

    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                if error
                    .io_error()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
                {
                    access_denied = true;
                } else {
                    unreadable = true;
                }
                continue;
            }
        };
        let metadata = match std::fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) => {
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    access_denied = true;
                } else {
                    unreadable = true;
                }
                continue;
            }
        };
        if crate::platform::attributes(&metadata).placeholder {
            placeholder_skipped = true;
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !metadata.is_dir()
                && metadata.nlink() > 1
                && !hard_links.insert((metadata.dev(), metadata.ino()))
            {
                continue;
            }
        }
        if metadata.is_file() {
            file_count = file_count.saturating_add(1);
        }
        if cfg!(unix) || metadata.is_file() {
            bytes = bytes.saturating_add(allocated_size(&metadata));
        }
    }
    placeholder_skipped |= placeholder_directory_skipped.get();

    if access_denied || unreadable || placeholder_skipped {
        let mut reasons = Vec::new();
        if access_denied {
            #[cfg(target_os = "macos")]
            reasons.push("Some entries are protected or inaccessible; check Full Disk Access in System Settings.");
            #[cfg(not(target_os = "macos"))]
            reasons.push("Some entries are protected or inaccessible.");
        }
        if unreadable {
            reasons.push("Some entries could not be read or changed during measurement.");
        }
        if placeholder_skipped {
            reasons.push("Online-only placeholders were skipped.");
        }
        base(
            SpaceInsightStatus::Partial,
            Some(bytes),
            file_count,
            Some(reasons.join(" ")),
        )
    } else {
        base(SpaceInsightStatus::Measured, Some(bytes), file_count, None)
    }
}

#[cfg(unix)]
fn allocated_size(metadata: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated_size(metadata: &std::fs::Metadata) -> u64 {
    metadata.len()
}

#[cfg(unix)]
fn size_basis() -> SpaceInsightSizeBasis {
    SpaceInsightSizeBasis::Allocated
}

#[cfg(not(unix))]
fn size_basis() -> SpaceInsightSizeBasis {
    SpaceInsightSizeBasis::Logical
}

/// The measured locations: every rule flagged `insight` in the junk rules
/// for this OS (macOS and Windows only).
fn catalog() -> Option<Vec<Location>> {
    let platform = crate::junk_rules::Platform::current()?;
    let env = crate::junk_rules::RuleEnv::current()?;
    // Windows needs LOCALAPPDATA; macOS needs an absolute HOME (checked above).
    #[cfg(target_os = "windows")]
    env.local_appdata.as_ref()?;
    Some(
        crate::junk_rules::current()
            .iter()
            .filter(|rule| rule.insight)
            .filter_map(|rule| {
                let path = crate::junk_rules::expand_root(rule, &env)?;
                Some(location(
                    &rule.id,
                    &rule.label,
                    &crate::junk_rules::display_root(rule, platform),
                    path,
                ))
            })
            .collect(),
    )
}

fn location(id: &str, label: &str, display_path: &str, path: PathBuf) -> Location {
    Location {
        id: id.into(),
        label: label.into(),
        display_path: display_path.into(),
        path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn measures_allocated_bytes_and_counts_hard_links_once() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::write(&first, vec![1u8; 1000]).unwrap();
        std::fs::hard_link(&first, &second).unwrap();
        let item = measure_location(location("test", "Test", "~/test", dir.path().to_path_buf()));
        assert_eq!(item.status, SpaceInsightStatus::Measured);
        assert_eq!(item.file_count, 1);
        assert!(item.bytes.unwrap() > 0);
    }

    #[cfg(unix)]
    #[test]
    fn includes_directory_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let expected = allocated_size(&std::fs::symlink_metadata(dir.path()).unwrap())
            + allocated_size(&std::fs::symlink_metadata(&child).unwrap());
        let item = measure_location(location("test", "Test", "~/test", dir.path().to_path_buf()));
        assert_eq!(item.bytes, Some(expected));
        assert_eq!(item.file_count, 0);
    }

    #[test]
    fn refuses_a_symlink_as_the_catalog_root() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("link");
        std::fs::create_dir(&target).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&target, &link).unwrap();
        let item = measure_location(location("test", "Test", "~/test", link));
        assert_eq!(item.status, SpaceInsightStatus::Unavailable);
        assert!(item.bytes.is_none());
    }

    #[test]
    fn measures_more_than_the_old_entry_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..50_001 {
            std::fs::write(dir.path().join(format!("{i}.txt")), []).unwrap();
        }
        let item = measure_location(location("test", "Test", "~/test", dir.path().to_path_buf()));
        assert_eq!(item.status, SpaceInsightStatus::Measured);
        assert_eq!(item.file_count, 50_001);
    }

    #[test]
    fn measures_beyond_the_old_depth_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut nested = dir.path().to_path_buf();
        for depth in 1..=65 {
            nested.push(format!("level-{depth}"));
            std::fs::create_dir(&nested).unwrap();
        }
        std::fs::write(nested.join("file.txt"), "x").unwrap();

        let item = measure_location(location("test", "Test", "~/test", dir.path().to_path_buf()));
        assert_eq!(item.status, SpaceInsightStatus::Measured);
        assert_eq!(item.file_count, 1);
    }

    #[cfg(unix)]
    #[test]
    fn inaccessible_entries_are_partial_with_an_actionable_reason() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let protected = dir.path().join("protected");
        std::fs::create_dir(&protected).unwrap();
        std::fs::write(protected.join("file"), "x").unwrap();
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&protected).is_ok() {
            std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        let item = measure_location(location("test", "Test", "~/test", dir.path().to_path_buf()));
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert_eq!(item.status, SpaceInsightStatus::Partial);
        assert!(item.note.unwrap().contains("protected or inaccessible"));
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinked_directories_inside_a_location() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let root = dir.path().join("root");
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(target.join("outside.txt"), vec![1u8; 1000]).unwrap();
        std::os::unix::fs::symlink(&target, root.join("linked")).unwrap();
        std::fs::write(root.join("inside.txt"), vec![1u8; 1000]).unwrap();

        let item = measure_location(location("test", "Test", "~/test", root));
        assert_eq!(item.status, SpaceInsightStatus::Measured);
        assert_eq!(item.file_count, 1);
    }

    #[test]
    fn catalog_contains_additional_known_locations_for_the_current_os() {
        let Some(locations) = catalog() else {
            return;
        };
        let ids = locations
            .iter()
            .map(|location| location.id.clone())
            .collect::<Vec<_>>();
        #[cfg(target_os = "macos")]
        for id in [
            "xcode-device-support",
            "xcode-documentation-cache",
            "simulator-caches",
        ] {
            assert!(ids.iter().any(|i| i == id), "missing location {id}");
        }
        #[cfg(target_os = "windows")]
        for id in ["directx-shader-cache", "windows-error-reports"] {
            assert!(ids.iter().any(|i| i == id), "missing location {id}");
        }
    }
}
