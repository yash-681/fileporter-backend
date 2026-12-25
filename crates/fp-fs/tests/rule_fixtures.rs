//! One fixture tree per shipped junk rule (macOS and Windows rule files both, run on any
//! unix machine through a fake environment). For every rule it builds the rule's root with
//! old and new children, an excluded name, a symlink and a nested tree, then checks what
//! the scanner measures and what the deletion policy would allow.
#![cfg(unix)]

use fp_fs::junk_rules::{self, expand_root, Mode, Platform, Rule, RuleEnv, Select};
use fp_fs::junk_scan::{scan, ScanConfig, Status};
use fp_fs::policy::Policy;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

fn write(path: &Path, bytes: usize, age_days: u64, now: SystemTime) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![7u8; bytes]).unwrap();
    let f = fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(now - Duration::from_secs(age_days * 86_400))
        .unwrap();
}

fn age_dirs(dir: &Path, skip: &Path, age_days: u64, now: SystemTime) {
    if dir == skip {
        return;
    }
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if e.file_type().unwrap().is_dir() {
            age_dirs(&p, skip, age_days, now);
        }
    }
    let f = fs::File::open(dir).unwrap();
    f.set_modified(now - Duration::from_secs(age_days * 86_400))
        .unwrap();
}

struct World {
    _t: tempfile::TempDir,
    env: RuleEnv,
    home: PathBuf,
}

fn world() -> World {
    let t = tempfile::tempdir().unwrap();
    let base = fp_fs::paths::canonicalize(t.path()).unwrap();
    let home = base.join("home");
    let env = RuleEnv {
        home: home.clone(),
        local_appdata: Some(home.join("AppData/Local")),
        appdata: Some(home.join("AppData/Roaming")),
        temp: Some(home.join("AppData/Local/Temp")),
    };
    fs::create_dir_all(&home).unwrap();
    World { _t: t, env, home }
}

fn check_rule(_platform: Platform, rule: &Rule) {
    let w = world();
    let now = SystemTime::now();
    let root =
        expand_root(rule, &w.env).unwrap_or_else(|| panic!("{}: root does not expand", rule.id));
    fs::create_dir_all(&root).unwrap();
    // A precious neighbour next to the root must never be touched or counted.
    let neighbour = root.parent().unwrap().join("zz-neighbour-keep.txt");
    write(&neighbour, 10, 900, now);

    let old = 400;
    write(&root.join("alpha.cache"), 1000, old, now);
    write(&root.join("beta/deep/er/file.bin"), 2000, old, now);
    write(&root.join("fresh-dir/file.bin"), 500, 0, now);
    for ex in &rule.exclude {
        write(&root.join(ex).join("keep.db"), 300, old, now);
    }
    // A symlink child pointing at a precious folder outside the root.
    let precious = w.home.join("precious");
    write(&precious.join("thesis.docx"), 50, old, now);
    std::os::unix::fs::symlink(&precious, root.join("link-out")).unwrap();

    // Folder mtimes count towards "recent activity", so age every folder except the fresh one.
    age_dirs(&root, &root.join("fresh-dir"), old, now);

    let cancel = AtomicBool::new(false);
    let rules = std::slice::from_ref(rule);
    let report = scan(&ScanConfig {
        rules,
        env: &w.env,
        now: SystemTime::now() + Duration::from_secs(5),
        cancel: &cancel,
        workers: 2,
    });
    let r = &report.reports[0];
    assert_eq!(r.rule_id, rule.id);
    assert!(
        matches!(r.status, Status::Measured | Status::Partial),
        "{}: status {:?}",
        rule.id,
        r.status
    );
    assert!(
        r.total_bytes >= 3000,
        "{}: total {}",
        rule.id,
        r.total_bytes
    );

    // The symlink's target is never measured or listed.
    assert!(
        !r.candidates.iter().any(|c| c.name == "link-out"),
        "{}: symlink listed",
        rule.id
    );
    assert!(
        r.total_bytes < 3000 + 500 + 300 * rule.exclude.len() as u64 + 4096 * 40,
        "{}: symlink target counted?",
        rule.id
    );

    match rule.select {
        Select::None => {
            assert!(
                r.candidates.is_empty(),
                "{}: measured-only rule must list no candidates",
                rule.id
            );
            assert_eq!(
                rule.mode,
                Mode::Tool,
                "{}: a measured-only rule is cleaned by a tool",
                rule.id
            );
        }
        Select::Children => {
            let names: Vec<&str> = r.candidates.iter().map(|c| c.name.as_str()).collect();
            for must in ["alpha.cache", "beta", "fresh-dir"] {
                assert!(
                    names.contains(&must),
                    "{}: {must} missing from {names:?}",
                    rule.id
                );
            }
            for ex in &rule.exclude {
                assert!(
                    !names.iter().any(|n| n.eq_ignore_ascii_case(ex)),
                    "{}: excluded {ex} was listed",
                    rule.id
                );
            }
            let fresh = r.candidates.iter().find(|c| c.name == "fresh-dir").unwrap();
            let alpha = r
                .candidates
                .iter()
                .find(|c| c.name == "alpha.cache")
                .unwrap();
            let beta = r.candidates.iter().find(|c| c.name == "beta").unwrap();
            assert!(
                alpha.old_enough && beta.old_enough,
                "{}: old children must qualify",
                rule.id
            );
            assert_eq!(
                fresh.old_enough,
                rule.min_age_days == 0,
                "{}: min_age_days {} vs fresh child",
                rule.id,
                rule.min_age_days
            );
            let expect: u64 = r
                .candidates
                .iter()
                .filter(|c| c.old_enough)
                .map(|c| c.bytes)
                .sum();
            assert_eq!(r.reclaimable_bytes, expect, "{}", rule.id);

            // The policy accepts every listed child and refuses the root itself.
            let policy = Policy::with_home(&w.home);
            if policy.check_target(&root, &root).is_ok() {
                panic!("{}: policy allowed the rule root itself", rule.id);
            }
            for c in &r.candidates {
                if let Err(e) = policy.check_target(&root, &c.path) {
                    panic!(
                        "{}: policy refused its own candidate {:?}: {e}",
                        rule.id, c.path
                    );
                }
            }
            // ...and refuses the symlink and anything outside the root.
            assert!(
                policy.check_target(&root, &root.join("link-out")).is_err(),
                "{}",
                rule.id
            );
            assert!(
                policy.check_target(&root, &neighbour).is_err(),
                "{}",
                rule.id
            );
            assert!(
                policy.check_target(&root, &precious).is_err(),
                "{}",
                rule.id
            );
        }
    }
    // Scanning never changes anything.
    assert!(neighbour.exists() && precious.join("thesis.docx").exists());
}

fn run(platform: Platform) {
    let rules = junk_rules::for_platform(platform).unwrap();
    assert!(!rules.is_empty());
    let mut tested = 0;
    for rule in &rules {
        check_rule(platform, rule);
        tested += 1;
    }
    assert_eq!(tested, rules.len());
}

#[test]
fn every_macos_rule_has_a_working_fixture_tree() {
    run(Platform::Macos);
}

#[test]
fn every_windows_rule_has_a_working_fixture_tree() {
    run(Platform::Windows);
}

#[test]
fn a_missing_root_is_reported_unavailable_not_zero() {
    let w = world();
    let rules = junk_rules::for_platform(Platform::Macos).unwrap();
    let cancel = AtomicBool::new(false);
    let report = scan(&ScanConfig {
        rules: &rules,
        env: &w.env,
        now: SystemTime::now(),
        cancel: &cancel,
        workers: 4,
    });
    assert_eq!(report.reports.len(), rules.len());
    assert!(report
        .reports
        .iter()
        .all(|r| r.status == Status::Unavailable && r.total_bytes == 0));
}

/// D7: no rule may reach a Mail or Messages store. A rule reaches a store if its root is the
/// store, inside it, or above it (a children-rule on an ancestor lists the store as a child).
#[test]
fn no_rule_can_reach_mail_or_messages_stores() {
    let w = world();
    let h = &w.home;
    let stores: Vec<PathBuf> = vec![
        h.join("Library/Messages"),
        h.join("Library/Mail"),
        h.join("Library/Containers/com.apple.MobileSMS"),
        h.join("Library/Group Containers/group.com.apple.mail"),
        h.join("Library/Containers/com.apple.mail/Data/Library/Mail"),
        h.join("AppData/Local/Microsoft/Outlook"),
        h.join("AppData/Roaming/Microsoft/Outlook"),
        h.join("AppData/Local/Packages/microsoft.windowscommunicationsapps_8wekyb3d8bbwe"),
        h.join("Documents/Outlook Files"),
    ];
    let mut checked = 0;
    for platform in [Platform::Macos, Platform::Windows] {
        for rule in junk_rules::for_platform(platform).unwrap() {
            let Some(root) = expand_root(&rule, &w.env) else {
                continue;
            };
            checked += 1;
            for store in &stores {
                let reaches = root.starts_with(store) || store.starts_with(&root);
                // A root above a store only matters when the rule lists the root's children.
                assert!(
                    !(reaches && (root.starts_with(store) || rule.select == Select::Children)),
                    "rule {} (root {root:?}) can reach the mail/messages store {store:?}",
                    rule.id
                );
            }
        }
    }
    assert!(checked > 20, "only {checked} rules checked");
}
