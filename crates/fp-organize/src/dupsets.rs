//! Derived duplicate sets. Groups (with context, confidence and reason) and
//! whole-folder duplicates are worked out once from the hashed files and
//! stored, then pages are plain index reads. A set is built again when its
//! inputs change: a new duplicate check, other exclusions, other scans in
//! the cross-folder scope, or files changed by an applied plan.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use fp_core::dto::{CopyContext, DuplicateExclusions, DuplicateScope};
use fp_core::AppError;
use fp_store::dupes::{
    folder_set_key, DupFileRow, DupGroupRow, DupKey, DupMember, FolderSetRow, ALL_SET, DIRTY_MAX,
};
use fp_store::files::FileRecord;
use fp_store::scans::ScanRecord;
use fp_store::Store;

use crate::context::{
    classify, classify_dir, confidence, confidence_str, context_str, group_context, parent, reason,
    Copy, Excluder, Projects, MARKER_DIRS, MARKER_EXTS, MARKER_NAMES,
};
use crate::plan::completed_scan;

/// Bump when the way groups are built changes, so stored sets are rebuilt.
const VERSION: &str = "groups-v2-hardlink-recovery";
const FOLDERS_VERSION: &str = "folders-v1";

/// The scans one set compares.
pub struct SetSpec {
    pub key: String,
    pub scope: DuplicateScope,
    /// `(scan, canonical root)`, the requested scan first.
    pub scans: Vec<(ScanRecord, PathBuf)>,
}

impl SetSpec {
    pub fn scan_ids(&self) -> Vec<String> {
        self.scans.iter().map(|(s, _)| s.id.clone()).collect()
    }

    /// Canonical root of a scan in the set.
    pub fn root_of(&self, scan_id: &str) -> Option<&PathBuf> {
        self.scans
            .iter()
            .find(|(s, _)| s.id == scan_id)
            .map(|(_, r)| r)
    }

    /// `(scan id, root)` of the folder with this id.
    pub fn by_folder(&self, folder_id: &str) -> Option<(&str, &PathBuf)> {
        self.scans
            .iter()
            .find(|(s, _)| s.folder.id == folder_id)
            .map(|(s, r)| (s.id.as_str(), r))
    }
}

/// The scans compared for `scan_id` in `scope`. The requested scan must be
/// completed and available; in the cross-folder scope, folders that aren't
/// available (a disconnected drive) are left out.
pub fn resolve(store: &Store, scan_id: &str, scope: DuplicateScope) -> Result<SetSpec, AppError> {
    let first = completed_scan(store, scan_id)?;
    let mut scans = vec![first];
    let key = match scope {
        DuplicateScope::Scan => scan_id.to_string(),
        DuplicateScope::AllFolders => {
            for id in store.scans_completed_ids()? {
                if id != scan_id {
                    if let Ok(s) = completed_scan(store, &id) {
                        scans.push(s);
                    }
                }
            }
            ALL_SET.to_string()
        }
    };
    Ok(SetSpec { key, scope, scans })
}

fn fingerprint(
    store: &Store,
    spec: &SetSpec,
    ex: &DuplicateExclusions,
) -> Result<String, AppError> {
    let mut h = blake3::Hasher::new();
    h.update(VERSION.as_bytes());
    let mut ids = spec.scan_ids();
    ids.sort();
    for id in &ids {
        let at = store.scan_dupes_checked_at(id)?.unwrap_or_default();
        h.update(format!("|{id}={at}").as_bytes());
    }
    h.update(serde_json::to_string(ex).unwrap_or_default().as_bytes());
    Ok(h.finalize().to_hex().to_string())
}

/// Build the set's groups unless the stored ones are current.
pub fn ensure_groups(
    store: &Store,
    spec: &SetSpec,
    ex: &DuplicateExclusions,
) -> Result<(), AppError> {
    let fp = fingerprint(store, spec, ex)?;
    if matches!(store.dup_set_state(&spec.key)?, Some((f, false)) if f == fp) {
        return Ok(());
    }
    // Two screens asking at once must not both build (seconds on a big
    // scan): the second waits, then finds the groups current.
    let _one = BUILD.lock().unwrap_or_else(|p| p.into_inner());
    let state = store.dup_set_state(&spec.key)?;
    if matches!(&state, Some((f, false)) if *f == fp) {
        return Ok(());
    }
    // Same inputs, only files changed by an applied plan: rebuild just the
    // groups holding those files when they are known and few.
    let res = match (&state, store.dup_dirty_take(&spec.key)) {
        (Some((f, true)), Some(keys)) if *f == fp && keys.len() <= DIRTY_MAX => {
            update_groups(store, spec, ex, &fp, keys)
        }
        _ => build_groups(store, spec, ex, &fp),
    };
    if res.is_err() {
        store.dup_dirty_forget(&spec.key);
    }
    res
}

/// One build at a time (see `ensure_groups`, `ensure_folders`).
static BUILD: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Project folders of a scan, from its marker files.
fn projects_of(store: &Store, scan_id: &str) -> Result<Projects, AppError> {
    let paths = store.files_marker_paths(scan_id, MARKER_NAMES, MARKER_EXTS, MARKER_DIRS)?;
    Ok(Projects::from_marker_paths(
        paths.iter().map(String::as_str),
    ))
}

pub(crate) fn group_id(hash: &str) -> String {
    format!("dup-{}", &hash[..hash.len().min(16)])
}

/// Builds groups from the hashed files of a set.
struct GroupBuilder<'a> {
    store: &'a Store,
    spec: &'a SetSpec,
    excluder: Excluder,
    kept: HashSet<(String, u64)>,
    records: HashMap<(String, String), FileRecord>,
    /// Project folders per scan, loaded when first needed.
    projects: HashMap<String, Projects>,
    groups: Vec<DupGroupRow>,
    members: Vec<DupMember>,
}

impl<'a> GroupBuilder<'a> {
    fn new(
        store: &'a Store,
        spec: &'a SetSpec,
        ex: &DuplicateExclusions,
        rows: &[DupFileRow],
    ) -> Result<Self, AppError> {
        let mut records = HashMap::with_capacity(rows.len());
        let mut ids_by_scan: HashMap<&str, Vec<String>> = HashMap::new();
        for row in rows {
            ids_by_scan
                .entry(&row.scan_id)
                .or_default()
                .push(row.file_id.clone());
        }
        for (scan, ids) in ids_by_scan {
            for record in store.files_get_in_scan(scan, &ids)?.into_iter().flatten() {
                records.insert((scan.to_string(), record.item.id.clone()), record);
            }
        }
        Ok(Self {
            store,
            spec,
            excluder: Excluder::new(ex),
            kept: if rows.is_empty() {
                HashSet::new()
            } else {
                store.dup_kept_all()?
            },
            records,
            projects: HashMap::new(),
            groups: Vec::new(),
            members: Vec::new(),
        })
    }

    /// Every group in `rows` (sorted by size, hash, then file id).
    fn add_all(&mut self, rows: &[DupFileRow]) -> Result<(), AppError> {
        for same in rows.chunk_by(|a, b| a.size == b.size && a.hash == b.hash) {
            self.add(same)?;
        }
        Ok(())
    }

    /// The group of `same` (files of one content), unless fewer than two
    /// are left after exclusions.
    fn add(&mut self, same: &[DupFileRow]) -> Result<(), AppError> {
        let (spec, excluder) = (self.spec, &self.excluder);
        let live: Vec<_> = same
            .iter()
            .filter(|r| {
                excluder.is_empty()
                    || spec
                        .root_of(&r.scan_id)
                        .is_none_or(|root| !excluder.excludes(root, &r.rel_path, &r.name))
            })
            .collect();
        if live.len() < 2 {
            return Ok(());
        }
        for r in &live {
            if !self.projects.contains_key(&r.scan_id) {
                let p = projects_of(self.store, &r.scan_id)?;
                self.projects.insert(r.scan_id.clone(), p);
            }
        }
        let copies: Vec<Copy> = live
            .iter()
            .map(|r| {
                let p = &self.projects[&r.scan_id];
                let root_name = spec
                    .scans
                    .iter()
                    .find(|(s, _)| s.id == r.scan_id)
                    .map_or("", |(s, _)| s.folder.display_name.as_str());
                Copy {
                    rel_path: &r.rel_path,
                    name: &r.name,
                    kind: r.kind,
                    context: classify(&r.rel_path, p),
                    root_name,
                    project: p.root_of(parent(&r.rel_path)),
                }
            })
            .collect();
        let ctx = group_context(copies.iter().map(|c| c.context));
        let conf = confidence(ctx, &copies);
        let first = live[0];
        let id = group_id(&first.hash);
        for (r, c) in live.iter().zip(&copies) {
            self.members
                .push((id.clone(), r.file_id.clone(), context_str(c.context)));
        }
        let n = live.len() as u32;
        let recoverable = live_recoverable_bytes(&live, &self.records);
        self.groups.push(DupGroupRow {
            group_id: id,
            size: first.size,
            hash: first.hash.clone(),
            file_count: n,
            recoverable,
            context: context_str(ctx).into(),
            confidence: confidence_str(conf).into(),
            reason: reason(ctx, &copies),
            kept: self.kept.contains(&(first.hash.clone(), first.size)),
            rank: 0,
        });
        Ok(())
    }
}

fn build_groups(
    store: &Store,
    spec: &SetSpec,
    ex: &DuplicateExclusions,
    fp: &str,
) -> Result<(), AppError> {
    let t = std::time::Instant::now();
    let rows = store.dup_file_rows(&spec.scan_ids())?;
    let mut b = GroupBuilder::new(store, spec, ex, &rows)?;
    b.add_all(&rows)?;
    drop(rows);
    let (mut groups, members) = (b.groups, b.members);
    groups.sort_by(|a, b| {
        b.recoverable
            .cmp(&a.recoverable)
            .then(b.size.cmp(&a.size))
            .then(a.hash.cmp(&b.hash))
    });
    for (i, g) in groups.iter_mut().enumerate() {
        g.rank = i as u32;
    }
    store.dup_set_replace_groups(&spec.key, fp, &groups, &members)?;
    tracing::info!(
        set = %spec.key,
        groups = groups.len(),
        files = members.len(),
        ms = t.elapsed().as_millis() as u64,
        "duplicate groups built"
    );
    Ok(())
}

/// Rebuild only the groups of `keys` (contents whose files changed); the
/// store ranks the set again. Gives the same rows as a full build.
fn update_groups(
    store: &Store,
    spec: &SetSpec,
    ex: &DuplicateExclusions,
    fp: &str,
    keys: HashSet<DupKey>,
) -> Result<(), AppError> {
    let t = std::time::Instant::now();
    let keys: Vec<DupKey> = keys.into_iter().collect();
    let rows = store.dup_file_rows_for(&spec.scan_ids(), &keys)?;
    let mut b = GroupBuilder::new(store, spec, ex, &rows)?;
    b.add_all(&rows)?;
    store.dup_set_update_groups(&spec.key, fp, &keys, &b.groups, &b.members)?;
    tracing::info!(
        set = %spec.key,
        changed = keys.len(),
        groups = b.groups.len(),
        ms = t.elapsed().as_millis() as u64,
        "duplicate groups updated"
    );
    Ok(())
}

/// Estimate reclaimable allocated space while retaining one listed copy.
/// Filesystem allocation metadata may count APFS clone-shared extents more
/// than once; those shared extents aren't measurable from this metadata.
/// Identities with an unobserved hard link aren't counted as reclaimable.
fn live_recoverable_bytes(
    live: &[&DupFileRow],
    records: &HashMap<(String, String), FileRecord>,
) -> u64 {
    let Some(files) = live
        .iter()
        .map(|row| records.get(&(row.scan_id.clone(), row.file_id.clone())))
        .collect::<Option<Vec<_>>>()
    else {
        return 0;
    };
    estimate_recoverable_bytes(&files)
}

fn estimate_recoverable_bytes(files: &[&FileRecord]) -> u64 {
    let mut by_identity: HashMap<&str, Vec<&FileRecord>> = HashMap::new();
    let mut unidentified = Vec::new();
    for file in files {
        if let Some(identity) = file.file_identity.as_deref() {
            by_identity.entry(identity).or_default().push(file);
        } else {
            unidentified.push(*file);
        }
    }

    let mut reclaimable = Vec::with_capacity(by_identity.len() + unidentified.len());
    let mut has_unobserved_links = false;
    for linked in by_identity.values() {
        let links = linked.iter().filter_map(|file| file.hard_link_count).max();
        if links.is_none_or(|count| count > linked.len() as u64) {
            has_unobserved_links = true;
            continue;
        }
        reclaimable.push(
            linked
                .iter()
                .map(|file| recoverable_bytes(file))
                .min()
                .unwrap_or(0),
        );
    }
    for file in unidentified {
        if file.hard_link_count.is_some_and(|count| count > 1) {
            has_unobserved_links = true;
            continue;
        }
        reclaimable.push(recoverable_bytes(file));
    }

    let total = reclaimable
        .iter()
        .fold(0u64, |sum, bytes| sum.saturating_add(*bytes));
    if has_unobserved_links {
        total
    } else {
        total.saturating_sub(reclaimable.into_iter().max().unwrap_or(0))
    }
}

fn recoverable_bytes(file: &FileRecord) -> u64 {
    file.private_bytes.unwrap_or_else(|| {
        if file.clone_identity.is_some() {
            0
        } else {
            file.item.allocated_bytes.unwrap_or(file.item.size_bytes)
        }
    })
}

// ------------------------------------------------------ folder duplicates

/// Build a scan's folder duplicates unless the stored ones are current.
pub fn ensure_folders(store: &Store, scan_id: &str) -> Result<(), AppError> {
    let key = folder_set_key(scan_id);
    let at = store.scan_dupes_checked_at(scan_id)?.unwrap_or_default();
    let fp = format!("{FOLDERS_VERSION}|{at}");
    if matches!(store.dup_set_state(&key)?, Some((f, false)) if f == fp) {
        return Ok(());
    }
    let _one = BUILD.lock().unwrap_or_else(|p| p.into_inner());
    if matches!(store.dup_set_state(&key)?, Some((f, false)) if f == fp) {
        return Ok(());
    }
    build_folders(store, scan_id, &key, &fp)
}

struct Dir {
    entries: Vec<(String, [u8; 32])>,
    files: u32,
    bytes: u64,
    ok: bool,
}

impl Dir {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            files: 0,
            bytes: 0,
            ok: true,
        }
    }
}

fn last(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// Whole-folder duplicates: a folder's signature covers every relative path,
/// size and content hash below it (a Merkle tree over the scan's files).
/// Only folders whose files all have a hash count (empty files need none).
fn build_folders(store: &Store, scan_id: &str, key: &str, fp: &str) -> Result<(), AppError> {
    let t = std::time::Instant::now();
    let rows = store.files_tree(scan_id)?;
    let projects = Projects::from_marker_paths(rows.iter().map(|r| r.rel_path.as_str()));
    let mut dirs: HashMap<String, Dir> = HashMap::new();
    for r in &rows {
        let dir = parent(&r.rel_path);
        let ok = r.plain && (r.size == 0 || r.hash.is_some());
        let mut h = blake3::Hasher::new();
        h.update(b"f");
        h.update(&r.size.to_le_bytes());
        h.update(r.hash.as_deref().unwrap_or("").as_bytes());
        let d = dirs.entry(dir.to_string()).or_insert_with(Dir::new);
        d.entries
            .push((last(&r.rel_path).to_string(), *h.finalize().as_bytes()));
        d.files += 1;
        d.bytes += r.size;
        d.ok &= ok;
        // Make sure every folder above exists, so sums reach the top.
        let mut p = dir;
        while !p.is_empty() {
            p = parent(p);
            if dirs.contains_key(p) {
                break;
            }
            dirs.insert(p.to_string(), Dir::new());
        }
    }
    drop(rows);
    let mut order: Vec<String> = dirs.keys().cloned().collect();
    // Deepest first, so children are done before their parent.
    order.sort_by_key(|d| {
        std::cmp::Reverse(if d.is_empty() {
            0
        } else {
            d.matches('/').count() + 1
        })
    });
    // Folder -> (signature, files, bytes) for folders that qualify.
    let mut done: HashMap<String, ([u8; 32], u32, u64)> = HashMap::new();
    for d in order {
        let Some(mut dir) = dirs.remove(&d) else {
            continue;
        };
        dir.entries.sort();
        let mut h = blake3::Hasher::new();
        h.update(b"d");
        for (name, sig) in &dir.entries {
            h.update(&(name.len() as u64).to_le_bytes());
            h.update(name.as_bytes());
            h.update(sig);
        }
        let sig = *h.finalize().as_bytes();
        if d.is_empty() {
            continue;
        }
        let up = parent(&d).to_string();
        if let Some(p) = dirs.get_mut(&up) {
            p.entries.push((last(&d).to_string(), sig));
            p.files += dir.files;
            p.bytes += dir.bytes;
            p.ok &= dir.ok;
        }
        if dir.ok && dir.files >= 2 && dir.bytes > 0 {
            done.insert(d, (sig, dir.files, dir.bytes));
        }
    }
    let mut by_sig: HashMap<[u8; 32], Vec<String>> = HashMap::new();
    for (d, (sig, _, _)) in &done {
        by_sig.entry(*sig).or_default().push(d.clone());
    }
    by_sig.retain(|_, v| v.len() > 1);
    let duplicated: HashSet<&str> = by_sig.values().flatten().map(String::as_str).collect();
    // Nested matches collapse: a set whose every folder sits in a folder
    // that is itself duplicated is covered by the bigger match.
    let mut sets: Vec<(FolderSetRow, Vec<String>)> = Vec::new();
    for (sig, mut folders) in by_sig.clone() {
        if folders
            .iter()
            .all(|f| duplicated.contains(parent(f)) && !parent(f).is_empty())
        {
            continue;
        }
        folders.sort_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b)));
        let (_, files, bytes) = done[&folders[0]];
        let n = folders.len() as u32;
        let hex: String = sig[..8].iter().map(|b| format!("{b:02x}")).collect();
        sets.push((
            FolderSetRow {
                set_id: format!("fdup-{hex}"),
                rank: 0,
                size: bytes,
                file_count: files,
                copies: n,
                recoverable: bytes * u64::from(n - 1),
            },
            folders,
        ));
    }
    sets.sort_by(|a, b| {
        b.0.recoverable
            .cmp(&a.0.recoverable)
            .then(b.0.size.cmp(&a.0.size))
            .then(a.0.set_id.cmp(&b.0.set_id))
    });
    let mut rows_out = Vec::with_capacity(sets.len());
    let mut members = Vec::new();
    for (i, (mut row, folders)) in sets.into_iter().enumerate() {
        row.rank = i as u32;
        for f in folders {
            let ctx: CopyContext = classify_dir(&f, &projects);
            members.push((row.set_id.clone(), f, context_str(ctx)));
        }
        rows_out.push(row);
    }
    store.dup_set_replace_folders(key, fp, &rows_out, &members)?;
    tracing::info!(
        set = %key,
        sets = rows_out.len(),
        ms = t.elapsed().as_millis() as u64,
        "folder duplicates built"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_core::dto::{FileItem, FileKind};

    fn file(
        id: &str,
        allocated_bytes: u64,
        identity: Option<&str>,
        hard_link_count: Option<u64>,
    ) -> FileRecord {
        FileRecord {
            item: FileItem {
                id: id.into(),
                name: format!("{id}.bin"),
                path: format!("/{id}.bin"),
                location: vec![],
                extension: Some("bin".into()),
                size_bytes: 4096,
                allocated_bytes: Some(allocated_bytes),
                created_at: None,
                modified_at: None,
                file_kind: FileKind::Other,
                is_placeholder: false,
                is_symlink: false,
                duplicate_group_id: None,
                is_suggested_keep: None,
            },
            rel_path: format!("{id}.bin"),
            folder_id: "folder".into(),
            root: PathBuf::from("/"),
            is_hidden: false,
            content_hash: Some("same".into()),
            partial_hash: None,
            file_identity: identity.map(str::to_string),
            hard_link_count,
            private_bytes: None,
            clone_identity: None,
        }
    }

    #[test]
    fn hard_linked_duplicate_paths_do_not_claim_recoverable_bytes() {
        let first = file("first", 2048, Some("volume:inode"), Some(2));
        let second = file("second", 2048, Some("volume:inode"), Some(2));

        assert_eq!(estimate_recoverable_bytes(&[&first, &second]), 0);
    }

    #[test]
    fn separate_duplicate_copies_use_allocated_bytes() {
        let first = file("first", 2048, Some("volume:inode-1"), Some(1));
        let second = file("second", 3072, Some("volume:inode-2"), Some(1));

        assert_eq!(estimate_recoverable_bytes(&[&first, &second]), 2048);
    }

    #[test]
    fn separate_copies_without_allocation_metadata_keep_size_estimate() {
        let mut first = file("first", 4096, None, None);
        let mut second = file("second", 4096, None, None);
        first.item.allocated_bytes = None;
        second.item.allocated_bytes = None;

        assert_eq!(estimate_recoverable_bytes(&[&first, &second]), 4096);
    }

    #[test]
    fn external_hard_link_is_not_counted_as_reclaimable() {
        let externally_linked = file("linked", 2048, Some("volume:inode-1"), Some(2));
        let separate = file("separate", 3072, Some("volume:inode-2"), Some(1));

        assert_eq!(
            estimate_recoverable_bytes(&[&externally_linked, &separate]),
            3072
        );
    }

    #[test]
    fn full_clone_recovery_uses_private_bytes_not_shared_allocation() {
        let mut first = file("first", 4096, None, Some(1));
        let mut second = file("second", 4096, None, Some(1));
        first.clone_identity = Some("volume:clone".into());
        second.clone_identity = first.clone_identity.clone();
        first.private_bytes = Some(64);
        second.private_bytes = Some(32);

        assert_eq!(estimate_recoverable_bytes(&[&first, &second]), 32);
    }

    #[test]
    fn full_clone_without_private_size_is_not_reported_as_freed() {
        let mut first = file("first", 4096, None, Some(1));
        let mut second = file("second", 4096, None, Some(1));
        first.clone_identity = Some("volume:clone".into());
        second.clone_identity = first.clone_identity.clone();

        assert_eq!(estimate_recoverable_bytes(&[&first, &second]), 0);
    }
}
