//! Scan benchmark, run by hand (read-only on the folder):
//!
//! ```text
//! FP_BENCH_DIR=/path/to/tree [FP_BENCH_ROUNDS=2] [FP_BENCH_BATCH=2000] \
//!   cargo test -p fileporter --release --lib scan_bench -- --ignored --nocapture
//! ```
//!
//! Prints one `RESULT` line per round (round 1 = first scan, later rounds =
//! repeat scans of an unchanged folder) and `QUERY` lines with the median time
//! of the queries the screens run. Run it under `/usr/bin/time -l` (macOS) for
//! peak memory, CPU time and block I/O; `bench/run.sh` in the docs does that.

use std::path::Path;
use std::time::{Duration, Instant};

use fp_core::dto::{FileKind, FileListRequest, FileSortKey, PageRequest, SortDirection};
use fp_store::Store;
use tokio_util::sync::CancellationToken;

use super::scan::{run, ScanJob, BATCH};
use crate::events::testing::Recorder;

fn on_disk(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum()
}

/// Current resident memory of this process, in MB (via `ps`, bench only).
fn rss_mb() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output();
    out.ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(0)
        / 1024
}

fn median(mut f: impl FnMut()) -> Duration {
    let mut t: Vec<Duration> = (0..7)
        .map(|_| {
            let s = Instant::now();
            f();
            s.elapsed()
        })
        .collect();
    t.sort();
    t[3]
}

fn list(
    store: &Store,
    scan: &str,
    sort: FileSortKey,
    kind: Option<FileKind>,
    query: Option<&str>,
    cursor: Option<String>,
) -> Option<String> {
    let req = FileListRequest {
        scan_id: scan.into(),
        kind,
        query: query.map(Into::into),
        sort: Some(sort),
        direction: Some(SortDirection::Asc),
        page: PageRequest {
            cursor,
            limit: Some(100),
        },
        ..Default::default()
    };
    store.files_list(&req).unwrap().unwrap().next_cursor
}

fn queries(store: &Store, scan: &str) {
    let q = |name: &str, d: Duration| {
        println!(
            "QUERY {name:<28} {:>8.2} ms  rss {} MB",
            d.as_secs_f64() * 1e3,
            rss_mb()
        )
    };
    q(
        "list by name (page 1)",
        median(|| {
            list(store, scan, FileSortKey::Name, None, None, None);
        }),
    );
    q(
        "list by size (page 1)",
        median(|| {
            list(store, scan, FileSortKey::Size, None, None, None);
        }),
    );
    q(
        "list by modified (page 1)",
        median(|| {
            list(store, scan, FileSortKey::Modified, None, None, None);
        }),
    );
    q(
        "list by location (page 1)",
        median(|| {
            list(store, scan, FileSortKey::Location, None, None, None);
        }),
    );
    q(
        "filter kind=image (page 1)",
        median(|| {
            list(
                store,
                scan,
                FileSortKey::Name,
                Some(FileKind::Image),
                None,
                None,
            );
        }),
    );
    q(
        "search \"invoice\" (page 1)",
        median(|| {
            list(store, scan, FileSortKey::Name, None, Some("invoice"), None);
        }),
    );
    // Deep paging: follow 20 cursors.
    q(
        "list by name (page 20)",
        median(|| {
            let mut c = None;
            for _ in 0..20 {
                c = list(store, scan, FileSortKey::Name, None, None, c);
            }
        }),
    );
    q(
        "category totals",
        median(|| {
            store.kind_totals(scan, None).unwrap().unwrap();
        }),
    );
    q(
        "duplicate sizes",
        median(|| {
            store.dup_sizes(scan).unwrap();
        }),
    );
}

#[test]
#[ignore]
fn scan_bench() {
    let Some(root) = std::env::var_os("FP_BENCH_DIR") else {
        return;
    };
    let root = fp_fs::paths::canonicalize(root).unwrap();
    let rounds: u32 = std::env::var("FP_BENCH_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    if let Some(b) = std::env::var("FP_BENCH_BATCH")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        BATCH.store(b, std::sync::atomic::Ordering::Relaxed);
    }
    let batch = BATCH.load(std::sync::atomic::Ordering::Relaxed);
    let data = tempfile::tempdir().unwrap();
    // FP_BENCH_KEEP=1 keeps the database for inspection (path printed).
    let data_path = if std::env::var_os("FP_BENCH_KEEP").is_some() {
        data.keep()
    } else {
        data.path().to_path_buf()
    };
    println!("DB {}", data_path.join("bench.db").display());
    let store = Store::open(&data_path.join("bench.db")).unwrap();
    let folder = store.folder_grant(&root, "Bench").unwrap();
    for round in 1..=rounds {
        let id = fp_core::ids::new_id(fp_core::ids::SCAN);
        store
            .scan_create(&id, &format!("op-{round}"), &folder.id, false)
            .unwrap();
        let t = Instant::now();
        run(
            &store,
            &Recorder::default(),
            ScanJob {
                scan_id: &id,
                operation_id: "op",
                root: &root,
                include_hidden: false,
                classifier: Default::default(),
            },
            &CancellationToken::new(),
        );
        let secs = t.elapsed().as_secs_f64();
        let n = store.files_count(&id).unwrap();
        println!(
            "RESULT round={round} kind={} batch={batch} files={n} secs={secs:.2} files_per_sec={:.0} db_mb={:.1}",
            if round == 1 { "first" } else { "repeat" },
            n as f64 / secs,
            on_disk(&data_path) as f64 / 1048576.0
        );
        println!("MEM after round {round} scan: {} MB", rss_mb());
        if std::env::var_os("FP_BENCH_DUPES").is_some() {
            let rec = Recorder::default();
            let t = Instant::now();
            let done = fp_organize::duplicates::find(
                &store,
                &rec,
                "op-dupes",
                &id,
                &CancellationToken::new(),
            );
            let read = rec
                .all("op://progress")
                .last()
                .and_then(|v| v["bytesDone"].as_u64())
                .unwrap_or(0);
            println!(
                "DUPES round={round} secs={:.2} read_mb={:.0} groups={} rss={} MB",
                t.elapsed().as_secs_f64(),
                read as f64 / 1048576.0,
                done.succeeded,
                rss_mb()
            );
        }
        if round == 1 {
            queries(&store, &id);
            println!("MEM after queries: {} MB", rss_mb());
        }
    }
    // Walk only (no database), to see how much of a scan is disk vs database.
    let t = Instant::now();
    let mut n = 0u32;
    fp_fs::scan(
        &root,
        &Default::default(),
        &|| false,
        &mut |_| n += 1,
        &mut |_| {},
    )
    .unwrap();
    println!("WALK files={n} secs={:.2}", t.elapsed().as_secs_f64());
}

/// Every screen's read path against a real database, run by hand:
/// `FP_BENCH_DB=/path/fileporter.db cargo test -p fileporter --release --lib tabs_bench -- --ignored --nocapture`
/// The file is only read (`Store::open_snapshot`), never changed. Prints
/// time and response size per call: response size is what the window has
/// to parse and draw.
#[test]
#[ignore]
fn tabs_bench() {
    use fp_core::dto::*;
    let Some(db) = std::env::var_os("FP_BENCH_DB") else {
        return;
    };
    let t = Instant::now();
    let store = Store::open_snapshot(std::path::Path::new(&db)).unwrap();
    println!(
        "TAB open (read-only) {:>8.1} ms",
        t.elapsed().as_secs_f64() * 1e3
    );
    let row = |name: &str, f: &mut dyn FnMut() -> serde_json::Value| {
        let t = Instant::now();
        let v = f();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        println!(
            "TAB {name:<34} {ms:>8.1} ms {:>9.1} KB  rss {} MB",
            v.to_string().len() as f64 / 1024.0,
            rss_mb()
        );
        v
    };
    let scan = row("scans_latest (Overview, Scan)", &mut || {
        serde_json::to_value(store.scan_latest().unwrap()).unwrap()
    });
    let scan_id = scan["scanId"]
        .as_str()
        .expect("a completed scan")
        .to_string();
    row("categories_summary (Organise)", &mut || {
        serde_json::to_value(store.kind_totals(&scan_id, None).unwrap().unwrap()).unwrap()
    });
    for (label, sort) in [
        ("files_list by name", FileSortKey::Name),
        ("files_list by modified", FileSortKey::Modified),
        ("files_list by size", FileSortKey::Size),
    ] {
        row(label, &mut || {
            let req = FileListRequest {
                scan_id: scan_id.clone(),
                kind: None,
                query: None,
                sort: Some(sort),
                direction: Some(SortDirection::Desc),
                page: PageRequest {
                    cursor: None,
                    limit: Some(50),
                },
                ..Default::default()
            };
            serde_json::to_value(store.files_list(&req).unwrap().unwrap()).unwrap()
        });
    }
    row("history_list (History, Overview)", &mut || {
        serde_json::to_value(
            fp_organize::history::list(
                &store,
                &HistoryListRequest {
                    page: PageRequest {
                        cursor: None,
                        limit: Some(50),
                    },
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .unwrap()
    });
    let dup = |cursor: Option<String>| DuplicatesListRequest {
        scan_id: scan_id.clone(),
        page: PageRequest {
            cursor,
            limit: Some(50),
        },
        ..Default::default()
    };
    let p = row("duplicates_list page 1", &mut || {
        serde_json::to_value(fp_organize::duplicates::page(&store, &dup(None)).unwrap()).unwrap()
    });
    println!("    groups={} files={}", p["groupCount"], p["fileCount"]);
    row("duplicates_list page 300", &mut || {
        serde_json::to_value(
            fp_organize::duplicates::page(&store, &dup(Some("o15000".into()))).unwrap(),
        )
        .unwrap()
    });
    let before = std::env::var_os("FP_BENCH_BEFORE").is_some();
    if before {
        row("BEFORE: duplicates_list, all groups", &mut || {
            serde_json::to_value(fp_organize::duplicates::list(&store, &scan_id).unwrap()).unwrap()
        });
        row("BEFORE: categorize_preview, full plan", &mut || {
            let req = CategorizePreviewRequest {
                scan_id: scan_id.clone(),
                dest_folder_id: None,
                conflict_policy: None,
                kinds: None,
                include_projects: Some(true),
                ..Default::default()
            };
            serde_json::to_value(fp_organize::plan::categorize(&store, &req).unwrap().plan).unwrap()
        });
    }
    // 0.7.0 additions.
    let files = |f: &dyn Fn(&mut FileListRequest)| {
        let mut req = FileListRequest {
            scan_id: scan_id.clone(),
            page: PageRequest {
                cursor: None,
                limit: Some(50),
            },
            ..Default::default()
        };
        f(&mut req);
        serde_json::to_value(store.files_list(&req).unwrap().unwrap()).unwrap()
    };
    let v = row("files_list total (first page)", &mut || files(&|_| {}));
    println!("    total={}", v["total"]);
    let v = row("files_list images, total", &mut || {
        files(&|r| r.kind = Some(FileKind::Image))
    });
    println!("    total={}", v["total"]);
    row("files_list largest", &mut || {
        files(&|r| r.sort = Some(FileSortKey::Largest))
    });
    let v = row("files_list >=10 MB, last 365 days", &mut || {
        files(&|r| {
            r.min_size = Some(10 << 20);
            r.modified_after = Some(fp_core::time::to_rfc3339(
                std::time::SystemTime::now() - std::time::Duration::from_secs(365 * 86_400),
            ));
        })
    });
    println!("    total={}", v["total"]);
    row("history_list kind+query filter", &mut || {
        serde_json::to_value(
            fp_organize::history::list(
                &store,
                &HistoryListRequest {
                    kind: Some(OperationKind::Categorize),
                    query: Some("downloads".into()),
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .unwrap()
    });
    row("lifetime totals (Overview)", &mut || {
        serde_json::to_value(store.lifetime_totals().unwrap()).unwrap()
    });
    row("overview_summary", &mut || {
        serde_json::to_value(
            crate::commands::organize::overview(
                &store,
                DeviceCounts::default(),
                &fp_core::dto::DuplicateExclusions::default(),
            )
            .unwrap(),
        )
        .unwrap()
    });
    let v = row("categorize_preview by date, projects out", &mut || {
        let req = CategorizePreviewRequest {
            scan_id: scan_id.clone(),
            layout: Some(OrganizeLayout::Date),
            ..Default::default()
        };
        serde_json::to_value(
            fp_organize::plan::categorize(&store, &req)
                .unwrap()
                .into_preview(),
        )
        .unwrap()
    });
    println!(
        "    actions={} skippedProjects={}",
        v["actionCount"], v["skippedProjects"]
    );
    // Faster rescans (not shipped): a rescan must still stat every file
    // (an edit in place doesn't change its folder's modified time), so
    // skipping folders could only save the directory reads. Compare a full
    // walk with metadata against reading the directories alone.
    let root = store
        .scan_get(&scan_id)
        .unwrap()
        .map(|s| s.folder.path)
        .filter(|p| p.is_dir());
    if let Some(root) = root {
        row("RESCAN walk with metadata (no DB)", &mut || {
            let mut n = 0u64;
            fp_fs::scan(
                &root,
                &Default::default(),
                &|| false,
                &mut |_| n += 1,
                &mut |_| {},
            )
            .unwrap();
            serde_json::json!(n)
        });
        row("RESCAN directory reads only", &mut || {
            fn walk(p: &std::path::Path, n: &mut u64) {
                let Ok(rd) = std::fs::read_dir(p) else { return };
                for e in rd.flatten() {
                    *n += 1;
                    if e.file_type().is_ok_and(|t| t.is_dir()) {
                        walk(&e.path(), n);
                    }
                }
            }
            let mut n = 0u64;
            walk(&root, &mut n);
            serde_json::json!(n)
        });
    }
    let mut plan_id = String::new();
    row("categorize_preview (all files)", &mut || {
        let req = CategorizePreviewRequest {
            scan_id: scan_id.clone(),
            dest_folder_id: None,
            conflict_policy: None,
            kinds: None,
            include_projects: Some(true),
            ..Default::default()
        };
        let p = fp_organize::plan::categorize(&store, &req)
            .unwrap()
            .into_preview();
        plan_id = p.plan_id.clone();
        serde_json::to_value(p).unwrap()
    });
    row("plan_actions page 2", &mut || {
        let req = PlanActionsRequest {
            plan_id: plan_id.clone(),
            page: PageRequest {
                cursor: Some("o100".into()),
                limit: Some(200),
            },
        };
        serde_json::to_value(fp_organize::plan::actions_page(&store, &req).unwrap()).unwrap()
    });
}

/// Duplicates tab on a real database, opened read-only: the scans are
/// copied into an in-memory database (nothing is written to the file).
/// `FP_BENCH_DB=/path/to.db cargo test -p fileporter --release --lib dupes_bench -- --ignored --nocapture`
#[test]
#[ignore]
fn dupes_bench() {
    use fp_core::dto::*;
    let Some(db) = std::env::var_os("FP_BENCH_DB") else {
        return;
    };
    let t = Instant::now();
    let store = Store::open_in_memory().unwrap();
    store
        .import_scans_read_only(std::path::Path::new(&db))
        .unwrap();
    println!(
        "DUP import (read-only)          {:>8.1} ms  rss {} MB",
        t.elapsed().as_secs_f64() * 1e3,
        rss_mb()
    );
    // The biggest scan.
    let scan_id = store
        .scans_completed_ids()
        .unwrap()
        .into_iter()
        .max_by_key(|s| store.files_count(s).unwrap())
        .expect("a completed scan");
    println!(
        "DUP scan {scan_id}: {} files",
        store.files_count(&scan_id).unwrap()
    );
    let row = |name: &str, f: &mut dyn FnMut() -> serde_json::Value| {
        let t = Instant::now();
        let v = f();
        println!(
            "DUP {name:<34} {:>8.1} ms {:>9.1} KB",
            t.elapsed().as_secs_f64() * 1e3,
            v.to_string().len() as f64 / 1024.0
        );
        v
    };
    let list = |f: &dyn Fn(&mut DuplicatesListRequest)| {
        let mut r = DuplicatesListRequest {
            scan_id: scan_id.clone(),
            page: PageRequest {
                cursor: None,
                limit: Some(50),
            },
            ..Default::default()
        };
        f(&mut r);
        serde_json::to_value(fp_organize::duplicates::page(&store, &r).unwrap()).unwrap()
    };
    let p = row("build groups + first page", &mut || list(&|_| {}));
    println!(
        "    default view: groups={} files={} counts={}",
        p["groupCount"], p["fileCount"], p["contextCounts"]
    );
    row("page 1 (user, >=64 KB)", &mut || list(&|_| {}));
    row("page 1 all contexts, all sizes", &mut || {
        list(&|r| {
            r.contexts = Some(vec![
                CopyContext::User,
                CopyContext::Project,
                CopyContext::Dependency,
            ]);
            r.min_size_bytes = Some(0);
        })
    });
    row("page 300 all contexts, all sizes", &mut || {
        list(&|r| {
            r.contexts = Some(vec![
                CopyContext::User,
                CopyContext::Project,
                CopyContext::Dependency,
            ]);
            r.min_size_bytes = Some(0);
            r.page.cursor = Some("o15000".into());
        })
    });
    row("page 1 dependency, newest", &mut || {
        list(&|r| {
            r.contexts = Some(vec![CopyContext::Dependency]);
            r.keep_policy = Some(KeepPolicy::Newest);
        })
    });
    row("page 1 project, shortestPath", &mut || {
        list(&|r| {
            r.contexts = Some(vec![CopyContext::Project]);
            r.keep_policy = Some(KeepPolicy::ShortestPath);
        })
    });
    let r = row("regenerable_folders_list", &mut || {
        serde_json::to_value(fp_organize::cleanup::regenerable_list(&store, &scan_id).unwrap())
            .unwrap()
    });
    println!(
        "    folders={} bytes={}",
        r["items"].as_array().unwrap().len(),
        r["totalBytes"]
    );
    let fr = || FolderDuplicatesListRequest {
        scan_id: scan_id.clone(),
        page: PageRequest::default(),
    };
    let f = row("folder_duplicates_list (build)", &mut || {
        serde_json::to_value(fp_organize::cleanup::folder_duplicates_page(&store, &fr()).unwrap())
            .unwrap()
    });
    println!("    sets={} bytes={}", f["setCount"], f["recoverableBytes"]);
    row("folder_duplicates_list", &mut || {
        serde_json::to_value(fp_organize::cleanup::folder_duplicates_page(&store, &fr()).unwrap())
            .unwrap()
    });
    println!("DUP rss {} MB", rss_mb());
}
