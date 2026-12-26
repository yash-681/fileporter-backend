//! Applying a plan. Before anything changes, every file must still look as
//! it did in the preview and every folder must still be granted. Each change
//! is journalled before it's made.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use fp_core::dto::{
    ActionKind, ConflictPolicy, ItemOutcome, OperationKind, OperationStatus, PlanKind,
};
use fp_core::events::{self as ev, emit, EventSink, OpCompleted, OpPhase, OpProgress};
use fp_core::text::BIN;
use fp_core::{time, AppError, ErrorCode};
use fp_store::dupes::ChangedPath;
use fp_store::files::parked_rel;
use fp_store::ops::{JournalEnd, JournalRow, OperationRecord, RecordEdit};
use fp_store::Store;
use tokio_util::sync::CancellationToken;

use crate::context::{is_marker_path, MARKER_DIRS, MARKER_EXTS, MARKER_NAMES};
use crate::plan::{PlanItem, StoredPlan};

/// Where Replace sends existing files: the OS Trash in the app, a folder in
/// tests.
/// Returns where the file landed, when known (macOS), so undo can restore it.
pub type TrashFn<'a> = dyn Fn(&Path) -> Result<Option<PathBuf>, String> + Send + Sync + 'a;

pub struct Env<'a> {
    pub store: &'a Store,
    pub sink: &'a dyn EventSink,
    pub trash: &'a TrashFn<'a>,
}

pub fn op_kind(k: PlanKind) -> OperationKind {
    match k {
        PlanKind::Categorize => OperationKind::Categorize,
        PlanKind::Duplicates => OperationKind::Duplicates,
        PlanKind::Rule => OperationKind::Rule,
        PlanKind::Undo => OperationKind::Undo,
        PlanKind::Cleanup => OperationKind::Cleanup,
    }
}

pub(crate) fn mtime_of(p: &Path) -> Option<String> {
    std::fs::metadata(p)
        .ok()?
        .modified()
        .ok()
        .map(time::to_rfc3339)
}

fn lexically_inside(p: &Path, roots: &[PathBuf]) -> bool {
    !p.components().any(|c| matches!(c, Component::ParentDir))
        && roots.iter().any(|r| fp_fs::paths::is_within(p, r))
}

fn same_path(a: &Path, b: &Path) -> bool {
    !b.components().any(|c| matches!(c, Component::ParentDir))
        && fp_fs::paths::strip_root(a, b).is_some_and(|rel| rel.as_os_str().is_empty())
}

fn legacy_regenerable_plan(sp: &StoredPlan) -> bool {
    sp.plan.kind == PlanKind::Duplicates
        && sp.plan.title.contains(" dependency folder")
        && !sp.keepers.iter().any(|(_, size)| *size == u64::MAX)
}

fn check_insight_item(store: &Store, sp: &StoredPlan, it: &PlanItem) -> Result<(), AppError> {
    if sp.insight_policy_version != crate::plan::INSIGHT_CLEANUP_POLICY_VERSION {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            "Insight cleanup rules changed. Preview again.",
        ));
    }
    let source = fp_fs::paths::canonicalize(&it.src).map_err(|_| {
        AppError::new(
            ErrorCode::PlanStale,
            "A scanned file changed. Preview again.",
        )
    })?;
    let mut granted = false;
    for id in &sp.folder_ids {
        if let Some(folder) = store.folder_get(id)? {
            if fp_fs::paths::canonicalize(folder.path)
                .is_ok_and(|root| fp_fs::paths::is_within(&source, &root))
            {
                granted = true;
            }
        }
    }
    if !granted
        || !same_path(&source, &it.src)
        || !sp
            .insight_roots
            .iter()
            .any(|root| fp_fs::paths::is_within(&source, root))
    {
        return Err(AppError::new(
            ErrorCode::PathNotAllowed,
            "A file in this plan is outside the selected location or its grant.",
        ));
    }
    if !std::fs::symlink_metadata(&it.src).is_ok_and(|m| {
        m.is_file() && m.len() == it.size && (it.mtime.is_none() || mtime_of(&it.src) == it.mtime)
    }) {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            "A scanned file changed. Preview again.",
        ));
    }
    Ok(())
}

/// Everything that must hold before the first change: replace confirmed,
/// folders still granted and present, every file unchanged since preview.
pub fn check_ready(store: &Store, sp: &StoredPlan, confirm_replace: bool) -> Result<(), AppError> {
    if !sp.insight_roots.is_empty()
        && sp.insight_policy_version != crate::plan::INSIGHT_CLEANUP_POLICY_VERSION
    {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            "Insight cleanup rules changed. Preview again.",
        ));
    }
    if legacy_regenerable_plan(sp) {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            "This folder preview predates the current safety checks. Preview again.",
        ));
    }
    if sp.plan.needs_replace_confirmation && !confirm_replace {
        return Err(AppError::invalid_input(
            format!("Some existing files would be replaced. Confirm that they'll be moved to the {BIN}, or preview again with Keep both."),
        ));
    }
    // Fail closed on the user's protected paths, even ones added after the preview.
    let protected = crate::protect::Protected::load(store)?;
    if let Some(it) = sp.items.iter().find(|i| {
        i.policy != ConflictPolicy::Skip && protected.blocks_item(&i.src, i.dst.as_deref())
    }) {
        let name = it
            .src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(AppError::new(
            ErrorCode::PathNotAllowed,
            format!("“{name}” is in or around something you protected, so nothing was changed. Preview again."),
        ));
    }
    let mut roots = Vec::new();
    for id in &sp.folder_ids {
        let f = store.folder_get(id)?.ok_or_else(|| {
            AppError::new(
                ErrorCode::PathNotAllowed,
                "A folder in this plan is no longer in FilePorter. Preview again.",
            )
        })?;
        roots.push(fp_fs::paths::canonicalize(&f.path).map_err(|_| {
            AppError::new(
                ErrorCode::DestUnavailable,
                format!(
                    "“{}” isn't available. Reconnect the drive and preview again.",
                    f.display_name
                ),
            )
        })?);
    }
    let mut changed = 0u32;
    for it in sp.items.iter().filter(|i| i.policy != ConflictPolicy::Skip) {
        if it.action == ActionKind::TrashFolder {
            // A whole folder: still a real folder (not a link), inside a
            // granted folder and not the granted folder itself.
            if !std::fs::symlink_metadata(&it.src).is_ok_and(|m| m.is_dir()) {
                changed += 1;
                continue;
            }
            let inside = fp_fs::paths::canonicalize(&it.src).is_ok_and(|c| {
                roots.iter().any(|r| {
                    fp_fs::paths::strip_root(&c, r).is_some_and(|rel| !rel.as_os_str().is_empty())
                })
            });
            if !inside {
                return Err(AppError::new(
                    ErrorCode::PathNotAllowed,
                    "A folder in this plan is outside the folders FilePorter may change.",
                ));
            }
            continue;
        }
        let ok = std::fs::symlink_metadata(&it.src)
            .ok()
            .filter(|m| m.is_file())
            .is_some_and(|m| {
                m.len() == it.size && crate::plan::mtime_unchanged(&it.src, it.mtime.as_deref())
            });
        if !ok {
            changed += 1;
            continue;
        }
        // Paths were built from canonical roots; refuse anything that drifted.
        let src_ok = fp_fs::paths::canonicalize(&it.src)
            .is_ok_and(|c| roots.iter().any(|r| fp_fs::paths::is_within(&c, r)));
        let insight_ok = sp.insight_roots.is_empty()
            || fp_fs::paths::canonicalize(&it.src).is_ok_and(|c| {
                same_path(&c, &it.src)
                    && sp
                        .insight_roots
                        .iter()
                        .any(|r| fp_fs::paths::is_within(&c, r))
            });
        let dst_ok = it.dst.as_ref().is_none_or(|d| lexically_inside(d, &roots));
        if !src_ok || !insight_ok || !dst_ok {
            return Err(AppError::new(
                ErrorCode::PathNotAllowed,
                "A file in this plan is outside the folders FilePorter may change.",
            ));
        }
    }
    let regenerable = if sp.keepers.iter().any(|(_, size)| *size == u64::MAX) {
        sp.scan_id
            .as_deref()
            .and_then(|id| crate::cleanup::regenerable_list(store, id).ok())
    } else {
        None
    };
    for (path, size) in &sp.keepers {
        if *size == u64::MAX {
            if !regenerable.as_ref().is_some_and(|list| {
                list.items.iter().any(|item| {
                    same_path(Path::new(&item.path), path)
                        && sp.items.iter().any(|planned| {
                            same_path(&planned.src, path) && planned.size == item.size_bytes
                        })
                })
            }) {
                changed += 1;
            }
            continue;
        }
        if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == *size) {
            changed += 1;
        }
    }
    for path in &sp.folder_keepers {
        if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
            changed += 1;
        }
    }
    if changed > 0 {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            format!(
                "{changed} file{} changed, moved or disappeared since the preview, so nothing was changed. Preview again.",
                if changed == 1 { "" } else { "s" }
            ),
        )
        .with_details(serde_json::json!({ "changedItems": changed })));
    }
    Ok(())
}

/// Progress events at most every 100 ms (the first and last always go).
#[derive(Default)]
pub(crate) struct Throttle(Option<Instant>);

impl Throttle {
    /// Whether to send an event now; `force` for the first and last.
    pub(crate) fn ready(&mut self, force: bool) -> bool {
        if !force
            && self
                .0
                .is_some_and(|l| l.elapsed() < Duration::from_millis(100))
        {
            return false;
        }
        self.0 = Some(Instant::now());
        true
    }
}

struct Progress {
    total: u32,
    bytes_total: u64,
    last: Throttle,
}

impl Progress {
    fn emit(
        &mut self,
        env: &Env<'_>,
        op: &str,
        phase: OpPhase,
        done: u32,
        bytes: u64,
        force: bool,
    ) {
        if !self.last.ready(force) {
            return;
        }
        emit(
            env.sink,
            ev::OP_PROGRESS,
            &OpProgress {
                operation_id: op.to_string(),
                phase,
                completed: done,
                total: Some(self.total),
                bytes_done: Some(bytes),
                bytes_total: Some(self.bytes_total),
            },
        );
    }
}

pub(crate) struct Counts {
    pub succeeded: u32,
    pub failed: u32,
    pub skipped: u32,
    pub first_error: Option<AppError>,
}

pub(crate) enum Step {
    Done(PathBuf),
    Skipped,
    Failed(AppError),
}

/// Most journal rows written `pending` in one go, and most outcomes kept
/// before they're written.
const BLOCK_MAX: usize = 256;
/// Rows journalled in the first block; the size then follows how fast the
/// files go (see [`run_tasks`]).
const BLOCK_START: usize = 64;
const BLOCK_MIN: usize = 8;
/// Outcomes (and the scan records they change) are written at least this
/// often.
const FLUSH_EVERY: Duration = Duration::from_millis(100);

/// The journal of one running operation, written in blocks.
///
/// Crash safety: a row is committed `pending` (in [`Journal::begin`])
/// before its file is touched, so startup recovery can check it against the
/// disk. Outcomes are queued and written together, with the scan records
/// they change, at most every [`FLUSH_EVERY`] or [`BLOCK_MAX`] rows; a crash
/// in between leaves those rows `pending` and recovery settles them from the
/// disk as before. Outcomes recovery couldn't work out from the disk are
/// written straight away (one small transaction each): where a file or
/// folder went in the Trash (undo needs it to put it back), and a Keep both
/// name.
pub(crate) struct Journal<'a> {
    store: &'a Store,
    op: &'a str,
    /// Plan whose scans follow the changes (none: no scan records kept).
    sp: Option<&'a StoredPlan>,
    /// Operation being undone: its rows put back are marked `undone` with
    /// the outcomes that put them back.
    undo_of: Option<&'a str>,
    ends: Vec<JournalEnd>,
    changes: Vec<Change>,
    undone: Vec<u32>,
    last: Instant,
}

impl<'a> Journal<'a> {
    pub(crate) fn new(store: &'a Store, op: &'a str, sp: Option<&'a StoredPlan>) -> Self {
        Self {
            store,
            op,
            sp,
            undo_of: None,
            ends: Vec::new(),
            changes: Vec::new(),
            undone: Vec::new(),
            last: Instant::now(),
        }
    }

    pub(crate) fn undoing(mut self, op: &'a str) -> Self {
        self.undo_of = Some(op);
        self
    }

    fn begin(&self, rows: &[JournalRow]) -> fp_store::StoreResult<()> {
        self.store.journal_begin_many(self.op, rows)
    }

    fn end(
        &mut self,
        seq: u32,
        status: ItemOutcome,
        dst: Option<&Path>,
        mtime: Option<String>,
        err: Option<&AppError>,
    ) {
        self.ends.push(JournalEnd {
            seq,
            status,
            dst: dst.map(|d| d.to_string_lossy().into_owned()),
            mtime,
            error_code: err.map(|e| e.code.as_str().to_string()),
        });
    }

    /// A change on disk for the scan records (written with the next flush).
    pub(crate) fn changed(&mut self, c: Change) {
        self.changes.push(c);
    }

    /// Row `seq` of the operation being undone was put back.
    pub(crate) fn undid(&mut self, seq: u32) {
        self.undone.push(seq);
    }

    fn due(&self) -> bool {
        self.ends.len() >= BLOCK_MAX || self.last.elapsed() >= FLUSH_EVERY
    }

    /// Write everything queued: outcomes first (one transaction), then the
    /// scan records.
    pub(crate) fn flush(&mut self) {
        self.settle(&[]);
    }

    /// Write the queued outcomes now (the scan records wait for the next
    /// flush).
    fn write_outcomes(&mut self) {
        self.write(&[]);
    }

    fn write(&mut self, drop: &[u32]) {
        let undone = self.undo_of.map(|o| (o, self.undone.as_slice()));
        if let Err(e) = self.store.journal_settle(self.op, &self.ends, drop, undone) {
            tracing::warn!(error = %e, "journal outcomes not saved");
        }
        self.ends.clear();
        self.undone.clear();
    }

    fn settle(&mut self, drop: &[u32]) {
        self.last = Instant::now();
        self.write(drop);
        if !self.changes.is_empty() {
            if let Some(sp) = self.sp {
                sync_records(self.store, sp, &self.changes);
            }
            self.changes.clear();
        }
    }
}

/// One journalled change, before it's made.
#[derive(Debug, Clone)]
pub(crate) enum Task<'p> {
    /// Move, copy or rename `src` to `dst`; a clash is resolved with
    /// `policy` (Replace journals the trashing of what was there).
    Change {
        kind: ActionKind,
        src: &'p Path,
        dst: &'p Path,
        size: u64,
        policy: ConflictPolicy,
    },
    /// Send a file to the Trash. With `verify`, only if it still hashes to
    /// `(BLAKE3 hash, size)`; otherwise it's skipped.
    Trash {
        path: &'p Path,
        verify: Option<([u8; 32], u64)>,
    },
    /// Send a whole folder to the Trash (`size`: what the scan saw in it).
    TrashFolder { path: &'p Path, size: u64 },
    /// Put a trashed folder back; never replaces anything at `dst`.
    MoveDir {
        src: &'p Path,
        dst: &'p Path,
        size: u64,
    },
}

impl Task<'_> {
    /// Whether a second row may follow (a Replace's trashing).
    fn needs_spare(&self) -> bool {
        matches!(
            self,
            Task::Change {
                policy: ConflictPolicy::Replace,
                ..
            }
        )
    }

    fn row(&self, seq: u32) -> JournalRow {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let (action, src, dst, size, mtime) = match *self {
            Task::Change {
                kind,
                src,
                dst,
                size,
                ..
            } => (kind, s(src), Some(s(dst)), size, None),
            Task::Trash { path, .. } => (
                ActionKind::Trash,
                s(path),
                None,
                std::fs::symlink_metadata(path)
                    .map(|m| m.len())
                    .unwrap_or(0),
                mtime_of(path),
            ),
            Task::TrashFolder { path, size } => {
                (ActionKind::TrashFolder, s(path), None, size, None)
            }
            Task::MoveDir { src, dst, size } => {
                (ActionKind::Move, s(src), Some(s(dst)), size, None)
            }
        };
        JournalRow {
            seq,
            action,
            src,
            dst,
            size,
            mtime,
            status: ItemOutcome::Pending,
            error_code: None,
        }
    }
}

struct BlockSize(usize);

impl Default for BlockSize {
    fn default() -> Self {
        Self(BLOCK_START)
    }
}

impl BlockSize {
    /// Bigger blocks while files go fast, smaller when slow (so a crash
    /// leaves few rows `pending` that never started).
    fn adapt(&mut self, took: Duration) {
        if took < FLUSH_EVERY / 2 {
            self.0 = (self.0 * 2).min(BLOCK_MAX);
        } else if took > FLUSH_EVERY * 2 {
            self.0 = (self.0 / 2).max(BLOCK_MIN);
        }
    }
}

/// Run `tasks` in blocks: each block's rows are journalled `pending` in one
/// transaction, then its files are changed one by one, outcomes queued in
/// `j` and flushed as they come due. `on_step(i, step, j)` follows each
/// task. Returns whether `token` stopped it; rows journalled for tasks that
/// never started are then removed. Leaves the last outcomes queued: call
/// [`Journal::flush`] when done.
pub(crate) fn run_tasks(
    env: &Env<'_>,
    j: &mut Journal<'_>,
    seq: &mut u32,
    tasks: &[Task<'_>],
    token: Option<&CancellationToken>,
    on_step: impl FnMut(usize, Step, &mut Journal<'_>),
) -> bool {
    run_tasks_checked(env, j, seq, tasks, token, |_| Ok(()), on_step)
}

fn run_tasks_checked(
    env: &Env<'_>,
    j: &mut Journal<'_>,
    seq: &mut u32,
    tasks: &[Task<'_>],
    token: Option<&CancellationToken>,
    mut check: impl FnMut(usize) -> Result<(), AppError>,
    mut on_step: impl FnMut(usize, Step, &mut Journal<'_>),
) -> bool {
    let mut size = BlockSize::default();
    let mut start = 0;
    while start < tasks.len() {
        if token.is_some_and(|t| t.is_cancelled()) {
            return true;
        }
        let block = &tasks[start..(start + size.0).min(tasks.len())];
        // Seqs: one per task, plus a spare right after for a Replace.
        let mut seqs = Vec::with_capacity(block.len());
        let rows: Vec<JournalRow> = block
            .iter()
            .map(|t| {
                let mine = *seq;
                *seq += if t.needs_spare() { 2 } else { 1 };
                seqs.push(mine);
                t.row(mine)
            })
            .collect();
        let began = Instant::now();
        if let Err(e) = j.begin(&rows) {
            let err: AppError = e.into();
            for k in 0..block.len() {
                on_step(start + k, Step::Failed(err.clone()), j);
            }
            start += block.len();
            continue;
        }
        for (k, t) in block.iter().enumerate() {
            if token.is_some_and(|t| t.is_cancelled()) {
                j.settle(&seqs[k..]);
                return true;
            }
            let spare = t.needs_spare().then(|| seqs[k] + 1);
            let step = match check(start + k) {
                Ok(()) => exec(env, j, t, seqs[k], spare),
                Err(err) => {
                    j.end(seqs[k], ItemOutcome::Failed, None, None, Some(&err));
                    Step::Failed(err)
                }
            };
            on_step(start + k, step, j);
            if j.due() {
                j.flush();
            }
        }
        size.adapt(began.elapsed());
        start += block.len();
    }
    false
}

fn check_before_item(store: &Store, sp: &StoredPlan, it: &PlanItem) -> Result<(), AppError> {
    let is_regenerable = sp
        .keepers
        .iter()
        .any(|(path, size)| *size == u64::MAX && same_path(path, &it.src));
    if legacy_regenerable_plan(sp)
        || (is_regenerable
            && !sp
                .scan_id
                .as_deref()
                .and_then(|id| crate::cleanup::regenerable_list(store, id).ok())
                .is_some_and(|list| {
                    list.items.iter().any(|item| {
                        same_path(Path::new(&item.path), &it.src) && item.size_bytes == it.size
                    })
                }))
    {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            "The folder changed or is in use. Preview again.",
        ));
    }
    if !sp.insight_roots.is_empty() {
        check_insight_item(store, sp, it)?;
    }
    Ok(())
}

/// Make the change of `t`, whose row `seq` is already journalled.
fn exec(env: &Env<'_>, j: &mut Journal<'_>, t: &Task<'_>, seq: u32, spare: Option<u32>) -> Step {
    match *t {
        Task::Trash { path, verify } => {
            if let Some((hash, size)) = verify {
                let same =
                    fp_fs::archive::file_hash(path).is_ok_and(|(h, n)| h == hash && n == size);
                if !same {
                    let err = AppError::new(ErrorCode::PlanStale, "The file changed.");
                    j.end(seq, ItemOutcome::Skipped, None, None, Some(&err));
                    return Step::Skipped;
                }
            }
            trash_file(env, j, seq, path)
        }
        Task::TrashFolder { path, .. } => trash_folder(env, j, seq, path),
        Task::MoveDir { src, dst, .. } => match fp_fs::ops::move_dir(src, dst) {
            Ok(()) => {
                j.end(seq, ItemOutcome::Done, Some(dst), None, None);
                Step::Done(dst.to_path_buf())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                j.end(seq, ItemOutcome::Skipped, None, None, None);
                Step::Skipped
            }
            Err(e) => {
                let err = AppError::from_io(&e);
                j.end(seq, ItemOutcome::Failed, None, None, Some(&err));
                Step::Failed(err)
            }
        },
        Task::Change {
            kind,
            src,
            dst,
            policy,
            ..
        } => change(env, j, seq, spare, kind, src, dst, policy),
    }
}

/// Send `path` to the Trash. The journal keeps where it landed (when the
/// OS says) so undo can put it back.
fn trash_file(env: &Env<'_>, j: &mut Journal<'_>, seq: u32, path: &Path) -> Step {
    match (env.trash)(path) {
        Ok(at) => {
            j.end(seq, ItemOutcome::Done, at.as_deref(), None, None);
            // Recovery can see it's gone, not where it went: keep that now.
            j.write_outcomes();
            Step::Done(at.unwrap_or_default())
        }
        Err(msg) => {
            tracing::warn!(error = %msg, "couldn't move a file to the Trash");
            let err = if path.exists() {
                AppError::new(
                    ErrorCode::FileInUse,
                    format!(
                        "The file couldn't be moved to the {BIN}. It may be open in another app."
                    ),
                )
            } else {
                AppError::new(ErrorCode::PathNotFound, "The file wasn't there any more.")
            };
            j.end(seq, ItemOutcome::Failed, None, None, Some(&err));
            Step::Failed(err)
        }
    }
}

/// Send a whole folder to the Trash. Refuses anything that isn't a real
/// folder.
fn trash_folder(env: &Env<'_>, j: &mut Journal<'_>, seq: u32, path: &Path) -> Step {
    let mut fail = |err: AppError| {
        j.end(seq, ItemOutcome::Failed, None, None, Some(&err));
        Step::Failed(err)
    };
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return fail(AppError::new(
            ErrorCode::PathNotFound,
            "The folder wasn't there any more.",
        ));
    }
    match (env.trash)(path) {
        Ok(at) => {
            j.end(seq, ItemOutcome::Done, at.as_deref(), None, None);
            // Recovery can see it's gone, not where it went: keep that now.
            j.write_outcomes();
            Step::Done(at.unwrap_or_default())
        }
        Err(msg) => {
            tracing::warn!(error = %msg, "couldn't move a folder to the Trash");
            fail(AppError::new(
                ErrorCode::FileInUse,
                format!("The folder couldn't be moved to the {BIN}. A file in it may be open in another app."),
            ))
        }
    }
}

/// Move (or copy, or rename) `src` to `dst`, resolving a clash with
/// `policy`. For Replace the file that was there is trashed under row
/// `spare`, journalled on its own before it's touched.
#[allow(clippy::too_many_arguments)]
fn change(
    env: &Env<'_>,
    j: &mut Journal<'_>,
    seq: u32,
    spare: Option<u32>,
    kind: ActionKind,
    src: &Path,
    dst: &Path,
    policy: ConflictPolicy,
) -> Step {
    let finish =
        |j: &mut Journal<'_>, status: ItemOutcome, at: Option<&Path>, err: Option<&AppError>| {
            j.end(seq, status, at, at.and_then(mtime_of), err);
        };
    if let Some(parent) = dst.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            let err = AppError::from_io(&e);
            finish(j, ItemOutcome::Failed, None, Some(&err));
            return Step::Failed(err);
        }
    }
    let mut target = dst.to_path_buf();
    let mut replaced = false;
    for _ in 0..1000 {
        let res = if kind == ActionKind::Copy {
            fp_fs::ops::copy_file(src, &target)
        } else {
            fp_fs::ops::move_file(src, &target)
        };
        match res {
            Ok(()) => {
                finish(j, ItemOutcome::Done, Some(&target), None);
                if target != dst {
                    // Recovery would take the file at `dst` (the one Keep
                    // both left alone) for this one.
                    j.write_outcomes();
                }
                return Step::Done(target);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match (policy, spare) {
                (ConflictPolicy::Skip, _) => {
                    finish(j, ItemOutcome::Skipped, None, None);
                    return Step::Skipped;
                }
                (ConflictPolicy::Replace, Some(spare))
                    if !replaced && std::fs::metadata(&target).is_ok_and(|m| m.is_file()) =>
                {
                    replaced = true;
                    let trash = Task::Trash {
                        path: &target,
                        verify: None,
                    };
                    // Its row is committed before it's touched, and its
                    // outcome (where it went) right after, before the move
                    // puts another file at `dst`.
                    let step = match j.begin(&[trash.row(spare)]) {
                        Ok(()) => trash_file(env, j, spare, &target),
                        Err(e) => Step::Failed(e.into()),
                    };
                    if let Step::Done(_) = step {
                        j.changed(Change::Removed(target.clone()));
                    } else {
                        let err = AppError::new(ErrorCode::FileInUse, format!("The file being replaced couldn't be moved to the {BIN}, so it was left alone."));
                        finish(j, ItemOutcome::Failed, None, Some(&err));
                        return Step::Failed(err);
                    }
                }
                // Keep both, or something reappeared after a replace.
                _ => target = fp_fs::ops::unique_name(dst, 2, &|_| false),
            },
            Err(e) => {
                if let Some(left) = fp_fs::ops::copy_left_behind(&e) {
                    // Copied to another drive, but neither the original nor
                    // the copy could be removed: record where the copy is
                    // (now: recovery couldn't tell it from a file that was
                    // already there) and list it in the scan.
                    let mut err = AppError::from_io(&left.source);
                    err.message = format!("{} A copy was left at the destination.", err.message);
                    finish(j, ItemOutcome::Failed, Some(&left.copy), Some(&err));
                    j.write_outcomes();
                    j.changed(Change::Copied(src.to_path_buf(), left.copy.clone()));
                    return Step::Failed(err);
                }
                let err = AppError::from_io(&e);
                finish(j, ItemOutcome::Failed, None, Some(&err));
                return Step::Failed(err);
            }
        }
    }
    let err = AppError::internal("Couldn't find a free name.");
    finish(j, ItemOutcome::Failed, None, Some(&err));
    Step::Failed(err)
}

/// One-line summary for History and the completion toast, e.g.
/// "12 files moved to the Trash. 2 skipped.".
pub fn describe(verb: &str, succeeded: u32, skipped: u32, failed: u32, cancelled: bool) -> String {
    describe_items("file", verb, succeeded, skipped, failed, cancelled)
}

/// [`describe`] with another noun, e.g. "3 folders moved to the Trash.".
pub fn describe_items(
    noun: &str,
    verb: &str,
    succeeded: u32,
    skipped: u32,
    failed: u32,
    cancelled: bool,
) -> String {
    let files = |n: u32| format!("{n} {noun}{}", if n == 1 { "" } else { "s" });
    let mut s = format!("{} {verb}.", files(succeeded));
    if skipped > 0 {
        s.push_str(&format!(" {skipped} skipped."));
    }
    if failed > 0 {
        s.push_str(&format!(" {failed} couldn't be changed."));
    }
    if cancelled {
        s.push_str(" Cancelled before the rest.");
    }
    s
}

pub(crate) fn final_status(c: &Counts, cancelled: bool) -> OperationStatus {
    if cancelled {
        OperationStatus::Cancelled
    } else if c.failed == 0 {
        OperationStatus::Completed
    } else if c.succeeded == 0 && c.skipped == 0 {
        OperationStatus::Failed
    } else {
        OperationStatus::Partial
    }
}

/// A change on disk, for keeping a scan's file list current.
#[derive(Debug, Clone)]
pub(crate) enum Change {
    Moved(PathBuf, PathBuf),
    Copied(PathBuf, PathBuf),
    Removed(PathBuf),
    Restored(PathBuf),
    /// A whole folder went to the Trash.
    RemovedTree(PathBuf),
    /// A whole folder came back.
    RestoredTree(PathBuf),
}

fn rel(root: &Path, p: &Path) -> Option<String> {
    let r = fp_fs::paths::strip_root(p, root)?;
    let parts: Vec<String> = r
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

/// Keep the scans' file lists matching the disk, and tell the store which
/// files changed so only their duplicate groups are rebuilt. A change that
/// can move a project folder (a marker file like `package.json`, or a
/// folder holding one) changes the context of other groups too, so the
/// scan's groups are then rebuilt whole.
pub(crate) fn sync_records(store: &Store, sp: &StoredPlan, changes: &[Change]) {
    let mut scans: Vec<(&str, &Path)> = Vec::new();
    if let (Some(scan), Some(root)) = (&sp.scan_id, &sp.scan_root) {
        scans.push((scan, root));
    }
    for (scan, root) in &sp.extra_scans {
        scans.push((scan, root));
    }
    if scans.is_empty() {
        return;
    }
    // The scan whose folder holds `p` (the deepest one), and the path in it.
    let locate = |p: &Path| -> Option<(&str, &Path, String)> {
        scans
            .iter()
            .filter(|(_, r)| fp_fs::paths::is_within(p, r))
            .max_by_key(|(_, r)| r.as_os_str().len())
            .and_then(|(s, r)| rel(r, p).map(|x| (*s, *r, x)))
    };
    // Marker files under a folder that goes or comes back: live ones before
    // (a folder to the Trash) and after (a folder restored).
    let tree_scans: Vec<&str> = {
        let mut v: Vec<&str> = changes
            .iter()
            .filter_map(|c| match c {
                Change::RemovedTree(p) | Change::RestoredTree(p) => locate(p).map(|(s, _, _)| s),
                _ => None,
            })
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let markers = |acc: &mut Vec<(String, String)>| {
        for s in &tree_scans {
            match store.files_marker_paths(s, MARKER_NAMES, MARKER_EXTS, MARKER_DIRS) {
                Ok(paths) => acc.extend(paths.into_iter().map(|p| (s.to_string(), p))),
                // Unknown: rebuild whole to be safe.
                Err(_) => acc.push((s.to_string(), String::new())),
            }
        }
    };
    let mut marker_paths: Vec<(String, String)> = Vec::new();
    markers(&mut marker_paths);
    let mut touched: Vec<(&str, ChangedPath)> = Vec::new();
    // File-row edits, written together; a whole-folder change writes the
    // ones before it first, so they apply in order.
    let mut edits: Vec<RecordEdit> = Vec::new();
    let write = |edits: &mut Vec<RecordEdit>| {
        if let Err(e) = store.scan_records_apply(edits) {
            tracing::warn!(error = %e, "scan records not updated");
        }
        edits.clear();
    };
    let set_removed = |scan: &str, rel: &str, removed: bool| RecordEdit::SetRemoved {
        scan: scan.to_string(),
        rel: rel.to_string(),
        removed,
    };
    for c in changes {
        let res = match c {
            Change::Moved(from, to) => {
                match (locate(from), locate(to)) {
                    // The row of a file replaced at `t` is parked by the
                    // store (see `fp_store::files::parked_rel`); its group
                    // changes too.
                    (Some((sf, _, f)), Some((st, _, t))) if sf == st => {
                        edits.push(RecordEdit::Move {
                            scan: sf.to_string(),
                            from: f.clone(),
                            to: t.clone(),
                        });
                        touched.push((sf, (parked_rel(&t), false)));
                        touched.push((sf, (f, false)));
                        touched.push((sf, (t, false)));
                    }
                    (Some((sf, _, f)), Some((st, _, t))) => {
                        edits.push(RecordEdit::Transfer {
                            from_scan: sf.to_string(),
                            from: f.clone(),
                            to_scan: st.to_string(),
                            to: t.clone(),
                        });
                        edits.push(set_removed(sf, &f, true));
                        touched.push((sf, (f, false)));
                        touched.push((st, (parked_rel(&t), false)));
                        touched.push((st, (t, false)));
                    }
                    (a, b) => {
                        if let Some((sf, _, f)) = a {
                            edits.push(set_removed(sf, &f, true));
                            touched.push((sf, (f, false)));
                        }
                        if let Some((st, _, t)) = b {
                            edits.push(set_removed(st, &t, false));
                            touched.push((st, (t, false)));
                        }
                    }
                }
                Ok(())
            }
            Change::Copied(from, to) => {
                if let (Some((sf, _, f)), Some((st, _, t))) = (locate(from), locate(to)) {
                    edits.push(RecordEdit::Transfer {
                        from_scan: sf.to_string(),
                        from: f,
                        to_scan: st.to_string(),
                        to: t.clone(),
                    });
                    touched.push((st, (parked_rel(&t), false)));
                    touched.push((st, (t, false)));
                }
                Ok(())
            }
            Change::Removed(p) => {
                if let Some((s, _, r)) = locate(p) {
                    edits.push(set_removed(s, &r, true));
                    touched.push((s, (r, false)));
                }
                Ok(())
            }
            Change::Restored(p) => {
                if let Some((s, _, r)) = locate(p) {
                    edits.push(set_removed(s, &r, false));
                    touched.push((s, (r, false)));
                }
                Ok(())
            }
            Change::RemovedTree(p) => locate(p).map_or(Ok(()), |(s, _, r)| {
                write(&mut edits);
                let res = store.files_set_removed_under(s, &r);
                touched.push((s, (r, true)));
                res
            }),
            // Only files really back on disk: some may have been removed
            // before the folder went to the Trash.
            Change::RestoredTree(p) => locate(p).map_or(Ok(()), |(s, root, r)| {
                write(&mut edits);
                let res = store.files_removed_under(s, &r).map(|rels| {
                    for x in rels {
                        if std::fs::symlink_metadata(fp_fs::scan::rel_to_path(root, &x)).is_ok() {
                            edits.push(set_removed(s, &x, false));
                        }
                    }
                });
                touched.push((s, (r, true)));
                res
            }),
        };
        if let Err(e) = res {
            tracing::warn!(error = %e, "scan record not updated");
        }
    }
    write(&mut edits);
    markers(&mut marker_paths);
    let mut ids: Vec<&str> = touched.iter().map(|(s, _)| *s).collect();
    ids.sort_unstable();
    ids.dedup();
    for s in ids {
        let paths: Vec<ChangedPath> = touched
            .iter()
            .filter(|(x, _)| *x == s)
            .map(|(_, p)| p.clone())
            .collect();
        let moves_projects = paths.iter().any(|(rel, folder)| {
            is_marker_path(rel)
                || (*folder
                    && marker_paths.iter().any(|(ms, m)| {
                        ms == s && (m.is_empty() || m.starts_with(&format!("{rel}/")))
                    }))
        });
        let res = if moves_projects {
            store.dup_sets_mark_stale(s)
        } else {
            store.dup_sets_mark_changed(s, &paths)
        };
        if let Err(e) = res {
            tracing::warn!(error = %e, "duplicate results not marked for rebuild");
        }
    }
}

pub(crate) fn phase_for(a: ActionKind) -> OpPhase {
    match a {
        ActionKind::Move => OpPhase::Moving,
        ActionKind::Copy => OpPhase::Copying,
        ActionKind::Rename => OpPhase::Renaming,
        ActionKind::Trash | ActionKind::TrashFolder => OpPhase::Trashing,
        ActionKind::Archive => OpPhase::Archiving,
    }
}

/// Run a plan that passed `check_ready`. Blocking; call on a worker thread.
pub fn apply(env: &Env<'_>, op: &str, sp: &StoredPlan, token: &CancellationToken) -> OpCompleted {
    let kind = op_kind(sp.plan.kind);
    let rec = OperationRecord {
        id: op.to_string(),
        plan_id: Some(sp.plan.plan_id.clone()),
        kind,
        title: sp.plan.title.clone(),
        status: OperationStatus::Running,
        started_at: time::now(),
        finished_at: None,
        undo_of: None,
        detail: String::new(),
    };
    if let Err(e) = env.store.operation_insert(&rec) {
        return finished(
            env,
            op,
            kind,
            Counts {
                succeeded: 0,
                failed: 0,
                skipped: 0,
                first_error: Some(e.into()),
            },
            false,
            OperationStatus::Failed,
            "changed",
            "",
        );
    }
    if sp.items.iter().any(|i| i.action == ActionKind::Archive) {
        let done = crate::file_cleanup::run_archive(env, op, sp, token);
        crate::plan::slim_applied(env.store, sp);
        return done;
    }
    let mut prog = Progress {
        total: sp.items.len() as u32,
        bytes_total: sp.plan.total_bytes,
        last: Throttle::default(),
    };
    let mut c = Counts {
        succeeded: 0,
        failed: 0,
        skipped: 0,
        first_error: None,
    };
    let (mut seq, mut bytes) = (0u32, 0u64);
    // Plan item of each task.
    let mut idx = Vec::with_capacity(sp.items.len());
    let mut tasks = Vec::with_capacity(sp.items.len());
    for (i, it) in sp.items.iter().enumerate() {
        match task_for(it) {
            Some(t) => {
                idx.push(i);
                tasks.push(t);
            }
            None => {
                c.failed += 1;
                c.first_error.get_or_insert(AppError::internal(
                    "This change is missing its destination.",
                ));
            }
        }
    }
    let mut j = Journal::new(env.store, op, Some(sp));
    if let Some(first) = sp.items.first() {
        prog.emit(env, op, phase_for(first.action), 0, 0, true);
    }
    let cancelled = run_tasks_checked(
        env,
        &mut j,
        &mut seq,
        &tasks,
        Some(token),
        |t| check_before_item(env.store, sp, &sp.items[idx[t]]),
        |t, step, j| {
            let i = idx[t];
            let it = &sp.items[i];
            match step {
                Step::Done(to) => {
                    c.succeeded += 1;
                    bytes += it.size;
                    j.changed(match it.action {
                        ActionKind::Copy => Change::Copied(it.src.clone(), to),
                        ActionKind::Trash => Change::Removed(it.src.clone()),
                        ActionKind::TrashFolder => Change::RemovedTree(it.src.clone()),
                        _ => Change::Moved(it.src.clone(), to),
                    });
                }
                Step::Skipped => c.skipped += 1,
                Step::Failed(e) => {
                    c.failed += 1;
                    c.first_error.get_or_insert(e);
                }
            }
            let next = sp.items.get(i + 1).unwrap_or(it);
            prog.emit(
                env,
                op,
                phase_for(next.action),
                (i + 1) as u32,
                bytes,
                false,
            );
        },
    );
    j.flush();
    let last_phase = sp
        .items
        .first()
        .map_or(OpPhase::Moving, |i| phase_for(i.action));
    prog.emit(
        env,
        op,
        last_phase,
        c.succeeded + c.failed + c.skipped,
        bytes,
        true,
    );
    let status = final_status(&c, cancelled);
    let verb = if sp.verb.is_empty() {
        "changed"
    } else {
        &sp.verb
    };
    let noun = if sp.noun.is_empty() { "file" } else { &sp.noun };
    let done = finished_items(env, op, kind, c, cancelled, status, noun, verb, "");
    crate::plan::slim_applied(env.store, sp);
    done
}

/// The journalled change for a plan item; none for an item without the
/// destination its action needs.
fn task_for(it: &PlanItem) -> Option<Task<'_>> {
    match (it.action, &it.dst) {
        (ActionKind::Move | ActionKind::Rename | ActionKind::Copy, Some(dst)) => {
            Some(Task::Change {
                kind: it.action,
                src: &it.src,
                dst,
                size: it.size,
                policy: it.policy,
            })
        }
        (ActionKind::Trash, _) => Some(Task::Trash {
            path: &it.src,
            verify: None,
        }),
        (ActionKind::TrashFolder, _) => Some(Task::TrashFolder {
            path: &it.src,
            size: it.size,
        }),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finished(
    env: &Env<'_>,
    op: &str,
    kind: OperationKind,
    c: Counts,
    cancelled: bool,
    status: OperationStatus,
    verb: &str,
    note: &str,
) -> OpCompleted {
    finished_items(env, op, kind, c, cancelled, status, "file", verb, note)
}

/// [`finished`] with another noun for the summary.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finished_items(
    env: &Env<'_>,
    op: &str,
    kind: OperationKind,
    c: Counts,
    cancelled: bool,
    status: OperationStatus,
    noun: &str,
    verb: &str,
    note: &str,
) -> OpCompleted {
    let detail = describe_items(noun, verb, c.succeeded, c.skipped, c.failed, cancelled) + note;
    if let Err(e) = env.store.operation_finish(op, status, &detail) {
        tracing::error!(error = %e, "operation result not saved");
    }
    tracing::info!(
        operation = op,
        ?kind,
        ?status,
        succeeded = c.succeeded,
        failed = c.failed,
        skipped = c.skipped,
        "operation finished"
    );
    let done = OpCompleted {
        operation_id: op.to_string(),
        status,
        succeeded: c.succeeded,
        failed: c.failed,
        skipped: c.skipped,
        detail,
        error: if matches!(status, OperationStatus::Failed | OperationStatus::Partial) {
            c.first_error
        } else {
            None
        },
    };
    emit(env.sink, ev::OP_COMPLETED, &done);
    done
}
