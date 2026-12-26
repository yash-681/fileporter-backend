//! The one place junk cleanup removes or moves things.
//!
//! Every call re-validates the target with [`Policy::check_target`] and
//! re-binds it to the identity captured at plan time, so a path swapped for
//! something else after the preview is refused. Only this module may call
//! `remove_*` or `rename` for junk cleanup (see `scripts/sink_audit.sh`).
//!
//! Residual race: between the final check and the syscall a path can still
//! be swapped. The window is small, the checks refuse symlinks and any
//! protected location, and the quarantine route keeps the result undoable.

use std::fs;
use std::path::{Path, PathBuf};

use crate::finder::{is_app, AppMover, FinderError};
use crate::policy::{Identity, Policy, Refusal};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Send to the OS Trash (user data).
    Trash,
    /// Move into the app's quarantine folder (rebuildable data, undoable).
    Quarantine,
    /// Delete for good. Only for items the caller proved rebuildable.
    Purge,
    /// Move into a visible "review" folder the user can open (undoable, never
    /// removed automatically). Needs [`Sink::with_review_dir`].
    Review,
}

#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    #[error("refused: {0}")]
    Refused(#[from] Refusal),
    #[error("quarantine must be on the same volume as the target")]
    CrossVolume,
    #[error("quarantine folder is not usable")]
    BadQuarantine,
    #[error("destination already exists")]
    Exists,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("trash failed: {0}")]
    Trash(String),
    #[error("{0}")]
    Finder(#[from] FinderError),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub mode: Mode,
    /// Where it went: the quarantine path, or the Trash path when known.
    pub dest: Option<PathBuf>,
}

/// Where an item is held in quarantine. Deterministic, so a crashed run can
/// be resolved from the journal alone.
pub fn quarantine_path(
    quarantine_dir: &Path,
    op_id: &str,
    seq: u32,
    name: &std::ffi::OsStr,
) -> PathBuf {
    let mut dest_name = std::ffi::OsString::from(format!("{seq:06}-"));
    dest_name.push(name);
    quarantine_dir.join(op_id).join(dest_name)
}

pub type TrashFn<'a> = dyn Fn(&Path) -> Result<Option<PathBuf>, String> + 'a;

pub struct Sink<'a> {
    policy: &'a Policy,
    /// `<quarantine>/<op_id>/` is created per operation.
    quarantine_dir: PathBuf,
    op_id: String,
    trash: &'a TrashFn<'a>,
    /// Visible folder for [`Mode::Review`] (e.g. `~/Desktop/FilePorter Review`).
    review_dir: Option<PathBuf>,
    /// Moves apps this user may not move alone (macOS asks for the password).
    mover: Option<&'a dyn AppMover>,
}

impl<'a> Sink<'a> {
    pub fn new(
        policy: &'a Policy,
        quarantine_dir: &Path,
        op_id: &str,
        trash: &'a TrashFn<'a>,
    ) -> Result<Sink<'a>, SinkError> {
        let ok = !op_id.is_empty()
            && op_id.len() <= 64
            && op_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok || !quarantine_dir.is_absolute() {
            return Err(SinkError::BadQuarantine);
        }
        Ok(Sink {
            policy,
            quarantine_dir: quarantine_dir.to_path_buf(),
            op_id: op_id.to_string(),
            trash,
            review_dir: None,
            mover: None,
        })
    }

    /// Who to ask when macOS refuses to move an app. Without it, a refusal is the end of it.
    pub fn with_app_mover(mut self, mover: &'a dyn AppMover) -> Sink<'a> {
        self.mover = Some(mover);
        self
    }

    /// Where [`Mode::Review`] puts things. Must be an absolute path.
    pub fn with_review_dir(mut self, dir: &Path) -> Sink<'a> {
        if dir.is_absolute() {
            self.review_dir = Some(dir.to_path_buf());
        }
        self
    }

    /// Where reviewed items were put (for messages), if configured.
    pub fn review_dir(&self) -> Option<&Path> {
        self.review_dir.as_deref()
    }

    /// Validate and remove/move `target` (below `rule_root`).
    /// `expected` is the identity captured when the plan was built.
    pub fn execute(
        &self,
        rule_root: &Path,
        target: &Path,
        expected: &Identity,
        mode: Mode,
        seq: u32,
    ) -> Result<Outcome, SinkError> {
        let now = self.policy.check_target(rule_root, target)?;
        if now != *expected {
            return Err(Refusal::IdentityChanged.into());
        }
        // Never act on the quarantine itself or anything inside it.
        if let Ok(q) = crate::paths::canonicalize(&self.quarantine_dir) {
            if target.starts_with(&q) || q.starts_with(target) {
                return Err(SinkError::BadQuarantine);
            }
        }
        match mode {
            Mode::Trash => match (self.trash)(target) {
                Ok(dest) => Ok(Outcome { mode, dest }),
                Err(why) => {
                    let Some(mover) = self.mover.filter(|_| is_app(target)) else {
                        return Err(SinkError::Trash(why));
                    };
                    // The checks above are repeated: the first try took a moment.
                    if self.policy.check_target(rule_root, target)? != *expected {
                        return Err(Refusal::IdentityChanged.into());
                    }
                    let dest = mover.trash(target)?;
                    Ok(Outcome { mode, dest })
                }
            },
            Mode::Purge => {
                if now.kind == crate::policy::EntryKind::Dir {
                    fs::remove_dir_all(target)?;
                } else {
                    fs::remove_file(target)?;
                }
                Ok(Outcome { mode, dest: None })
            }
            Mode::Review => {
                let dir = self.review_dir.as_deref().ok_or(SinkError::BadQuarantine)?;
                // Never review something that is the review folder or inside it.
                if target.starts_with(dir) || dir.starts_with(target) {
                    return Err(SinkError::BadQuarantine);
                }
                let name = target.file_name().ok_or(Refusal::NotBelowRoot)?;
                fs::create_dir_all(dir)?;
                let dest = unique_in(dir, name);
                match fs::rename(target, &dest) {
                    Ok(()) => Ok(Outcome {
                        mode,
                        dest: Some(dest),
                    }),
                    Err(e) if is_cross_device(&e) => Err(SinkError::CrossVolume),
                    Err(e) => Err(e.into()),
                }
            }
            Mode::Quarantine => {
                let name = target.file_name().ok_or(Refusal::NotBelowRoot)?;
                let dest = quarantine_path(&self.quarantine_dir, &self.op_id, seq, name);
                if let Some(dir) = dest.parent() {
                    fs::create_dir_all(dir)?;
                }
                if dest.exists() {
                    return Err(SinkError::Exists);
                }
                match fs::rename(target, &dest) {
                    Ok(()) => Ok(Outcome {
                        mode,
                        dest: Some(dest),
                    }),
                    Err(e) if is_cross_device(&e) => Err(SinkError::CrossVolume),
                    Err(e) => Err(e.into()),
                }
            }
        }
    }

    /// Remove an app with its own uninstaller (Windows). Refused where nothing
    /// may be asked to do that, as in tests.
    pub fn uninstall(&self, app_id: &str, dir: &Path) -> Result<(), SinkError> {
        let mover = self.mover.ok_or(FinderError::NoUninstaller)?;
        Ok(mover.uninstall(app_id, dir)?)
    }

    /// Permanently remove something held in quarantine (its undo window has
    /// ended). Only paths strictly inside the quarantine folder qualify.
    pub fn purge_quarantined(&self, path: &Path) -> Result<(), SinkError> {
        let q = crate::paths::canonicalize(&self.quarantine_dir)
            .map_err(|_| SinkError::BadQuarantine)?;
        let meta = fs::symlink_metadata(path)?;
        let parent = path.parent().ok_or(SinkError::BadQuarantine)?;
        let parent = crate::paths::canonicalize(parent).map_err(|_| SinkError::BadQuarantine)?;
        // <q>/<op>/<item>: the parent must be exactly one level below `q`.
        if parent.parent() != Some(q.as_path()) || meta.file_type().is_symlink() {
            return Err(SinkError::BadQuarantine);
        }
        if meta.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Remove `<quarantine>/<op_id>` if it is empty (best effort).
    pub fn remove_empty_op_dir(&self, op_id: &str) {
        if !op_id.is_empty()
            && op_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            let _ = fs::remove_dir(self.quarantine_dir.join(op_id));
        }
    }

    /// Put something sent to the Trash back where it was. Never overwrites
    /// and refuses protected destinations.
    pub fn restore_trashed(&self, trashed: &Path, original: &Path) -> Result<(), SinkError> {
        if !original.is_absolute()
            || original
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            || self.policy.is_protected(original)
        {
            return Err(Refusal::Protected.into());
        }
        if fs::symlink_metadata(original).is_ok() {
            return Err(SinkError::Exists);
        }
        if fs::symlink_metadata(trashed).is_err() {
            return Err(SinkError::Io(std::io::ErrorKind::NotFound.into()));
        }
        match fs::rename(trashed, original) {
            Ok(()) => {
                crate::recycle::put_back(trashed);
                Ok(())
            }
            Err(e) if is_cross_device(&e) => Err(SinkError::CrossVolume),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && is_app(trashed) => {
                match self.mover {
                    Some(mover) => Ok(mover.put_back(trashed, original)?),
                    None => Err(e.into()),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Put something from the review folder back where it was. Only paths
    /// strictly inside the review folder qualify; never overwrites.
    pub fn restore_reviewed(&self, reviewed: &Path, original: &Path) -> Result<(), SinkError> {
        let dir = self.review_dir.as_deref().ok_or(SinkError::BadQuarantine)?;
        let dir = crate::paths::canonicalize(dir).map_err(|_| SinkError::BadQuarantine)?;
        let src = crate::paths::canonicalize(reviewed).map_err(|_| SinkError::BadQuarantine)?;
        if !src.starts_with(&dir) || src == dir {
            return Err(SinkError::BadQuarantine);
        }
        self.restore_trashed(&src, original)
    }

    /// Undo a quarantine move. Never overwrites: refuses if `original`
    /// exists again, and only restores from inside the quarantine folder.
    pub fn restore(&self, quarantined: &Path, original: &Path) -> Result<(), SinkError> {
        let q = crate::paths::canonicalize(&self.quarantine_dir)
            .map_err(|_| SinkError::BadQuarantine)?;
        let src = crate::paths::canonicalize(quarantined).map_err(|_| SinkError::BadQuarantine)?;
        if !src.starts_with(&q) || src == q {
            return Err(SinkError::BadQuarantine);
        }
        if fs::symlink_metadata(original).is_ok() {
            return Err(SinkError::Exists);
        }
        match fs::rename(&src, original) {
            Ok(()) => Ok(()),
            Err(e) if is_cross_device(&e) => Err(SinkError::CrossVolume),
            Err(e) => Err(e.into()),
        }
    }
}

/// `dir/name`, or `dir/name (2)`, `dir/name (3)`… when that is taken.
fn unique_in(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    first
}

fn is_cross_device(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::EXDEV)
    }
    #[cfg(windows)]
    {
        e.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = e;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Identity;
    use std::cell::RefCell;

    struct Fx {
        _t: tempfile::TempDir,
        policy: Policy,
        root: PathBuf,
        q: PathBuf,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let base = crate::paths::canonicalize(t.path()).unwrap();
        let home = base.join("home");
        let root = home.join("Library/Caches");
        fs::create_dir_all(root.join("app/inner")).unwrap();
        fs::write(root.join("app/inner/f"), b"data").unwrap();
        fs::create_dir_all(home.join("Documents")).unwrap();
        let q = base.join("quarantine");
        Fx {
            policy: Policy::with_home(&home),
            root,
            q,
            _t: t,
        }
    }

    fn no_trash(_: &Path) -> Result<Option<PathBuf>, String> {
        Err("trash must not be called".into())
    }

    #[test]
    fn purge_removes_dir_after_revalidation() {
        let f = fx();
        let target = f.root.join("app");
        let id = Identity::of(&target).unwrap();
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash).unwrap();
        let out = s.execute(&f.root, &target, &id, Mode::Purge, 0).unwrap();
        assert_eq!(out.dest, None);
        assert!(!target.exists());
        assert!(f.root.exists());
    }

    #[test]
    fn quarantine_moves_then_restore_brings_it_back() {
        let f = fx();
        let target = f.root.join("app");
        let id = Identity::of(&target).unwrap();
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash).unwrap();
        let out = s
            .execute(&f.root, &target, &id, Mode::Quarantine, 1)
            .unwrap();
        let dest = out.dest.unwrap();
        assert!(dest.join("inner/f").exists());
        assert!(!target.exists());
        s.restore(&dest, &target).unwrap();
        assert!(target.join("inner/f").exists());
    }

    #[test]
    fn review_moves_into_a_visible_folder_with_unique_names_and_restores() {
        let f = fx();
        let review = f.q.parent().unwrap().join("Desktop/FilePorter Review");
        let target = f.root.join("app");
        let id = Identity::of(&target).unwrap();
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash)
            .unwrap()
            .with_review_dir(&review);
        let out = s.execute(&f.root, &target, &id, Mode::Review, 0).unwrap();
        let dest = out.dest.unwrap();
        assert_eq!(dest, review.join("app"));
        assert!(dest.join("inner/f").exists() && !target.exists());
        // A second item with the same name gets its own name, nothing is overwritten.
        fs::create_dir_all(f.root.join("app")).unwrap();
        let id2 = Identity::of(&f.root.join("app")).unwrap();
        let out2 = s
            .execute(&f.root, &f.root.join("app"), &id2, Mode::Review, 1)
            .unwrap();
        assert_eq!(out2.dest.unwrap(), review.join("app (2)"));
        // Undo puts the first one back, and refuses anything outside the review folder.
        s.restore_reviewed(&dest, &target).unwrap();
        assert!(target.join("inner/f").exists());
        assert!(s.restore_reviewed(&f.root, &target).is_err());
    }

    #[test]
    fn review_without_a_folder_configured_is_refused() {
        let f = fx();
        let target = f.root.join("app");
        let id = Identity::of(&target).unwrap();
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash).unwrap();
        assert!(s.execute(&f.root, &target, &id, Mode::Review, 0).is_err());
        assert!(target.exists());
    }

    #[test]
    fn restore_never_overwrites_and_only_reads_from_quarantine() {
        let f = fx();
        let target = f.root.join("app");
        let id = Identity::of(&target).unwrap();
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash).unwrap();
        let dest = s
            .execute(&f.root, &target, &id, Mode::Quarantine, 1)
            .unwrap()
            .dest
            .unwrap();
        fs::create_dir_all(&target).unwrap();
        assert!(matches!(s.restore(&dest, &target), Err(SinkError::Exists)));
        // A path outside the quarantine can't be "restored" from.
        let other = f.root.join("other");
        fs::write(&other, b"x").unwrap();
        assert!(matches!(
            s.restore(&other, &f.root.join("elsewhere")),
            Err(SinkError::BadQuarantine)
        ));
    }

    #[test]
    fn trash_mode_uses_the_trash_function() {
        let f = fx();
        let target = f.root.join("app");
        let id = Identity::of(&target).unwrap();
        let seen = RefCell::new(Vec::new());
        let trash = |p: &Path| {
            seen.borrow_mut().push(p.to_path_buf());
            Ok(Some(PathBuf::from("/fake/trash/app")))
        };
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let out = s.execute(&f.root, &target, &id, Mode::Trash, 0).unwrap();
        assert_eq!(out.dest, Some(PathBuf::from("/fake/trash/app")));
        assert_eq!(seen.borrow().as_slice(), [target]);
    }

    #[test]
    fn swapped_entry_is_refused_by_identity() {
        let f = fx();
        let target = f.root.join("app/inner/f");
        let stale = Identity {
            ino: Identity::of(&target).unwrap().ino.wrapping_add(1),
            ..Identity::of(&target).unwrap()
        };
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash).unwrap();
        let err = s
            .execute(&f.root, &target, &stale, Mode::Purge, 0)
            .unwrap_err();
        assert!(matches!(err, SinkError::Refused(Refusal::IdentityChanged)));
        assert!(target.exists());
    }

    #[test]
    fn protected_and_escaping_targets_are_never_touched() {
        let f = fx();
        let docs = f.root.parent().unwrap().parent().unwrap().join("Documents");
        let id = Identity::of(&docs).unwrap();
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash).unwrap();
        for mode in [Mode::Purge, Mode::Quarantine, Mode::Trash] {
            assert!(s.execute(&f.root, &docs, &id, mode, 0).is_err());
            assert!(s.execute(&f.root, &f.root, &id, mode, 0).is_err());
        }
        assert!(docs.exists());
    }

    #[test]
    fn cannot_act_on_the_quarantine_itself() {
        let f = fx();
        // Quarantine placed inside the rule root.
        let q = f.root.join("qdir");
        fs::create_dir_all(q.join("op1")).unwrap();
        let id = Identity::of(&q).unwrap();
        let s = Sink::new(&f.policy, &q, "op1", &no_trash).unwrap();
        assert!(matches!(
            s.execute(&f.root, &q, &id, Mode::Purge, 0),
            Err(SinkError::BadQuarantine)
        ));
        assert!(q.exists());
    }

    #[test]
    fn bad_op_ids_and_relative_quarantine_are_rejected() {
        let f = fx();
        for bad in ["", "../x", "a/b", "a b"] {
            assert!(Sink::new(&f.policy, &f.q, bad, &no_trash).is_err(), "{bad}");
        }
        assert!(Sink::new(&f.policy, Path::new("rel"), "op", &no_trash).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_planted_after_planning_is_refused() {
        let f = fx();
        let target = f.root.join("app");
        let id = Identity::of(&target).unwrap();
        fs::remove_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(
            f.root.parent().unwrap().parent().unwrap().join("Documents"),
            &target,
        )
        .unwrap();
        let s = Sink::new(&f.policy, &f.q, "op1", &no_trash).unwrap();
        assert!(s.execute(&f.root, &target, &id, Mode::Purge, 0).is_err());
        assert!(f
            .root
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("Documents")
            .exists());
    }
}
