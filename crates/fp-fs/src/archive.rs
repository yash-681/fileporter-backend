//! Writing a verified zip for "archive" cleanups.
//!
//! The zip is written to `<dst>.fporter-tmp`, fsynced, then read back: every
//! entry must decompress to exactly the bytes that were read from the
//! original (same BLAKE3 hash and size). Only then does it get its real name,
//! without ever replacing an existing file. On any error the temp file is
//! removed and nothing else on disk has changed.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::ops::{place_no_clobber, TMP_SUFFIX};

/// One file to add.
#[derive(Debug, Clone)]
pub struct Entry {
    pub src: PathBuf,
    /// Path inside the zip, `/`-separated, unique within the archive.
    pub name: String,
    /// Size seen at preview; the file must still have it.
    pub size: u64,
}

/// What was written, per entry (same order as the input).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub hash: [u8; 32],
    pub size: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("cancelled")]
    Cancelled,
    /// A file changed size while it was being added.
    #[error("“{0}” changed while it was being archived")]
    Changed(String),
    /// The read-back check found a difference.
    #[error("the archive didn't match the originals")]
    Verify,
    #[error("an archive with that name already exists")]
    Exists,
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
}

/// Extensions already compressed: stored, not deflated (faster, same size).
const STORED_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "mp4", "mov", "m4v", "mkv",
    "webm", "avi", "mp3", "m4a", "aac", "ogg", "opus", "flac", "zip", "gz", "tgz", "bz2", "xz",
    "zst", "7z", "rar", "dmg", "pkg", "docx", "xlsx", "pptx", "pdf",
];

fn method_for(name: &str) -> CompressionMethod {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if STORED_EXTS.contains(&ext.as_str()) {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    }
}

/// Zip-format timestamp (local fields, 1980–2107) from a system time, UTC.
fn zip_time(t: Option<SystemTime>) -> DateTime {
    let Some(secs) = t
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
    else {
        return DateTime::default();
    };
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (H. Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as u16;
    DateTime::from_date_and_time(
        y,
        m,
        d,
        (rem / 3600) as u8,
        (rem % 3600 / 60) as u8,
        (rem % 60) as u8,
    )
    .unwrap_or_default()
}

struct Hashing<R> {
    inner: R,
    hasher: blake3::Hasher,
    n: u64,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = self.inner.read(buf)?;
        self.hasher.update(&buf[..k]);
        self.n += k as u64;
        Ok(k)
    }
}

/// `<dst>.fporter-tmp`.
pub fn temp_path(dst: &Path) -> PathBuf {
    let mut name = dst.file_name().unwrap_or_default().to_os_string();
    name.push(TMP_SUFFIX);
    dst.with_file_name(name)
}

/// Write, verify and place the zip. `progress(i)` is called before entry
/// `i`; `cancelled()` is polled between entries (and makes the call fail
/// with nothing left behind).
pub fn write_verified(
    dst: &Path,
    entries: &[Entry],
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(usize),
) -> Result<Vec<Written>, ArchiveError> {
    if fs::symlink_metadata(dst).is_ok() {
        return Err(ArchiveError::Exists);
    }
    let tmp = temp_path(dst);
    let res = write_and_check(&tmp, entries, cancelled, progress).and_then(|w| {
        place_no_clobber(&tmp, dst).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                ArchiveError::Exists
            } else {
                e.into()
            }
        })?;
        Ok(w)
    });
    if res.is_err() {
        // SAFE: removes the temporary file this archive write created itself
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn write_and_check(
    tmp: &Path,
    entries: &[Entry],
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(usize),
) -> Result<Vec<Written>, ArchiveError> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)?;
    let mut zw = ZipWriter::new(BufWriter::new(file));
    let mut written = Vec::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        if cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        progress(i);
        let f = File::open(&e.src)?;
        let meta = f.metadata()?;
        if !meta.is_file() || meta.len() != e.size {
            return Err(ArchiveError::Changed(e.name.clone()));
        }
        let opts = SimpleFileOptions::default()
            .compression_method(method_for(&e.name))
            .last_modified_time(zip_time(meta.modified().ok()))
            .large_file(e.size >= u32::MAX as u64);
        zw.start_file(e.name.as_str(), opts)?;
        let mut r = Hashing {
            inner: BufReader::with_capacity(256 * 1024, f),
            hasher: blake3::Hasher::new(),
            n: 0,
        };
        io::copy(&mut r, &mut zw)?;
        if r.n != e.size {
            return Err(ArchiveError::Changed(e.name.clone()));
        }
        written.push(Written {
            hash: *r.hasher.finalize().as_bytes(),
            size: r.n,
        });
    }
    let mut out = zw.finish()?;
    out.flush()?;
    out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    verify(tmp, entries, &written)?;
    Ok(written)
}

/// Read the zip back: same entry names in the same order, each decompressing
/// to the recorded size and hash.
pub fn verify(zip_path: &Path, entries: &[Entry], written: &[Written]) -> Result<(), ArchiveError> {
    let mut za = ZipArchive::new(BufReader::new(File::open(zip_path)?))?;
    if za.len() != entries.len() || written.len() != entries.len() {
        return Err(ArchiveError::Verify);
    }
    for (i, (e, w)) in entries.iter().zip(written).enumerate() {
        let mut zf = za.by_index(i)?;
        if zf.name() != e.name || zf.size() != w.size {
            return Err(ArchiveError::Verify);
        }
        let mut h = blake3::Hasher::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut n = 0u64;
        loop {
            let k = zf.read(&mut buf)?;
            if k == 0 {
                break;
            }
            h.update(&buf[..k]);
            n += k as u64;
        }
        if n != w.size || h.finalize().as_bytes() != &w.hash {
            return Err(ArchiveError::Verify);
        }
    }
    Ok(())
}

/// BLAKE3 of a file on disk (to check an original is still what was zipped
/// before it goes to the Trash).
pub fn file_hash(p: &Path) -> io::Result<([u8; 32], u64)> {
    let mut r = Hashing {
        inner: BufReader::with_capacity(256 * 1024, File::open(p)?),
        hasher: blake3::Hasher::new(),
        n: 0,
    };
    io::copy(&mut r, &mut io::sink())?;
    Ok((*r.hasher.finalize().as_bytes(), r.n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_verifies_and_never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.txt");
        let b = d.path().join("b.jpg");
        fs::write(&a, "hello ".repeat(1000)).unwrap();
        fs::write(&b, [1u8, 2, 3]).unwrap();
        let entries = vec![
            Entry {
                src: a.clone(),
                name: "a.txt".into(),
                size: 6000,
            },
            Entry {
                src: b.clone(),
                name: "sub/b.jpg".into(),
                size: 3,
            },
        ];
        let zip = d.path().join("out.zip");
        let mut seen = vec![];
        let w = write_verified(&zip, &entries, &|| false, &mut |i| seen.push(i)).unwrap();
        assert_eq!(seen, [0, 1]);
        assert_eq!(w[1].size, 3);
        assert_eq!(w[0].hash, file_hash(&a).unwrap().0);
        verify(&zip, &entries, &w).unwrap();
        assert!(!temp_path(&zip).exists());

        // Never replaces; nothing left behind.
        let before = fs::read(&zip).unwrap();
        assert!(matches!(
            write_verified(&zip, &entries, &|| false, &mut |_| {}),
            Err(ArchiveError::Exists)
        ));
        assert_eq!(fs::read(&zip).unwrap(), before);

        // A changed size or a cancel leaves no zip and no temp file.
        let z2 = d.path().join("two.zip");
        let mut bad = entries.clone();
        bad[1].size = 4;
        assert!(matches!(
            write_verified(&z2, &bad, &|| false, &mut |_| {}),
            Err(ArchiveError::Changed(_))
        ));
        assert!(matches!(
            write_verified(&z2, &entries, &|| true, &mut |_| {}),
            Err(ArchiveError::Cancelled)
        ));
        assert!(!z2.exists() && !temp_path(&z2).exists());
        // The originals are untouched.
        assert!(a.exists() && b.exists());
    }

    #[test]
    fn zip_times() {
        let t = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let z = zip_time(Some(t));
        assert_eq!((z.year(), z.month(), z.day()), (2023, 11, 14));
        assert_eq!((z.hour(), z.minute(), z.second()), (22, 13, 20));
        assert_eq!(zip_time(Some(UNIX_EPOCH)), DateTime::default());
    }
}
