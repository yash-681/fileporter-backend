//! Protected paths (Settings) are honoured by the scan-based plans too: Organize,
//! Duplicates, file clean-up and folder clean-up. Previews leave protected items out and
//! count them; `check_ready` refuses a plan whose items were protected after the preview.

use std::fs;
use std::path::{Path, PathBuf};

use fp_core::dto::*;
use fp_core::events::Recorder;
use fp_core::ErrorCode;
use fp_organize::{apply, duplicates, file_cleanup, plan};
use fp_store::scans::ScanCounts;
use fp_store::Store;
use tokio_util::sync::CancellationToken;

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    scan_id: String,
}

fn write(root: &Path, rel: &str, body: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn age_tree(path: &Path) {
    let meta = fs::symlink_metadata(path).unwrap();
    if meta.is_dir() {
        for e in fs::read_dir(path).unwrap() {
            age_tree(&e.unwrap().path());
        }
    }
    if !meta.is_symlink() {
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400);
        fs::File::open(path).unwrap().set_modified(t).unwrap();
    }
}

fn fx(files: &[(&str, &[u8])]) -> Fx {
    fx_with(files, false)
}

fn fx_with(files: &[(&str, &[u8])], aged: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = fp_fs::paths::canonicalize(dir.path()).unwrap();
    for (rel, body) in files {
        write(&root, rel, body);
    }
    if aged {
        for e in fs::read_dir(&root).unwrap() {
            age_tree(&e.unwrap().path());
        }
    }
    let store = Store::open_in_memory().unwrap();
    let folder = store.folder_grant(&root, "Downloads").unwrap();
    let scan_id = fp_core::ids::new_id("scan");
    store
        .scan_create(&scan_id, "op-scan", &folder.id, false)
        .unwrap();
    let mut found = vec![];
    fp_fs::scan(
        &root,
        &Default::default(),
        &|| false,
        &mut |f| found.push(f),
        &mut |_| {},
    )
    .unwrap();
    store.files_insert(&scan_id, &found).unwrap();
    store
        .scan_complete(
            &scan_id,
            ScanCounts {
                files: found.len() as u32,
                folders: 0,
                bytes: 0,
                skipped: 0,
                ..Default::default()
            },
        )
        .unwrap();
    Fx {
        _dir: dir,
        root,
        store,
        scan_id,
    }
}

fn protect(f: &Fx, rel: &str) {
    f.store
        .protected_path_add(f.root.join(rel).to_str().unwrap(), "2026-01-01T00:00:00Z")
        .unwrap();
}

fn categorize(f: &Fx) -> Result<plan::StoredPlan, fp_core::AppError> {
    plan::categorize(
        &f.store,
        &CategorizePreviewRequest {
            scan_id: f.scan_id.clone(),
            ..Default::default()
        },
    )
}

#[test]
fn organize_leaves_protected_files_and_folders_where_they_are() {
    let f = fx(&[
        ("a.txt", b"1"),
        ("b.txt", b"2"),
        ("keep/c.txt", b"3"),
        ("keep/deep/d.jpg", b"4"),
        ("e.jpg", b"5"),
    ]);
    let all = categorize(&f).unwrap();
    assert_eq!(all.plan.action_count, 5);
    assert_eq!(all.plan.skipped_user_protected, None);

    protect(&f, "b.txt");
    protect(&f, "keep");
    let sp = categorize(&f).unwrap();
    let from: Vec<String> = sp.plan.actions.iter().map(|a| a.name.clone()).collect();
    assert_eq!(sp.plan.action_count, 2, "{from:?}");
    assert!(from.contains(&"a.txt".to_string()) && from.contains(&"e.jpg".to_string()));
    assert_eq!(
        sp.plan.skipped_user_protected,
        Some(3),
        "b.txt, keep/c.txt, keep/deep/d.jpg"
    );
    // The count shown before the preview matches the preview.
    let (n, bytes) = plan::categorize_count(
        &f.store,
        &CategorizePreviewRequest {
            scan_id: f.scan_id.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((n, bytes), (sp.plan.action_count, sp.plan.total_bytes));
}

#[test]
fn a_plan_that_would_only_touch_protected_things_is_refused() {
    let f = fx(&[("a.txt", b"1")]);
    protect(&f, "a.txt");
    let e = categorize(&f).map(|_| ()).unwrap_err();
    assert_eq!(e.code, ErrorCode::PathNotAllowed);
}

#[test]
fn protecting_after_the_preview_stops_apply_before_anything_changes() {
    let f = fx(&[("a.txt", b"1"), ("b.jpg", b"2")]);
    let sp = categorize(&f).unwrap();
    apply::check_ready(&f.store, &sp, false).expect("ready before protecting");
    protect(&f, "b.jpg");
    let e = apply::check_ready(&f.store, &sp, false).unwrap_err();
    assert_eq!(e.code, ErrorCode::PathNotAllowed);
    assert!(e.message.contains("protected"), "{}", e.message);
    assert!(f.root.join("a.txt").exists() && f.root.join("b.jpg").exists());
}

#[test]
fn nothing_may_be_moved_into_a_protected_folder() {
    let f = fx(&[("a.txt", b"1"), ("Documents/keep.txt", b"2")]);
    // Organize would put a.txt into Documents; that folder is protected.
    protect(&f, "Documents");
    let e = categorize(&f).map(|_| ()).unwrap_err();
    assert_eq!(e.code, ErrorCode::PathNotAllowed);
}

#[test]
fn duplicates_never_trash_or_move_a_protected_copy() {
    let big = vec![9u8; 5000];
    let f = fx(&[("one.bin", &big), ("two.bin", &big), ("three.bin", &big)]);
    duplicates::find(
        &f.store,
        &Recorder::default(),
        "op-find",
        &f.scan_id,
        &CancellationToken::new(),
    );
    let g = duplicates::list(&f.store, &f.scan_id).unwrap().remove(0);
    let file = |name: &str| g.files.iter().find(|x| x.name == name).unwrap().id.clone();
    let req = |ids: Vec<String>, action| DuplicatesPreviewRequest {
        scan_id: f.scan_id.clone(),
        file_ids: ids,
        action,
        scope: None,
    };

    protect(&f, "two.bin");
    let sp = duplicates::preview(
        &f.store,
        &req(
            vec![file("two.bin"), file("three.bin")],
            DuplicateAction::Trash,
        ),
    )
    .unwrap();
    assert_eq!(sp.plan.action_count, 1);
    assert_eq!(sp.plan.actions[0].name, "three.bin");
    assert_eq!(sp.plan.skipped_user_protected, Some(1));

    // Only the protected copy chosen: refused, never an empty "success".
    let e = duplicates::preview(
        &f.store,
        &req(vec![file("two.bin")], DuplicateAction::Trash),
    )
    .map(|_| ())
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::PathNotAllowed);

    // Moving to the review folder honours it too.
    let sp = duplicates::preview(
        &f.store,
        &req(
            vec![file("two.bin"), file("three.bin")],
            DuplicateAction::MoveToReview,
        ),
    )
    .unwrap();
    assert_eq!(
        (sp.plan.action_count, sp.plan.skipped_user_protected),
        (1, Some(1))
    );
}

#[test]
fn file_cleanup_skips_protected_files_in_all_three_actions() {
    let f = fx(&[
        ("old/a.log", b"aaaa"),
        ("old/b.log", b"bbbb"),
        ("old/c.log", b"cccc"),
    ]);
    protect(&f, "old/b.log");
    let ids: Vec<String> = f
        .store
        .files_for_scan(&f.scan_id)
        .unwrap()
        .into_iter()
        .map(|r| r.item.id)
        .collect();
    for action in [
        CleanupAction::Trash,
        CleanupAction::MoveToFolder,
        CleanupAction::Archive,
    ] {
        let sp = file_cleanup::preview(
            &f.store,
            &CleanupPreviewRequest {
                scan_id: f.scan_id.clone(),
                file_ids: ids.clone(),
                action,
                dest_folder_id: None,
                archive_name: Some("x".into()),
            },
        )
        .unwrap();
        assert_eq!(sp.plan.action_count, 2, "{action:?}");
        assert!(
            sp.plan.actions.iter().all(|a| a.name != "b.log"),
            "{action:?}"
        );
        assert_eq!(sp.plan.skipped_user_protected, Some(1), "{action:?}");
        assert!(
            sp.plan.title.contains('2'),
            "title counts what will change: {}",
            sp.plan.title
        );
    }
}

#[cfg(unix)]
#[test]
fn dependency_folders_with_a_protected_file_inside_are_left_alone() {
    use fp_organize::cleanup;
    // The dependency detector asks `lsof` whether files are open.
    if !std::process::Command::new("lsof")
        .arg("-v")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }
    let f = fx_with(
        &[
            ("proj1/package.json", b"{}"),
            ("proj1/node_modules/x/index.js", b"console.log(1)"),
            ("proj2/package.json", b"{}"),
            ("proj2/node_modules/y/index.js", b"console.log(2)"),
        ],
        true,
    );
    let list = cleanup::regenerable_list(&f.store, &f.scan_id).unwrap();
    assert_eq!(
        list.items.len(),
        2,
        "{:?}",
        list.items.iter().map(|i| &i.path).collect::<Vec<_>>()
    );
    let rel = |p: &str| {
        let abs = list
            .items
            .iter()
            .find(|i| i.path.contains(p))
            .unwrap()
            .path
            .clone();
        Path::new(&abs)
            .strip_prefix(&f.root)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    protect(&f, "proj1/node_modules/x/index.js");
    let req = |paths: Vec<String>| FolderPathsRequest {
        scan_id: f.scan_id.clone(),
        folder_paths: paths,
    };

    let sp =
        cleanup::regenerable_preview(&f.store, &req(vec![rel("proj1"), rel("proj2")])).unwrap();
    assert_eq!(sp.plan.action_count, 1);
    assert!(sp.plan.actions[0].from.contains("proj2"));
    assert_eq!(sp.plan.skipped_user_protected, Some(1));
    assert!(sp.plan.title.contains('1'), "{}", sp.plan.title);

    let e = cleanup::regenerable_preview(&f.store, &req(vec![rel("proj1")]))
        .map(|_| ())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::PathNotAllowed);
    assert!(f.root.join("proj1/node_modules/x/index.js").exists());
}

#[test]
fn an_unprotected_run_is_unchanged() {
    let f = fx(&[("a.txt", b"1"), ("b.jpg", b"2")]);
    let sp = categorize(&f).unwrap();
    assert_eq!(
        (sp.plan.action_count, sp.plan.skipped_user_protected),
        (2, None)
    );
    apply::check_ready(&f.store, &sp, false).unwrap();
}

#[test]
fn moving_only_protected_files_says_protected_not_already_there() {
    let f = fx(&[("old/a.log", b"aaaa")]);
    protect(&f, "old/a.log");
    let ids: Vec<String> = f
        .store
        .files_for_scan(&f.scan_id)
        .unwrap()
        .into_iter()
        .map(|r| r.item.id)
        .collect();
    let e = file_cleanup::preview(
        &f.store,
        &CleanupPreviewRequest {
            scan_id: f.scan_id.clone(),
            file_ids: ids,
            action: CleanupAction::MoveToFolder,
            dest_folder_id: None,
            archive_name: None,
        },
    )
    .map(|_| ())
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::PathNotAllowed);
    assert_eq!(e.details.unwrap()["skippedUserProtected"], 1);
}
