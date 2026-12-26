//! Bounded previews for locally available files inside granted folders, and
//! an on-disk cache of finished previews ([`ThumbnailCache`]).

use std::io::{BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine};
use fp_core::{AppError, AppResult, ErrorCode};

use crate::{guard::PathGuard, platform};

const MAX_SOURCE_BYTES: u64 = 20 * 1024 * 1024;

pub fn image(root: &Path, relative_path: &str) -> AppResult<Option<String>> {
    let Some((path, metadata)) = guarded_file(root, relative_path)? else {
        return Ok(None);
    };
    decode_file(&path, &metadata)
}

fn guarded_file(
    root: &Path,
    relative_path: &str,
) -> AppResult<Option<(PathBuf, std::fs::Metadata)>> {
    let guard = PathGuard::new(root).map_err(AppError::from)?;
    let joined = guard.join(relative_path).map_err(AppError::from)?;
    if let Some(parent) = joined.parent() {
        guard.check_existing(parent).map_err(AppError::from)?;
    }
    let metadata = std::fs::symlink_metadata(&joined).map_err(|e| AppError::from_io(&e))?;
    if !metadata.is_file() || platform::attributes(&metadata).placeholder {
        return Ok(None);
    }
    let path = guard.resolve(relative_path).map_err(AppError::from)?;
    Ok(Some((path, metadata)))
}

/// Decode an image file already checked by [`guarded_file`].
fn decode_file(path: &Path, metadata: &std::fs::Metadata) -> AppResult<Option<String>> {
    if metadata.len() > MAX_SOURCE_BYTES {
        return Ok(None);
    }
    let file = std::fs::File::open(path).map_err(|e| AppError::from_io(&e))?;
    if file.metadata().map_err(|e| AppError::from_io(&e))?.len() > MAX_SOURCE_BYTES {
        return Ok(None);
    }
    decode_image(BufReader::new(file))
}

fn decode_image<R: std::io::BufRead + std::io::Seek>(input: R) -> AppResult<Option<String>> {
    let mut reader = image::ImageReader::new(input)
        .with_guessed_format()
        .map_err(|e| AppError::from_io(&e))?;
    if !matches!(
        reader.format(),
        Some(
            image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::Gif
                | image::ImageFormat::WebP
        )
    ) {
        return Ok(None);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_000);
    limits.max_image_height = Some(16_000);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| AppError::invalid_input("This image could not be previewed."))?;
    let mut output = Cursor::new(Vec::new());
    image
        .thumbnail(512, 512)
        .write_to(&mut output, image::ImageFormat::Png)
        .map_err(|_| AppError::internal("Could not create an image preview."))?;
    Ok(Some(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(output.into_inner())
    )))
}

fn has_image_extension(relative_path: &str) -> bool {
    let ext = relative_path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp")
}

/// Best preview for `relative_path` under `root`: decoded for common image
/// formats, otherwise the platform's native preview (Quick Look on macOS;
/// none elsewhere). Symlinks, placeholders and paths outside `root` give
/// `None` or `E_PATH_NOT_ALLOWED`, as for [`image`].
pub fn preview(root: &Path, relative_path: &str) -> AppResult<Option<String>> {
    preview_cached(None, root, relative_path)
}

/// [`preview`], served from (and saved to) `cache` when given.
pub fn preview_cached(
    cache: Option<&ThumbnailCache>,
    root: &Path,
    relative_path: &str,
) -> AppResult<Option<String>> {
    cached(
        cache,
        root,
        relative_path,
        has_image_extension(relative_path),
    )
}

/// [`preview`] for an absolute path recorded by FilePorter itself (a
/// transferred or changed file): checked against `root`, the folder it must
/// be inside. `None` if `path` isn't under `root`.
pub fn preview_at(root: &Path, path: &Path) -> AppResult<Option<String>> {
    preview_at_cached(None, root, path)
}

/// [`preview_at`], served from (and saved to) `cache` when given.
pub fn preview_at_cached(
    cache: Option<&ThumbnailCache>,
    root: &Path,
    path: &Path,
) -> AppResult<Option<String>> {
    // Tolerates a \\?\ prefix, `/` vs `\` and letter case on Windows.
    let Some(rel) = crate::paths::strip_root(path, root) else {
        return Ok(None);
    };
    let rel = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    if rel.is_empty() {
        return Ok(None);
    }
    preview_cached(cache, root, &rel)
}

/// The preview of `relative_path` under `root`: decoded as an image first if
/// `try_image`, otherwise (or if that gives nothing) the native preview. The
/// path checks always run; only the expensive part (decoding, Quick Look,
/// encoding) is skipped when `cache` holds the answer for this exact file
/// (same path, size and modification time).
pub fn cached(
    cache: Option<&ThumbnailCache>,
    root: &Path,
    relative_path: &str,
    try_image: bool,
) -> AppResult<Option<String>> {
    let Some((path, metadata)) = guarded_file(root, relative_path)? else {
        return Ok(None);
    };
    let entry = cache.map(|c| (c, c.entry(&path, &metadata, try_image)));
    if let Some((c, entry)) = &entry {
        if let Some(hit) = c.read(entry) {
            return hit;
        }
    }
    let result = generate(&path, &metadata, try_image);
    if let Some((c, entry)) = &entry {
        c.write(entry, &result);
    }
    result
}

#[cfg(test)]
thread_local! {
    /// Previews generated on this thread (tests count cache misses).
    static GENERATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn generate(
    path: &Path,
    metadata: &std::fs::Metadata,
    try_image: bool,
) -> AppResult<Option<String>> {
    #[cfg(test)]
    GENERATED.with(|g| g.set(g.get() + 1));
    if try_image {
        if let Some(p) = decode_file(path, metadata)? {
            return Ok(Some(p));
        }
    }
    native_file(path, metadata)
}

/// Use Quick Look only for formats with native visual previews. Other platforms
/// and formats continue to use file-type icons.
pub fn native(root: &Path, relative_path: &str) -> AppResult<Option<String>> {
    let Some((path, metadata)) = guarded_file(root, relative_path)? else {
        return Ok(None);
    };
    native_file(&path, &metadata)
}

/// Types the system can draw a preview of.
fn has_native_preview(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "pdf"
            | "doc"
            | "docx"
            | "ppt"
            | "pptx"
            | "xls"
            | "xlsx"
            | "heic"
            | "heif"
            | "tif"
            | "tiff"
            | "mp4"
            | "m4v"
            | "mov"
            | "avi"
            | "mpeg"
            | "mpg"
    )
}

/// [`native`] for a file already checked by [`guarded_file`].
fn native_file(path: &Path, metadata: &std::fs::Metadata) -> AppResult<Option<String>> {
    if !has_native_preview(path) || metadata.len() > 2 * 1024 * 1024 * 1024 {
        return Ok(None);
    }
    // What File Explorer shows; types it has no preview for keep their icon.
    #[cfg(windows)]
    {
        match crate::shell_image::preview(path, 512, Duration::from_secs(8)) {
            Ok(Some(png)) => decode_image(std::io::Cursor::new(png)),
            Ok(None) => Ok(None),
            Err(crate::shell_image::TimedOut) => {
                Err(AppError::internal("The native file preview timed out."))
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};
        use std::time::Instant;
        let output = tempfile::tempdir().map_err(|e| AppError::from_io(&e))?;
        let mut child = Command::new("/usr/bin/qlmanage")
            .args(["-t", "-s", "512", "-o"])
            .arg(output.path())
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| AppError::from_io(&e))?;
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(status) = child.try_wait().map_err(|e| AppError::from_io(&e))? {
                if !status.success() {
                    return Err(AppError::internal(
                        "Could not generate a native file preview.",
                    ));
                }
                break;
            }
            if Instant::now() >= deadline {
                child.kill().map_err(|e| AppError::from_io(&e))?;
                child.wait().map_err(|e| AppError::from_io(&e))?;
                return Err(AppError::internal("The native file preview timed out."));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut name = path
            .file_name()
            .ok_or_else(|| AppError::invalid_input("Invalid file name."))?
            .to_os_string();
        name.push(".png");
        let generated = output.path().join(name);
        let file = match std::fs::File::open(generated) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(AppError::from_io(&error)),
        };
        if file.metadata().map_err(|e| AppError::from_io(&e))?.len() > 10 * 1024 * 1024 {
            return Err(AppError::internal("The native file preview was too large."));
        }
        decode_image(BufReader::new(file))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    Ok(None)
}

// ---------------------------------------------------------------- cache

/// Bump to ignore every entry written by an older version (different size,
/// format or rules).
const CACHE_FORMAT: u32 = 1;
/// Entry body for "this file has no preview".
const NO_PREVIEW: &str = "none";
/// Entry body prefix for "this file can't be decoded" (`E_INVALID_INPUT`,
/// the same for every attempt until the file changes).
const UNREADABLE: &str = "invalid:";
/// Every complete entry ends with this; anything else is ignored (a torn
/// write after a crash).
const END: char = '\n';
/// Prune when the folder holds more than this many entries or bytes...
pub const CACHE_MAX_ENTRIES: usize = 4_000;
pub const CACHE_MAX_BYTES: u64 = 200 * 1024 * 1024;
/// (...down to 75% of both, oldest entries first.)
/// Hits refresh an entry's modification time (so pruning drops the least
/// recently used) at most this often.
const TOUCH_AFTER: Duration = Duration::from_secs(24 * 3600);

/// Finished previews on disk, one small text file per file version:
/// `<blake3 hex>.txt` holding the `data:` URI, [`NO_PREVIEW`] or
/// [`UNREADABLE`]. The key covers the format version, the absolute path, the
/// size and the modification time, so a changed file is a miss and its old
/// entry ages out. Every failure to read or write the cache falls back to
/// generating the preview; it never fails a request.
#[derive(Debug, Clone)]
pub struct ThumbnailCache {
    dir: PathBuf,
}

impl ThumbnailCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn entry(&self, path: &Path, metadata: &std::fs::Metadata, try_image: bool) -> PathBuf {
        let mut h = blake3::Hasher::new();
        h.update(&CACHE_FORMAT.to_le_bytes());
        h.update(&[u8::from(try_image)]);
        h.update(path.as_os_str().as_encoded_bytes());
        h.update(&[0]);
        h.update(&metadata.len().to_le_bytes());
        match metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        {
            Some(d) => {
                h.update(&[1]);
                h.update(&d.as_nanos().to_le_bytes());
            }
            None => {
                h.update(&[0]);
            }
        }
        self.dir.join(format!("{}.txt", h.finalize().to_hex()))
    }

    /// The cached answer, or `None` on a miss or any problem with the entry.
    fn read(&self, entry: &Path) -> Option<AppResult<Option<String>>> {
        let mut text = std::fs::read_to_string(entry).ok()?;
        if !text.ends_with(END) {
            return None;
        }
        text.pop();
        let hit = if text.starts_with("data:image/") {
            Ok(Some(text))
        } else if text == NO_PREVIEW {
            Ok(None)
        } else {
            Err(AppError::invalid_input(text.strip_prefix(UNREADABLE)?))
        };
        touch_if_stale(entry);
        Some(hit)
    }

    /// Save `result` (best effort). Errors other than "can't be decoded" may
    /// be temporary (file in use, Quick Look timed out) and aren't saved.
    fn write(&self, entry: &Path, result: &AppResult<Option<String>>) {
        let body: std::borrow::Cow<'_, str> = match result {
            Ok(Some(uri)) => uri.into(),
            Ok(None) => NO_PREVIEW.into(),
            Err(e) if e.code == ErrorCode::InvalidInput => {
                format!("{UNREADABLE}{}", e.message).into()
            }
            Err(_) => return,
        };
        if let Err(e) = write_atomic(&self.dir, entry, &body) {
            tracing::debug!(error = %e, "thumbnail cache write failed");
        }
    }

    /// [`Self::prune_to`] with the standard limits.
    pub fn prune(&self) -> usize {
        self.prune_to(CACHE_MAX_ENTRIES, CACHE_MAX_BYTES)
    }

    /// If the folder holds more than `max_entries` entries or `max_bytes`,
    /// delete the least recently written or used entries until both are at
    /// 75% of their limit. Also removes leftover temporary files. Returns how
    /// many entries were deleted.
    pub fn prune_to(&self, max_entries: usize, max_bytes: u64) -> usize {
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        let now = SystemTime::now();
        let mut entries = Vec::new();
        let mut bytes = 0u64;
        for item in dir.flatten() {
            let path = item.path();
            let Ok(meta) = item.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            match path.extension().and_then(|e| e.to_str()) {
                Some("txt") => {
                    bytes += meta.len();
                    entries.push((modified, meta.len(), path));
                }
                // Left by a crash mid-write.
                Some("tmp")
                    if now.duration_since(modified).unwrap_or_default()
                        > Duration::from_secs(3600) =>
                {
                    // SAFE: removes a half-written file left in FilePorter's own thumbnail cache
                    let _ = std::fs::remove_file(&path);
                }
                _ => {}
            }
        }
        if entries.len() <= max_entries && bytes <= max_bytes {
            return 0;
        }
        let keep_entries = max_entries / 4 * 3;
        let keep_bytes = max_bytes / 4 * 3;
        entries.sort_by_key(|(modified, _, _)| *modified);
        let mut count = entries.len();
        let mut deleted = 0;
        for (_, len, path) in entries {
            if count <= keep_entries && bytes <= keep_bytes {
                break;
            }
            // SAFE: evicts old entries from FilePorter's own thumbnail cache folder
            if std::fs::remove_file(&path).is_ok() {
                deleted += 1;
            }
            count -= 1;
            bytes = bytes.saturating_sub(len);
        }
        if deleted > 0 {
            tracing::info!(deleted, "old thumbnails removed from the cache");
        }
        deleted
    }
}

fn touch_if_stale(entry: &Path) {
    let stale = std::fs::metadata(entry)
        .and_then(|m| m.modified())
        .is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() > TOUCH_AFTER);
    if stale {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(entry) {
            let _ = f.set_modified(SystemTime::now());
        }
    }
}

/// Write `body` + [`END`] to `entry` via a temporary file in `dir` and a
/// rename, so readers never see a partial entry.
fn write_atomic(dir: &Path, entry: &Path, body: &str) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        "{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.write_all(&[END as u8])?;
        drop(f);
        // SAFE: finishes an atomic write of FilePorter's own thumbnail cache entry
        std::fs::rename(&tmp, entry)
    })();
    if written.is_err() {
        // SAFE: removes the temporary thumbnail file this write created
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_core::ErrorCode;

    #[test]
    fn image_preview_is_bounded_and_handles_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        image::RgbImage::from_pixel(800, 600, image::Rgb([20, 80, 140]))
            .save(dir.path().join("photo.png"))
            .unwrap();
        let preview = image(dir.path(), "photo.png").unwrap().unwrap();
        let bytes = STANDARD
            .decode(preview.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        let thumbnail = image::load_from_memory(&bytes).unwrap();
        assert!(thumbnail.width() <= 512 && thumbnail.height() <= 512);

        std::fs::write(dir.path().join("bad.png"), b"\x89PNG\r\n\x1a\nbroken").unwrap();
        assert_eq!(
            image(dir.path(), "bad.png").unwrap_err().code,
            ErrorCode::InvalidInput
        );
        std::fs::write(dir.path().join("unsupported.png"), b"not an image").unwrap();
        assert!(image(dir.path(), "unsupported.png").unwrap().is_none());
        std::fs::File::create(dir.path().join("large.png"))
            .unwrap()
            .set_len(20 * 1024 * 1024 + 1)
            .unwrap();
        assert!(image(dir.path(), "large.png").unwrap().is_none());
        assert_eq!(
            image(dir.path(), "../photo.png").unwrap_err().code,
            ErrorCode::PathNotAllowed
        );
    }

    fn generated() -> u32 {
        GENERATED.with(|g| g.get())
    }

    fn set_mtime(path: &Path, t: SystemTime) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    #[test]
    fn cache_serves_unchanged_files_and_regenerates_changed_ones() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = ThumbnailCache::new(cache_dir.path().join("thumbnails"));
        let root = dir.path();
        let photo = root.join("photo.png");
        image::RgbImage::from_pixel(800, 600, image::Rgb([20, 80, 140]))
            .save(&photo)
            .unwrap();
        let get = |rel: &str| cached(Some(&cache), root, rel, has_image_extension(rel));

        let start = generated();
        let first = get("photo.png").unwrap().unwrap();
        assert_eq!(generated(), start + 1);
        // Same file, unchanged: from the cache, identical.
        assert_eq!(get("photo.png").unwrap().unwrap(), first);
        assert_eq!(generated(), start + 1);
        let entries = || {
            std::fs::read_dir(cache.dir())
                .unwrap()
                .filter(|e| e.as_ref().unwrap().path().extension().unwrap() == "txt")
                .count()
        };
        assert_eq!(entries(), 1);

        // Different content and size: regenerated.
        image::RgbImage::from_fn(640, 480, |x, y| image::Rgb([x as u8, y as u8, 7]))
            .save(&photo)
            .unwrap();
        let second = get("photo.png").unwrap().unwrap();
        assert_ne!(second, first);
        assert_eq!(generated(), start + 2);
        // Only the modification time changed: regenerated too.
        set_mtime(&photo, SystemTime::now() - Duration::from_secs(3600));
        get("photo.png").unwrap().unwrap();
        assert_eq!(generated(), start + 3);
        get("photo.png").unwrap().unwrap();
        assert_eq!(generated(), start + 3);

        // "No preview" and "can't be decoded" are remembered as well.
        std::fs::write(root.join("notes.txt"), "text").unwrap();
        assert!(get("notes.txt").unwrap().is_none());
        assert!(get("notes.txt").unwrap().is_none());
        assert_eq!(generated(), start + 4);
        std::fs::write(root.join("bad.png"), b"\x89PNG\r\n\x1a\nbroken").unwrap();
        assert_eq!(get("bad.png").unwrap_err().code, ErrorCode::InvalidInput);
        let again = get("bad.png").unwrap_err();
        assert_eq!(again.code, ErrorCode::InvalidInput);
        assert_eq!(again.message, "This image could not be previewed.");
        assert_eq!(generated(), start + 5);

        // A damaged entry is ignored and rewritten.
        for e in std::fs::read_dir(cache.dir()).unwrap() {
            std::fs::write(e.unwrap().path(), "data:image/png;base64,trunc").unwrap();
        }
        let third = get("photo.png").unwrap().unwrap();
        assert_eq!(generated(), start + 6);
        assert_eq!(get("photo.png").unwrap().unwrap(), third);
        assert_eq!(generated(), start + 6);

        // Path checks still run on a hit.
        assert_eq!(
            get("../photo.png").unwrap_err().code,
            ErrorCode::PathNotAllowed
        );
        std::fs::remove_file(&photo).unwrap();
        assert_eq!(get("photo.png").unwrap_err().code, ErrorCode::PathNotFound);
    }

    #[test]
    fn cache_that_cannot_be_written_still_gives_previews() {
        let dir = tempfile::tempdir().unwrap();
        image::RgbImage::from_pixel(64, 64, image::Rgb([1, 2, 3]))
            .save(dir.path().join("a.png"))
            .unwrap();
        // The cache "folder" is a file: every read and write fails.
        let blocker = dir.path().join("not-a-folder");
        std::fs::write(&blocker, "x").unwrap();
        let cache = ThumbnailCache::new(&blocker);
        let start = generated();
        for _ in 0..2 {
            assert!(cached(Some(&cache), dir.path(), "a.png", true)
                .unwrap()
                .is_some());
        }
        assert_eq!(generated(), start + 2);
    }

    #[test]
    fn prune_drops_the_oldest_entries_down_to_three_quarters() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ThumbnailCache::new(dir.path());
        let now = SystemTime::now();
        for i in 0..10u64 {
            let p = dir.path().join(format!("{i:02}.txt"));
            std::fs::write(&p, "none\n").unwrap();
            set_mtime(&p, now - Duration::from_secs(1000 - i * 10));
        }
        let old_tmp = dir.path().join("1-1.tmp");
        std::fs::write(&old_tmp, "partial").unwrap();
        set_mtime(&old_tmp, now - Duration::from_secs(7200));
        assert_eq!(cache.prune_to(10, u64::MAX), 0, "within the limits");
        assert!(!old_tmp.exists(), "leftover temporary file removed");
        assert_eq!(cache.prune_to(8, u64::MAX), 4);
        let mut left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["04.txt", "05.txt", "06.txt", "07.txt", "08.txt", "09.txt"]
        );
        // By size: 6 entries of 5 bytes, limit 20 -> keep 15 bytes (3).
        assert_eq!(cache.prune_to(100, 20), 3);
    }

    /// Cold vs cached timings for large photos. Run with
    /// `cargo test -p fp-fs --release thumbnail_cache_bench -- --ignored --nocapture`
    /// (`FP_BENCH_IMAGES`, `FP_BENCH_W`, `FP_BENCH_H` change the set).
    #[test]
    #[ignore]
    fn thumbnail_cache_bench() {
        let env = |k: &str, d: u32| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(d)
        };
        let (n, w, h) = (
            env("FP_BENCH_IMAGES", 40),
            env("FP_BENCH_W", 4000),
            env("FP_BENCH_H", 3000),
        );
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = ThumbnailCache::new(cache_dir.path());
        let mut names = Vec::new();
        let made = std::time::Instant::now();
        for i in 0..n {
            let img = image::RgbImage::from_fn(w, h, |x, y| {
                image::Rgb([(x / 16 + i) as u8, (y / 16) as u8, ((x ^ y) / 32) as u8])
            });
            let name = if i % 2 == 0 {
                format!("photo{i}.jpg")
            } else {
                format!("photo{i}.png")
            };
            img.save(dir.path().join(&name)).unwrap();
            names.push(name);
        }
        let source_bytes: u64 = names
            .iter()
            .map(|n| std::fs::metadata(dir.path().join(n)).unwrap().len())
            .sum();
        eprintln!(
            "made {n} images {w}x{h} ({:.1} MB) in {:?}",
            source_bytes as f64 / 1e6,
            made.elapsed()
        );
        let run = |label: &str, cache: Option<&ThumbnailCache>| {
            let t = std::time::Instant::now();
            for name in &names {
                assert!(cached(cache, dir.path(), name, true).unwrap().is_some());
            }
            let e = t.elapsed();
            eprintln!(
                "{label}: {e:?} total, {:.2} ms per thumbnail",
                e.as_secs_f64() * 1000.0 / f64::from(n)
            );
        };
        run("no cache", None);
        run("cold (generate + save)", Some(&cache));
        run("cached", Some(&cache));
        run("cached again", Some(&cache));
        let cache_bytes: u64 = std::fs::read_dir(cache.dir())
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        eprintln!("cache: {:.1} KB for {n} entries", cache_bytes as f64 / 1e3);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_preview_renders_pdf_and_rejects_unsupported_files() {
        let dir = tempfile::tempdir().unwrap();
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R >>",
            "<< /Length 27 >>\nstream\n0 0 1 rg 20 20 150 150 re f\nendstream",
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, object));
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 5\n0000000000 65535 f \n");
        for offset in offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        ));
        std::fs::write(dir.path().join("page.pdf"), pdf).unwrap();
        let preview = native(dir.path(), "page.pdf").unwrap().unwrap();
        let bytes = STANDARD
            .decode(preview.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        let image = image::load_from_memory(&bytes).unwrap();
        assert!(image.width() <= 512 && image.height() <= 512);
        assert!(image
            .to_rgb8()
            .pixels()
            .any(|pixel| pixel[2] > 200 && pixel[0] < 80 && pixel[1] < 80));
        std::fs::write(dir.path().join("notes.txt"), "text").unwrap();
        assert!(native(dir.path(), "notes.txt").unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn image_preview_never_follows_symlinks_outside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        image::RgbImage::from_pixel(1, 1, image::Rgb([0, 0, 0]))
            .save(outside.path().join("photo.png"))
            .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("photo.png"),
            dir.path().join("link.png"),
        )
        .unwrap();
        assert!(image(dir.path(), "link.png").unwrap().is_none());
        std::os::unix::fs::symlink(outside.path(), dir.path().join("outside")).unwrap();
        assert_eq!(
            image(dir.path(), "outside/photo.png").unwrap_err().code,
            ErrorCode::PathNotAllowed
        );
    }
}
