//! File changes that never overwrite: a destination that exists is always
//! reported, never replaced. Callers decide what to do about it.
//!
//! Two exceptions to "exists means clash", both the same file under another
//! spelling: a case-only rename (`report.txt` → `Report.txt`) on a
//! case-insensitive disk goes through a temp name in the same folder (see
//! [`is_case_variant`]). Operations another app's open file blocks are tried
//! again briefly before failing (see [`fp_core::error::is_file_in_use`]).

use std::fs::{self, FileTimes};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Temp suffix for cross-volume copies before they're put in place.
pub const TMP_SUFFIX: &str = ".fporter-tmp";

/// Suffix of the in-between name of a case-only rename (see [`case_temp`]).
pub const CASE_TMP_SUFFIX: &str = ".fporter-case";

/// "name (n).ext" for the first n ≥ `start` that doesn't exist and isn't in
/// `taken` (case-insensitive), next to `path`.
pub fn unique_name(path: &Path, start: u32, taken: &dyn Fn(&Path) -> bool) -> PathBuf {
    unique_name_from(path, start, taken).0
}

/// [`unique_name`], also returning the number used, so a caller naming many
/// files alike can start the next search after it instead of at 2 again.
pub fn unique_name_from(path: &Path, start: u32, taken: &dyn Fn(&Path) -> bool) -> (PathBuf, u32) {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut n = start;
    loop {
        let candidate = path.with_file_name(format!("{stem} ({n}){ext}"));
        if fs::symlink_metadata(&candidate).is_err() && !taken(&candidate) {
            return (candidate, n);
        }
        n += 1;
    }
}

fn is_cross_device(e: &io::Error) -> bool {
    // EXDEV on Unix, ERROR_NOT_SAME_DEVICE on Windows.
    matches!(e.raw_os_error(), Some(18) if cfg!(unix))
        || matches!(e.raw_os_error(), Some(17) if cfg!(windows))
}

/// Waits between tries of an operation blocked by a file open in another
/// app: three tries over about 300 ms.
const IN_USE_WAITS: [Duration; 2] = [Duration::from_millis(100), Duration::from_millis(200)];

/// Run `f`, trying again briefly while the file is open in another app.
fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for wait in IN_USE_WAITS {
        match f() {
            Err(e) if fp_core::error::is_file_in_use(&e) => std::thread::sleep(wait),
            r => return r,
        }
    }
    f()
}

/// `p`'s folder ("." for a bare name).
fn dir_of(p: &Path) -> &Path {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    }
}

/// Whether `a` and `b` are the same file on disk (same device and inode;
/// on Windows same volume serial and file index). `follow`: through
/// symlinks.
#[cfg(unix)]
fn same_inode(a: &Path, b: &Path, follow: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    let stat = |p: &Path| {
        if follow {
            fs::metadata(p)
        } else {
            fs::symlink_metadata(p)
        }
    };
    match (stat(a), stat(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(windows)]
fn same_inode(a: &Path, b: &Path, _follow: bool) -> bool {
    same_file::is_same_file(a, b).unwrap_or(false)
}

#[cfg(not(any(unix, windows)))]
fn same_inode(a: &Path, b: &Path, _follow: bool) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Whether `a` and `b` are two spellings of one name of one file: they
/// differ only in letter case (or Unicode normalisation) and the disk
/// treats them as the same entry, as default macOS and Windows disks do.
/// Moving one to the other is a rename, never a clash, and neither may be
/// deleted as "the other copy".
pub fn is_case_variant(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| fp_core::text::name_key(&p.to_string_lossy());
    a != b && key(a) == key(b) && same_inode(a, b, false) && same_inode(dir_of(a), dir_of(b), true)
}

/// Whether `p`'s folder lists an entry spelled exactly like `p`'s name. On
/// a case-insensitive disk `p` also "exists" under other spellings.
pub fn has_exact_entry(p: &Path) -> bool {
    let Some(name) = p.file_name() else {
        return false;
    };
    fs::read_dir(dir_of(p)).is_ok_and(|rd| rd.flatten().any(|e| e.file_name() == name))
}

/// Where a case-only rename to `dst` parks the file in between: a hidden
/// name next to it. Fixed, so startup recovery can find a file a crash left
/// there.
pub fn case_temp(dst: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(dst.file_name().unwrap_or_default());
    name.push(CASE_TMP_SUFFIX);
    dst.with_file_name(name)
}

/// `src` → `dst` where both name the same file (see [`is_case_variant`]):
/// rename to [`case_temp`], then to `dst`. Renaming straight to the new
/// spelling is a no-op on some systems; and a link + unlink would remove
/// the only name.
fn rename_case_only(src: &Path, dst: &Path) -> io::Result<()> {
    if src.file_name() == dst.file_name() {
        // Only the folder's spelling differs: the file is already there.
        return Ok(());
    }
    if has_exact_entry(dst) {
        // A second name spelled exactly like `dst` (a case-sensitive disk
        // with two links to one file): a real clash.
        return Err(io::Error::from(ErrorKind::AlreadyExists));
    }
    let tmp = case_temp(dst);
    if fs::symlink_metadata(&tmp).is_ok() {
        return Err(io::Error::other(
            "a temporary name from an earlier rename is in the way",
        ));
    }
    // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
    retry(|| fs::rename(src, &tmp))?;
    // `dst` is free now; never replace something that appeared there.
    if let Err(e) = place_no_clobber(&tmp, dst) {
        if fs::symlink_metadata(&tmp).is_ok() && fs::symlink_metadata(src).is_err() {
            // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
            let _ = fs::rename(&tmp, src);
        }
        return Err(e);
    }
    Ok(())
}

/// Put `src` at `dst` without ever replacing an existing `dst`. Same volume:
/// a hard link then unlink (atomic no-clobber), or a checked rename where
/// links aren't supported. Different volume: copy to a temp file, fsync,
/// verify the size, put in place, then remove the source (see
/// [`copy_left_behind`] for when that fails). A case-only rename of the same
/// file is done through a temp name.
///
/// Returns `AlreadyExists` if `dst` exists (and isn't `src` respelled).
pub fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dst).is_ok() {
        if is_case_variant(src, dst) {
            return rename_case_only(src, dst);
        }
        return Err(io::Error::from(ErrorKind::AlreadyExists));
    }
    match fs::hard_link(src, dst) {
        Ok(()) => {
            // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
            if let Err(e) = retry(|| fs::remove_file(src)) {
                // Leave things as they were.
                // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
                let _ = fs::remove_file(dst);
                return Err(e);
            }
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(e),
        Err(e) if is_cross_device(&e) => copy_then_remove(src, dst, &remove_source, &remove_copy),
        // Filesystems without hard links (FAT/exFAT, some network shares).
        Err(_) => {
            if fs::symlink_metadata(dst).is_ok() {
                return Err(io::Error::from(ErrorKind::AlreadyExists));
            }
            // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
            match retry(|| fs::rename(src, dst)) {
                Err(e) if is_cross_device(&e) => {
                    copy_then_remove(src, dst, &remove_source, &remove_copy)
                }
                r => r,
            }
        }
    }
}

/// A cross-volume move copied the file, couldn't remove the original
/// (`source`), and couldn't remove the copy either: the file is now at both
/// places. Carried inside the `io::Error` [`move_file`] returns (same kind
/// as `source`); see [`copy_left_behind`].
#[derive(Debug)]
pub struct CopyLeftBehind {
    /// The complete copy at the destination.
    pub copy: PathBuf,
    /// Why the original couldn't be removed.
    pub source: io::Error,
}

impl std::fmt::Display for CopyLeftBehind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "copied, but the original couldn't be removed: {}",
            self.source
        )
    }
}

impl std::error::Error for CopyLeftBehind {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Whether a failed [`move_file`] left a complete copy at its destination
/// (see [`CopyLeftBehind`]).
pub fn copy_left_behind(e: &io::Error) -> Option<&CopyLeftBehind> {
    e.get_ref()?.downcast_ref::<CopyLeftBehind>()
}

fn remove_source(p: &Path) -> io::Result<()> {
    // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
    fs::remove_file(p)
}

/// Remove a copy this module made (read-only on Windows when the original
/// was).
fn remove_copy(p: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if let Ok(m) = fs::symlink_metadata(p) {
        let mut perm = m.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = fs::set_permissions(p, perm);
        }
    }
    // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
    fs::remove_file(p)
}

/// The cross-volume half of [`move_file`]: copy, then remove `src`. If
/// `src` can't be removed (open in another app, read-only, held by an
/// antivirus), the copy is removed too and that error returned, so the file
/// is never left in two places unrecorded. If even the copy can't be
/// removed, the error carries a [`CopyLeftBehind`].
fn copy_then_remove(
    src: &Path,
    dst: &Path,
    remove_src: &dyn Fn(&Path) -> io::Result<()>,
    remove_dst: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    copy_file(src, dst)?;
    let Err(e) = retry(|| remove_src(src)) else {
        return Ok(());
    };
    match retry(|| remove_dst(dst)) {
        Ok(()) => Err(e),
        Err(_) => Err(io::Error::new(
            e.kind(),
            CopyLeftBehind {
                copy: dst.to_path_buf(),
                source: e,
            },
        )),
    }
}

/// Move a whole folder to `dst` (same volume only) without replacing an
/// existing `dst`. Returns `AlreadyExists` if `dst` exists. Folders are never
/// copied across volumes: that could leave half a folder behind.
pub fn move_dir(src: &Path, dst: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(src).is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::from(ErrorKind::NotFound));
    }
    if fs::symlink_metadata(dst).is_ok() {
        return Err(io::Error::from(ErrorKind::AlreadyExists));
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
    retry(|| fs::rename(src, dst))
}

/// Give the finished temp file `tmp` its real name `dst`, never replacing an
/// existing `dst` (`AlreadyExists`). A hard link where supported, otherwise a
/// checked rename. On error `dst` was not created.
pub fn place_no_clobber(tmp: &Path, dst: &Path) -> io::Result<()> {
    match fs::hard_link(tmp, dst) {
        // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
        Ok(()) => retry(|| fs::remove_file(tmp)).inspect_err(|_| {
            // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
            let _ = fs::remove_file(dst);
        }),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(e),
        // SAFE: low-level move/copy primitive; every caller has already passed PathGuard or the policy and is journaled
        Err(_) if fs::symlink_metadata(dst).is_err() => retry(|| fs::rename(tmp, dst)),
        Err(_) => Err(io::Error::from(ErrorKind::AlreadyExists)),
    }
}

/// Copy `src` to `dst` (which must not exist) via a temp file. The copy is
/// fsynced and its size checked before it appears under its real name.
///
/// Kept: the modified time, and as far as the system allows, the rest of
/// what makes the file the same file: permissions (the executable bit),
/// extended attributes (Finder tags, "where from", quarantine) and creation
/// date on macOS; on Windows (copied by `CopyFileExW`) hidden, system and
/// read-only attributes, alternate data streams including `Zone.Identifier`
/// (the "downloaded from the internet" mark), and creation date. Metadata
/// that can't be copied is skipped, never an error.
pub fn copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dst).is_ok() {
        return Err(io::Error::from(ErrorKind::AlreadyExists));
    }
    let meta = fs::metadata(src)?;
    let mut tmp_name = dst.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(TMP_SUFFIX);
    let tmp = dst.with_file_name(tmp_name);
    let result = write_copy(src, &tmp, &meta).and_then(|()| place_no_clobber(&tmp, dst));
    if result.is_err() {
        let _ = remove_copy(&tmp);
    }
    #[cfg(windows)]
    if result.is_ok() && meta.permissions().readonly() {
        // Cleared on the temp file so it could be synced and renamed.
        if let Ok(m) = fs::metadata(dst) {
            let mut perm = m.permissions();
            perm.set_readonly(true);
            let _ = fs::set_permissions(dst, perm);
        }
    }
    result
}

/// Times to give a copy: modified, and created where the system can set it.
fn copy_times(meta: &fs::Metadata) -> FileTimes {
    let mut t = FileTimes::new();
    if let Ok(m) = meta.modified() {
        t = t.set_modified(m);
    }
    #[cfg(target_os = "macos")]
    if let Ok(c) = meta.created() {
        use std::os::macos::fs::FileTimesExt;
        t = t.set_created(c);
    }
    #[cfg(windows)]
    if let Ok(c) = meta.created() {
        use std::os::windows::fs::FileTimesExt;
        t = t.set_created(c);
    }
    t
}

/// Write the copy of `src` (described by `meta`) to the new file `tmp`.
#[cfg(not(windows))]
fn write_copy(src: &Path, tmp: &Path, meta: &fs::Metadata) -> io::Result<()> {
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)?;
    let mut input = retry(|| fs::File::open(src))?;
    io::copy(&mut input, &mut out)?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    xattr::copy(&input, &out);
    #[cfg(unix)]
    {
        let _ = out.set_permissions(meta.permissions());
    }
    let _ = out.set_times(copy_times(meta));
    out.sync_all()?;
    drop(out);
    if fs::metadata(tmp)?.len() != meta.len() {
        return Err(io::Error::other("copy size mismatch"));
    }
    Ok(())
}

/// Windows: `std::fs::copy` is `CopyFileExW`, which also copies alternate
/// data streams (`Zone.Identifier` included), file attributes and the
/// modified time.
#[cfg(windows)]
fn write_copy(src: &Path, tmp: &Path, meta: &fs::Metadata) -> io::Result<()> {
    // Claim the temp name first (never reuse someone else's file).
    drop(
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(tmp)?,
    );
    retry(|| fs::copy(src, tmp))?;
    if meta.permissions().readonly() {
        // Put back on the final name by `copy_file`.
        let mut perm = fs::metadata(tmp)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(tmp, perm)?;
    }
    let out = fs::OpenOptions::new().write(true).open(tmp)?;
    let _ = out.set_times(copy_times(meta));
    out.sync_all()?;
    drop(out);
    if fs::metadata(tmp)?.len() != meta.len() {
        return Err(io::Error::other("copy size mismatch"));
    }
    Ok(())
}

/// Extended attributes (macOS: Finder tags and info, "where from",
/// quarantine, resource forks; Linux: `user.*` and whatever else may be
/// set).
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod xattr {
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::raw::{c_char, c_void};

    #[cfg(target_os = "macos")]
    unsafe fn sys_list(fd: RawFd, buf: *mut c_char, size: usize) -> isize {
        libc::flistxattr(fd, buf, size, 0)
    }
    #[cfg(target_os = "macos")]
    unsafe fn sys_get(fd: RawFd, name: *const c_char, buf: *mut c_void, size: usize) -> isize {
        libc::fgetxattr(fd, name, buf, size, 0, 0)
    }
    #[cfg(target_os = "macos")]
    unsafe fn sys_set(fd: RawFd, name: *const c_char, buf: *const c_void, size: usize) -> i32 {
        libc::fsetxattr(fd, name, buf, size, 0, 0)
    }
    #[cfg(target_os = "linux")]
    unsafe fn sys_list(fd: RawFd, buf: *mut c_char, size: usize) -> isize {
        libc::flistxattr(fd, buf, size)
    }
    #[cfg(target_os = "linux")]
    unsafe fn sys_get(fd: RawFd, name: *const c_char, buf: *mut c_void, size: usize) -> isize {
        libc::fgetxattr(fd, name, buf, size)
    }
    #[cfg(target_os = "linux")]
    unsafe fn sys_set(fd: RawFd, name: *const c_char, buf: *const c_void, size: usize) -> i32 {
        libc::fsetxattr(fd, name, buf, size, 0)
    }

    /// Ask for a size, then read into a buffer that big; again if the value
    /// grew in between. `None`: unreadable.
    fn read_sized(mut call: impl FnMut(*mut u8, usize) -> isize) -> Option<Vec<u8>> {
        for _ in 0..3 {
            let n = call(std::ptr::null_mut(), 0);
            if n < 0 {
                return None;
            }
            let mut buf = vec![0u8; n as usize];
            if buf.is_empty() {
                return Some(buf);
            }
            let m = call(buf.as_mut_ptr(), buf.len());
            if m >= 0 {
                buf.truncate(m as usize);
                return Some(buf);
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::ERANGE) {
                return None;
            }
        }
        None
    }

    /// Copy every extended attribute of `from` to `to`. Best effort: one
    /// that can't be read or set (a protected system attribute, a disk
    /// without xattrs) is skipped.
    pub(super) fn copy(from: &File, to: &File) {
        let (src, dst) = (from.as_raw_fd(), to.as_raw_fd());
        // SAFETY: the buffer pointer and size describe a live allocation (or
        // are null/0 to ask for the size); `src` is an open descriptor.
        let Some(names) = read_sized(|p, n| unsafe { sys_list(src, p.cast(), n) }) else {
            return;
        };
        for name in names.split(|&b| b == 0).filter(|n| !n.is_empty()) {
            let Ok(name) = CString::new(name) else {
                continue;
            };
            // SAFETY: as above; `name` is a NUL-terminated string.
            let value = read_sized(|p, n| unsafe { sys_get(src, name.as_ptr(), p.cast(), n) });
            if let Some(value) = value {
                // SAFETY: `value` is live for the call; `dst` is open.
                let rc = unsafe { sys_set(dst, name.as_ptr(), value.as_ptr().cast(), value.len()) };
                if rc != 0 {
                    tracing::debug!(attr = ?name, error = %io::Error::last_os_error(), "extended attribute not copied");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_never_overwrites_and_keeps_content_and_mtime() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a.txt"), d.path().join("b.txt"));
        fs::write(&a, b"A").unwrap();
        fs::write(&b, b"B").unwrap();
        assert_eq!(
            move_file(&a, &b).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&b).unwrap(), b"B");
        assert!(a.exists());

        let mtime = fs::metadata(&a).unwrap().modified().unwrap();
        let c = d.path().join("sub-c.txt");
        move_file(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read(&c).unwrap(), b"A");
        assert_eq!(fs::metadata(&c).unwrap().modified().unwrap(), mtime);
    }

    #[test]
    fn copy_is_atomic_and_preserves_mtime() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.bin");
        fs::write(&a, vec![7u8; 100_000]).unwrap();
        let b = d.path().join("b.bin");
        copy_file(&a, &b).unwrap();
        assert_eq!(fs::read(&b).unwrap().len(), 100_000);
        assert_eq!(
            fs::metadata(&a).unwrap().modified().unwrap(),
            fs::metadata(&b).unwrap().modified().unwrap()
        );
        assert!(!d.path().join("b.bin.fporter-tmp").exists());
        assert_eq!(
            copy_file(&a, &b).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn unique_names_skip_existing_and_taken() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("IMG.HEIC");
        fs::write(d.path().join("IMG (2).HEIC"), b"").unwrap();
        let taken = |c: &Path| c.ends_with("IMG (3).HEIC");
        assert_eq!(unique_name(&p, 2, &taken), d.path().join("IMG (4).HEIC"));
        assert_eq!(
            unique_name(&d.path().join("README"), 2, &|_| false),
            d.path().join("README (2)")
        );
    }

    /// Whether `dir` is on a case-insensitive disk (default macOS/Windows).
    pub(crate) fn case_insensitive(dir: &Path) -> bool {
        let probe = dir.join("case-probe.txt");
        fs::write(&probe, b"").unwrap();
        let yes = dir.join("CASE-PROBE.TXT").exists();
        fs::remove_file(probe).unwrap();
        yes
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn case_only_rename_keeps_the_one_file_under_its_new_name() {
        let d = tempfile::tempdir().unwrap();
        if !case_insensitive(d.path()) {
            eprintln!("skipped: temp dir is case-sensitive");
            return;
        }
        let (old, new) = (d.path().join("report.txt"), d.path().join("Report.txt"));
        fs::write(&old, b"only copy").unwrap();
        let mtime = fs::metadata(&old).unwrap().modified().unwrap();
        assert!(is_case_variant(&old, &new));
        assert!(!has_exact_entry(&new));
        move_file(&old, &new).unwrap();
        assert_eq!(names(d.path()), ["Report.txt"]);
        assert_eq!(fs::read(&new).unwrap(), b"only copy");
        assert_eq!(fs::metadata(&new).unwrap().modified().unwrap(), mtime);
        // Back again, and a copy onto the same file is still a clash.
        move_file(&new, &old).unwrap();
        assert_eq!(names(d.path()), ["report.txt"]);
        assert_eq!(
            copy_file(&old, &new).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(names(d.path()), ["report.txt"]);
    }

    #[test]
    fn two_links_to_one_file_are_still_a_clash() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a.txt"), d.path().join("b.txt"));
        fs::write(&a, b"x").unwrap();
        fs::hard_link(&a, &b).unwrap();
        assert!(!is_case_variant(&a, &b));
        assert_eq!(
            move_file(&a, &b).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert!(a.exists() && b.exists());
    }

    #[cfg(unix)]
    fn is_root() -> bool {
        // SAFETY: no arguments, no memory.
        unsafe { libc::geteuid() == 0 }
    }

    #[cfg(unix)]
    #[test]
    fn cross_volume_move_removes_the_copy_when_the_original_cant_go() {
        use std::os::unix::fs::PermissionsExt;
        if is_root() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let locked = d.path().join("locked");
        fs::create_dir(&locked).unwrap();
        let src = locked.join("a.txt");
        fs::write(&src, b"A").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let dst = d.path().join("a.txt");
        let e = copy_then_remove(&src, &dst, &remove_source, &remove_copy).unwrap_err();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert!(copy_left_behind(&e).is_none());
        assert!(src.exists(), "original kept");
        assert!(!dst.exists(), "no hidden second copy");
        assert!(!d.path().join("a.txt.fporter-tmp").exists());
    }

    #[test]
    fn a_copy_that_cant_be_removed_either_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("a.txt"), d.path().join("b.txt"));
        fs::write(&src, b"A").unwrap();
        let busy =
            |_: &Path| -> io::Result<()> { Err(io::Error::from(ErrorKind::PermissionDenied)) };
        let e = copy_then_remove(&src, &dst, &busy, &busy).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        let left = copy_left_behind(&e).expect("records the copy");
        assert_eq!(left.copy, dst);
        assert_eq!(left.source.kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&dst).unwrap(), b"A");
        assert!(src.exists());
    }

    #[test]
    fn busy_files_are_tried_again_briefly() {
        let busy = || io::Error::from_raw_os_error(if cfg!(windows) { 32 } else { 16 });
        let mut tries = 0;
        let e = retry(|| -> io::Result<()> {
            tries += 1;
            Err(busy())
        })
        .unwrap_err();
        assert_eq!(tries, 3);
        assert!(fp_core::error::is_file_in_use(&e));
        let mut tries = 0;
        retry(|| {
            tries += 1;
            if tries < 2 {
                Err(busy())
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(tries, 2);
        // Other errors aren't retried.
        let mut tries = 0;
        let _ = retry(|| -> io::Result<()> {
            tries += 1;
            Err(io::Error::from(ErrorKind::NotFound))
        });
        assert_eq!(tries, 1);
    }

    #[cfg(unix)]
    #[test]
    fn cross_volume_move_keeps_exec_bit_xattrs_and_dates() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("run.sh"), d.path().join("moved.sh"));
        fs::write(&src, b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o751)).unwrap();
        let attr = if cfg!(target_os = "macos") {
            "com.example.fporter-test"
        } else {
            "user.fporter-test"
        };
        let have_xattr = set_xattr(&src, attr, b"tagged");
        let before = fs::metadata(&src).unwrap();
        copy_then_remove(&src, &dst, &remove_source, &remove_copy).unwrap();
        assert!(!src.exists());
        let after = fs::metadata(&dst).unwrap();
        assert_eq!(after.permissions().mode() & 0o7777, 0o751);
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        #[cfg(target_os = "macos")]
        assert_eq!(after.created().unwrap(), before.created().unwrap());
        if have_xattr {
            assert_eq!(get_xattr(&dst, attr).as_deref(), Some(&b"tagged"[..]));
        } else {
            eprintln!("xattr part skipped: not supported here");
        }
    }

    #[cfg(unix)]
    fn set_xattr(p: &Path, name: &str, value: &[u8]) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let (p, n) = (
            std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap(),
            std::ffi::CString::new(name).unwrap(),
        );
        // SAFETY: valid NUL-terminated strings and a live buffer.
        #[cfg(target_os = "macos")]
        let rc = unsafe {
            libc::setxattr(
                p.as_ptr(),
                n.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            libc::setxattr(
                p.as_ptr(),
                n.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let rc = {
            let _ = (p, n, value);
            -1
        };
        rc == 0
    }

    #[cfg(unix)]
    fn get_xattr(p: &Path, name: &str) -> Option<Vec<u8>> {
        use std::os::unix::ffi::OsStrExt;
        let (p, n) = (
            std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap(),
            std::ffi::CString::new(name).unwrap(),
        );
        let mut buf = vec![0u8; 256];
        // SAFETY: valid NUL-terminated strings and a live buffer.
        #[cfg(target_os = "macos")]
        let n = unsafe {
            libc::getxattr(
                p.as_ptr(),
                n.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
                0,
            )
        };
        #[cfg(target_os = "linux")]
        let n =
            unsafe { libc::getxattr(p.as_ptr(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let n = {
            let _ = (p, n);
            -1
        };
        (n >= 0).then(|| {
            buf.truncate(n as usize);
            buf
        })
    }
}
