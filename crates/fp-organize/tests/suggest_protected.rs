//! Suggestion lists and totals leave out protected files, matching previews.

use std::fs;
use std::path::{Path, PathBuf};

use fp_core::dto::*;
use fp_organize::suggest;
use fp_store::scans::ScanCounts;
use fp_store::Store;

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

#[allow(dead_code)]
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

#[allow(dead_code)]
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

const MB: usize = 1_100_000;

fn list(f: &Fx, limit: u32) -> SuggestionsPage {
    suggest::list(
        &f.store,
        &SuggestionsListRequest {
            scan_id: f.scan_id.clone(),
            kinds: Some(vec![SuggestionKind::Large]),
            large_file_bytes: Some(1_000_000),
            older_than_days: None,
            page: PageRequest {
                cursor: None,
                limit: Some(limit),
            },
        },
    )
    .unwrap()
}

#[test]
fn suggestions_leave_out_protected_files_and_totals_match() {
    let big = vec![1u8; MB];
    let f = fx(&[
        ("a.bin", &big),
        ("b.bin", &big),
        ("keep/c.bin", &big),
        ("keep/d.bin", &big),
        ("e.bin", &big),
    ]);
    assert_eq!(list(&f, 50).totals[0].count, 5);

    protect(&f, "b.bin");
    protect(&f, "keep");
    let page = list(&f, 50);
    let mut names: Vec<_> = page.items.iter().map(|i| i.name.clone()).collect();
    names.sort();
    assert_eq!(names, ["a.bin", "e.bin"]);
    assert_eq!(page.totals[0].count, 2);
    assert_eq!(page.totals[0].bytes, 2 * MB as u64);

    // Paging still works over the filtered list.
    let p1 = list(&f, 1);
    assert_eq!(p1.items.len(), 1);
    assert!(p1.next_cursor.is_some());

    let t = suggest::totals(
        &f.store,
        &SuggestionsTotalsRequest {
            scan_ids: vec![f.scan_id.clone()],
            large_file_bytes: Some(1_000_000),
            older_than_days: None,
        },
    )
    .unwrap();
    let large = t[0]
        .totals
        .as_ref()
        .unwrap()
        .iter()
        .find(|x| x.kind == SuggestionKind::Large)
        .unwrap();
    assert_eq!(large.count, 2);
}
