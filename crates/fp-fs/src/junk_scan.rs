//! Measures junk and app-cache rule roots directly, outside any granted
//! folder. Read-only: nothing here deletes or moves anything.
//!
//! Sizing: per file `min(allocated, logical)` (sparse and compressed files
//! count what they occupy; rounding up to blocks is not counted), hard links
//! are counted once, and on APFS clones that share all blocks are counted
//! once. Anything that could not be read makes a result `Partial`, which is
//! a lower bound, never zero.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use walkdir::WalkDir;

use crate::junk_rules::{expand_root, Rule, RuleEnv, Select};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Measured,
    /// A lower bound: some entries were unreadable, protected or skipped.
    Partial,
    /// Root missing, not a directory, or not readable.
    Unavailable,
    /// The scan was cancelled before this rule finished.
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub bytes: u64,
    pub file_count: u32,
    pub newest_modified: Option<SystemTime>,
    /// Old enough for the rule's `min_age_days`.
    pub old_enough: bool,
    /// Some entries inside could not be read (`bytes` is a lower bound).
    pub partial: bool,
}

#[derive(Debug, Clone)]
pub struct RuleReport {
    pub rule_id: String,
    pub root: PathBuf,
    pub status: Status,
    /// Everything under the root (a lower bound unless `Measured`).
    pub total_bytes: u64,
    /// Sum of candidates that are old enough and not excluded.
    pub reclaimable_bytes: u64,
    pub file_count: u32,
    pub candidates: Vec<Candidate>,
    pub access_denied: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct JunkReport {
    pub reports: Vec<RuleReport>,
    pub cancelled: bool,
}

pub struct ScanConfig<'a> {
    pub rules: &'a [Rule],
    pub env: &'a RuleEnv,
    pub now: SystemTime,
    pub cancel: &'a AtomicBool,
    /// Worker threads (clamped to 1..=12).
    pub workers: usize,
}

pub fn scan(cfg: &ScanConfig) -> JunkReport {
    let n = cfg.rules.len();
    let slots: Mutex<Vec<Option<RuleReport>>> = Mutex::new(vec![None; n]);
    let next = AtomicUsize::new(0);
    let workers = cfg.workers.clamp(1, 12).min(n.max(1));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let report = if cfg.cancel.load(Ordering::Relaxed) {
                    cancelled_report(&cfg.rules[i], cfg.env)
                } else {
                    measure_rule(&cfg.rules[i], cfg)
                };
                slots.lock().unwrap()[i] = Some(report);
            });
        }
    });
    let reports: Vec<RuleReport> = slots.into_inner().unwrap().into_iter().flatten().collect();
    JunkReport {
        cancelled: cfg.cancel.load(Ordering::Relaxed),
        reports,
    }
}

fn empty_report(rule: &Rule, root: PathBuf, status: Status) -> RuleReport {
    RuleReport {
        rule_id: rule.id.clone(),
        root,
        status,
        total_bytes: 0,
        reclaimable_bytes: 0,
        file_count: 0,
        candidates: Vec::new(),
        access_denied: false,
        notes: Vec::new(),
    }
}

fn cancelled_report(rule: &Rule, env: &RuleEnv) -> RuleReport {
    let root = expand_root(rule, env).unwrap_or_default();
    empty_report(rule, root, Status::Cancelled)
}

#[derive(Default)]
struct Seen {
    #[cfg(unix)]
    hard_links: HashSet<(u64, u64)>,
    clones: HashSet<String>,
}

#[derive(Default)]
struct Tally {
    bytes: u64,
    files: u32,
    newest: Option<SystemTime>,
    access_denied: bool,
    unreadable: bool,
    placeholder: bool,
    cancelled: bool,
}

impl Tally {
    fn partial(&self) -> bool {
        self.access_denied || self.unreadable || self.placeholder
    }
}

fn measure_rule(rule: &Rule, cfg: &ScanConfig) -> RuleReport {
    let Some(root) = expand_root(rule, cfg.env) else {
        let mut r = empty_report(rule, PathBuf::new(), Status::Unavailable);
        r.notes
            .push("A folder this location depends on is unknown on this computer.".into());
        return r;
    };
    let mut report = empty_report(rule, root.clone(), Status::Measured);
    match std::fs::symlink_metadata(&root) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
        Ok(_) => {
            report.status = Status::Unavailable;
            report
                .notes
                .push("The location is not a regular folder.".into());
            return report;
        }
        Err(e) => {
            report.status = Status::Unavailable;
            match e.kind() {
                std::io::ErrorKind::NotFound => {
                    report.notes.push("Not present on this computer.".into())
                }
                std::io::ErrorKind::PermissionDenied => {
                    report.access_denied = true;
                    report.notes.push("Access is restricted.".into());
                }
                _ => report.notes.push("The location could not be read.".into()),
            }
            return report;
        }
    }

    let mut seen = Seen::default();
    let min_age = Duration::from_secs(u64::from(rule.min_age_days) * 86_400);
    let mut overall = Tally::default();

    match rule.select {
        Select::None => {
            let t = walk(&root, true, cfg.cancel, &mut seen);
            absorb(&mut overall, &t);
        }
        Select::Children => {
            let entries = match std::fs::read_dir(&root) {
                Ok(rd) => rd,
                Err(e) => {
                    report.status = Status::Unavailable;
                    report.access_denied = e.kind() == std::io::ErrorKind::PermissionDenied;
                    report
                        .notes
                        .push("The location could not be listed.".into());
                    return report;
                }
            };
            let mut children: Vec<(String, PathBuf)> = entries
                .filter_map(Result::ok)
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect();
            children.sort();
            let mut skipped_links = 0u32;
            for (name, path) in children {
                if cfg.cancel.load(Ordering::Relaxed) {
                    overall.cancelled = true;
                    break;
                }
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    overall.unreadable = true;
                    continue;
                };
                if meta.file_type().is_symlink() {
                    skipped_links += 1;
                    continue;
                }
                if crate::platform::attributes(&meta).placeholder {
                    overall.placeholder = true;
                    continue;
                }
                let t = walk(&path, meta.is_dir(), cfg.cancel, &mut seen);
                let old_enough = t
                    .newest
                    .is_none_or(|n| cfg.now.duration_since(n).is_ok_and(|age| age >= min_age));
                let excluded = rule.exclude.iter().any(|x| x.eq_ignore_ascii_case(&name));
                if excluded {
                    // Counted in the total, never a candidate.
                    absorb(&mut overall, &t);
                    continue;
                }
                report.candidates.push(Candidate {
                    name,
                    path,
                    is_dir: meta.is_dir(),
                    bytes: t.bytes,
                    file_count: t.files,
                    newest_modified: t.newest,
                    old_enough,
                    partial: t.partial(),
                });
                absorb(&mut overall, &t);
            }
            if skipped_links > 0 {
                report
                    .notes
                    .push(format!("{skipped_links} symbolic link(s) were skipped."));
            }
        }
    }

    report.total_bytes = overall.bytes;
    report.file_count = overall.files;
    report.access_denied |= overall.access_denied;
    report.reclaimable_bytes = report
        .candidates
        .iter()
        .filter(|c| c.old_enough)
        .map(|c| c.bytes)
        .fold(0u64, u64::saturating_add);
    if overall.access_denied {
        #[cfg(target_os = "macos")]
        report
            .notes
            .push("Some entries are protected; check Full Disk Access in System Settings.".into());
        #[cfg(not(target_os = "macos"))]
        report
            .notes
            .push("Some entries are protected or inaccessible.".into());
    }
    if overall.unreadable {
        report
            .notes
            .push("Some entries could not be read or changed during measurement.".into());
    }
    if overall.placeholder {
        report
            .notes
            .push("Online-only placeholders were skipped.".into());
    }
    report.status = if overall.cancelled {
        Status::Cancelled
    } else if overall.partial() {
        Status::Partial
    } else {
        Status::Measured
    };
    report
}

fn absorb(into: &mut Tally, t: &Tally) {
    into.bytes = into.bytes.saturating_add(t.bytes);
    into.files = into.files.saturating_add(t.files);
    into.access_denied |= t.access_denied;
    into.unreadable |= t.unreadable;
    into.placeholder |= t.placeholder;
    into.cancelled |= t.cancelled;
}

fn walk(path: &Path, is_dir: bool, cancel: &AtomicBool, seen: &mut Seen) -> Tally {
    let mut t = Tally::default();
    if !is_dir {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            count_file(path, &meta, seen, &mut t);
        } else {
            t.unreadable = true;
        }
        return t;
    }
    let placeholder_dir = std::cell::Cell::new(false);
    let walker = WalkDir::new(path)
        .follow_links(false)
        .max_open(16)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 || !e.file_type().is_dir() {
                return true;
            }
            match std::fs::symlink_metadata(e.path()) {
                Ok(m) if crate::platform::attributes(&m).placeholder => {
                    placeholder_dir.set(true);
                    false
                }
                _ => true,
            }
        });
    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            t.cancelled = true;
            break;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                if e.io_error()
                    .is_some_and(|i| i.kind() == std::io::ErrorKind::PermissionDenied)
                {
                    t.access_denied = true;
                } else {
                    t.unreadable = true;
                }
                continue;
            }
        };
        let meta = match std::fs::symlink_metadata(entry.path()) {
            Ok(m) => m,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    t.access_denied = true;
                } else {
                    t.unreadable = true;
                }
                continue;
            }
        };
        if meta.is_dir() {
            note_mtime(&meta, &mut t);
            continue;
        }
        count_file(entry.path(), &meta, seen, &mut t);
    }
    t.placeholder |= placeholder_dir.get();
    t
}

/// Size of one path, measured the same way as a rule candidate.
#[derive(Debug, Clone, Copy, Default)]
pub struct Measured {
    pub bytes: u64,
    pub files: u32,
    pub newest_modified: Option<SystemTime>,
    /// Some entries were unreadable or skipped (`bytes` is a lower bound).
    pub partial: bool,
    pub cancelled: bool,
}

/// Measure a file or folder (symlinks are not followed).
pub fn measure_path(path: &Path, cancel: &AtomicBool) -> Measured {
    let is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    let t = walk(path, is_dir, cancel, &mut Seen::default());
    Measured {
        bytes: t.bytes,
        files: t.files,
        newest_modified: t.newest,
        partial: t.partial(),
        cancelled: t.cancelled,
    }
}

fn note_mtime(meta: &std::fs::Metadata, t: &mut Tally) {
    if let Ok(m) = meta.modified() {
        t.newest = Some(t.newest.map_or(m, |n| n.max(m)));
    }
}

fn count_file(path: &Path, meta: &std::fs::Metadata, seen: &mut Seen, t: &mut Tally) {
    note_mtime(meta, t);
    if crate::platform::attributes(meta).placeholder {
        t.placeholder = true;
        return;
    }
    if meta.file_type().is_symlink() {
        // The link itself occupies almost nothing and is never followed.
        t.files = t.files.saturating_add(1);
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 && !seen.hard_links.insert((meta.dev(), meta.ino())) {
            return;
        }
    }
    if let Some(id) = crate::platform::allocation_details(path, meta).clone_identity {
        if !seen.clones.insert(id) {
            t.files = t.files.saturating_add(1);
            return;
        }
    }
    t.files = t.files.saturating_add(1);
    t.bytes = t.bytes.saturating_add(file_bytes(meta));
}

/// `min(allocated, logical)`; Windows reports logical bytes.
fn file_bytes(meta: &std::fs::Metadata) -> u64 {
    let logical = meta.len();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        logical.min(meta.blocks().saturating_mul(512))
    }
    #[cfg(not(unix))]
    {
        logical
    }
}

/// A cheap summary of a folder's top level: its own modified time plus each
/// direct child's name, size and modified time (not recursive). Equal
/// fingerprints mean nothing at the top level changed; deeper changes are
/// caught by the watcher and the index's time-to-live.
pub fn fingerprint(root: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(root).ok()?;
    let mut h = blake3::Hasher::new();
    let stamp = |m: &std::fs::Metadata| {
        m.modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos())
    };
    h.update(&stamp(&meta).to_le_bytes());
    let mut names: Vec<(std::ffi::OsString, u128, u64)> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .take(50_000)
        .map(|e| {
            // Windows updates the times and sizes in a folder listing late, so the listing
            // can differ between two reads of an unchanged folder. Ask the entry itself.
            let m = if cfg!(windows) {
                std::fs::symlink_metadata(e.path()).ok()
            } else {
                e.metadata().ok()
            };
            (
                e.file_name(),
                m.as_ref().map_or(0, stamp),
                m.filter(|m| !cfg!(windows) || !m.is_dir())
                    .map_or(0, |m| m.len()),
            )
        })
        .collect();
    names.sort();
    for (name, mtime, len) in names {
        h.update(name.to_string_lossy().as_bytes());
        h.update(&mtime.to_le_bytes());
        h.update(&len.to_le_bytes());
    }
    Some(h.finalize().to_hex().to_string())
}

/// Scan this OS's shipped rules for the current user. `None` when the OS or
/// the user's home folder is unsupported.
pub fn scan_current(cancel: &AtomicBool) -> Option<(JunkReport, &'static [Rule])> {
    crate::junk_rules::Platform::current()?;
    let env = RuleEnv::current()?;
    let rules = crate::junk_rules::current();
    let cfg = ScanConfig {
        rules,
        env: &env,
        now: SystemTime::now(),
        cancel,
        workers: std::thread::available_parallelism().map_or(4, |n| n.get().min(8)),
    };
    Some((scan(&cfg), rules))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::junk_rules::{parse, Platform};
    use std::fs;

    fn env(home: &Path) -> RuleEnv {
        RuleEnv {
            home: home.to_path_buf(),
            local_appdata: None,
            appdata: None,
            temp: None,
        }
    }

    fn rules(extra: &str) -> Vec<Rule> {
        parse(
            &format!(
                "[[rule]]\nid=\"c\"\nlabel=\"C\"\nroot=\"~/Library/Caches\"\nrisk=\"safe\"\nmode=\"quarantine\"\nrebuild_note=\"n\"\n{extra}"
            ),
            Platform::Macos,
        )
        .unwrap()
    }

    fn run(rules: &[Rule], home: &Path) -> RuleReport {
        let cancel = AtomicBool::new(false);
        let cfg = ScanConfig {
            rules,
            env: &env(home),
            now: SystemTime::now(),
            cancel: &cancel,
            workers: 4,
        };
        scan(&cfg).reports.into_iter().next().unwrap()
    }

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(t.path()).unwrap();
        fs::create_dir_all(home.join("Library/Caches/com.a/deep")).unwrap();
        fs::create_dir_all(home.join("Library/Caches/Homebrew")).unwrap();
        fs::write(home.join("Library/Caches/com.a/deep/f"), vec![1u8; 10_000]).unwrap();
        fs::write(home.join("Library/Caches/com.a/g"), vec![1u8; 20_000]).unwrap();
        fs::write(home.join("Library/Caches/Homebrew/h"), vec![1u8; 5_000]).unwrap();
        fs::write(home.join("Library/Caches/loose"), vec![1u8; 3_000]).unwrap();
        (t, home)
    }

    #[test]
    fn lists_children_as_candidates_with_sizes() {
        let (_t, home) = setup();
        let r = run(&rules(""), &home);
        assert_eq!(r.status, Status::Measured);
        let names: Vec<_> = r.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Homebrew", "com.a", "loose"]);
        let a = r.candidates.iter().find(|c| c.name == "com.a").unwrap();
        assert!(a.is_dir && a.file_count == 2);
        assert!(a.bytes <= 30_000 && a.bytes >= 10_000, "{}", a.bytes);
        assert_eq!(r.reclaimable_bytes, r.total_bytes);
        assert!(r.candidates.iter().all(|c| c.old_enough));
    }

    #[test]
    fn excluded_children_count_in_total_but_are_not_candidates() {
        let (_t, home) = setup();
        let r = run(&rules("exclude=[\"homebrew\"]"), &home);
        assert!(r.candidates.iter().all(|c| c.name != "Homebrew"));
        assert!(r.total_bytes > r.reclaimable_bytes);
    }

    #[test]
    fn min_age_marks_recent_candidates_not_eligible() {
        let (_t, home) = setup();
        let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
        let loose = fs::File::options()
            .write(true)
            .open(home.join("Library/Caches/loose"))
            .unwrap();
        loose.set_modified(old).unwrap();
        drop(loose);
        let r = run(&rules("min_age_days=30"), &home);
        let eligible: Vec<_> = r
            .candidates
            .iter()
            .filter(|c| c.old_enough)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(eligible, ["loose"]);
        assert!(r.reclaimable_bytes < r.total_bytes);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_skipped_and_never_followed() {
        let (_t, home) = setup();
        let outside = home.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("big"), vec![1u8; 1_000_000]).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("Library/Caches/link")).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("Library/Caches/com.a/inner-link")).unwrap();
        let r = run(&rules(""), &home);
        assert!(r.candidates.iter().all(|c| c.name != "link"));
        assert!(r.total_bytes < 100_000, "{}", r.total_bytes);
        assert!(r.notes.iter().any(|n| n.contains("symbolic link")));
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_are_counted_once() {
        let (_t, home) = setup();
        let a = home.join("Library/Caches/com.a/g");
        fs::hard_link(&a, home.join("Library/Caches/com.a/g2")).unwrap();
        let single = run(&rules(""), &home);
        fs::remove_file(home.join("Library/Caches/com.a/g2")).unwrap();
        let without = run(&rules(""), &home);
        assert_eq!(single.total_bytes, without.total_bytes);
    }

    #[cfg(unix)]
    #[test]
    fn sparse_files_count_what_they_occupy() {
        let (_t, home) = setup();
        let f = fs::File::create(home.join("Library/Caches/sparse")).unwrap();
        f.set_len(500_000_000).unwrap();
        drop(f);
        let r = run(&rules(""), &home);
        let c = r.candidates.iter().find(|c| c.name == "sparse").unwrap();
        assert!(c.bytes < 10_000_000, "{}", c.bytes);
    }

    #[test]
    fn missing_root_is_unavailable_not_zero_measured() {
        let t = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(t.path()).unwrap();
        let r = run(&rules(""), &home);
        assert_eq!(r.status, Status::Unavailable);
        assert!(r.notes.iter().any(|n| n.contains("Not present")));
    }

    #[test]
    fn tool_rules_measure_the_root_without_candidates() {
        let (_t, home) = setup();
        let rs = parse(
            "[[rule]]\nid=\"b\"\nlabel=\"B\"\nroot=\"~/Library/Caches/Homebrew\"\nselect=\"none\"\nmode=\"tool\"\ntool=\"brew-cleanup\"\nrisk=\"safe\"\nrebuild_note=\"n\"\n",
            Platform::Macos,
        )
        .unwrap();
        let r = run(&rs, &home);
        assert!(r.candidates.is_empty());
        assert!(r.total_bytes > 0 && r.status == Status::Measured);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_entries_make_the_result_partial_with_a_lower_bound() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, home) = setup();
        let locked = home.join("Library/Caches/com.a/deep");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let r = run(&rules(""), &home);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        // Running as root can read anything; only assert when it was denied.
        if r.status == Status::Partial {
            assert!(r.access_denied);
            assert!(r.total_bytes > 0);
        }
    }

    #[test]
    fn cancelled_scan_reports_cancelled_and_publishes_no_candidates_as_complete() {
        let (_t, home) = setup();
        let rs = rules("");
        let cancel = AtomicBool::new(true);
        let cfg = ScanConfig {
            rules: &rs,
            env: &env(&home),
            now: SystemTime::now(),
            cancel: &cancel,
            workers: 2,
        };
        let rep = scan(&cfg);
        assert!(rep.cancelled);
        assert_eq!(rep.reports[0].status, Status::Cancelled);
        assert!(rep.reports[0].candidates.is_empty());
    }

    #[test]
    fn many_rules_run_in_parallel_and_keep_order() {
        let (_t, home) = setup();
        let mut src = String::new();
        for i in 0..20 {
            src.push_str(&format!(
                "[[rule]]\nid=\"r{i}\"\nlabel=\"R\"\nroot=\"~/Library/Caches\"\nrisk=\"safe\"\nmode=\"quarantine\"\nrebuild_note=\"n\"\n"
            ));
        }
        let rs = parse(&src, Platform::Macos).unwrap();
        let cancel = AtomicBool::new(false);
        let cfg = ScanConfig {
            rules: &rs,
            env: &env(&home),
            now: SystemTime::now(),
            cancel: &cancel,
            workers: 12,
        };
        let rep = scan(&cfg);
        let ids: Vec<_> = rep.reports.iter().map(|r| r.rule_id.clone()).collect();
        assert_eq!(ids, (0..20).map(|i| format!("r{i}")).collect::<Vec<_>>());
    }

    /// Manual check against the real machine: `cargo test -p fp-fs
    /// real_machine -- --ignored --nocapture`, then compare with `du -sk`.
    #[test]
    #[ignore = "reads the real user profile"]
    fn real_machine_report() {
        let cancel = AtomicBool::new(false);
        let (rep, _) = scan_current(&cancel).expect("supported OS");
        for r in &rep.reports {
            println!(
                "{:<28} {:?} total={} reclaimable={} files={} candidates={} root={}",
                r.rule_id,
                r.status,
                r.total_bytes,
                r.reclaimable_bytes,
                r.file_count,
                r.candidates.len(),
                r.root.display()
            );
        }
    }
}
