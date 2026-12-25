//! Read-only selection of scanned files in explicitly selected insight locations.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use fp_core::dto::{CleanupAction, CleanupPreviewRequest, SpaceInsightsPreviewRequest};
use fp_core::{AppError, ErrorCode};
use fp_store::Store;

use crate::{file_cleanup, plan::StoredPlan};

fn catalog() -> Option<Vec<(String, PathBuf)>> {
    fp_fs::insights::catalog_paths()
}

fn cleanup_ids() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            "user-caches",
            "xcode-derived-data",
            "xcode-documentation-cache",
            "simulator-caches",
        ]
    }
    #[cfg(target_os = "windows")]
    {
        &["user-temp", "directx-shader-cache"]
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        &[]
    }
}

fn same_scanned_path(canonical: &Path, scanned: &Path) -> bool {
    scanned.is_absolute()
        && !scanned
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        && fp_fs::paths::strip_root(canonical, scanned)
            .is_some_and(|relative| relative.as_os_str().is_empty())
}

fn bad_ids() -> AppError {
    AppError::invalid_input("Choose distinct, known storage insight IDs.")
        .with_details(serde_json::json!({ "field": "ids" }))
}

pub fn preview(store: &Store, req: &SpaceInsightsPreviewRequest) -> Result<StoredPlan, AppError> {
    if req.ids.is_empty() {
        return Err(bad_ids());
    }
    let locations = catalog().ok_or_else(|| {
        AppError::new(
            ErrorCode::PathNotFound,
            "Storage insight locations are unavailable.",
        )
    })?;
    preview_catalog(store, req, &locations, cleanup_ids())
}

fn preview_catalog(
    store: &Store,
    req: &SpaceInsightsPreviewRequest,
    catalog: &[(String, PathBuf)],
    cleanup_ids: &[&str],
) -> Result<StoredPlan, AppError> {
    let mut seen = HashSet::new();
    if req.ids.is_empty()
        || req.ids.iter().any(|id| !seen.insert(id.as_str()))
        || req
            .ids
            .iter()
            .any(|id| !catalog.iter().any(|(known, _)| id == known))
    {
        return Err(bad_ids());
    }
    if req.ids.iter().any(|id| !cleanup_ids.contains(&id.as_str())) {
        return Err(AppError::new(
            ErrorCode::PathNotAllowed,
            "Some selected storage insight locations are measurement-only.",
        ));
    }
    let mut locations = Vec::new();
    for id in &req.ids {
        let Some((_, path)) = catalog.iter().find(|(known, _)| id == known) else {
            return Err(
                AppError::invalid_input("Choose distinct, known storage insight IDs.")
                    .with_details(serde_json::json!({ "field": "ids" })),
            );
        };
        let location_error = |e: std::io::Error| {
            let code = if e.kind() == std::io::ErrorKind::PermissionDenied {
                ErrorCode::PermissionDenied
            } else {
                ErrorCode::PathNotFound
            };
            AppError::new(code, "A selected insight location is unavailable.")
        };
        let metadata = std::fs::symlink_metadata(path).map_err(location_error)?;
        if !metadata.is_dir() {
            return Err(AppError::new(
                ErrorCode::PathNotFound,
                "A selected insight location is unavailable.",
            ));
        }
        locations.push(fp_fs::paths::canonicalize(path).map_err(location_error)?);
    }
    for (i, a) in locations.iter().enumerate() {
        if locations[i + 1..]
            .iter()
            .any(|b| fp_fs::paths::is_within(a, b) || fp_fs::paths::is_within(b, a))
        {
            return Err(AppError::invalid_input(
                "Selected insight locations overlap.",
            ));
        }
    }

    // One completed scan must cover all selected locations. This ensures
    // cleanup uses the normal file, duplicate-keeper and scan-update checks.
    for folder in store.folders_list()? {
        let Ok(root) = fp_fs::paths::canonicalize(&folder.path) else {
            continue;
        };
        if !locations.iter().all(|p| fp_fs::paths::is_within(p, &root)) {
            continue;
        }
        let Some(scan) = store.scan_latest_for(&folder.id)? else {
            continue;
        };
        let mut ids = Vec::new();
        for record in store.files_iter(&scan.scan_id) {
            let record = record?;
            if record.item.is_symlink || record.item.is_placeholder {
                continue;
            }
            let path = fp_fs::scan::rel_to_path(&root, &record.rel_path);
            if !locations
                .iter()
                .any(|location| fp_fs::paths::is_within(&path, location))
            {
                continue;
            }
            let canonical = fp_fs::paths::canonicalize(&path).map_err(|_| {
                AppError::new(ErrorCode::PlanStale, "A scanned file changed. Scan again.")
            })?;
            if !same_scanned_path(&canonical, &path)
                || !locations
                    .iter()
                    .any(|location| fp_fs::paths::is_within(&canonical, location))
                || !fp_fs::paths::is_within(&canonical, &root)
            {
                return Err(AppError::new(
                    ErrorCode::PathNotAllowed,
                    "A scanned file is outside the selected location.",
                ));
            }
            ids.push(record.item.id);
            if ids.len() > file_cleanup::MAX_CLEANUP_FILES {
                return Err(AppError::invalid_input(
                    "The selected locations contain more than 10,000 scanned files.",
                ));
            }
        }
        if ids.is_empty() {
            return Err(AppError::invalid_input(
                "No eligible scanned files were found in the selected locations.",
            ));
        }
        let plan = file_cleanup::preview_with_insight_roots(
            store,
            &CleanupPreviewRequest {
                scan_id: scan.scan_id,
                file_ids: ids,
                action: CleanupAction::Trash,
                dest_folder_id: None,
                archive_name: None,
            },
            locations,
            crate::plan::INSIGHT_CLEANUP_POLICY_VERSION,
        )?;
        crate::apply::check_ready(store, &plan, false)?;
        return Ok(plan);
    }

    Err(AppError::new(
        ErrorCode::PathNotAllowed,
        "Grant and scan a folder containing all selected locations first.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{apply, history, undo};
    use fp_core::dto::{ActionKind, OperationDetailRequest};
    use fp_core::events::Recorder;
    use fp_store::scans::ScanCounts;
    use tokio_util::sync::CancellationToken;

    fn setup() -> (tempfile::TempDir, Store, Vec<(String, PathBuf)>) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("a")).unwrap();
        std::fs::create_dir(root.join("b")).unwrap();
        std::fs::write(root.join("a/one"), b"one").unwrap();
        std::fs::write(root.join("b/two"), b"two").unwrap();
        let store = Store::open_in_memory().unwrap();
        let folder = store.folder_grant(&root, "test").unwrap();
        store
            .scan_create("scan-1", "op-scan", &folder.id, true)
            .unwrap();
        let mut files = vec![];
        fp_fs::scan(
            &root,
            &Default::default(),
            &|| false,
            &mut |f| files.push(f),
            &mut |_| {},
        )
        .unwrap();
        store.files_insert("scan-1", &files).unwrap();
        store
            .scan_complete("scan-1", ScanCounts::default())
            .unwrap();
        let catalog = vec![
            ("a".to_string(), root.join("a")),
            ("b".to_string(), root.join("b")),
        ];
        (dir, store, catalog)
    }

    fn req(ids: &[&str]) -> SpaceInsightsPreviewRequest {
        SpaceInsightsPreviewRequest {
            ids: ids.iter().map(|s| (*s).into()).collect(),
        }
    }

    #[test]
    fn cleanup_allowlist_ids_exist_in_the_measurement_catalog() {
        let Some(catalog) = catalog() else {
            return;
        };
        let all_ids = catalog
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(all_ids.len(), catalog.len(), "catalog IDs must be unique");
        assert!(cleanup_ids()
            .iter()
            .all(|id| catalog.iter().any(|(known, _)| known.as_str() == *id)));
    }

    #[test]
    fn cleanup_policy_remains_a_small_explicit_platform_allowlist() {
        #[cfg(target_os = "macos")]
        assert_eq!(
            cleanup_ids(),
            &[
                "user-caches",
                "xcode-derived-data",
                "xcode-documentation-cache",
                "simulator-caches",
            ]
        );
        #[cfg(target_os = "windows")]
        assert_eq!(cleanup_ids(), &["user-temp", "directx-shader-cache"]);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        assert!(cleanup_ids().is_empty());
    }

    fn preview_test_catalog(
        store: &Store,
        req: &SpaceInsightsPreviewRequest,
        catalog: &[(String, PathBuf)],
    ) -> Result<StoredPlan, AppError> {
        preview_catalog(store, req, catalog, &["a", "b"])
    }

    #[test]
    fn preview_apply_history_undo_are_scoped_and_reversible() {
        let (_dir, store, catalog) = setup();
        let plan = preview_test_catalog(&store, &req(&["a"]), &catalog).unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].action, ActionKind::Trash);
        assert!(catalog[0].1.join("one").exists());
        assert!(catalog[1].1.join("two").exists());
        let plan = StoredPlan::load(&store, &plan.plan.plan_id).unwrap();
        apply::check_ready(&store, &plan, false).unwrap();
        let bin = tempfile::tempdir().unwrap();
        let trash = |path: &std::path::Path| {
            let dest = bin.path().join(path.file_name().unwrap());
            std::fs::rename(path, &dest).map_err(|e| e.to_string())?;
            Ok(Some(dest))
        };
        let recorder = Recorder::default();
        let env = apply::Env {
            store: &store,
            sink: &recorder,
            trash: &trash,
        };
        let result = apply::apply(&env, "op-test", &plan, &CancellationToken::new());
        assert_eq!(result.succeeded, 1);
        assert!(!catalog[0].1.join("one").exists());
        assert!(catalog[1].1.join("two").exists());
        assert!(history::detail(
            &store,
            &OperationDetailRequest {
                id: "op-test".into(),
                page: Default::default()
            }
        )
        .is_ok());
        let checked = undo::check(&store, "op-test").unwrap();
        assert_eq!(
            undo::undo(&env, "op-undo", &checked, &CancellationToken::new()).succeeded,
            1
        );
        assert!(catalog[0].1.join("one").exists());
    }

    #[test]
    fn preview_stores_paths_in_production_canonical_form() {
        let (_dir, store, catalog) = setup();
        let plan = preview_test_catalog(&store, &req(&["a"]), &catalog).unwrap();
        assert_eq!(
            plan.insight_roots,
            vec![fp_fs::paths::canonicalize(&catalog[0].1).unwrap()]
        );
        assert_eq!(
            plan.items[0].src,
            fp_fs::paths::canonicalize(catalog[0].1.join("one")).unwrap()
        );
        apply::check_ready(&store, &plan, false).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn scanned_path_comparison_handles_windows_representations() {
        assert!(same_scanned_path(
            Path::new(r"C:\Users\You\Cache\file"),
            Path::new(r"\\?\c:\users\YOU\cache\file"),
        ));
        assert!(same_scanned_path(
            Path::new(r"\\server\share\cache\file"),
            Path::new(r"\\?\UNC\SERVER\SHARE\cache\file"),
        ));
        assert!(!same_scanned_path(
            Path::new(r"C:\Users\You\Cache\file"),
            Path::new(r"C:\Users\You\Cache\other"),
        ));
        assert!(!same_scanned_path(
            Path::new(r"C:\Users\You\Cache\file"),
            Path::new(r"C:\Users\You\Cache\folder\..\file"),
        ));
    }

    #[test]
    fn selection_validation_grants_and_stale_files_are_enforced() {
        let (_dir, store, catalog) = setup();
        for ids in [vec![], vec!["a", "a"], vec!["unknown"], vec!["../a"]] {
            assert_eq!(
                preview_test_catalog(&store, &req(&ids), &catalog)
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidInput
            );
        }
        let plan = preview_test_catalog(&store, &req(&["a"]), &catalog).unwrap();
        std::fs::write(catalog[0].1.join("one"), b"changed").unwrap();
        assert_eq!(
            apply::check_ready(&store, &plan, false).unwrap_err().code,
            ErrorCode::PlanStale
        );
        let folder = store.folders_list().unwrap().remove(0);
        store.folder_revoke(&folder.id).unwrap();
        assert_eq!(
            preview_test_catalog(&store, &req(&["a"]), &catalog)
                .unwrap_err()
                .code,
            ErrorCode::PathNotAllowed
        );
    }

    #[test]
    fn measurement_only_and_mixed_selections_are_rejected() {
        let (_dir, store, catalog) = setup();
        for ids in [vec!["b"], vec!["a", "b"]] {
            assert_eq!(
                preview_catalog(&store, &req(&ids), &catalog, &["a"])
                    .unwrap_err()
                    .code,
                ErrorCode::PathNotAllowed
            );
        }
    }

    #[test]
    fn selected_locations_must_be_covered_by_one_granted_folder() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first_location = first.path().join("cache");
        let second_location = second.path().join("cache");
        std::fs::create_dir(&first_location).unwrap();
        std::fs::create_dir(&second_location).unwrap();

        let store = Store::open_in_memory().unwrap();
        store.folder_grant(first.path(), "first").unwrap();
        store.folder_grant(second.path(), "second").unwrap();
        let catalog = vec![
            ("first-cache".to_string(), first_location),
            ("second-cache".to_string(), second_location),
        ];

        assert_eq!(
            preview_catalog(
                &store,
                &req(&["first-cache", "second-cache"]),
                &catalog,
                &["first-cache", "second-cache"],
            )
            .unwrap_err()
            .code,
            ErrorCode::PathNotAllowed
        );
    }

    #[test]
    fn plans_from_an_older_cleanup_policy_are_stale() {
        let (_dir, store, catalog) = setup();
        let mut plan = preview_test_catalog(&store, &req(&["a"]), &catalog).unwrap();
        plan.insight_policy_version = 0;
        assert_eq!(
            apply::check_ready(&store, &plan, false).unwrap_err().code,
            ErrorCode::PlanStale
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_location_and_redirected_file() {
        use std::os::unix::fs::symlink;
        let (_dir, store, catalog) = setup();
        let plan = preview_test_catalog(&store, &req(&["a"]), &catalog).unwrap();
        std::fs::remove_file(catalog[0].1.join("one")).unwrap();
        symlink(catalog[1].1.join("two"), catalog[0].1.join("one")).unwrap();
        assert_eq!(
            apply::check_ready(&store, &plan, false).unwrap_err().code,
            ErrorCode::PlanStale
        );
        let link = catalog[0].1.parent().unwrap().join("link");
        symlink(&catalog[0].1, &link).unwrap();
        assert_eq!(
            preview_catalog(&store, &req(&["link"]), &[("link".into(), link)], &["link"],)
                .unwrap_err()
                .code,
            ErrorCode::PathNotFound
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_redirected_parent_even_inside_grant() {
        use std::os::unix::fs::symlink;
        let (_dir, store, catalog) = setup();
        let plan = preview_test_catalog(&store, &req(&["a"]), &catalog).unwrap();
        std::fs::rename(&catalog[0].1, catalog[0].1.with_extension("old")).unwrap();
        symlink(&catalog[1].1, &catalog[0].1).unwrap();
        // Even a same-size file under the redirected directory is not the
        // file shown in the preview.
        std::fs::hard_link(
            catalog[0].1.with_extension("old").join("one"),
            catalog[1].1.join("one"),
        )
        .unwrap();
        assert_eq!(
            apply::check_ready(&store, &plan, false).unwrap_err().code,
            ErrorCode::PathNotAllowed
        );
    }

    #[cfg(unix)]
    #[test]
    fn preview_refuses_redirected_scanned_parent_inside_grant() {
        use std::os::unix::fs::symlink;
        let (_dir, store, catalog) = setup();
        let root = catalog[0].1.parent().unwrap();
        std::fs::create_dir(catalog[0].1.join("inner")).unwrap();
        std::fs::write(catalog[0].1.join("inner/file"), b"file").unwrap();
        let folder = store.folders_list().unwrap().remove(0);
        store
            .scan_create("scan-2", "op-scan-2", &folder.id, true)
            .unwrap();
        let mut files = vec![];
        fp_fs::scan(
            root,
            &Default::default(),
            &|| false,
            &mut |f| files.push(f),
            &mut |_| {},
        )
        .unwrap();
        store.files_insert("scan-2", &files).unwrap();
        store
            .scan_complete("scan-2", ScanCounts::default())
            .unwrap();
        std::fs::rename(catalog[0].1.join("inner"), catalog[1].1.join("moved")).unwrap();
        symlink(catalog[1].1.join("moved"), catalog[0].1.join("inner")).unwrap();
        assert_eq!(
            preview_test_catalog(&store, &req(&["a"]), &catalog)
                .unwrap_err()
                .code,
            ErrorCode::PathNotAllowed
        );
    }

    #[test]
    fn apply_rechecks_grant_between_items() {
        let (_dir, store, catalog) = setup();
        let plan = preview_test_catalog(&store, &req(&["a", "b"]), &catalog).unwrap();
        apply::check_ready(&store, &plan, false).unwrap();
        let folder_id = store.folders_list().unwrap()[0].id.clone();
        let bin = tempfile::tempdir().unwrap();
        let trash = |path: &std::path::Path| {
            let dest = bin.path().join(path.file_name().unwrap());
            std::fs::rename(path, &dest).map_err(|e| e.to_string())?;
            store.folder_revoke(&folder_id).map_err(|e| e.to_string())?;
            Ok(Some(dest))
        };
        let recorder = Recorder::default();
        let env = apply::Env {
            store: &store,
            sink: &recorder,
            trash: &trash,
        };
        let result = apply::apply(&env, "op-revoke", &plan, &CancellationToken::new());
        assert_eq!((result.succeeded, result.failed), (1, 1));
        assert!(!catalog[0].1.join("one").exists());
        assert!(catalog[1].1.join("two").exists());
    }
}
