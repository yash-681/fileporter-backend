//! Where something sent to the Windows Recycle Bin landed, so Undo can put
//! it back the way it does from the Trash on a Mac.
//!
//! Each drive keeps `$Recycle.Bin\<user>\`. A deleted item becomes `$Rxxxxxx.ext`
//! and a small `$Ixxxxxx.ext` beside it says where it came from. Windows does
//! not report the new name, so it is looked up in those small files.
//! Nothing here depends on Windows itself: the tests run everywhere.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Folder at the top of a drive.
pub const BIN_DIR: &str = "$Recycle.Bin";

/// Folder FilePorter keeps removed files in on a drive without a Recycle Bin
/// (USB sticks, network drives). Visible, so its owner can empty it.
pub const OWN_BIN_DIR: &str = "FilePorter Recycle Bin";
const OWN_BIN_NOTE: &str = "About this folder.txt";
const OWN_BIN_TEXT: &str =
    "This drive has no Recycle Bin, so FilePorter keeps the files you removed here.\r\n\
\r\n\
Undo in FilePorter puts them back. To free up the space, delete them from this folder.\r\n";

/// File times that differ by less than this count as the same moment (FAT
/// drives store even seconds only).
const SLACK: Duration = Duration::from_secs(5);

/// What a `$I` file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub original: PathBuf,
    pub deleted: Option<SystemTime>,
}

/// A Windows FILETIME (100 ns steps since 1601). 0 means "not set".
pub fn from_filetime(ft: u64) -> Option<SystemTime> {
    const TO_UNIX: u64 = 116_444_736_000_000_000;
    let since = ft.checked_sub(TO_UNIX)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(
        since / 10_000_000,
        u32::try_from(since % 10_000_000).ok()? * 100,
    ))
}

/// Version 1 (Windows 7, 8) has a fixed name field, version 2 (Windows 10
/// and later) says how long the name is.
pub fn parse_info(b: &[u8]) -> Option<Info> {
    let num = |at: usize| Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?));
    let name = match num(0)? {
        1 => b.get(24..)?,
        2 => {
            let chars = u32::from_le_bytes(b.get(24..28)?.try_into().ok()?);
            b.get(28..28 + usize::try_from(chars).ok()?.checked_mul(2)?)?
        }
        _ => return None,
    };
    let units: Vec<u16> = name
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|c| *c != 0)
        .collect();
    let original = String::from_utf16(&units).ok().filter(|s| !s.is_empty())?;
    Some(Info {
        original: original.into(),
        deleted: from_filetime(num(16)?),
    })
}

/// Windows compares names without case; `\\?\` and slashes don't matter.
fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
        s.trim_end_matches('\\').to_string()
    };
    norm(a) == norm(b)
}

/// Finds `original`, deleted at `since` or later, in the Recycle Bin folder
/// `bin`. The newest one wins when there are several.
pub fn find(bin: &Path, original: &Path, since: SystemTime) -> Option<PathBuf> {
    let since = since.checked_sub(SLACK)?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    // One folder per user; those of others can't be opened and are passed over.
    for user in std::fs::read_dir(bin).ok()?.filter_map(Result::ok) {
        let Ok(items) = std::fs::read_dir(user.path()) else {
            continue;
        };
        for e in items.filter_map(Result::ok) {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix("$I") else {
                continue;
            };
            // Only what was just written has to be opened.
            let fresh = e
                .metadata()
                .is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t >= since));
            if !fresh {
                continue;
            }
            let Some(info) = std::fs::read(e.path()).ok().and_then(|b| parse_info(&b)) else {
                continue;
            };
            let at = info.deleted.unwrap_or(since);
            let kept = user.path().join(format!("$R{rest}"));
            if at >= since
                && same_path(&info.original, original)
                && std::fs::symlink_metadata(&kept).is_ok()
                && best.as_ref().is_none_or(|(t, _)| at >= *t)
            {
                best = Some((at, kept));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// The `$I` file that belongs to `trashed`, when that is in a Recycle Bin.
fn info_file(trashed: &Path) -> Option<PathBuf> {
    let name = trashed.file_name()?.to_str()?;
    let rest = name.strip_prefix("$R")?;
    let user = trashed.parent()?;
    let bin = user.parent()?.file_name()?.to_str()?;
    bin.eq_ignore_ascii_case(BIN_DIR)
        .then(|| user.join(format!("$I{rest}")))
}

/// After `trashed` was put back: drop its `$I` file, or the Recycle Bin would
/// list something that is no longer there. Does nothing for any other path.
pub fn put_back(trashed: &Path) {
    if let Some(info) = info_file(trashed) {
        if std::fs::symlink_metadata(trashed).is_err() {
            // SAFE: only the Recycle Bin's own note about an item that was just put back
            let _ = std::fs::remove_file(info);
        }
    }
}

/// Keeps `path` in FilePorter's own folder at the top of its drive, because
/// that drive has no Recycle Bin for it.
pub fn keep_on_drive(drive: &Path, path: &Path) -> Result<PathBuf, String> {
    let dir = drive.join(OWN_BIN_DIR);
    if path.starts_with(&dir) || dir.starts_with(path) {
        return Err(format!(
            "It is already in the “{OWN_BIN_DIR}” folder. Delete it there to free up the space"
        ));
    }
    let left = |why: &dyn std::fmt::Display| {
        format!("This drive has no Recycle Bin and FilePorter couldn’t keep the item in a folder there, so it was left where it is ({why})")
    };
    std::fs::create_dir_all(&dir).map_err(|e| left(&e))?;
    let note = dir.join(OWN_BIN_NOTE);
    if std::fs::symlink_metadata(&note).is_err() {
        let _ = std::fs::write(note, OWN_BIN_TEXT);
    }
    match crate::trash::move_to_folder(&dir, path) {
        Ok(Some(at)) => Ok(at),
        Ok(None) => Err(left(&"the new place is unknown")),
        Err(e) => Err(left(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filetime(t: SystemTime) -> u64 {
        let d = t.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        116_444_736_000_000_000 + d.as_secs() * 10_000_000 + u64::from(d.subsec_nanos() / 100)
    }

    fn info(version: u64, original: &str, at: SystemTime) -> Vec<u8> {
        let mut b = version.to_le_bytes().to_vec();
        b.extend(5u64.to_le_bytes());
        b.extend(filetime(at).to_le_bytes());
        let mut name: Vec<u8> = original
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        if version == 2 {
            b.extend(u32::try_from(name.len() / 2).unwrap().to_le_bytes());
        } else {
            name.resize(520, 0);
        }
        b.extend(name);
        b
    }

    /// A bin with one user folder; returns (bin, user folder).
    fn bin(root: &Path) -> (PathBuf, PathBuf) {
        let bin = root.join(BIN_DIR);
        let user = bin.join("S-1-5-21-1-2-3-1001");
        std::fs::create_dir_all(&user).unwrap();
        (bin, user)
    }

    #[test]
    fn both_formats_say_where_an_item_came_from() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        for v in [1, 2] {
            let got = parse_info(&info(v, r"C:\Users\mé\Docs\a.txt", now)).unwrap();
            assert_eq!(got.original, PathBuf::from(r"C:\Users\mé\Docs\a.txt"));
            assert_eq!(got.deleted, Some(now));
        }
        // Cut short, unknown or lying about its length: ignored, never a crash.
        let whole = info(2, r"C:\a.txt", now);
        for n in 0..whole.len() {
            assert_eq!(parse_info(&whole[..n]), None, "{n}");
        }
        assert_eq!(parse_info(&info(3, r"C:\a.txt", now)), None);
        let mut lying = whole;
        lying[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_info(&lying), None);
    }

    #[test]
    fn finds_the_newest_item_with_that_name_and_no_other() {
        let t = tempfile::tempdir().unwrap();
        let (bin, user) = bin(t.path());
        let now = SystemTime::now();
        let put = |id: &str, original: &str, at: SystemTime| {
            std::fs::write(user.join(format!("$I{id}")), info(2, original, at)).unwrap();
            std::fs::write(user.join(format!("$R{id}")), id).unwrap();
        };
        put("OLD001.txt", r"C:\d\a.txt", now - Duration::from_secs(3600));
        put("AAA001.txt", r"C:\d\a.txt", now);
        put("AAA002.txt", r"C:\D\A.TXT", now + Duration::from_secs(1));
        put("BBB001.txt", r"C:\d\b.txt", now);
        let find = |p: &str| find(&bin, Path::new(p), now);
        assert_eq!(find(r"C:\d\a.txt"), Some(user.join("$RAAA002.txt")));
        assert_eq!(find(r"\\?\C:\d\b.txt"), Some(user.join("$RBBB001.txt")));
        assert_eq!(find(r"C:\d\c.txt"), None);
        // An item whose content is gone can't be put back.
        std::fs::remove_file(user.join("$RBBB001.txt")).unwrap();
        assert_eq!(find(r"C:\d\b.txt"), None);
    }

    #[test]
    fn an_older_item_of_the_same_name_is_not_taken_for_this_one() {
        let t = tempfile::tempdir().unwrap();
        let (bin, user) = bin(t.path());
        let now = SystemTime::now();
        let old = now - Duration::from_secs(3600);
        std::fs::write(user.join("$IX.txt"), info(2, r"C:\a.txt", old)).unwrap();
        std::fs::write(user.join("$RX.txt"), "x").unwrap();
        assert_eq!(find(&bin, Path::new(r"C:\a.txt"), now), None);
    }

    #[test]
    fn putting_back_drops_only_the_note_of_that_item() {
        let t = tempfile::tempdir().unwrap();
        let (_, user) = bin(t.path());
        for f in ["$IA.txt", "$RA.txt", "$IB.txt", "$RB.txt"] {
            std::fs::write(user.join(f), "x").unwrap();
        }
        put_back(&user.join("$RA.txt"));
        assert!(user.join("$IA.txt").exists(), "still in the bin");
        std::fs::remove_file(user.join("$RA.txt")).unwrap();
        put_back(&user.join("$RA.txt"));
        assert!(!user.join("$IA.txt").exists() && user.join("$IB.txt").exists());
        // The same names anywhere else are somebody's files.
        let other = t.path().join("docs");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("$IA.txt"), "mine").unwrap();
        put_back(&other.join("$RA.txt"));
        assert!(other.join("$IA.txt").exists());
    }

    #[test]
    fn a_drive_without_a_bin_keeps_removed_files_in_its_own_folder() {
        let t = tempfile::tempdir().unwrap();
        let drive = t.path();
        std::fs::create_dir(drive.join("docs")).unwrap();
        for body in ["one", "two"] {
            let f = drive.join("docs/a.txt");
            std::fs::write(&f, body).unwrap();
            let at = keep_on_drive(drive, &f).unwrap();
            assert!(at.starts_with(drive.join(OWN_BIN_DIR)) && !f.exists());
            assert_eq!(std::fs::read_to_string(&at).unwrap(), body);
        }
        assert!(drive.join(OWN_BIN_DIR).join(OWN_BIN_NOTE).exists());
        // Never into itself.
        assert!(keep_on_drive(drive, &drive.join(OWN_BIN_DIR)).is_err());
        assert!(keep_on_drive(drive, &drive.join(OWN_BIN_DIR).join("a.txt")).is_err());
        assert!(drive.join(OWN_BIN_DIR).join("a.txt").exists());
    }
}
