//! Planning. A plan holds the exact changes previewed plus what each file
//! looked like then (size, modified time), so apply can refuse if anything
//! changed in between.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use fp_core::dto::{
    ActionKind, CategorizePreviewRequest, ConflictPolicy, FileKind, OrganizeLayout, Page, Plan,
    PlanActionsRequest, PlanKind, PlanKindTotal, PlannedAction, PlannedConflict,
    PLAN_PREVIEW_ACTIONS,
};
use fp_core::{ids, time, AppError, ErrorCode};
use fp_store::files::FileRecord;
use fp_store::ops::PlanRecord;
use fp_store::scans::ScanRecord;
use fp_store::Store;
use serde::{Deserialize, Serialize};

/// How long a preview stays valid.
pub const PLAN_TTL: Duration = Duration::from_secs(30 * 60);
pub(crate) const INSIGHT_CLEANUP_POLICY_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanItem {
    pub action_id: String,
    pub file_id: String,
    pub action: ActionKind,
    pub src: PathBuf,
    pub dst: Option<PathBuf>,
    /// What to do if `dst` exists at apply time.
    pub policy: ConflictPolicy,
    pub size: u64,
    pub mtime: Option<String>,
}

/// The plan as stored: the DTO shown to the user, plus what apply needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPlan {
    pub plan: Plan,
    pub items: Vec<PlanItem>,
    /// Granted folders this plan may touch, by id (checked again on apply).
    pub folder_ids: Vec<String>,
    /// Scan whose records follow the moves.
    pub scan_id: Option<String>,
    /// Canonical root of that scan's folder.
    pub scan_root: Option<PathBuf>,
    /// Past-tense summary verb, e.g. "moved into category folders".
    #[serde(default)]
    pub verb: String,
    /// Files that must still exist, unchanged in size, for the plan to be
    /// safe (the copies kept when removing duplicates).
    #[serde(default)]
    pub keepers: Vec<(PathBuf, u64)>,
    /// Folders that must still exist (the copy kept of a duplicate folder).
    #[serde(default)]
    pub folder_keepers: Vec<PathBuf>,
    /// Other scans whose records follow the changes (cross-folder
    /// duplicates): `(scan id, canonical root)`.
    #[serde(default)]
    pub extra_scans: Vec<(String, PathBuf)>,
    /// What one item is called in summaries: "file" (default) or "folder".
    #[serde(default)]
    pub noun: String,
    /// Canonical insight locations restricting sources in an insight cleanup.
    #[serde(default)]
    pub insight_roots: Vec<PathBuf>,
    /// Invalidates insight cleanup plans after eligibility rules change.
    #[serde(default)]
    pub insight_policy_version: u32,
}

impl StoredPlan {
    /// Restrict a categorization plan to the exact actions approved by the user.
    pub fn select_actions(mut self, action_ids: &[String]) -> Result<Self, AppError> {
        if self.plan.kind != PlanKind::Categorize || action_ids.is_empty() {
            return Err(AppError::invalid_input(
                "Select at least one categorization suggestion.",
            ));
        }
        let selected: HashSet<&str> = action_ids.iter().map(String::as_str).collect();
        let known: HashSet<&str> = self
            .items
            .iter()
            .map(|item| item.action_id.as_str())
            .collect();
        let shown: HashSet<&str> = self
            .plan
            .actions
            .iter()
            .map(|action| action.action_id.as_str())
            .collect();
        if selected.len() != action_ids.len()
            || known.len() != self.items.len()
            || shown.len() != self.plan.actions.len()
            || known != shown
            || !selected.is_subset(&known)
        {
            return Err(AppError::invalid_input(
                "The selected suggestions are invalid. Preview again.",
            ));
        }
        self.items
            .retain(|item| selected.contains(item.action_id.as_str()));
        self.plan
            .actions
            .retain(|action| selected.contains(action.action_id.as_str()));
        if self
            .items
            .iter()
            .all(|item| item.policy == ConflictPolicy::Skip)
        {
            return Err(AppError::invalid_input(
                "Select at least one suggestion that changes a file.",
            ));
        }
        self.plan.action_count = self.items.len() as u32;
        self.plan.conflict_count = self
            .plan
            .actions
            .iter()
            .filter(|action| action.conflict.is_some())
            .count() as u32;
        self.plan.total_bytes = self
            .items
            .iter()
            .filter(|item| item.policy != ConflictPolicy::Skip)
            .map(|item| item.size)
            .sum();
        self.plan.needs_replace_confirmation = self
            .items
            .iter()
            .any(|item| item.policy == ConflictPolicy::Replace);
        Ok(self)
    }

    pub fn save(&self, store: &Store) -> Result<(), AppError> {
        store.plan_insert(&PlanRecord {
            id: self.plan.plan_id.clone(),
            kind: self.plan.kind,
            created_at: self.plan.created_at.clone(),
            expires_at: self.plan.expires_at.clone(),
            status: "open".into(),
            payload: serde_json::to_string(self).map_err(|e| AppError::internal(e.to_string()))?,
        })?;
        Ok(())
    }

    /// The plan as a preview response: only the first
    /// [`PLAN_PREVIEW_ACTIONS`] actions (`actionCount` stays the total).
    pub fn into_preview(self) -> Plan {
        let mut p = self.plan;
        if p.actions.len() > PLAN_PREVIEW_ACTIONS {
            p.actions.truncate(PLAN_PREVIEW_ACTIONS);
            p.next_actions_cursor = Some(format!("o{PLAN_PREVIEW_ACTIONS}"));
        }
        p
    }

    /// Load an open, unexpired plan.
    pub fn load(store: &Store, plan_id: &str) -> Result<Self, AppError> {
        Ok((*load_shared(store, plan_id)?).clone())
    }
}

/// Parsed plans recently loaded, newest last. Paging a big preview ("show
/// more actions") would otherwise read and parse its whole payload for
/// every page.
static PLAN_CACHE: Mutex<Vec<CachedPlan>> = Mutex::new(Vec::new());
/// Plans kept parsed.
const PLAN_CACHE_SIZE: usize = 2;

struct CachedPlan {
    id: String,
    /// [`Store::plan_generation`] when it was read: any later write to a
    /// plan (taken, expired, payload replaced, pruned) makes it stale.
    generation: u64,
    expires_at: String,
    sp: Arc<StoredPlan>,
}

fn plan_cache() -> std::sync::MutexGuard<'static, Vec<CachedPlan>> {
    PLAN_CACHE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Drop a plan from the cache (it was applied).
pub fn forget_cached(plan_id: &str) {
    plan_cache().retain(|c| c.id != plan_id);
}

/// [`StoredPlan::load`] without copying: served from the cache while no
/// plan was written since it was parsed.
pub fn load_shared(store: &Store, plan_id: &str) -> Result<Arc<StoredPlan>, AppError> {
    let gone = || AppError::not_found("This preview has expired. Preview the changes again.");
    let expired = |at: &str| time::parse(at).is_none_or(|t| t < SystemTime::now());
    // Read before the plan, so a write in between leaves the entry stale.
    let generation = Store::plan_generation();
    {
        let mut cache = plan_cache();
        cache.retain(|c| c.generation == generation);
        if let Some(c) = cache.iter().find(|c| c.id == plan_id) {
            if expired(&c.expires_at) {
                return Err(gone());
            }
            return Ok(c.sp.clone());
        }
    }
    let rec = store.plan_get(plan_id)?.ok_or_else(gone)?;
    if rec.status != "open" {
        return Err(AppError::invalid_input(
            "These changes were already applied.",
        ));
    }
    if expired(&rec.expires_at) {
        return Err(gone());
    }
    let sp: Arc<StoredPlan> = Arc::new(
        serde_json::from_str(&rec.payload).map_err(|e| AppError::internal(e.to_string()))?,
    );
    let mut cache = plan_cache();
    cache.retain(|c| c.id != plan_id && c.generation == generation);
    if cache.len() >= PLAN_CACHE_SIZE {
        cache.remove(0);
    }
    cache.push(CachedPlan {
        id: plan_id.to_string(),
        generation,
        expires_at: rec.expires_at,
        sp: sp.clone(),
    });
    Ok(sp)
}

/// Applied plans longer than this are slimmed at startup (see [`tidy`]).
const SLIM_OVER: usize = 16 * 1024;

/// What undo still needs of a plan that ran: which folders and scans it
/// touched, and its summary words. The items and actions go.
fn slimmed(sp: &StoredPlan) -> StoredPlan {
    let plan = Plan {
        actions: Vec::new(),
        next_actions_cursor: None,
        ..sp.plan.clone()
    };
    StoredPlan {
        plan,
        items: Vec::new(),
        folder_ids: sp.folder_ids.clone(),
        scan_id: sp.scan_id.clone(),
        scan_root: sp.scan_root.clone(),
        verb: sp.verb.clone(),
        keepers: Vec::new(),
        folder_keepers: Vec::new(),
        extra_scans: sp.extra_scans.clone(),
        noun: sp.noun.clone(),
        insight_roots: Vec::new(),
        insight_policy_version: 0,
    }
}

/// Once `sp` has run, keep only what undo needs of it (a 100,000-file
/// plan is tens of MB), and delete plans nothing can use any more.
pub fn slim_applied(store: &Store, sp: &StoredPlan) {
    let id = &sp.plan.plan_id;
    forget_cached(id);
    let res = payload_json(&slimmed(sp)).and_then(|p| Ok(store.plan_set_applied_payload(id, &p)?));
    if let Err(e) = res {
        tracing::warn!(error = %e, "applied plan not slimmed");
    }
    if let Err(e) = store.plans_prune(&time::now()) {
        tracing::warn!(error = %e, "old plans not removed");
    }
}

/// Startup tidy: delete plans nothing can use any more, slim applied ones
/// that weren't (saved by an older version, or a crash mid-apply), and give
/// the space back. Returns how many plans were removed or slimmed.
pub fn tidy(store: &Store) -> usize {
    let mut n = store.plans_prune(&time::now()).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "old plans not removed");
        0
    });
    for id in store.plans_bulky_applied(SLIM_OVER).unwrap_or_default() {
        let res = store.plan_get(&id).map_err(AppError::from).and_then(|rec| {
            let Some(rec) = rec else { return Ok(()) };
            let sp: StoredPlan = serde_json::from_str(&rec.payload)
                .map_err(|e| AppError::internal(e.to_string()))?;
            store.plan_set_applied_payload(&id, &payload_json(&slimmed(&sp))?)?;
            Ok(())
        });
        match res {
            Ok(()) => n += 1,
            Err(e) => tracing::warn!(error = %e, "applied plan not slimmed"),
        }
    }
    if n > 0 {
        store.compact();
        tracing::info!(plans = n, "old plans removed or slimmed");
    }
    n
}

pub const ALL_KINDS: [FileKind; 7] = [
    FileKind::Document,
    FileKind::Image,
    FileKind::Video,
    FileKind::Audio,
    FileKind::Archive,
    FileKind::Code,
    FileKind::Other,
];

/// Folder name each kind is sorted into.
pub fn category_folder(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Document => "Documents",
        FileKind::Image => "Images",
        FileKind::Video => "Videos",
        FileKind::Audio => "Audio",
        FileKind::Archive => "Archives",
        FileKind::Code => "Code",
        FileKind::Other => "Other",
    }
}

pub(crate) fn key(p: &Path) -> String {
    fp_core::text::name_key(&p.to_string_lossy())
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// Whether a file's modified time `now` (RFC 3339) still matches `planned`,
/// the one seen at preview. FAT and exFAT drives store local time with
/// 2-second steps, so a daylight-saving change in between shifts every
/// file by exactly an hour and a copy may round by up to 2 s: neither
/// counts as a change (callers also compare sizes).
pub fn mtimes_match(planned: &str, now: &str) -> bool {
    if planned == now {
        return true;
    }
    let (Some(a), Some(b)) = (time::parse(planned), time::parse(now)) else {
        return false;
    };
    let d = a
        .duration_since(b)
        .or_else(|_| b.duration_since(a))
        .map(|d| d.as_secs_f64())
        .unwrap_or(f64::MAX);
    d <= 2.0 || d == 3600.0
}

/// [`mtimes_match`] for the file at `p` now; `planned` `None` (unknown at
/// preview) always matches.
pub(crate) fn mtime_unchanged(p: &Path, planned: Option<&str>) -> bool {
    planned.is_none_or(|m| crate::apply::mtime_of(p).is_some_and(|now| mtimes_match(m, &now)))
}

/// Whether `a` and `b` are on the same volume (a move between them is a
/// rename, not a copy). `b` may not exist yet: its nearest existing parent
/// counts. Unknown counts as different.
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    let Some(b) = b.ancestors().find(|p| exists(p)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::symlink_metadata(a), std::fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        // The drive letter or `\\server\share` (paths here are absolute).
        use std::path::{Component, Prefix};
        let volume = |p: &Path| match p.components().next() {
            Some(Component::Prefix(pre)) => Some(match pre.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    (d.to_ascii_uppercase() as char).to_string()
                }
                Prefix::UNC(srv, share) | Prefix::VerbatimUNC(srv, share) => format!(
                    "{}\\{}",
                    srv.to_string_lossy().to_lowercase(),
                    share.to_string_lossy().to_lowercase()
                ),
                _ => pre.as_os_str().to_string_lossy().to_lowercase(),
            }),
            _ => None,
        };
        volume(a).is_some_and(|v| Some(v) == volume(b))
    }
}

/// Whether changing online-only file `f` (an iCloud or OneDrive placeholder)
/// from `src` to `dst` would download it: a copy always does, a move to
/// another drive too. A rename or a move on the same drive doesn't.
pub(crate) fn downloads_placeholder(
    f: &FileRecord,
    action: ActionKind,
    src: &Path,
    dst: &Path,
) -> bool {
    f.item.is_placeholder
        && match action {
            ActionKind::Copy | ActionKind::Archive => true,
            ActionKind::Move => !same_volume(src, dst),
            _ => false,
        }
}

/// A completed, still-granted scan and its folder's canonical root.
pub(crate) fn completed_scan(
    store: &Store,
    scan_id: &str,
) -> Result<(ScanRecord, PathBuf), AppError> {
    let scan = store
        .scan_get(scan_id)?
        .filter(|s| s.status == "completed")
        .ok_or_else(|| {
            AppError::not_found("That scan is no longer available. Scan the folder again.")
        })?;
    let root = fp_fs::paths::canonicalize(&scan.folder.path).map_err(|_| {
        AppError::new(
            ErrorCode::PathNotFound,
            format!(
                "“{}” isn't available. Reconnect the drive or grant the folder again.",
                scan.folder.display_name
            ),
        )
    })?;
    Ok((scan, root))
}

/// A granted folder's canonical path, for use as a destination.
pub(crate) fn dest_folder(store: &Store, id: &str) -> Result<PathBuf, AppError> {
    let f = store.folder_get(id)?.ok_or_else(|| {
        AppError::new(
            ErrorCode::PathNotAllowed,
            "Choose a destination folder you've given FilePorter access to.",
        )
    })?;
    fp_fs::paths::canonicalize(&f.path).map_err(|_| {
        AppError::new(
            ErrorCode::DestUnavailable,
            "The destination folder isn't available. Reconnect the drive or pick another folder.",
        )
    })
}

/// Builds a plan's actions, resolving name clashes with existing files and
/// with other files in the same plan.
pub(crate) struct Builder {
    policy: ConflictPolicy,
    taken: HashSet<String>,
    /// Next "(n)" to try per destination name. Without it the 6,000th
    /// `index.js` moved into one folder retried names 2..6000 (each a disk
    /// check): an 84 s preview on a real Downloads folder.
    next_n: HashMap<String, u32>,
    actions: Vec<PlannedAction>,
    items: Vec<PlanItem>,
    conflicts: u32,
    total: u64,
    needs_replace: bool,
    /// Online-only files left out (see [`downloads_placeholder`]).
    online_only: u32,
    protected: crate::protect::Protected,
    protected_skipped: u32,
    pub folder_keepers: Vec<PathBuf>,
    pub extra_scans: Vec<(String, PathBuf)>,
    pub noun: &'static str,
    pub insight_roots: Vec<PathBuf>,
    pub insight_policy_version: u32,
}

impl Builder {
    pub fn new(policy: ConflictPolicy) -> Self {
        Self {
            policy,
            taken: HashSet::new(),
            next_n: HashMap::new(),
            actions: vec![],
            items: vec![],
            conflicts: 0,
            total: 0,
            needs_replace: false,
            online_only: 0,
            protected: Default::default(),
            protected_skipped: 0,
            folder_keepers: vec![],
            extra_scans: vec![],
            noun: "file",
            insight_roots: vec![],
            insight_policy_version: 0,
        }
    }

    /// Load the user's protected paths. Every plan builder calls this first; an error
    /// (the list cannot be read) means the plan must not be built.
    pub fn protect(&mut self, store: &Store) -> Result<(), AppError> {
        self.protected = crate::protect::Protected::load(store)?;
        Ok(())
    }

    /// How many items were left out because they are protected.
    pub fn protected_skipped(&self) -> u32 {
        self.protected_skipped
    }

    /// Would changing `src` (and writing `dst`) touch something the user protected?
    pub fn blocked(&self, src: &Path, dst: Option<&Path>) -> bool {
        self.protected.blocks_item(src, dst)
    }

    /// Leave out an item that touches a protected path, and count it for the preview.
    /// Returns whether it was left out.
    pub fn skip_protected(&mut self, src: &Path, dst: Option<&Path>) -> bool {
        let skip = self.blocked(src, dst);
        if skip {
            self.protected_skipped += 1;
        }
        skip
    }

    /// Move a whole folder (`rel` inside the scanned folder, at `src`) to the
    /// Trash. `size` is what the scan saw inside it.
    pub fn add_folder(&mut self, rel: &str, src: PathBuf, size: u64) {
        if self.skip_protected(&src, None) {
            return;
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let action_id = format!("a{}", self.items.len() + 1);
        self.total += size;
        self.actions.push(PlannedAction {
            action_id: action_id.clone(),
            action: ActionKind::TrashFolder,
            file_id: rel.to_string(),
            name,
            from: src.to_string_lossy().into_owned(),
            to: None,
            size_bytes: size,
            conflict: None,
        });
        self.items.push(PlanItem {
            action_id,
            file_id: rel.to_string(),
            action: ActionKind::TrashFolder,
            src,
            dst: None,
            policy: ConflictPolicy::KeepBoth,
            size,
            mtime: None,
        });
    }

    /// Leave out `f` instead of `add`ing it when the change would download
    /// an online-only file (see [`downloads_placeholder`]); counted for the
    /// preview. Returns whether it was left out.
    pub fn skip_online_only(
        &mut self,
        f: &FileRecord,
        action: ActionKind,
        src: &Path,
        dst: &Path,
    ) -> bool {
        let skip = downloads_placeholder(f, action, src, dst);
        if skip {
            self.online_only += 1;
        }
        skip
    }

    /// Add one change for `f` (at `src`). `dst` is required except for Trash.
    pub fn add(&mut self, f: &FileRecord, action: ActionKind, src: PathBuf, dst: Option<PathBuf>) {
        // Safety net: call sites check `skip_protected` first so their counts stay right.
        if self.blocked(&src, dst.as_deref()) {
            self.protected_skipped += 1;
            return;
        }
        let mut conflict = None;
        let mut dst = dst;
        if let Some(d) = dst.as_mut() {
            // Renaming to a name that differs only in case (photo.JPG →
            // photo.jpg) is the same file on case-insensitive disks: not a
            // clash, the move renames it in place (see
            // `fp_fs::ops::is_case_variant`). On a case-sensitive disk with a
            // real second file there, the move reports the clash and
            // `policy` applies then. Another file of this plan taking the
            // name is still a clash.
            let respelled = key(d) == key(&src);
            let clash = (exists(d) && !respelled) || self.taken.contains(&key(d));
            if clash {
                self.conflicts += 1;
                let effective = match self.policy {
                    // Two files in this plan can't replace each other.
                    ConflictPolicy::Replace
                        if self.taken.contains(&key(d))
                            || std::fs::metadata(&*d).is_ok_and(|m| m.is_dir()) =>
                    {
                        ConflictPolicy::KeepBoth
                    }
                    p => p,
                };
                match effective {
                    ConflictPolicy::KeepBoth => {
                        let taken = &self.taken;
                        let name_key = key(d);
                        let start = self.next_n.get(&name_key).copied().unwrap_or(2);
                        let (free, n) =
                            fp_fs::ops::unique_name_from(d, start, &|c| taken.contains(&key(c)));
                        self.next_n.insert(name_key, n + 1);
                        *d = free;
                        conflict = Some(PlannedConflict {
                            policy: ConflictPolicy::KeepBoth,
                            resolved_name: d.file_name().map(|n| n.to_string_lossy().into_owned()),
                        });
                    }
                    ConflictPolicy::Skip => {
                        conflict = Some(PlannedConflict {
                            policy: ConflictPolicy::Skip,
                            resolved_name: None,
                        })
                    }
                    ConflictPolicy::Replace => {
                        self.needs_replace = true;
                        conflict = Some(PlannedConflict {
                            policy: ConflictPolicy::Replace,
                            resolved_name: None,
                        });
                    }
                }
            }
        }
        let policy = conflict
            .as_ref()
            .map(|c| c.policy)
            .unwrap_or(ConflictPolicy::KeepBoth);
        if policy != ConflictPolicy::Skip {
            if let Some(d) = &dst {
                self.taken.insert(key(d));
            }
            self.total += f.item.size_bytes;
        }
        let action_id = format!("a{}", self.items.len() + 1);
        self.actions.push(PlannedAction {
            action_id: action_id.clone(),
            action,
            file_id: f.item.id.clone(),
            name: f.item.name.clone(),
            from: src.to_string_lossy().into_owned(),
            to: dst.as_ref().map(|d| d.to_string_lossy().into_owned()),
            size_bytes: f.item.size_bytes,
            conflict,
        });
        self.items.push(PlanItem {
            action_id,
            file_id: f.item.id.clone(),
            action,
            src,
            dst,
            policy,
            size: f.item.size_bytes,
            mtime: f.item.modified_at.clone(),
        });
    }

    /// Add one file to the zip at `zip` (same for every archive action; no
    /// clash handling: the zip's own name was chosen free).
    pub fn add_archive(&mut self, f: &FileRecord, src: PathBuf, zip: &Path) {
        if self.blocked(&src, Some(zip)) {
            self.protected_skipped += 1;
            return;
        }
        let action_id = format!("a{}", self.items.len() + 1);
        self.total += f.item.size_bytes;
        self.actions.push(PlannedAction {
            action_id: action_id.clone(),
            action: ActionKind::Archive,
            file_id: f.item.id.clone(),
            name: f.item.name.clone(),
            from: src.to_string_lossy().into_owned(),
            to: Some(zip.to_string_lossy().into_owned()),
            size_bytes: f.item.size_bytes,
            conflict: None,
        });
        self.items.push(PlanItem {
            action_id,
            file_id: f.item.id.clone(),
            action: ActionKind::Archive,
            src,
            dst: Some(zip.to_path_buf()),
            policy: ConflictPolicy::KeepBoth,
            size: f.item.size_bytes,
            mtime: f.item.modified_at.clone(),
        });
    }

    /// Actions added so far and their total bytes, without storing a plan.
    pub fn counts(&self) -> (u32, u64) {
        (self.actions.len() as u32, self.total)
    }

    /// Store and return the plan.
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        self,
        store: &Store,
        kind: PlanKind,
        title: String,
        verb: &str,
        folder_ids: Vec<String>,
        scan_id: &str,
        root: PathBuf,
        keepers: Vec<(PathBuf, u64)>,
    ) -> Result<StoredPlan, AppError> {
        self.finish_with_ttl(
            store, kind, title, verb, folder_ids, scan_id, root, keepers, PLAN_TTL,
        )
    }

    /// `finish` with a custom lifetime (automatic rule suggestions wait
    /// longer for the user than an interactive preview).
    #[allow(clippy::too_many_arguments)]
    pub fn finish_with_ttl(
        self,
        store: &Store,
        kind: PlanKind,
        title: String,
        verb: &str,
        folder_ids: Vec<String>,
        scan_id: &str,
        root: PathBuf,
        keepers: Vec<(PathBuf, u64)>,
        ttl: Duration,
    ) -> Result<StoredPlan, AppError> {
        if self.actions.is_empty() && self.protected_skipped > 0 {
            return Err(AppError::new(
                ErrorCode::PathNotAllowed,
                "Everything chosen is in or around something you protected, so nothing would change.",
            )
            .with_details(serde_json::json!({ "skippedUserProtected": self.protected_skipped })));
        }
        let now = SystemTime::now();
        let plan = Plan {
            plan_id: ids::new_id(ids::PLAN),
            kind,
            title,
            action_count: self.actions.len() as u32,
            actions: self.actions,
            next_actions_cursor: None,
            conflict_count: self.conflicts,
            total_bytes: self.total,
            needs_replace_confirmation: self.needs_replace,
            created_at: time::to_rfc3339(now),
            expires_at: time::to_rfc3339(now + ttl),
            skipped_projects: None,
            skipped_online_only: (self.online_only > 0).then_some(self.online_only),
            skipped_user_protected: (self.protected_skipped > 0).then_some(self.protected_skipped),
            by_kind: None,
        };
        let stored = StoredPlan {
            plan,
            items: self.items,
            folder_ids,
            scan_id: Some(scan_id.to_string()),
            scan_root: Some(root),
            verb: verb.to_string(),
            keepers,
            folder_keepers: self.folder_keepers,
            extra_scans: self.extra_scans,
            noun: self.noun.to_string(),
            insight_roots: self.insight_roots,
            insight_policy_version: self.insight_policy_version,
        };
        stored.save(store)?;
        Ok(stored)
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Folder for files without a modified time in the date layout.
pub const UNDATED_FOLDER: &str = "Undated";

/// `2026/03 March` for a modified time (local time zone), or `Undated`.
pub fn date_folder(modified_at: Option<&str>) -> PathBuf {
    use chrono::{Datelike, Local};
    match modified_at.and_then(|m| chrono::DateTime::parse_from_rfc3339(m).ok()) {
        Some(t) => {
            let t = t.with_timezone(&Local);
            let m = t.month0() as usize;
            PathBuf::from(format!("{:04}", t.year())).join(format!("{:02} {}", m + 1, MONTHS[m]))
        }
        None => PathBuf::from(UNDATED_FOLDER),
    }
}

/// `YYYY-MM-DD` of an RFC 3339 time in the local time zone (what the date
/// folders use), for rename patterns and zip names.
pub fn local_date(rfc3339: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(rfc3339).ok().map(|t| {
        t.with_timezone(&chrono::Local)
            .format("%Y-%m-%d")
            .to_string()
    })
}

/// Today's `YYYY-MM-DD` in the local time zone.
pub fn local_today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// Whether `name` is a month folder the date layout creates (`03 March`).
pub(crate) fn is_month_folder(name: &str) -> bool {
    name.split_once(' ').is_some_and(|(n, m)| {
        n.len() == 2
            && n.parse::<usize>()
                .is_ok_and(|n| (1..=12).contains(&n) && MONTHS[n - 1] == m)
    })
}

/// Whether `name` is a year folder the date layout creates (`2026`).
pub(crate) fn is_year_folder(name: &str) -> bool {
    name.len() == 4 && name.bytes().all(|b| b.is_ascii_digit())
}

/// Files whose presence makes their folder a code project.
const PROJECT_MARKERS: &[&str] = &[
    "package.json",
    "go.mod",
    "cargo.toml",
    "pyproject.toml",
    "requirements.txt",
    "pom.xml",
    "build.gradle",
    "composer.json",
    "gemfile",
    "setup.py",
];

/// Folders that belong to the project around them (dependencies, build
/// output): files inside are never moved on their own.
const DEPENDENCY_FOLDERS: &[&str] = &[
    "node_modules",
    ".terraform",
    "vendor",
    "venv",
    ".venv",
    "site-packages",
    "__pycache__",
    "target",
    "build",
    "dist",
    ".git",
];

fn is_marker(name_lower: &str) -> bool {
    PROJECT_MARKERS.contains(&name_lower)
        || name_lower.ends_with(".sln")
        || name_lower.ends_with(".tf")
        || name_lower.ends_with(".xcodeproj")
}

/// Code projects inside a scanned folder, as `/`-separated relative paths
/// (outermost only). The scanned folder itself is never one: organising
/// "inside" it is what the user asked for.
pub(crate) struct Projects {
    roots: Vec<String>,
}

impl Projects {
    /// `rel_paths`: every file in the scan. `.git` folders are checked on
    /// disk (scans may skip hidden entries).
    pub fn detect<'a>(root: &Path, rel_paths: impl Iterator<Item = &'a str>) -> Self {
        let mut found: HashSet<String> = HashSet::new();
        let mut dirs: HashSet<String> = HashSet::new();
        for rel in rel_paths {
            let parts: Vec<&str> = rel.split('/').collect();
            let Some((name, parents)) = parts.split_last() else {
                continue;
            };
            // Every ancestor folder (not the root).
            for i in 1..=parents.len() {
                dirs.insert(parents[..i].join("/"));
            }
            if !parents.is_empty() && is_marker(&name.to_lowercase()) {
                found.insert(parents.join("/"));
            }
            // A dependency folder: its parent is the project (or, right
            // under the root, the folder itself is left alone).
            if let Some(i) = parents
                .iter()
                .position(|p| DEPENDENCY_FOLDERS.contains(&p.to_lowercase().as_str()))
            {
                found.insert(parents[..i.max(1)].join("/"));
            }
        }
        for d in &dirs {
            if root.join(d).join(".git").exists() || root.join(d).join(".terraform").is_dir() {
                found.insert(d.clone());
            }
        }
        let mut roots: Vec<String> = found.into_iter().collect();
        roots.sort();
        // Keep the outermost: drop any root inside an earlier one.
        let mut outer: Vec<String> = Vec::new();
        for r in roots {
            if !outer
                .iter()
                .any(|o| r.starts_with(o.as_str()) && r.as_bytes().get(o.len()) == Some(&b'/'))
            {
                outer.push(r);
            }
        }
        Self { roots: outer }
    }

    /// The project a file is in, if any.
    pub fn containing(&self, rel: &str) -> Option<&str> {
        self.roots
            .iter()
            .find(|r| rel.starts_with(r.as_str()) && rel.as_bytes().get(r.len()) == Some(&b'/'))
            .map(String::as_str)
    }
}

/// Normalised exclusions: `name_key` of each `/`-separated relative path.
pub(crate) fn exclusions(paths: Option<&[String]>) -> Result<Vec<String>, AppError> {
    let mut out = Vec::new();
    for p in paths.unwrap_or_default() {
        let parts: Vec<&str> = p
            .split(['/', '\\'])
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        // A leading `/` is read as "from the scanned folder"; drive paths
        // and `..` are refused.
        if parts.iter().any(|s| *s == ".." || s.contains(':')) {
            return Err(AppError::invalid_input(
                "Leave out folders by their path inside the scanned folder, like Work/Clients.",
            ));
        }
        if !parts.is_empty() {
            out.push(fp_core::text::name_key(&parts.join("/")));
        }
    }
    Ok(out)
}

pub(crate) fn excluded(rel: &str, excl: &[String]) -> bool {
    if excl.is_empty() {
        return false;
    }
    let k = fp_core::text::name_key(rel);
    excl.iter()
        .any(|e| k.starts_with(e.as_str()) && k.as_bytes().get(e.len()) == Some(&b'/'))
}

/// Validates and normalizes a `pathPrefix` scope to a `name_key` for
/// [`in_scope`].
fn scope_key(path_prefix: Option<&str>) -> Result<Option<String>, AppError> {
    Ok(match path_prefix {
        Some(p) => fp_core::text::clean_path_prefix(p)?.map(|s| fp_core::text::name_key(&s)),
        None => None,
    })
}

/// `true` if `rel` is `scope` itself or inside it; always `true` when
/// `scope` is `None` (no scoping).
fn in_scope(rel: &str, scope: Option<&str>) -> bool {
    let Some(scope) = scope else {
        return true;
    };
    let k = fp_core::text::name_key(rel);
    k == scope || (k.starts_with(scope) && k.as_bytes().get(scope.len()) == Some(&b'/'))
}

/// What [`categorize_build`] produces: a filled [`Builder`] plus what only
/// `categorize` needs to finish and store a plan.
struct CategorizeMatch {
    builder: Builder,
    scan: ScanRecord,
    root: PathBuf,
    layout: OrganizeLayout,
    folder_ids: Vec<String>,
    /// Code-project folders left out (see `Plan.skippedProjects`).
    skipped_projects: u32,
    /// Per-kind `(count, bytes)` of files matched, in scan order. Raw sizes,
    /// the same approximation `categorize_count` uses: a file a conflict
    /// policy later skips is still counted here (see `Builder::add`).
    by_kind: Vec<(FileKind, u32, u64)>,
}

/// The matching loop shared by [`categorize`] and [`categorize_count`].
fn categorize_build(
    store: &Store,
    req: &CategorizePreviewRequest,
) -> Result<CategorizeMatch, AppError> {
    let (scan, root) = completed_scan(store, &req.scan_id)?;
    let excl = exclusions(req.exclude_paths.as_deref())?;
    let scope = scope_key(req.path_prefix.as_deref())?;
    let layout = req.layout.unwrap_or_default();
    let mut folder_ids = vec![scan.folder.id.clone()];
    let dest_root = match &req.dest_folder_id {
        Some(id) if *id != scan.folder.id => {
            folder_ids.push(id.clone());
            dest_folder(store, id)?
        }
        _ => root.clone(),
    };
    // Project detection needs every path first: one light pass for paths
    // only, then the real one (the file list can be 500K rows).
    let projects = if req.include_projects.unwrap_or(false) {
        None
    } else {
        let mut rels = Vec::new();
        for f in store.files_iter(&req.scan_id) {
            rels.push(f?.rel_path);
        }
        Some(Projects::detect(&root, rels.iter().map(String::as_str)))
    };
    let mut skipped: HashSet<String> = HashSet::new();
    let mut by_kind: HashMap<FileKind, (u32, u64)> = HashMap::new();
    let mut b = Builder::new(req.conflict_policy.unwrap_or(ConflictPolicy::KeepBoth));
    b.protect(store)?;
    for f in store.files_iter(&req.scan_id) {
        let f = &f?;
        let kind = f.item.file_kind;
        if f.item.is_symlink
            || req.kinds.as_ref().is_some_and(|k| !k.contains(&kind))
            || excluded(&f.rel_path, &excl)
            || !in_scope(&f.rel_path, scope.as_deref())
        {
            continue;
        }
        if let Some(p) = projects.as_ref().and_then(|p| p.containing(&f.rel_path)) {
            if !skipped.contains(p) {
                skipped.insert(p.to_string());
            }
            continue;
        }
        let src = fp_fs::scan::rel_to_path(&root, &f.rel_path);
        let folder = match layout {
            OrganizeLayout::Type => dest_root.join(category_folder(kind)),
            OrganizeLayout::Date => dest_root.join(date_folder(f.item.modified_at.as_deref())),
        };
        // Already sorted.
        if src.parent().is_some_and(|p| key(p) == key(&folder)) {
            continue;
        }
        let dst = folder.join(&f.item.name);
        if b.skip_protected(&src, Some(&dst)) || b.skip_online_only(f, ActionKind::Move, &src, &dst)
        {
            continue;
        }
        let e = by_kind.entry(kind).or_default();
        e.0 += 1;
        e.1 += f.item.size_bytes;
        b.add(f, ActionKind::Move, src, Some(dst));
    }
    let mut by_kind: Vec<(FileKind, u32, u64)> = by_kind
        .into_iter()
        .map(|(kind, (count, bytes))| (kind, count, bytes))
        .collect();
    by_kind.sort_by_key(|(kind, ..)| ALL_KINDS.iter().position(|k| k == kind));
    Ok(CategorizeMatch {
        builder: b,
        scan,
        root,
        layout,
        folder_ids,
        skipped_projects: skipped.len() as u32,
        by_kind,
    })
}

/// Plan moving every scanned file into a category (or date) folder.
pub fn categorize(store: &Store, req: &CategorizePreviewRequest) -> Result<StoredPlan, AppError> {
    let m = categorize_build(store, req)?;
    let (title, verb) = match m.layout {
        OrganizeLayout::Type => (
            format!("Organize {} by type", m.scan.folder.display_name),
            "moved into category folders",
        ),
        OrganizeLayout::Date => (
            format!("Organize {} by date", m.scan.folder.display_name),
            "moved into date folders",
        ),
    };
    let mut sp = m.builder.finish(
        store,
        PlanKind::Categorize,
        title,
        verb,
        m.folder_ids,
        &req.scan_id,
        m.root,
        vec![],
    )?;
    let include_projects = req.include_projects.unwrap_or(false);
    if !include_projects {
        sp.plan.skipped_projects = Some(m.skipped_projects);
    }
    if !m.by_kind.is_empty() {
        sp.plan.by_kind = Some(
            m.by_kind
                .into_iter()
                .map(|(kind, count, bytes)| PlanKindTotal { kind, count, bytes })
                .collect(),
        );
    }
    if !include_projects || sp.plan.by_kind.is_some() {
        // Saved before these fields were set: store it again.
        store.plan_update_payload(&sp.plan.plan_id, &payload_json(&sp)?)?;
    }
    Ok(sp)
}

/// Same matching as [`categorize`], without building or storing a plan:
/// `(actionCount, totalBytes)`, exactly what `categorize(..).into_preview()`
/// would report, at the cost of one scan pass and no disk writes.
pub fn categorize_count(
    store: &Store,
    req: &CategorizePreviewRequest,
) -> Result<(u32, u64), AppError> {
    Ok(categorize_build(store, req)?.builder.counts())
}

fn payload_json(sp: &StoredPlan) -> Result<String, AppError> {
    serde_json::to_string(sp).map_err(|e| AppError::internal(e.to_string()))
}

/// A page of an open plan's actions, for previews too big to send at once.
pub fn actions_page(
    store: &Store,
    req: &PlanActionsRequest,
) -> Result<Page<PlannedAction>, AppError> {
    let offset = fp_store::files::parse_cursor(req.page.cursor.as_deref())? as usize;
    let limit = req.page.limit.unwrap_or(100).clamp(1, 500) as usize;
    let sp = load_shared(store, &req.plan_id)?;
    let total = sp.plan.actions.len();
    let items = sp
        .plan
        .actions
        .iter()
        .skip(offset)
        .take(limit)
        .cloned()
        .collect();
    let next_cursor = (offset + limit < total).then(|| format!("o{}", offset + limit));
    Ok(Page {
        items,
        next_cursor,
        total: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_folders() {
        assert_eq!(date_folder(None), PathBuf::from("Undated"));
        assert_eq!(date_folder(Some("garbage")), PathBuf::from("Undated"));
        // Mid-month, so any time zone gives the same month.
        let p = date_folder(Some("2026-03-15T12:00:00Z"));
        assert_eq!(p, PathBuf::from("2026").join("03 March"));
        assert!(is_month_folder("03 March"));
        assert!(!is_month_folder("13 March"));
        assert!(!is_month_folder("03 April"));
        assert!(is_year_folder("2026"));
        assert!(!is_year_folder("Docs"));
    }

    #[test]
    fn projects_and_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("repo/.git")).unwrap();
        let files = [
            "package.json", // at the root: the root is never a project
            "notes.txt",
            "web/package.json",
            "web/src/app.js",
            "web/sub/go.mod", // nested inside web: web wins
            "repo/readme.md",
            "loose/node_modules/x/index.js",
            "infra/main.tf",
            "photos/a.jpg",
        ];
        let p = Projects::detect(dir.path(), files.iter().copied());
        assert_eq!(p.roots, ["infra", "loose", "repo", "web"]);
        assert_eq!(p.containing("web/src/app.js"), Some("web"));
        assert_eq!(p.containing("notes.txt"), None);
        assert_eq!(p.containing("photos/a.jpg"), None);
        assert_eq!(p.containing("webby/a.txt"), None);

        let ex = exclusions(Some(&["/Work/Clients/".into(), "".into()])).unwrap();
        assert!(excluded("work/clients/a.pdf", &ex));
        assert!(excluded("Work/Clients/deep/a.pdf", &ex));
        assert!(!excluded("Work/ClientsOld/a.pdf", &ex));
        assert!(!excluded("Work/a.pdf", &ex));
        assert!(exclusions(Some(&["../x".into()])).is_err());
        assert!(exclusions(Some(&["C:\\Users".into()])).is_err());
    }

    #[test]
    fn same_volume_looks_at_the_nearest_existing_folder() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        assert!(same_volume(&f, &dir.path().join("not/yet/there.txt")));
        #[cfg(unix)]
        {
            assert!(!same_volume(&dir.path().join("gone.txt"), dir.path()));
            assert!(!same_volume(&f, Path::new("/dev/x.txt")), "devfs");
        }
    }

    #[test]
    fn mtimes_allow_fat_rounding_and_daylight_saving() {
        let t = "2026-03-29T10:00:00Z";
        assert!(mtimes_match(t, t));
        assert!(mtimes_match(t, "2026-03-29T10:00:02Z"), "FAT 2 s steps");
        assert!(mtimes_match(t, "2026-03-29T09:59:58Z"));
        assert!(mtimes_match(t, "2026-03-29T11:00:00Z"), "DST, one hour on");
        assert!(
            mtimes_match(t, "2026-03-29T09:00:00Z"),
            "DST, one hour back"
        );
        assert!(!mtimes_match(t, "2026-03-29T10:00:03Z"));
        assert!(!mtimes_match(t, "2026-03-29T11:00:01Z"));
        assert!(!mtimes_match(t, "2026-03-29T12:00:00Z"));
        assert!(!mtimes_match(t, "garbage"));
    }
}
