//! Performance gate for the junk scan: a large cache tree must be measured within a
//! time budget, with exact counts. The budget is generous in debug builds and tight in
//! release (`scripts/bench/junk_gate.sh` runs this with `--release`). Override with
//! FP_JUNK_BUDGET_MS. Prints the measured speed so a trend can be read from the log.
#![cfg(unix)]

use fp_fs::junk_rules::{Mode, Risk, Rule, RuleEnv, Select};
use fp_fs::junk_scan::{scan, ScanConfig, Status};
use std::fs;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime};

const APPS: usize = 300;
const FILES_PER_APP: usize = 100;

fn rule(root: &str, id: &str) -> Rule {
    Rule {
        id: id.into(),
        label: id.into(),
        root: root.into(),
        select: Select::Children,
        insight: false,
        owner: None,
        owner_from_child: false,
        exclude: vec![],
        min_age_days: 0,
        risk: Risk::Safe,
        mode: Mode::Quarantine,
        tool: None,
        rebuild_note: "fixture".into(),
    }
}

#[test]
fn a_30000_file_cache_tree_is_measured_within_budget() {
    let t = tempfile::tempdir().unwrap();
    let home = fp_fs::paths::canonicalize(t.path()).unwrap().join("home");
    for app in 0..APPS {
        for sub in 0..4 {
            let d = home
                .join("Library/Caches")
                .join(format!("com.example.app{app}"))
                .join(format!("s{sub}"));
            fs::create_dir_all(&d).unwrap();
            for f in 0..FILES_PER_APP / 4 {
                fs::write(d.join(format!("f{f}.bin")), [1u8; 64]).unwrap();
            }
        }
    }
    let env = RuleEnv {
        home: home.clone(),
        local_appdata: None,
        appdata: None,
        temp: None,
    };
    let rules = vec![
        rule("~/Library/Caches", "perf-caches"),
        rule("~/Library/Logs", "perf-missing"),
    ];
    let cancel = AtomicBool::new(false);

    let started = Instant::now();
    let report = scan(&ScanConfig {
        rules: &rules,
        env: &env,
        now: SystemTime::now(),
        cancel: &cancel,
        workers: 8,
    });
    let took = started.elapsed();

    let r = &report.reports[0];
    assert_eq!(r.status, Status::Measured);
    assert_eq!(r.file_count as usize, APPS * FILES_PER_APP);
    assert_eq!(r.candidates.len(), APPS);
    assert_eq!(report.reports[1].status, Status::Unavailable);

    let budget_ms: u64 = std::env::var("FP_JUNK_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) {
            20_000
        } else {
            3_000
        });
    let files = (APPS * FILES_PER_APP) as f64;
    println!(
        "junk scan: {} files in {:?} ({:.0} files/s), budget {budget_ms} ms",
        APPS * FILES_PER_APP,
        took,
        files / took.as_secs_f64()
    );
    assert!(
        took < Duration::from_millis(budget_ms),
        "scan took {took:?}, budget {budget_ms} ms"
    );
}
