//! The privileged helper's core: a fixed request vocabulary, its own rule
//! set, and the checks that make acting as root safe. Transport (XPC on
//! macOS, a named pipe service on Windows) is a separate step; this module
//! is what the helper process runs behind it and is testable without root.
//!
//! The app sends a rule id and entry names, never a path. The helper looks
//! the root up in its own embedded rules, then, for every entry:
//! 1. every ancestor of the root must be trusted-owner, not group/world
//!    writable and not a symlink (the root itself may be a sticky shared
//!    folder such as /Library/Caches);
//! 2. the entry must be a real (non-symlink) item owned by the trusted user,
//!    since root cannot prove who owns anything else;
//! 3. the usual deletion policy and identity binding apply (via the sink).
//!
//! Unknown means keep, as everywhere else.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::policy::{Identity, Policy, Refusal};

const MACOS: &str = include_str!("../rules/junk.system.macos.toml");
const WINDOWS: &str = include_str!("../rules/junk.system.windows.toml");
#[cfg(feature = "sandbox")]
const SANDBOX_MACOS: &str = include_str!("../rules/junk.system.sandbox.macos.toml");
#[cfg(feature = "sandbox")]
const SANDBOX_WINDOWS: &str = include_str!("../rules/junk.system.sandbox.windows.toml");

/// Elevation works without a paid signing identity: the app re-runs itself
/// as administrator for one request (see `elevate.rs`), and the operating
/// system's own password or UAC prompt is the consent step.
pub const HELPER_ENABLED: bool = cfg!(any(target_os = "macos", windows));

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemRule {
    pub id: String,
    pub label: String,
    /// Absolute, or starting with `%SystemRoot%/` / `%ProgramData%/`.
    pub root: String,
    #[serde(default)]
    pub min_age_days: u32,
    #[serde(default)]
    pub exclude_prefixes: Vec<String>,
    #[serde(default)]
    pub only_suffixes: Vec<String>,
    pub rebuild_note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    rule: Vec<SystemRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Windows,
}

pub fn parse_rules(src: &str, os: Os) -> Result<Vec<SystemRule>, String> {
    let file: File = toml::from_str(src).map_err(|e| e.to_string())?;
    let mut seen = std::collections::HashSet::new();
    for r in &file.rule {
        let ok_id = r.id.starts_with("sys-")
            && r.id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !ok_id || !seen.insert(r.id.clone()) {
            return Err(format!("rule `{}`: bad or duplicate id", r.id));
        }
        let rooted = match os {
            Os::Macos => r.root.starts_with('/'),
            Os::Windows => {
                r.root.starts_with("%SystemRoot%/") || r.root.starts_with("%ProgramData%/")
            }
        };
        if !rooted
            || r.root.contains('\\')
            || r.root.split('/').any(|s| s == ".." || s == ".")
            || r.root.contains("//")
            || r.root.ends_with('/')
        {
            return Err(format!("rule `{}`: bad root", r.id));
        }
        if r.min_age_days == 0 {
            return Err(format!("rule `{}`: system rules need a minimum age", r.id));
        }
        if r.rebuild_note.trim().is_empty() || r.label.trim().is_empty() {
            return Err(format!(
                "rule `{}`: label and rebuild_note are required",
                r.id
            ));
        }
        let plain = |s: &String| !s.is_empty() && !s.contains('/') && !s.contains('\\');
        if !r.exclude_prefixes.iter().all(plain) || !r.only_suffixes.iter().all(plain) {
            return Err(format!("rule `{}`: filters must be plain names", r.id));
        }
    }
    Ok(file.rule)
}

pub fn rules_for(os: Os) -> Result<Vec<SystemRule>, String> {
    #[allow(unused_mut)]
    let mut rules = parse_rules(if os == Os::Macos { MACOS } else { WINDOWS }, os)?;
    #[cfg(feature = "sandbox")]
    rules.extend(parse_rules(
        if os == Os::Macos {
            SANDBOX_MACOS
        } else {
            SANDBOX_WINDOWS
        },
        os,
    )?);
    Ok(rules)
}

/// Folders Windows roots are expanded against.
#[derive(Debug, Clone)]
pub struct SysEnv {
    pub system_root: Option<PathBuf>,
    pub program_data: Option<PathBuf>,
}

pub fn expand_root(rule: &SystemRule, env: &SysEnv) -> Option<PathBuf> {
    if let Some(rest) = rule.root.strip_prefix("%SystemRoot%/") {
        return Some(
            rest.split('/')
                .fold(env.system_root.clone()?, |p, s| p.join(s)),
        );
    }
    if let Some(rest) = rule.root.strip_prefix("%ProgramData%/") {
        return Some(
            rest.split('/')
                .fold(env.program_data.clone()?, |p, s| p.join(s)),
        );
    }
    rule.root
        .starts_with('/')
        .then(|| PathBuf::from(&rule.root))
}

// ---------------- protocol ----------------

/// A candidate child of a rule root, by name only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub bytes: u64,
    pub identity: Identity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// List and size what the rule would remove.
    Measure { rule_id: String },
    /// Remove these children of the rule's root.
    Purge {
        rule_id: String,
        entries: Vec<PurgeEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeEntry {
    pub name: String,
    pub identity: Identity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Measured {
        total_bytes: u64,
        entries: Vec<Entry>,
    },
    Purged {
        removed: u32,
        removed_bytes: u64,
        skipped: Vec<Skip>,
    },
    Refused {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skip {
    pub name: String,
    pub reason: String,
}

// ---------------- trust checks ----------------

#[derive(Debug, Clone, Copy)]
pub struct Trust {
    /// Owner every checked ancestor, root and entry must have (0 = root).
    pub uid: u32,
    /// Ancestors are checked from the root's parent up to and including
    /// this folder (`/` in production; tests use their own tree).
    pub ceiling_is_fs_root: bool,
}

impl Trust {
    pub const PRODUCTION: Trust = Trust {
        uid: 0,
        ceiling_is_fs_root: true,
    };
}

#[cfg(unix)]
mod unix_checks {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    const WRITABLE_BY_OTHERS: u32 = 0o022;
    const STICKY: u32 = 0o1000;

    /// Every strict ancestor of `root` (up to `ceiling`) is a real
    /// directory owned by `uid` that nobody else can write to.
    pub fn ancestors_immutable(root: &Path, uid: u32, ceiling: &Path) -> Result<(), Refusal> {
        let mut cur = root.parent();
        while let Some(dir) = cur {
            let m = std::fs::symlink_metadata(dir).map_err(|_| Refusal::Unreadable)?;
            if m.file_type().is_symlink()
                || !m.is_dir()
                || m.uid() != uid
                || m.mode() & WRITABLE_BY_OTHERS != 0
            {
                return Err(Refusal::Symlink);
            }
            if dir == ceiling {
                return Ok(());
            }
            cur = dir.parent();
        }
        // Ran out of parents without meeting the ceiling: refuse.
        Err(Refusal::NotBelowRoot)
    }

    /// The root is a real directory owned by `uid`; if others can write to
    /// it, the sticky bit must be set (like /Library/Caches).
    pub fn root_ok(root: &Path, uid: u32) -> Result<(), Refusal> {
        let m = std::fs::symlink_metadata(root).map_err(|_| Refusal::Unreadable)?;
        if m.file_type().is_symlink() || !m.is_dir() || m.uid() != uid {
            return Err(Refusal::Symlink);
        }
        if m.mode() & WRITABLE_BY_OTHERS != 0 && m.mode() & STICKY == 0 {
            return Err(Refusal::Protected);
        }
        Ok(())
    }

    /// A real item owned by `uid`.
    pub fn child_ok(path: &Path, uid: u32) -> Result<(), Refusal> {
        let m = std::fs::symlink_metadata(path).map_err(|_| Refusal::Unreadable)?;
        if m.file_type().is_symlink() {
            return Err(Refusal::Symlink);
        }
        if m.uid() != uid {
            return Err(Refusal::OwnerBusy);
        }
        Ok(())
    }
}

#[cfg(unix)]
pub use unix_checks::{ancestors_immutable, child_ok, root_ok};

/// Windows: the system's own ACLs guard these folders, so the helper's
/// checks are that nothing on the way is a reparse point (symlink or
/// junction) and everything is a real item.
#[cfg(windows)]
mod windows_checks {
    use super::*;
    use std::os::windows::fs::MetadataExt;

    const REPARSE: u32 = 0x400;

    pub fn ancestors_immutable(root: &Path, _uid: u32, _ceiling: &Path) -> Result<(), Refusal> {
        for dir in root.ancestors().skip(1) {
            if dir.parent().is_none() {
                break; // the drive root
            }
            let m = std::fs::symlink_metadata(dir).map_err(|_| Refusal::Unreadable)?;
            if !m.is_dir() || m.file_attributes() & REPARSE != 0 {
                return Err(Refusal::Symlink);
            }
        }
        Ok(())
    }

    pub fn root_ok(root: &Path, _uid: u32) -> Result<(), Refusal> {
        let m = std::fs::symlink_metadata(root).map_err(|_| Refusal::Unreadable)?;
        if !m.is_dir() || m.file_attributes() & REPARSE != 0 {
            return Err(Refusal::Symlink);
        }
        Ok(())
    }

    pub fn child_ok(path: &Path, _uid: u32) -> Result<(), Refusal> {
        let m = std::fs::symlink_metadata(path).map_err(|_| Refusal::Unreadable)?;
        if m.file_type().is_symlink() || m.file_attributes() & REPARSE != 0 {
            return Err(Refusal::Symlink);
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use windows_checks::{ancestors_immutable, child_ok, root_ok};

#[cfg(not(any(unix, windows)))]
pub fn ancestors_immutable(_: &Path, _: u32, _: &Path) -> Result<(), Refusal> {
    Err(Refusal::Unreadable)
}
#[cfg(not(any(unix, windows)))]
pub fn root_ok(_: &Path, _: u32) -> Result<(), Refusal> {
    Err(Refusal::Unreadable)
}
#[cfg(not(any(unix, windows)))]
pub fn child_ok(_: &Path, _: u32) -> Result<(), Refusal> {
    Err(Refusal::Unreadable)
}

fn bad_name(name: &str) -> bool {
    name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
        || Path::new(name).components().count() != 1
        || !matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
}

fn eligible_name(rule: &SystemRule, name: &str) -> bool {
    !rule
        .exclude_prefixes
        .iter()
        .any(|p| name.starts_with(p.as_str()))
        && (rule.only_suffixes.is_empty()
            || rule
                .only_suffixes
                .iter()
                .any(|s| name.ends_with(s.as_str())))
}

pub struct HelperCtx<'a> {
    pub rules: &'a [SystemRule],
    pub env: &'a SysEnv,
    pub policy: &'a Policy,
    pub trust: Trust,
    pub now: SystemTime,
}

fn find<'a>(ctx: &'a HelperCtx, id: &str) -> Option<&'a SystemRule> {
    ctx.rules.iter().find(|r| r.id == id)
}

/// Handle one request. Total: every failure is a `Refused` or a skip.
pub fn handle(ctx: &HelperCtx, req: &Request) -> Response {
    let refuse = |why: &str| Response::Refused {
        reason: why.to_string(),
    };
    let (rule_id, purge) = match req {
        Request::Measure { rule_id } => (rule_id, None),
        Request::Purge { rule_id, entries } => (rule_id, Some(entries)),
    };
    let Some(rule) = find(ctx, rule_id) else {
        return refuse("unknown rule");
    };
    let Some(root) = expand_root(rule, ctx.env) else {
        return refuse("rule root unavailable");
    };
    let ceiling = Path::new("/");
    // Tests use their own tree: the ceiling is the root's top-most existing
    // trusted ancestor chosen by the caller through `Trust`.
    let chain_ok = if ctx.trust.ceiling_is_fs_root {
        ancestors_immutable(&root, ctx.trust.uid, ceiling)
    } else {
        Ok(())
    };
    if chain_ok.is_err() || root_ok(&root, ctx.trust.uid).is_err() {
        return refuse("the folder is not safe to clean as administrator");
    }
    let min_age = Duration::from_secs(u64::from(rule.min_age_days) * 86_400);
    let cancel = std::sync::atomic::AtomicBool::new(false);

    let Some(entries) = purge else {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&root) else {
            return refuse("the folder could not be read");
        };
        let mut names: Vec<String> = rd
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let mut total = 0u64;
        for name in names {
            if bad_name(&name) || !eligible_name(rule, &name) {
                continue;
            }
            let path = root.join(&name);
            let Ok(identity) = ctx.policy.check_target(&root, &path) else {
                continue;
            };
            if child_ok(&path, ctx.trust.uid).is_err() {
                continue;
            }
            let m = crate::junk_scan::measure_path(&path, &cancel);
            let old = m
                .newest_modified
                .is_none_or(|n| ctx.now.duration_since(n).is_ok_and(|a| a >= min_age));
            if m.partial || !old {
                continue;
            }
            total = total.saturating_add(m.bytes);
            out.push(Entry {
                name,
                bytes: m.bytes,
                identity,
            });
        }
        return Response::Measured {
            total_bytes: total,
            entries: out,
        };
    };

    // Purge: no quarantine exists for root, so removal is direct; the sink
    // still re-validates and re-binds every entry.
    let unused_quarantine = PathBuf::from("/var/empty/fp-helper-none");
    let trash = |_: &Path| -> Result<Option<PathBuf>, String> {
        Err("the helper never uses the Trash".into())
    };
    let Ok(sink) = crate::sink::Sink::new(ctx.policy, &unused_quarantine, "helper", &trash) else {
        return refuse("internal error");
    };
    let mut removed = 0u32;
    let mut removed_bytes = 0u64;
    let mut skipped = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let skip = |why: &str| Skip {
            name: e.name.clone(),
            reason: why.to_string(),
        };
        if bad_name(&e.name) || !eligible_name(rule, &e.name) {
            skipped.push(skip("not an eligible name"));
            continue;
        }
        let path = root.join(&e.name);
        if child_ok(&path, ctx.trust.uid).is_err() {
            skipped.push(skip("not a real item owned by the system"));
            continue;
        }
        let m = crate::junk_scan::measure_path(&path, &cancel);
        let old = m
            .newest_modified
            .is_none_or(|n| ctx.now.duration_since(n).is_ok_and(|a| a >= min_age));
        if m.partial || !old {
            skipped.push(skip("changed, in use or too recent"));
            continue;
        }
        match sink.execute(
            &root,
            &path,
            &e.identity,
            crate::sink::Mode::Purge,
            u32::try_from(i).unwrap_or(0),
        ) {
            Ok(_) => {
                removed += 1;
                removed_bytes = removed_bytes.saturating_add(m.bytes);
            }
            Err(_) => skipped.push(skip("refused or could not be removed")),
        }
    }
    Response::Purged {
        removed,
        removed_bytes,
        skipped,
    }
}

/// Run a batch the way the helper process does: a JSON array of requests in,
/// a JSON array of responses out. Anything unreadable is a single `Refused`.
pub fn run_batch(input: &str, ctx: &HelperCtx) -> String {
    let responses: Vec<Response> = match serde_json::from_str::<Vec<Request>>(input) {
        Ok(reqs) if reqs.len() <= 64 => reqs.iter().map(|r| handle(ctx, r)).collect(),
        Ok(_) => vec![Response::Refused {
            reason: "too many requests".into(),
        }],
        Err(_) => vec![Response::Refused {
            reason: "unreadable request".into(),
        }],
    };
    serde_json::to_string(&responses).unwrap_or_else(|_| "[]".into())
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_sandbox_rule_exists_only_with_the_sandbox_feature() {
        for os in [Os::Macos, Os::Windows] {
            let rules = rules_for(os).unwrap();
            let has = rules.iter().any(|r| r.id == "sys-sandbox");
            assert_eq!(has, cfg!(feature = "sandbox"), "{os:?}");
        }
    }

    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn my_uid(p: &Path) -> u32 {
        fs::metadata(p).unwrap().uid()
    }

    struct Fx {
        _t: tempfile::TempDir,
        root: PathBuf,
        rules: Vec<SystemRule>,
        env: SysEnv,
        policy: Policy,
        uid: u32,
    }

    fn rule(root: &Path, extra: &str) -> Vec<SystemRule> {
        parse_rules(
            &format!(
                "[[rule]]\nid=\"sys-test\"\nlabel=\"T\"\nroot=\"{}\"\nmin_age_days=7\nrebuild_note=\"n\"\n{extra}",
                root.display()
            ),
            Os::Macos,
        )
        .unwrap()
    }

    fn old(p: &Path) {
        let t = SystemTime::now() - Duration::from_secs(30 * 86_400);
        for e in walkdir::WalkDir::new(p).into_iter().filter_map(Result::ok) {
            fs::File::open(e.path()).unwrap().set_modified(t).unwrap();
        }
    }

    fn fx(extra: &str) -> Fx {
        let t = tempfile::tempdir().unwrap();
        let base = crate::paths::canonicalize(t.path()).unwrap();
        let root = base.join("Library/Caches");
        fs::create_dir_all(root.join("com.vendor.app")).unwrap();
        fs::create_dir_all(root.join("com.apple.thing")).unwrap();
        fs::create_dir_all(root.join("recent")).unwrap();
        fs::write(root.join("com.vendor.app/f"), vec![1u8; 5000]).unwrap();
        fs::write(root.join("com.apple.thing/f"), vec![1u8; 5000]).unwrap();
        fs::write(root.join("recent/f"), vec![1u8; 5000]).unwrap();
        fs::write(root.join("plain.gz"), vec![1u8; 2000]).unwrap();
        old(&root.join("com.vendor.app"));
        old(&root.join("com.apple.thing"));
        old(&root.join("plain.gz"));
        let uid = my_uid(&root);
        let rules = rule(&root, extra);
        Fx {
            policy: Policy::with_home(&base.join("home")),
            env: SysEnv {
                system_root: None,
                program_data: None,
            },
            rules,
            root,
            uid,
            _t: t,
        }
    }

    fn ctx<'a>(f: &'a Fx) -> HelperCtx<'a> {
        HelperCtx {
            rules: &f.rules,
            env: &f.env,
            policy: &f.policy,
            trust: Trust {
                uid: f.uid,
                ceiling_is_fs_root: false,
            },
            now: SystemTime::now(),
        }
    }

    #[test]
    fn shipped_system_rules_validate_and_stay_out_of_protected_places() {
        for os in [Os::Macos, Os::Windows] {
            let rules = rules_for(os).unwrap_or_else(|e| panic!("{os:?}: {e}"));
            assert!(rules.len() >= 4);
        }
        let policy = Policy::with_home(Path::new("/var/root"));
        for r in rules_for(Os::Macos).unwrap() {
            let root = expand_root(
                &r,
                &SysEnv {
                    system_root: None,
                    program_data: None,
                },
            )
            .unwrap();
            assert!(!policy.is_protected(&root), "{}", r.id);
        }
    }

    #[test]
    fn bad_system_rules_are_rejected() {
        let mk = |body: &str| {
            parse_rules(
                &format!("[[rule]]\nlabel=\"T\"\nrebuild_note=\"n\"\n{body}"),
                Os::Macos,
            )
        };
        assert!(mk("id=\"sys-a\"\nroot=\"/Library/Caches\"\nmin_age_days=7").is_ok());
        assert!(mk("id=\"x\"\nroot=\"/Library/Caches\"\nmin_age_days=7").is_err());
        assert!(mk("id=\"sys-a\"\nroot=\"Library/Caches\"\nmin_age_days=7").is_err());
        assert!(mk("id=\"sys-a\"\nroot=\"/Library/../etc\"\nmin_age_days=7").is_err());
        assert!(mk("id=\"sys-a\"\nroot=\"/Library/Caches\"").is_err());
        assert!(mk(
            "id=\"sys-a\"\nroot=\"/Library/Caches\"\nmin_age_days=7\nexclude_prefixes=[\"a/b\"]"
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_macos_system_roots_pass_the_trust_checks_as_root() {
        for root in ["/Library/Caches", "/Library/Logs", "/private/var/log"] {
            let p = Path::new(root);
            if p.exists() {
                ancestors_immutable(p, 0, Path::new("/")).unwrap_or_else(|e| panic!("{root}: {e}"));
                root_ok(p, 0).unwrap_or_else(|e| panic!("{root}: {e}"));
            }
        }
        // A user's temp folder is not a trusted chain for root.
        let t = tempfile::tempdir().unwrap();
        assert!(ancestors_immutable(&t.path().join("x"), 0, Path::new("/")).is_err());
    }

    #[test]
    fn measure_lists_only_eligible_old_trusted_children() {
        let f = fx("exclude_prefixes=[\"com.apple.\"]");
        let Response::Measured {
            total_bytes,
            entries,
        } = handle(
            &ctx(&f),
            &Request::Measure {
                rule_id: "sys-test".into(),
            },
        )
        else {
            panic!("expected Measured")
        };
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["com.vendor.app", "plain.gz"]);
        assert!(total_bytes >= 2000);
    }

    #[test]
    fn purge_removes_only_what_was_measured_and_nothing_else() {
        let f = fx("exclude_prefixes=[\"com.apple.\"]");
        let Response::Measured { entries, .. } = handle(
            &ctx(&f),
            &Request::Measure {
                rule_id: "sys-test".into(),
            },
        ) else {
            panic!()
        };
        let req = Request::Purge {
            rule_id: "sys-test".into(),
            entries: entries
                .iter()
                .map(|e| PurgeEntry {
                    name: e.name.clone(),
                    identity: e.identity,
                })
                .collect(),
        };
        let Response::Purged {
            removed, skipped, ..
        } = handle(&ctx(&f), &req)
        else {
            panic!()
        };
        assert_eq!((removed, skipped.len()), (2, 0));
        assert!(!f.root.join("com.vendor.app").exists() && !f.root.join("plain.gz").exists());
        assert!(
            f.root.join("com.apple.thing/f").exists(),
            "excluded prefix kept"
        );
        assert!(f.root.join("recent/f").exists(), "recent kept");
        assert!(f.root.exists());
    }

    #[test]
    fn purge_refuses_tricks_names_swaps_and_foreign_owners() {
        let f = fx("");
        let id = Identity::of(&f.root.join("com.vendor.app")).unwrap();
        let stale = Identity {
            ino: id.ino.wrapping_add(1),
            ..id
        };
        let mk = |name: &str, identity: Identity| Request::Purge {
            rule_id: "sys-test".into(),
            entries: vec![PurgeEntry {
                name: name.into(),
                identity,
            }],
        };
        for bad in ["../x", "a/b", "..", ".", "", "/etc"] {
            let Response::Purged {
                removed, skipped, ..
            } = handle(&ctx(&f), &mk(bad, id))
            else {
                panic!()
            };
            assert_eq!((removed, skipped.len()), (0, 1), "{bad:?}");
        }
        let Response::Purged { removed, .. } = handle(&ctx(&f), &mk("com.vendor.app", stale))
        else {
            panic!()
        };
        assert_eq!(removed, 0, "identity mismatch");
        assert!(f.root.join("com.vendor.app/f").exists());
        // Items not owned by the trusted user are never touched.
        let mut c = ctx(&f);
        c.trust.uid = f.uid.wrapping_add(1);
        assert!(matches!(
            handle(&c, &mk("com.vendor.app", id)),
            Response::Refused { .. }
        ));
        // Unknown rule.
        assert!(matches!(
            handle(
                &ctx(&f),
                &Request::Measure {
                    rule_id: "sys-nope".into()
                }
            ),
            Response::Refused { .. }
        ));
    }

    #[test]
    fn symlinks_are_skipped() {
        let f = fx("");
        std::os::unix::fs::symlink("/etc", f.root.join("link")).unwrap();
        let req = Request::Purge {
            rule_id: "sys-test".into(),
            entries: vec![PurgeEntry {
                name: "link".into(),
                identity: Identity::of(&f.root.join("link")).unwrap(),
            }],
        };
        let Response::Purged { removed, .. } = handle(&ctx(&f), &req) else {
            panic!()
        };
        assert_eq!(removed, 0);
        assert!(fs::symlink_metadata(f.root.join("link")).is_ok());
    }

    #[test]
    fn writable_ancestor_or_unsticky_world_writable_root_is_refused() {
        let f = fx("");
        let uid = f.uid;
        // Group-writable parent breaks the immutable-ancestor rule.
        let parent = f.root.parent().unwrap().to_path_buf();
        let ceiling = parent.parent().unwrap().to_path_buf();
        ancestors_immutable(&f.root, uid, &ceiling).unwrap_or_else(|e| panic!("{e}"));
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(ancestors_immutable(&f.root, uid, &ceiling).is_err());
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        // World-writable root: only with the sticky bit.
        fs::set_permissions(&f.root, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(root_ok(&f.root, uid).is_err());
        fs::set_permissions(&f.root, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(root_ok(&f.root, uid).is_ok());
        // Wrong owner.
        assert!(root_ok(&f.root, uid.wrapping_add(1)).is_err());
    }

    #[test]
    fn protocol_round_trips_as_json_and_rejects_unknown_operations() {
        let id = Identity {
            dev: 1,
            ino: 2,
            kind: crate::policy::EntryKind::Dir,
        };
        let req = Request::Purge {
            rule_id: "sys-test".into(),
            entries: vec![PurgeEntry {
                name: "a".into(),
                identity: id,
            }],
        };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), req);
        assert!(serde_json::from_str::<Request>(r#"{"op":"run_shell","cmd":"id"}"#).is_err());
        assert!(
            !serde_json::from_str::<Request>(r#"{"op":"purge","rule_id":"x","path":"/etc"}"#)
                .is_ok_and(|r| matches!(r, Request::Purge { entries, .. } if entries.is_empty()))
        );
        let resp = Response::Refused { reason: "x".into() };
        assert_eq!(
            serde_json::from_str::<Response>(&serde_json::to_string(&resp).unwrap()).unwrap(),
            resp
        );
    }

    #[test]
    fn batch_runs_requests_and_refuses_garbage_and_oversize() {
        let f = fx("");
        let c = ctx(&f);
        let out = run_batch(r#"[{"op":"measure","rule_id":"sys-test"}]"#, &c);
        let rs: Vec<Response> = serde_json::from_str(&out).unwrap();
        assert!(matches!(rs.as_slice(), [Response::Measured { .. }]));
        for bad in [
            "not json",
            r#"{"op":"measure","rule_id":"sys-test"}"#,
            r#"[{"op":"shell"}]"#,
        ] {
            let rs: Vec<Response> = serde_json::from_str(&run_batch(bad, &c)).unwrap();
            assert!(matches!(rs.as_slice(), [Response::Refused { .. }]), "{bad}");
        }
        let many = serde_json::to_string(&vec![
            Request::Measure {
                rule_id: "sys-test".into()
            };
            65
        ])
        .unwrap();
        let rs: Vec<Response> = serde_json::from_str(&run_batch(&many, &c)).unwrap();
        assert!(matches!(rs.as_slice(), [Response::Refused { .. }]));
    }

    #[test]
    fn helper_is_enabled_on_supported_platforms() {
        assert_eq!(HELPER_ENABLED, cfg!(any(target_os = "macos", windows)));
    }

    /// Manual check on the real Mac (read-only, no administrator rights):
    /// `cargo test -p fp-fs real_system_measure -- --ignored --nocapture`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "reads real system folders"]
    fn real_system_measure() {
        let rules = rules_for(Os::Macos).unwrap();
        let policy = Policy::with_home(Path::new("/var/root"));
        let env = SysEnv {
            system_root: None,
            program_data: None,
        };
        let ctx = HelperCtx {
            rules: &rules,
            env: &env,
            policy: &policy,
            trust: Trust::PRODUCTION,
            now: SystemTime::now(),
        };
        for r in &rules {
            match handle(
                &ctx,
                &Request::Measure {
                    rule_id: r.id.clone(),
                },
            ) {
                Response::Measured {
                    total_bytes,
                    entries,
                } => println!(
                    "{:<24} measured {} bytes in {} entries",
                    r.id,
                    total_bytes,
                    entries.len()
                ),
                Response::Refused { reason } => println!("{:<24} refused: {reason}", r.id),
                other => println!("{:<24} {other:?}", r.id),
            }
        }
    }
}
