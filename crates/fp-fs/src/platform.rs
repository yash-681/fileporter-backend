//! Per-OS file attributes: hidden flag and cloud placeholders.
//!
//! Placeholders (iCloud "dataless" files, OneDrive/Dropbox online-only files)
//! must never be opened or hashed, because reading them triggers a download.

use std::fs::Metadata;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllocationDetails {
    /// Bytes not shared with a clone or snapshot that would be freed if this
    /// file were deleted. Available only where the filesystem reports it.
    pub private_bytes: Option<u64>,
    /// Same-volume identity for files that share all data extents.
    pub clone_identity: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Attributes {
    pub hidden: bool,
    pub placeholder: bool,
}

#[cfg(target_os = "macos")]
pub fn attributes(meta: &Metadata) -> Attributes {
    use std::os::macos::fs::MetadataExt;
    const UF_HIDDEN: u32 = 0x0000_8000;
    const SF_DATALESS: u32 = 0x4000_0000;
    let flags = meta.st_flags();
    Attributes {
        hidden: flags & UF_HIDDEN != 0,
        placeholder: flags & SF_DATALESS != 0,
    }
}

#[cfg(windows)]
pub fn attributes(meta: &Metadata) -> Attributes {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let a = meta.file_attributes();
    Attributes {
        hidden: a & (HIDDEN | SYSTEM) != 0,
        placeholder: a & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0,
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn attributes(_meta: &Metadata) -> Attributes {
    Attributes::default()
}

/// APFS can report per-file private bytes and identify full clones. Private
/// bytes are a lower-bound deletion estimate; partially shared extents cannot
/// be attributed exactly through this API.
#[cfg(target_os = "macos")]
pub fn allocation_details(path: &std::path::Path, meta: &Metadata) -> AllocationDetails {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

    const EF_SHARES_ALL_BLOCKS: u64 = 0x40;
    let Some(c) = std::ffi::CString::new(path.as_os_str().as_bytes()).ok() else {
        return AllocationDetails::default();
    };
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE
            | libc::ATTR_CMNEXT_CLONEID
            | libc::ATTR_CMNEXT_EXT_FLAGS,
    };
    let mut storage = [0u8; 64];
    // SAFETY: path is a valid C string; the attribute list and output buffer
    // are writable for the sizes passed to getattrlist.
    let rc = unsafe {
        libc::getattrlist(
            c.as_ptr(),
            (&mut attrs as *mut libc::attrlist).cast(),
            storage.as_mut_ptr().cast(),
            storage.len(),
            libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED,
        )
    };
    if rc != 0 {
        return AllocationDetails::default();
    }

    let len = u32::from_ne_bytes(storage[..4].try_into().unwrap()) as usize;
    let header_len = 4 + std::mem::size_of::<libc::attribute_set_t>();
    if len < header_len || len > storage.len() {
        return AllocationDetails::default();
    }
    // SAFETY: the returned-attributes header fits within the validated length.
    let returned = unsafe {
        std::ptr::read_unaligned(storage.as_ptr().add(4).cast::<libc::attribute_set_t>())
    };
    let bytes = &storage[..len];
    let mut offset = header_len;
    let mut private_bytes = None;
    let mut clone_id = None;
    let mut ext_flags = None;

    // getattrlist emits requested extended attributes in bitmap order.
    if returned.forkattr & libc::ATTR_CMNEXT_PRIVATESIZE != 0 {
        let value = read_attr::<libc::off_t>(bytes, &mut offset);
        private_bytes = value.and_then(|n| u64::try_from(n).ok());
    }
    if returned.forkattr & libc::ATTR_CMNEXT_CLONEID != 0 {
        clone_id = read_attr::<u64>(bytes, &mut offset);
    }
    if returned.forkattr & libc::ATTR_CMNEXT_EXT_FLAGS != 0 {
        ext_flags = read_attr::<u64>(bytes, &mut offset);
    }

    let clone_identity = match (clone_id, ext_flags) {
        (Some(id), Some(flags)) if id != 0 && flags & EF_SHARES_ALL_BLOCKS != 0 => {
            Some(format!("{}:{id}", meta.dev()))
        }
        _ => None,
    };
    AllocationDetails {
        private_bytes,
        clone_identity,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn allocation_details(_path: &std::path::Path, _meta: &Metadata) -> AllocationDetails {
    AllocationDetails::default()
}

#[cfg(target_os = "macos")]
fn read_attr<T: Copy>(bytes: &[u8], offset: &mut usize) -> Option<T> {
    let end = offset.checked_add(std::mem::size_of::<T>())?;
    if end > bytes.len() {
        return None;
    }
    // SAFETY: bounds were checked, and read_unaligned supports the attribute
    // buffer's four-byte packing.
    let value = unsafe { std::ptr::read_unaligned(bytes.as_ptr().add(*offset).cast::<T>()) };
    *offset = end;
    Some(value)
}

/// Older iCloud Drive versions replace an evicted `Report.pdf` with a hidden
/// stub named `.Report.pdf.icloud`. Returns the real name for such stubs.
pub fn icloud_stub_name(file_name: &str) -> Option<&str> {
    file_name
        .strip_prefix('.')?
        .strip_suffix(".icloud")
        .filter(|n| !n.is_empty())
}

/// macOS package directories (apps, photo libraries…) look like folders but
/// must be treated as a single item: reorganising their insides breaks them.
pub fn is_package_dir(dir_name: &str) -> bool {
    let Some((_, ext)) = dir_name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "app"
            | "bundle"
            | "framework"
            | "plugin"
            | "kext"
            | "photoslibrary"
            | "photolibrary"
            | "musiclibrary"
            | "tvlibrary"
            | "fcpbundle"
            | "imovielibrary"
            | "logicx"
            | "band"
            | "xcodeproj"
            | "xcworkspace"
            | "lrlibrary"
            | "rtfd"
            | "pages"
            | "numbers"
            | "key"
    )
}

/// When the file was added to its current folder (macOS "Date Added":
/// download, copy or move into the folder). `None` elsewhere or if the
/// volume doesn't record it. One `getattrlist` call; not used by scans.
#[cfg(target_os = "macos")]
pub fn added_time(path: &std::path::Path) -> Option<std::time::SystemTime> {
    use std::os::unix::ffi::OsStrExt;
    use std::time::{Duration, UNIX_EPOCH};

    #[repr(C, packed(4))]
    struct Buf {
        len: u32,
        added: libc::timespec,
    }
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_ADDEDTIME,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = std::mem::MaybeUninit::<Buf>::zeroed();
    // SAFETY: valid C string, attrlist and a buffer of the size passed.
    let rc = unsafe {
        libc::getattrlist(
            c.as_ptr(),
            (&mut attrs as *mut libc::attrlist).cast(),
            buf.as_mut_ptr().cast(),
            std::mem::size_of::<Buf>(),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: zero-initialised and filled by the kernel.
    let buf = unsafe { buf.assume_init() };
    let len = buf.len;
    if (len as usize) < std::mem::size_of::<Buf>() {
        return None; // attribute not returned by this volume
    }
    let ts = buf.added;
    let secs = u64::try_from(ts.tv_sec).ok()?;
    if secs == 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::new(secs, ts.tv_nsec.clamp(0, 999_999_999) as u32))
}

/// A file that was downloaded or copied gets its "date created" at that moment.
#[cfg(windows)]
pub fn added_time(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::symlink_metadata(path).ok()?.created().ok()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn added_time(_path: &std::path::Path) -> Option<std::time::SystemTime> {
    None
}

#[cfg(all(test, target_os = "macos"))]
mod added_tests {
    #[test]
    fn added_time_is_recent_for_a_new_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.txt");
        std::fs::write(&p, "x").unwrap();
        // APFS records it; other volumes may not.
        if let Some(t) = super::added_time(&p) {
            let age = std::time::SystemTime::now()
                .duration_since(t)
                .unwrap_or_default();
            assert!(age.as_secs() < 600, "{age:?}");
        }
        assert!(super::added_time(&d.path().join("missing")).is_none());
    }

    #[test]
    fn allocation_details_are_reported_for_apfs_clones() {
        use std::io::{Seek, SeekFrom, Write};
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.txt");
        std::fs::write(&p, vec![1u8; 128 * 1024]).unwrap();
        let cpath = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::statfs(cpath.as_ptr(), &mut st) }, 0);
        if unsafe { std::ffi::CStr::from_ptr(st.f_fstypename.as_ptr()) }.to_bytes() != b"apfs" {
            return;
        }
        let clone = d.path().join("clone.txt");
        let cclone = std::ffi::CString::new(clone.as_os_str().as_bytes()).unwrap();
        assert_eq!(
            unsafe { libc::clonefile(cpath.as_ptr(), cclone.as_ptr(), 0) },
            0
        );
        let first = super::allocation_details(&p, &std::fs::symlink_metadata(&p).unwrap());
        let second = super::allocation_details(&clone, &std::fs::symlink_metadata(&clone).unwrap());
        assert!(first.private_bytes.is_some(), "{first:?}");
        assert!(second.private_bytes.is_some(), "{second:?}");
        assert!(first.clone_identity.is_some(), "{first:?}");
        assert_eq!(first.clone_identity, second.clone_identity);

        let mut modified = std::fs::OpenOptions::new()
            .write(true)
            .open(&clone)
            .unwrap();
        modified.seek(SeekFrom::Start(0)).unwrap();
        modified.write_all(&[2u8; 4096]).unwrap();
        modified.sync_all().unwrap();
        let partial =
            super::allocation_details(&clone, &std::fs::symlink_metadata(&clone).unwrap());
        assert!(partial.private_bytes.is_some(), "{partial:?}");
        assert!(partial.clone_identity.is_none(), "{partial:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icloud_stubs() {
        assert_eq!(icloud_stub_name(".Report.pdf.icloud"), Some("Report.pdf"));
        assert_eq!(icloud_stub_name("Report.pdf"), None);
        assert_eq!(icloud_stub_name("..icloud"), None);
    }

    #[test]
    fn packages() {
        assert!(is_package_dir("Safari.app"));
        assert!(is_package_dir("Photos Library.photoslibrary"));
        assert!(!is_package_dir("Projects"));
        assert!(!is_package_dir("v1.2"));
    }
}
