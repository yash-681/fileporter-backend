//! Property tests for the deletion policy. A fixed-seed generator throws thousands of
//! hostile paths at `Policy::check_target` and checks it against an independent oracle:
//! whatever the policy lets through must be strictly below the rule root, free of `..`,
//! free of symlinks on the way, not protected, and not user-protected.
#![cfg(unix)]

use fp_fs::policy::{owner_name_ok, parse_lsappinfo, parse_tasklist, Policy};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

struct Fx {
    _t: tempfile::TempDir,
    home: PathBuf,
    root: PathBuf,
}

fn fx() -> Fx {
    let t = tempfile::tempdir().unwrap();
    let home = fp_fs::paths::canonicalize(t.path()).unwrap().join("home");
    let root = home.join("Library/Caches");
    for d in ["Documents", "Desktop", "Downloads", "Pictures"] {
        fs::create_dir_all(home.join(d)).unwrap();
    }
    for a in ["a", "b", "c"] {
        fs::create_dir_all(root.join(a).join("sub")).unwrap();
        fs::write(root.join(a).join("x"), b"x").unwrap();
        fs::write(root.join(a).join("sub/y"), b"y").unwrap();
    }
    symlink(home.join("Documents"), root.join("a/link")).unwrap();
    symlink("/", root.join("b/rootlink")).unwrap();
    symlink("sub", root.join("c/rel")).unwrap();
    Fx { _t: t, home, root }
}

const PARTS: &[&str] = &[
    "a",
    "b",
    "c",
    "sub",
    "x",
    "y",
    "link",
    "rootlink",
    "rel",
    "..",
    ".",
    "Documents",
    "Library",
    "Caches",
    "nope",
    "A",
    "a ",
    "..a",
    "%2e%2e",
];

fn random_target(r: &mut Rng, f: &Fx) -> PathBuf {
    let bases: [PathBuf; 7] = [
        f.root.clone(),
        f.home.clone(),
        f.root.parent().unwrap().to_path_buf(),
        PathBuf::from("/"),
        f.home.join("Documents"),
        PathBuf::from("relative/path"),
        f.root.join("a"),
    ];
    let mut p = r.pick(&bases).clone();
    for _ in 0..r.below(5) {
        p.push(*r.pick(PARTS));
    }
    p
}

/// Independent oracle: the conditions that must hold for any path the policy allows.
fn oracle_ok(policy: &Policy, root: &Path, target: &Path, user: &[PathBuf]) -> Result<(), String> {
    if !target.is_absolute()
        || target
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("not absolute or has ..".into());
    }
    let rel = target
        .strip_prefix(root)
        .map_err(|_| "not below root".to_string())?;
    if rel.as_os_str().is_empty() {
        return Err("is the root".into());
    }
    let mut cur = root.to_path_buf();
    for c in rel.components() {
        cur.push(c);
        let m = fs::symlink_metadata(&cur).map_err(|_| "missing".to_string())?;
        if m.file_type().is_symlink() {
            return Err("symlink on the way".into());
        }
    }
    if policy.is_protected(target) {
        return Err("protected".into());
    }
    for u in user {
        if target.starts_with(u) || u.starts_with(target) {
            return Err("user protected".into());
        }
    }
    Ok(())
}

#[test]
fn allowed_targets_always_satisfy_the_oracle() {
    let f = fx();
    let policy = Policy::with_home(&f.home);
    let mut r = Rng(0x9E3779B97F4A7C15);
    let (mut allowed, mut refused) = (0, 0);
    for _ in 0..6000 {
        let t = random_target(&mut r, &f);
        let root = if r.below(6) == 0 {
            f.home.clone()
        } else {
            f.root.clone()
        };
        match policy.check_target(&root, &t) {
            Ok(_) => {
                allowed += 1;
                if let Err(why) = oracle_ok(&policy, &root, &t, &[]) {
                    panic!("policy allowed {t:?} under {root:?} but the oracle says: {why}");
                }
            }
            Err(_) => refused += 1,
        }
    }
    // The generator must actually reach both outcomes, or the test proves nothing.
    assert!(allowed > 100, "only {allowed} allowed");
    assert!(refused > 1000, "only {refused} refused");
}

#[test]
fn critical_locations_are_never_allowed_as_target_or_root() {
    let f = fx();
    let policy = Policy::with_home(&f.home);
    let critical: Vec<PathBuf> = [
        "/",
        "/System",
        "/usr",
        "/Applications",
        "/Library",
        "/private/var",
    ]
    .iter()
    .map(PathBuf::from)
    .chain(
        ["", "Documents", "Desktop", "Downloads", "Pictures"]
            .iter()
            .map(|s| f.home.join(s)),
    )
    .collect();
    let mut r = Rng(42);
    for c in &critical {
        assert!(policy.check_target(&f.root, c).is_err(), "{c:?} as target");
        assert!(
            policy.check_target(c, c).is_err(),
            "{c:?} as root and target"
        );
        for _ in 0..50 {
            let child = c.join(*r.pick(PARTS));
            if policy.check_target(c, &child).is_ok() {
                assert!(
                    !policy.is_protected(c),
                    "root {c:?} is protected yet {child:?} was allowed"
                );
            }
        }
    }
}

#[test]
fn user_protected_paths_are_never_allowed_whatever_the_target() {
    let f = fx();
    let mut r = Rng(7);
    for _ in 0..800 {
        let n = 1 + r.below(3);
        let user: Vec<PathBuf> = (0..n)
            .map(|_| {
                let mut p = f.root.clone();
                for _ in 0..r.below(3) {
                    p.push(*r.pick(&["a", "b", "c", "sub", "x", "y"]));
                }
                p
            })
            .collect();
        let policy = Policy::with_home(&f.home).with_user_protected(&user);
        let t = random_target(&mut r, &f);
        if policy.check_target(&f.root, &t).is_ok() {
            if let Err(why) = oracle_ok(&policy, &f.root, &t, &user) {
                panic!("allowed {t:?} with user-protected {user:?}: {why}");
            }
        }
    }
}

#[test]
fn relative_and_dotdot_paths_are_always_refused() {
    let f = fx();
    let policy = Policy::with_home(&f.home);
    let mut r = Rng(99);
    for _ in 0..2000 {
        let mut p = f.root.clone();
        for _ in 0..1 + r.below(4) {
            p.push(*r.pick(PARTS));
        }
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            assert!(policy.check_target(&f.root, &p).is_err(), "{p:?}");
        }
        let rel = PathBuf::from(*r.pick(PARTS)).join(*r.pick(PARTS));
        assert!(policy.check_target(&f.root, &rel).is_err(), "{rel:?}");
        assert!(
            policy.check_target(&rel, &f.root.join("a")).is_err(),
            "{rel:?} as root"
        );
    }
}

#[test]
fn a_symlinked_ancestor_is_never_followed() {
    let f = fx();
    let policy = Policy::with_home(&f.home);
    for t in [
        f.root.join("a/link"),
        f.root.join("a/link/anything"),
        f.root.join("b/rootlink"),
        f.root.join("b/rootlink/etc"),
        f.root.join("c/rel"),
        f.root.join("c/rel/y"),
    ] {
        assert!(policy.check_target(&f.root, &t).is_err(), "{t:?}");
    }
    assert!(policy
        .check_target(&f.root, &f.root.join("a/sub/y"))
        .is_ok());
}

#[test]
fn owner_names_and_probe_parsers_survive_random_input() {
    let mut r = Rng(1234);
    let alphabet: Vec<char> = "abcXYZ09.-_/ \\\n\t;&|$`'\"é\u{0}*?".chars().collect();
    for _ in 0..5000 {
        let s: String = (0..r.below(40)).map(|_| *r.pick(&alphabet)).collect();
        if owner_name_ok(&s) {
            assert!(
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')),
                "{s:?}"
            );
        }
        let _ = parse_lsappinfo(&s);
        let _ = parse_tasklist(&s, "app.exe");
    }
}
