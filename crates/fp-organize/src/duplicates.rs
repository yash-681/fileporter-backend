//! Duplicate detection (size → first 64 KB → full BLAKE3) and plans that
//! remove duplicates while always keeping at least one copy. Recovery bytes
//! are estimates based on filesystem-reported allocation; unobserved hard
//! links are excluded, but APFS clone-shared extents aren't measurable here.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fp_core::dto::{
    ActionKind, ConflictPolicy, ContextCount, CopyContext, DuplicateAction, DuplicateExclusions,
    DuplicateGroup, DuplicateGroupRef, DuplicateScope, DuplicatesListRequest, DuplicatesPage,
    DuplicatesPreviewRequest, KeepPolicy, OperationStatus, PlanKind, DUPLICATE_GROUP_FILES,
    DUPLICATE_MIN_SIZE,
};
use fp_core::events::{self as ev, emit, EventSink, OpCompleted, OpPhase, OpProgress};
use fp_core::text::BIN;
use fp_core::AppError;
use fp_core::ErrorCode;
use fp_fs::hash::{empty_hash, hash_file_buf, BUF, PARTIAL};
use fp_store::dupes::{DupGroupRow, KeepOrder, ALL_SET};
use fp_store::files::FileRecord;
use fp_store::Store;
use tokio_util::sync::CancellationToken;

use crate::context::{confidence_from, context_from, context_str};
use crate::dupsets::{ensure_groups, resolve, SetSpec};
use crate::plan::{completed_scan, Builder, StoredPlan};

fn progress(sink: &dyn EventSink, op: &str, done: u32, total: u32, bytes: u64, bytes_total: u64) {
    emit(
        sink,
        ev::OP_PROGRESS,
        &OpProgress {
            operation_id: op.to_string(),
            phase: OpPhase::Hashing,
            completed: done,
            total: Some(total),
            bytes_done: Some(bytes),
            bytes_total: Some(bytes_total),
        },
    );
}

/// Hash the scan's same-size files and record content hashes. Blocking.
/// Not a file change, so it isn't listed in History.
pub fn find(
    store: &Store,
    sink: &dyn EventSink,
    op: &str,
    scan_id: &str,
    token: &CancellationToken,
) -> OpCompleted {
    find_scoped(
        store,
        sink,
        op,
        scan_id,
        DuplicateScope::Scan,
        &DuplicateExclusions::default(),
        token,
    )
}

/// [`find`] in a scope, then build the groups with these exclusions so the
/// first page is fast. `allFolders` hashes files whose size matches a file
/// in any granted folder's latest scan.
pub fn find_scoped(
    store: &Store,
    sink: &dyn EventSink,
    op: &str,
    scan_id: &str,
    scope: DuplicateScope,
    ex: &DuplicateExclusions,
    token: &CancellationToken,
) -> OpCompleted {
    let result = run_find(store, sink, op, scan_id, scope, ex, token);
    let done = match result {
        Ok(((groups, freeable, protected), skipped, cancelled)) => {
            let mut detail = if cancelled {
                "Duplicate check cancelled. Results from the last finished check are kept."
                    .to_string()
            } else if groups == 0 {
                "No duplicates found.".to_string()
            } else {
                let mut d = format!(
                    "Found {groups} group{} of duplicates. About {} may be recoverable (estimate; APFS clone-shared extents aren't measured).",
                    if groups == 1 { "" } else { "s" },
                    human_bytes(freeable)
                );
                if protected > 0 {
                    d.push_str(&format!(
                        " {protected} of them are inside code projects or dependency folders."
                    ));
                }
                d
            };
            if skipped > 0 {
                detail.push_str(&format!(
                    " {skipped} file{} couldn't be read or changed since the scan.",
                    if skipped == 1 { "" } else { "s" }
                ));
            }
            OpCompleted {
                operation_id: op.to_string(),
                status: if cancelled {
                    OperationStatus::Cancelled
                } else {
                    OperationStatus::Completed
                },
                succeeded: groups,
                failed: 0,
                skipped,
                detail,
                error: None,
            }
        }
        Err(e) => OpCompleted {
            operation_id: op.to_string(),
            status: OperationStatus::Failed,
            succeeded: 0,
            failed: 0,
            skipped: 0,
            detail: e.message.clone(),
            error: Some(e),
        },
    };
    tracing::info!(operation = op, status = ?done.status, groups = done.succeeded, "duplicate check finished");
    emit(sink, ev::OP_COMPLETED, &done);
    done
}

fn human_bytes(b: u64) -> String {
    match b {
        b if b < 1_000 => format!("{b} B"),
        b if b < 1_000_000 => format!("{:.0} KB", b as f64 / 1e3),
        b if b < 1_000_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b => format!("{:.2} GB", b as f64 / 1e9),
    }
}

/// Unchanged since the scan (same size and modified time)? One `lstat`.
fn fresh(f: &FileRecord) -> bool {
    let Ok(m) = std::fs::symlink_metadata(f.abs_path()) else {
        return false;
    };
    m.is_file()
        && m.len() == f.item.size_bytes
        && (f.item.modified_at.is_none()
            || m.modified().ok().map(fp_core::time::to_rfc3339) == f.item.modified_at)
}

/// Files loaded from the database at a time. Candidates are processed a few
/// sizes at a time so memory stays flat however large the scan is.
const CHUNK_FILES: u32 = 2000;

/// How often progress is reported while files are being read.
const TICK: Duration = Duration::from_millis(100);

/// Threads reading files at once: enough to hide per-file open latency
/// (antivirus scanning on Windows, network folders) without flooding a
/// spinning disk.
fn workers() -> usize {
    std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(2, 8)
}

/// Progress shared by the reading threads.
#[derive(Default)]
struct Counters {
    skipped: AtomicU32,
    /// Files whose outcome is known (hashed as far as needed, or skipped).
    done: AtomicU32,
    bytes: AtomicU64,
    bytes_total: AtomicU64,
}

impl Counters {
    fn count(&self) {
        self.done.fetch_add(1, Relaxed);
    }
    /// Changed since the scan or unreadable: counted as skipped.
    fn skip(&self) {
        self.skipped.fetch_add(1, Relaxed);
        self.done.fetch_add(1, Relaxed);
    }
}

struct Hasher<'a> {
    token: &'a CancellationToken,
    sink: &'a dyn EventSink,
    op: &'a str,
    total: u32,
    c: Counters,
    last: Cell<Instant>,
    /// Hash results waiting to be written (one transaction per chunk).
    out: Vec<(String, Option<String>, Option<String>)>,
}

/// `Err(())` means cancelled.
type Step<T> = Result<T, ()>;

/// Hex digits of the first-64-KB hash that are stored. It only picks which
/// files get a full hash (a rare prefix collision costs one extra read);
/// duplicates are always decided by the full hash.
const PARTIAL_DIGITS: usize = 16;

/// What stage 1 found out about one file.
enum First {
    /// Changed since the scan, or unreadable: recorded with no hashes.
    Skipped,
    /// Hashes carried over from the previous check (nothing read).
    Known {
        partial: String,
        full: Option<String>,
    },
    /// Hash of the first 64 KB (the whole file when smaller), computed now.
    Hashed(String),
}

/// A file in a size group, with what is known about its content.
struct Item {
    /// Index into the chunk's work list.
    at: usize,
    partial: String,
    full: Option<String>,
    /// Hashes computed now that need writing back.
    dirty: bool,
}

/// Run `work` for every index in `0..n` on a few threads while the calling
/// thread reports progress. Results come back by index; `None` where the
/// check was cancelled first (`work` returns `None` when cancelled mid-file).
/// Each thread gets its own read buffer of `buf_len` bytes.
fn par_map<T: Send>(
    token: &CancellationToken,
    n: usize,
    buf_len: usize,
    on_tick: &dyn Fn(),
    work: &(dyn Fn(usize, &mut [u8]) -> Option<T> + Sync),
) -> Vec<Option<T>> {
    let mut res: Vec<Option<T>> = std::iter::repeat_with(|| None).take(n).collect();
    if n == 0 {
        return res;
    }
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<Vec<(usize, T)>>();
    std::thread::scope(|s| {
        for _ in 0..workers().min(n) {
            let (tx, next) = (tx.clone(), &next);
            s.spawn(move || {
                let mut buf = vec![0u8; buf_len];
                let mut got = Vec::new();
                while !token.is_cancelled() {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= n {
                        break;
                    }
                    match work(i, &mut buf) {
                        Some(v) => got.push((i, v)),
                        None => break,
                    }
                }
                let _ = tx.send(got);
            });
        }
        drop(tx);
        loop {
            match rx.recv_timeout(TICK) {
                Ok(got) => {
                    for (i, v) in got {
                        res[i] = Some(v);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            on_tick();
        }
    });
    res
}

impl Hasher<'_> {
    /// Report progress, at most every [`TICK`] unless `force`d. Calling
    /// thread only, so events stay in order and never go backwards.
    fn tick(&self, force: bool) {
        if !force && self.last.get().elapsed() < TICK {
            return;
        }
        self.last.set(Instant::now());
        progress(
            self.sink,
            self.op,
            self.c.done.load(Relaxed).min(self.total),
            self.total,
            self.c.bytes.load(Relaxed),
            self.c.bytes_total.load(Relaxed),
        );
    }
}

/// Stage 1 for one file, on a worker thread. `None` means cancelled.
fn first(
    c: &Counters,
    token: &CancellationToken,
    size: u64,
    f: &FileRecord,
    buf: &mut [u8],
) -> Option<First> {
    let first = size.min(PARTIAL);
    if !fresh(f) {
        c.bytes_total.fetch_sub(first, Relaxed);
        c.skip();
        return Some(First::Skipped);
    }
    let small_known = (size <= PARTIAL).then(|| f.content_hash.clone()).flatten();
    let known = f.partial_hash.clone().or_else(|| {
        small_known
            .as_ref()
            .map(|h| h[..PARTIAL_DIGITS.min(h.len())].to_string())
    });
    if let Some(partial) = known {
        c.bytes_total.fetch_sub(first, Relaxed);
        let full = f.content_hash.clone();
        if full.is_some() {
            c.count(); // nothing more to read
        }
        return Some(First::Known { partial, full });
    }
    if size == 0 {
        // Nothing to read: don't open it (antivirus scans every open).
        c.count();
        return Some(First::Hashed(empty_hash()));
    }
    match read(c, token, f, Some(PARTIAL), size.min(PARTIAL), buf)? {
        Some(h) => {
            if size <= PARTIAL {
                c.count(); // that was the whole file
            }
            Some(First::Hashed(h))
        }
        None => Some(First::Skipped),
    }
}

/// Full hash of one file, on a worker thread. `None` means cancelled,
/// `Some(None)` unreadable.
fn full(
    c: &Counters,
    token: &CancellationToken,
    f: &FileRecord,
    buf: &mut [u8],
) -> Option<Option<String>> {
    let h = read(c, token, f, None, f.item.size_bytes, buf)?;
    if h.is_some() {
        c.count();
    }
    Some(h)
}

/// Hash `f` (up to `limit` bytes, `expect` of them counted in the bytes
/// total). `None` means cancelled, `Some(None)` unreadable: counted as
/// skipped and its unread bytes taken off the total.
fn read(
    c: &Counters,
    token: &CancellationToken,
    f: &FileRecord,
    limit: Option<u64>,
    expect: u64,
    buf: &mut [u8],
) -> Option<Option<String>> {
    let mut got = 0;
    let r = hash_file_buf(
        &f.abs_path(),
        limit,
        buf,
        &|| token.is_cancelled(),
        &mut |n| {
            got += n;
            c.bytes.fetch_add(n, Relaxed);
        },
    );
    match r {
        Ok(h) => Some(Some(h)),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => None,
        Err(_) => {
            c.bytes_total.fetch_sub(expect.saturating_sub(got), Relaxed);
            c.skip();
            Some(None)
        }
    }
}

impl Hasher<'_> {
    /// The size groups of one chunk (each two or more files of one size).
    /// Stage 1: hash of the first 64 KB (the whole file when smaller), for
    /// every file of the chunk in parallel. Stage 2: full hash, in parallel,
    /// only for files whose first 64 KB matches another file's of the same
    /// size. Hashes carried over from the previous scan (unchanged files)
    /// are reused without reading. Whatever was hashed is queued in `out`,
    /// even when cancelled.
    fn chunk(&mut self, groups: &[(u64, &[FileRecord])]) -> Step<()> {
        let files: Vec<(u64, &FileRecord)> = groups
            .iter()
            .flat_map(|(size, g)| g.iter().map(move |f| (*size, f)))
            .collect();
        let (this, c, token) = (&*self, &self.c, self.token);
        let firsts = par_map(
            token,
            files.len(),
            PARTIAL as usize,
            &|| this.tick(false),
            &|i, buf| first(c, token, files[i].0, files[i].1, buf),
        );
        let mut cancelled = self.token.is_cancelled() || firsts.iter().any(Option::is_none);

        // Items of each group, sorted by partial hash, group after group.
        let mut items: Vec<Item> = Vec::with_capacity(files.len());
        let mut ranges = Vec::with_capacity(groups.len());
        for (at, r) in firsts.into_iter().enumerate() {
            let size = files[at].0;
            if at == 0 || size != files[at - 1].0 {
                ranges.push(items.len()..items.len());
            }
            let (partial, full, dirty) = match r {
                None => continue, // cancelled before this file
                Some(First::Skipped) => {
                    self.out.push((files[at].1.item.id.clone(), None, None));
                    continue;
                }
                Some(First::Known { partial, full }) => (partial, full, false),
                // Up to 64 KB, the first-64-KB hash is the whole file's hash.
                Some(First::Hashed(h)) => (
                    h[..PARTIAL_DIGITS].to_string(),
                    (size <= PARTIAL).then_some(h),
                    true,
                ),
            };
            items.push(Item {
                at,
                partial,
                full,
                dirty,
            });
            ranges.last_mut().expect("range started").end = items.len();
        }

        // Which files need a full hash.
        let mut need: Vec<usize> = Vec::new();
        if !cancelled {
            for r in &ranges {
                let group = &mut items[r.clone()];
                group.sort_by(|a, b| a.partial.cmp(&b.partial));
                let mut start = r.start;
                for same in group.chunk_by(|a, b| a.partial == b.partial) {
                    for (k, it) in same.iter().enumerate() {
                        if it.full.is_some() {
                            continue; // already counted in stage 1
                        }
                        if same.len() > 1 {
                            self.c.bytes_total.fetch_add(files[it.at].0, Relaxed);
                            need.push(start + k);
                        } else {
                            self.c.count(); // unique first 64 KB: not a duplicate
                        }
                    }
                    start += same.len();
                }
            }
        }

        let (this, c, items_ref) = (&*self, &self.c, &items);
        let fulls = par_map(token, need.len(), BUF, &|| this.tick(false), &|j, buf| {
            full(c, token, files[items_ref[need[j]].at].1, buf)
        });
        for (j, r) in fulls.into_iter().enumerate() {
            let it = &mut items[need[j]];
            match r {
                None => cancelled = true, // keep the first-64-KB hash
                Some(Some(h)) => {
                    it.full = Some(h);
                    it.dirty = true;
                }
                Some(None) => {
                    it.dirty = false;
                    self.out.push((files[it.at].1.item.id.clone(), None, None));
                }
            }
        }
        for it in items.iter().filter(|it| it.dirty) {
            self.out.push((
                files[it.at].1.item.id.clone(),
                Some(it.partial.clone()),
                it.full.clone(),
            ));
        }
        if cancelled || self.token.is_cancelled() {
            return Err(());
        }
        Ok(())
    }
}

/// ((groups, freeable bytes, groups in projects/dependencies), skipped,
/// cancelled)
type FindResult = ((u32, u64, u32), u32, bool);

fn run_find(
    store: &Store,
    sink: &dyn EventSink,
    op: &str,
    scan_id: &str,
    scope: DuplicateScope,
    ex: &DuplicateExclusions,
    token: &CancellationToken,
) -> Result<FindResult, AppError> {
    let spec = resolve(store, scan_id, scope)?;
    let scan_ids = spec.scan_ids();
    let sizes = store.dup_sizes_in(&scan_ids)?;
    let mut h = Hasher {
        token,
        sink,
        op,
        total: sizes.iter().map(|(_, n)| n).sum(),
        c: Counters::default(),
        last: Cell::new(Instant::now()),
        out: Vec::new(),
    };
    h.c.bytes_total.store(
        sizes.iter().map(|(s, n)| s.min(&PARTIAL) * *n as u64).sum(),
        Relaxed,
    );
    h.tick(true);

    let mut i = 0;
    while i < sizes.len() {
        // The next few sizes, about CHUNK_FILES files in all.
        let start = i;
        let mut n = 0;
        while i < sizes.len() && (i == start || n + sizes[i].1 <= CHUNK_FILES) {
            n += sizes[i].1;
            i += 1;
        }
        let wanted = &sizes[start..i];
        let rows =
            store.dup_candidates_between_in(&scan_ids, wanted[0].0, wanted[wanted.len() - 1].0)?;
        let groups: Vec<(u64, &[FileRecord])> = rows
            .chunk_by(|a, b| a.item.size_bytes == b.item.size_bytes)
            .map(|g| (g[0].item.size_bytes, g))
            .filter(|(size, g)| g.len() > 1 && wanted.binary_search_by_key(size, |w| w.0).is_ok())
            .collect();
        let cancelled = h.chunk(&groups).is_err();
        h.tick(false);
        // Keep what was hashed even when cancelled: the next check reuses it.
        store.files_set_hashes(&std::mem::take(&mut h.out))?;
        if cancelled {
            h.tick(true);
            return Ok(((0, 0, 0), h.c.skipped.load(Relaxed), true));
        }
    }
    // Every candidate has been accounted for.
    h.c.done.fetch_max(h.total, Relaxed);
    h.tick(true);
    // Every scan's own candidates were part of this check.
    for id in &scan_ids {
        store.scan_mark_dupes_checked(id)?;
    }
    if scope == DuplicateScope::AllFolders {
        store.dup_check_set(ALL_SET, &joined(&scan_ids))?;
    }
    ensure_groups(store, &spec, ex)?;
    let (mut groups, mut freeable, mut protected) = (0, 0, 0);
    for (ctx, r) in store.dup_group_summary(&spec.key, 0)? {
        groups += r.groups;
        freeable += r.bytes;
        if ctx != "user" {
            protected += r.groups;
        }
    }
    Ok((
        (groups, freeable, protected),
        h.c.skipped.load(Relaxed),
        false,
    ))
}

fn joined(ids: &[String]) -> String {
    let mut v = ids.to_vec();
    v.sort();
    v.join(",")
}

fn group_dto(row: DupGroupRow, files: Vec<FileRecord>) -> DuplicateGroup {
    let confidence = confidence_from(&row.confidence);
    DuplicateGroup {
        group_id: row.group_id,
        content_hash: row.hash,
        size_bytes: row.size,
        recoverable_bytes: row.recoverable,
        suggested_keep_id: files[0].item.id.clone(),
        file_count: row.file_count,
        files: files.into_iter().map(|f| f.item).collect(),
        context: context_from(&row.context),
        confidence,
        reason: row.reason,
        preselect: confidence == fp_core::dto::DuplicateConfidence::Safe,
        kept: row.kept,
    }
}

const ALL_CONTEXTS: [CopyContext; 3] = [
    CopyContext::User,
    CopyContext::Project,
    CopyContext::Dependency,
];

/// `keepPolicy` as a store ordering. `inFolder` needs `keepFolderPath`:
/// relative to the requested scan's folder, or absolute inside a folder of
/// the set.
fn keep_order<'a>(
    spec: &'a SetSpec,
    req: &DuplicatesListRequest,
    rel_out: &'a mut String,
) -> Result<KeepOrder<'a>, AppError> {
    Ok(match req.keep_policy.unwrap_or_default() {
        KeepPolicy::Oldest => KeepOrder::Oldest,
        KeepPolicy::Newest => KeepOrder::Newest,
        KeepPolicy::ShortestPath => KeepOrder::ShortestPath,
        KeepPolicy::InFolder => {
            let bad = || {
                AppError::invalid_input(
                    "Choose a folder inside the scanned folder to keep copies in.",
                )
                .with_details(serde_json::json!({ "field": "keepFolderPath" }))
            };
            let raw = req.keep_folder_path.as_deref().map(str::trim).unwrap_or("");
            if raw.is_empty() {
                return Err(bad());
            }
            let p = Path::new(raw);
            let (scan_id, rel) = if p.is_absolute() {
                let canon = fp_fs::paths::resolve_lenient(p);
                spec.scans
                    .iter()
                    .filter(|(_, r)| fp_fs::paths::is_within(&canon, r))
                    .max_by_key(|(_, r)| r.as_os_str().len())
                    .map(|(s, r)| {
                        let rel = fp_fs::paths::strip_root(&canon, r)
                            .unwrap_or_default()
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        (s.id.as_str(), rel)
                    })
                    .ok_or_else(bad)?
            } else {
                let rel = raw.replace('\\', "/").trim_matches('/').to_string();
                if rel.split('/').any(|s| s == "..") {
                    return Err(bad());
                }
                (spec.scans[0].0.id.as_str(), rel)
            };
            *rel_out = rel;
            KeepOrder::InFolder {
                scan_id,
                rel: rel_out.as_str(),
            }
        }
    })
}

/// One page of duplicate groups from the last finished check, most space to
/// free first, with totals for the filtered groups. Each group lists at most
/// [`DUPLICATE_GROUP_FILES`] files (the suggested copy first). No
/// exclusions; the app uses [`page_with`].
pub fn page(store: &Store, req: &DuplicatesListRequest) -> Result<DuplicatesPage, AppError> {
    page_with(store, req, &DuplicateExclusions::default())
}

/// [`page`] with the user's exclusions.
pub fn page_with(
    store: &Store,
    req: &DuplicatesListRequest,
    ex: &DuplicateExclusions,
) -> Result<DuplicatesPage, AppError> {
    let scope = req.scope.unwrap_or_default();
    let spec = resolve(store, &req.scan_id, scope)?;
    let offset = fp_store::files::parse_cursor(req.page.cursor.as_deref())?;
    let limit = req
        .page
        .limit
        .unwrap_or(GROUPS_PAGE)
        .clamp(1, GROUPS_PAGE_MAX);
    let mut rel = String::new();
    let order = keep_order(&spec, req, &mut rel)?;
    ensure_groups(store, &spec, ex)?;

    let mut contexts: Vec<CopyContext> = req
        .contexts
        .clone()
        .unwrap_or_else(|| vec![CopyContext::User]);
    contexts.sort_by_key(|c| ALL_CONTEXTS.iter().position(|x| x == c));
    contexts.dedup();
    let ctx_strs: Vec<&str> = contexts.iter().map(|c| context_str(*c)).collect();
    let min = req.min_size_bytes.unwrap_or(DUPLICATE_MIN_SIZE);
    let include_kept = req.include_kept.unwrap_or(false);

    let (mut group_count, mut file_count, mut recoverable_bytes) = (0u32, 0u32, 0u64);
    let (mut kept_group_count, mut small_group_count) = (0u32, 0u32);
    let mut context_counts: Vec<ContextCount> = ALL_CONTEXTS
        .iter()
        .map(|c| ContextCount {
            context: *c,
            group_count: 0,
            file_count: 0,
            recoverable_bytes: 0,
        })
        .collect();
    for (ctx, r) in store.dup_group_summary(&spec.key, min)? {
        let chosen = ctx_strs.contains(&ctx.as_str());
        if r.kept {
            kept_group_count += r.groups;
        } else if let Some(c) = context_counts
            .iter_mut()
            .find(|c| context_str(c.context) == ctx)
        {
            c.group_count += r.groups;
            c.file_count += r.files;
            c.recoverable_bytes += r.bytes;
        }
        if !chosen || (r.kept && !include_kept) {
            continue;
        }
        if r.big {
            group_count += r.groups;
            file_count += r.files;
            recoverable_bytes += r.bytes;
        } else {
            small_group_count += r.groups;
        }
    }

    let rows = store.dup_group_rows(&spec.key, &ctx_strs, min, include_kept, offset, limit)?;
    let ids: Vec<String> = rows.iter().map(|r| r.group_id.clone()).collect();
    let files =
        store.dup_groups_members(&spec.key, &ids, order, Some(DUPLICATE_GROUP_FILES as u32))?;
    let mut items = Vec::with_capacity(rows.len());
    for (row, files) in rows.into_iter().zip(files) {
        if !files.is_empty() {
            items.push(group_dto(row, files));
        }
    }
    let next_cursor = (offset + limit < group_count).then(|| format!("o{}", offset + limit));
    Ok(DuplicatesPage {
        items,
        next_cursor,
        group_count,
        file_count,
        recoverable_bytes,
        checked: checked(store, &spec)?,
        context_counts,
        kept_group_count,
        small_group_count,
    })
}

/// Whether a duplicate check has finished for the set's scans.
pub(crate) fn checked(store: &Store, spec: &SetSpec) -> Result<bool, AppError> {
    Ok(match spec.scope {
        DuplicateScope::Scan => store.scan_dupes_checked(&spec.key)?,
        DuplicateScope::AllFolders => store
            .dup_check_get(ALL_SET)?
            .is_some_and(|(ids, _)| ids == joined(&spec.scan_ids())),
    })
}

/// Every duplicate group of a scan with every file, in page order, whatever
/// the context, size or kept flag, without exclusions. For tests and small
/// scans; the UI pages with [`page_with`].
pub fn list(store: &Store, scan_id: &str) -> Result<Vec<DuplicateGroup>, AppError> {
    let spec = resolve(store, scan_id, DuplicateScope::Scan)?;
    ensure_groups(store, &spec, &DuplicateExclusions::default())?;
    let ctx: Vec<&str> = ALL_CONTEXTS.iter().map(|c| context_str(*c)).collect();
    let mut out = Vec::new();
    for row in store.dup_group_rows(&spec.key, &ctx, 0, true, 0, u32::MAX)? {
        let files = store.dup_group_members(&spec.key, &row.group_id, KeepOrder::Oldest, None)?;
        if !files.is_empty() {
            out.push(group_dto(row, files));
        }
    }
    Ok(out)
}

const GROUPS_PAGE: u32 = 50;
const GROUPS_PAGE_MAX: u32 = 200;

/// Keep every copy of a group (`keep`), or stop keeping it. Remembered by
/// content hash and size, so the group stays kept after a rescan.
pub fn keep_group(store: &Store, req: &DuplicateGroupRef, keep: bool) -> Result<(), AppError> {
    completed_scan(store, &req.scan_id)?;
    let row = match store.dup_group_get(&req.scan_id, &req.group_id)? {
        Some(r) => Some(r),
        None => store.dup_group_get(ALL_SET, &req.group_id)?,
    };
    let row = row.ok_or_else(|| {
        AppError::new(
            ErrorCode::NotFound,
            "That duplicate group isn't listed any more. Check for duplicates again.",
        )
        .with_details(serde_json::json!({ "groupId": req.group_id }))
    })?;
    store.dup_kept_set(&row.hash, row.size, keep)?;
    Ok(())
}

/// Plan removing the chosen duplicates. Refuses a plan that would remove
/// every listed copy in a group, or files that aren't listed duplicates.
/// No exclusions; the app uses [`preview_with`].
pub fn preview(store: &Store, req: &DuplicatesPreviewRequest) -> Result<StoredPlan, AppError> {
    preview_with(store, req, &DuplicateExclusions::default())
}

/// [`preview`] with the user's exclusions (excluded files aren't in any
/// group, so they can't be chosen and don't count as kept copies).
pub fn preview_with(
    store: &Store,
    req: &DuplicatesPreviewRequest,
    ex: &DuplicateExclusions,
) -> Result<StoredPlan, AppError> {
    let spec = resolve(store, &req.scan_id, req.scope.unwrap_or_default())?;
    if req.file_ids.is_empty() {
        return Err(
            AppError::invalid_input("Choose at least one duplicate to remove.")
                .with_details(serde_json::json!({ "field": "fileIds" })),
        );
    }
    ensure_groups(store, &spec, ex)?;
    // Only the groups the chosen files belong to, not every group.
    let mut groups: Vec<(String, Vec<FileRecord>)> = Vec::new();
    for gid in store.dup_groups_of_files(&spec.key, &req.file_ids)? {
        let files = store.dup_group_members(&spec.key, &gid, KeepOrder::Oldest, None)?;
        if files.len() > 1 {
            groups.push((gid, files));
        }
    }
    let wanted: HashSet<&str> = req.file_ids.iter().map(String::as_str).collect();
    let known: HashSet<&str> = groups
        .iter()
        .flat_map(|(_, g)| g.iter())
        .map(|f| f.item.id.as_str())
        .collect();
    if let Some(bad) = req.file_ids.iter().find(|id| !known.contains(id.as_str())) {
        return Err(AppError::invalid_input(
            "Only files found as duplicates can be removed here. Run the duplicate check again.",
        )
        .with_details(serde_json::json!({ "fileId": bad })));
    }
    let (scan, root) = &spec.scans[0];
    let mut b = Builder::new(ConflictPolicy::KeepBoth);
    b.protect(store)?;
    let mut keepers = Vec::new();
    let mut folders = vec![scan.folder.id.clone()];
    let mut count = 0u32;
    let root_of = |f: &FileRecord| -> Result<(String, std::path::PathBuf), AppError> {
        spec.by_folder(&f.folder_id)
            .map(|(s, r)| (s.to_string(), r.clone()))
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::PlanStale,
                    "A folder in this group is no longer available. Check for duplicates again.",
                )
            })
    };
    for (gid, g) in &groups {
        let chosen: Vec<&FileRecord> = g
            .iter()
            .filter(|f| wanted.contains(f.item.id.as_str()))
            .collect();
        if chosen.is_empty() {
            continue;
        }
        if chosen.len() == g.len() {
            return Err(
                AppError::invalid_input("At least one copy in each group must be kept.")
                    .with_details(serde_json::json!({ "groupId": gid })),
            );
        }
        for f in g.iter().filter(|f| !wanted.contains(f.item.id.as_str())) {
            let (_, r) = root_of(f)?;
            keepers.push((fp_fs::scan::rel_to_path(&r, &f.rel_path), f.item.size_bytes));
        }
        for f in chosen {
            let (sid, r) = root_of(f)?;
            if sid != scan.id && !b.extra_scans.iter().any(|(s, _)| *s == sid) {
                b.extra_scans.push((sid, r.clone()));
                folders.push(f.folder_id.clone());
            }
            let src = fp_fs::scan::rel_to_path(&r, &f.rel_path);
            match req.action {
                DuplicateAction::Trash => {
                    if b.skip_protected(&src, None) {
                        continue;
                    }
                    b.add(f, ActionKind::Trash, src, None)
                }
                DuplicateAction::MoveToReview => {
                    let (review, grant) = crate::undo::review_destination(store, &r);
                    if let Some(id) = grant {
                        if !folders.contains(&id) {
                            folders.push(id);
                        }
                    }
                    let dst = review.join(&f.item.name);
                    if b.skip_protected(&src, Some(&dst)) {
                        continue;
                    }
                    b.add(f, ActionKind::Move, src, Some(dst));
                }
            }
            count += 1;
        }
    }
    // Kept copies in other folders must stay granted too.
    for (p, _) in &keepers {
        if let Some((s, _)) = spec
            .scans
            .iter()
            .find(|(_, r)| fp_fs::paths::is_within(p, r))
        {
            if !folders.contains(&s.folder.id) {
                folders.push(s.folder.id.clone());
            }
        }
    }
    let n = |n: u32| format!("{n} duplicate{}", if n == 1 { "" } else { "s" });
    let (title, verb) = match req.action {
        DuplicateAction::Trash => (
            format!("Move {} to {BIN}", n(count)),
            format!("moved to the {BIN}"),
        ),
        DuplicateAction::MoveToReview => (
            format!("Move {} to review folder", n(count)),
            "moved to the review folder".to_string(),
        ),
    };
    b.finish(
        store,
        PlanKind::Duplicates,
        title,
        &verb,
        folders,
        &req.scan_id,
        root.clone(),
        keepers,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_core::events::Recorder;
    use fp_store::scans::ScanCounts;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    struct Fx {
        _dir: tempfile::TempDir,
        store: Store,
        scan_id: String,
        /// Expected groups (file names) and files that should be skipped.
        want: BTreeSet<Vec<String>>,
        skipped: u32,
    }

    fn scan_into(store: &Store, root: &Path) -> String {
        let folder = store.folder_grant(root, "Test").unwrap();
        let scan_id = fp_core::ids::new_id("scan");
        store
            .scan_create(&scan_id, "op-scan", &folder.id, false)
            .unwrap();
        let mut found = vec![];
        fp_fs::scan(
            root,
            &Default::default(),
            &|| false,
            &mut |f| found.push(f),
            &mut |_| {},
        )
        .unwrap();
        store.files_insert(&scan_id, &found).unwrap();
        store
            .scan_complete(
                &scan_id,
                ScanCounts {
                    files: found.len() as u32,
                    folders: 0,
                    bytes: 0,
                    skipped: 0,
                    ..Default::default()
                },
            )
            .unwrap();
        scan_id
    }

    /// Duplicates of many sizes (more than one chunk), unique files,
    /// same-size files that differ in or after the first 64 KB, zero-byte
    /// files, a file changed since the scan and an unreadable one.
    fn mixed() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root: PathBuf = fp_fs::paths::canonicalize(dir.path()).unwrap();
        let mut want: Vec<Vec<String>> = Vec::new();
        let mut put = |name: String, body: &[u8], group: Option<usize>| {
            fs::write(root.join(&name), body).unwrap();
            if let Some(g) = group {
                if want.len() <= g {
                    want.resize(g + 1, vec![]);
                }
                want[g].push(name);
            }
        };
        let mut g = 0;
        // 2,100 tiny files: 700 groups of 3 over sizes 1 to 3 bytes.
        for i in 0..2100 {
            put(
                format!("m{i}"),
                (i % 700).to_string().as_bytes(),
                Some(g + i % 700),
            );
        }
        g += 700;
        // Groups of 2 to 4 copies, small and over 64 KB.
        for k in 0..30usize {
            let size = if k % 2 == 0 {
                5_000 + k * 7
            } else {
                70_000 + k * 1_000
            };
            for c in 0..2 + k % 3 {
                put(format!("g{k}-{c}"), &vec![k as u8 + 1; size], Some(g));
            }
            g += 1;
        }
        // Same size and first 64 KB, different after; plus one that differs
        // in its first byte.
        let x = vec![5u8; 100_000];
        let mut y = x.clone();
        y[99_999] = 6;
        let mut z = x.clone();
        z[0] = 7;
        put("nearA1".into(), &x, Some(g));
        put("nearA2".into(), &x, Some(g));
        put("nearB1".into(), &y, Some(g + 1));
        put("nearB2".into(), &y, Some(g + 1));
        put("head".into(), &z, None);
        g += 2;
        // Same size, different content; unique sizes; zero-byte files.
        put("s1".into(), b"abcdefgh", None);
        put("s2".into(), b"stuvwxyz", None);
        for i in 0..5 {
            put(format!("u{i}"), &vec![9u8; 200_000 + i], None);
        }
        for i in 0..3 {
            put(format!("zero{i}"), b"", None);
        }
        // Changed since the scan: left out of its group.
        for i in 0..3 {
            put(format!("chg{i}"), &[3u8; 777], (i < 2).then_some(g));
        }
        g += 1;
        // Unreadable (where permissions allow it).
        for i in 0..3 {
            put(format!("nr{i}"), &[4u8; 888], Some(g));
        }
        let store = Store::open_in_memory().unwrap();
        let scan_id = scan_into(&store, &root);

        let changed = root.join("chg2");
        fs::write(&changed, [8u8; 777]).unwrap();
        let t = std::time::SystemTime::now() - Duration::from_secs(86_400);
        fs::File::options()
            .write(true)
            .open(&changed)
            .unwrap()
            .set_modified(t)
            .unwrap();
        // Only the Unix block below adds to it.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut skipped = 1;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = root.join("nr2");
            fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::File::open(&p).is_err() {
                want[g].retain(|n| n != "nr2");
                skipped += 1;
            }
        }
        let want = want
            .into_iter()
            .map(|mut v| {
                v.sort();
                v
            })
            .collect();
        Fx {
            _dir: dir,
            store,
            scan_id,
            want,
            skipped,
        }
    }

    fn groups(fx: &Fx) -> BTreeSet<Vec<String>> {
        list(&fx.store, &fx.scan_id)
            .unwrap()
            .into_iter()
            .map(|g| {
                // Every member really has the group's content.
                for f in &g.files {
                    assert_eq!(f.size_bytes, g.size_bytes);
                }
                let mut v: Vec<String> = g.files.into_iter().map(|f| f.name).collect();
                v.sort();
                v
            })
            .collect()
    }

    #[test]
    fn parallel_hashing_finds_the_same_groups() {
        let fx = mixed();
        let rec = Recorder::default();
        let done = find(
            &fx.store,
            &rec,
            "op",
            &fx.scan_id,
            &CancellationToken::new(),
        );
        assert_eq!(done.status, OperationStatus::Completed, "{done:?}");
        assert_eq!(done.skipped, fx.skipped, "{}", done.detail);
        assert_eq!(done.succeeded as usize, fx.want.len());
        assert_eq!(groups(&fx), fx.want);
        // Again, reusing the stored hashes: same answer, nothing read.
        let rec = Recorder::default();
        let again = find(
            &fx.store,
            &rec,
            "op2",
            &fx.scan_id,
            &CancellationToken::new(),
        );
        assert_eq!(again.status, OperationStatus::Completed);
        assert_eq!(groups(&fx), fx.want);
        let last = rec.last(ev::OP_PROGRESS).unwrap();
        assert_eq!(last["bytesDone"], 0, "{last}");
    }

    #[test]
    fn progress_is_monotonic_and_ends_at_total() {
        let fx = mixed();
        let rec = Recorder::default();
        find(
            &fx.store,
            &rec,
            "op",
            &fx.scan_id,
            &CancellationToken::new(),
        );
        let events = rec.all(ev::OP_PROGRESS);
        assert!(events.len() >= 2);
        let total = events[0]["total"].as_u64().unwrap();
        assert!(total > 2000, "every candidate counted: {total}");
        let mut prev = 0;
        for e in &events {
            assert_eq!(e["total"].as_u64(), Some(total));
            let c = e["completed"].as_u64().unwrap();
            assert!(c >= prev, "went backwards: {prev} then {c}");
            assert!(c <= total);
            prev = c;
        }
        let last = events.last().unwrap();
        assert_eq!(last["completed"].as_u64(), Some(total));
        assert_eq!(last["bytesDone"], last["bytesTotal"], "{last}");
    }

    /// Cancels the check as soon as it reports that it has started.
    struct CancelOnProgress(CancellationToken, Recorder);
    impl EventSink for CancelOnProgress {
        fn emit_json(&self, event: &str, payload: serde_json::Value) {
            if event == ev::OP_PROGRESS {
                self.0.cancel();
            }
            self.1.emit_json(event, payload);
        }
    }

    #[test]
    fn cancelling_mid_check_returns_cancelled_then_a_rerun_finishes() {
        let fx = mixed();
        let token = CancellationToken::new();
        let sink = CancelOnProgress(token.clone(), Recorder::default());
        let done = find(&fx.store, &sink, "op", &fx.scan_id, &token);
        assert_eq!(done.status, OperationStatus::Cancelled, "{done:?}");
        let spec = resolve(&fx.store, &fx.scan_id, DuplicateScope::Scan).unwrap();
        assert!(!checked(&fx.store, &spec).unwrap(), "not a finished check");
        let rerun = find(
            &fx.store,
            &Recorder::default(),
            "op2",
            &fx.scan_id,
            &CancellationToken::new(),
        );
        assert_eq!(rerun.status, OperationStatus::Completed);
        assert_eq!(groups(&fx), fx.want);
    }

    /// Times a duplicate check of `FP_DUP_BENCH_DIR` (for example from
    /// `scripts/bench/gen_content.py`). Run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_find() {
        let Ok(dir) = std::env::var("FP_DUP_BENCH_DIR") else {
            return;
        };
        let store = Store::open_in_memory().unwrap();
        let scan_id = scan_into(&store, &fp_fs::paths::canonicalize(dir).unwrap());
        let rec = Recorder::default();
        let t = Instant::now();
        let done = find(&store, &rec, "op", &scan_id, &CancellationToken::new());
        let last = rec.last(ev::OP_PROGRESS).unwrap();
        println!(
            "first check: {:?}, {} groups, {} MB read, {} progress events",
            t.elapsed(),
            done.succeeded,
            last["bytesDone"].as_u64().unwrap() / 1_000_000,
            rec.all(ev::OP_PROGRESS).len()
        );
    }

    #[test]
    fn workers_stop_promptly_when_cancelled() {
        let token = CancellationToken::new();
        let ran = AtomicUsize::new(0);
        // Cancel when the 50th item starts. Each item takes a moment, like a
        // real file read: with no work at all, other threads (on Windows'
        // scheduler especially) finish many items in the time the cancel
        // call itself takes. After the cancel each worker can finish at most
        // the item it already took.
        let res = par_map(&token, 10_000, 16, &|| {}, &|i, _| {
            if ran.fetch_add(1, Relaxed) + 1 == 50 {
                token.cancel();
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            Some(i)
        });
        assert_eq!(res.len(), 10_000);
        assert!(ran.load(Relaxed) <= 50 + 2 * workers(), "{ran:?}");
        assert!(res[9_999].is_none());
        // Without cancelling, every item runs once, in place.
        let all = par_map(&CancellationToken::new(), 5_000, 16, &|| {}, &|i, _| {
            Some(i * 2)
        });
        assert!(all.iter().enumerate().all(|(i, v)| *v == Some(i * 2)));
    }
}
