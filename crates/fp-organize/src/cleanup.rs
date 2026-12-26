//! Whole-folder cleanups: dependency/build folders that can be created again
//! ("regenerable folders") and folders whose whole tree is duplicated. Both
//! only ever move whole folders to the Trash, never part of one.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use fp_core::dto::{
    DuplicateFolder, FolderDuplicateSet, FolderDuplicatesListRequest, FolderDuplicatesPage,
    FolderPathsRequest, PlanKind, RegenerableFolder, RegenerableFolders, RegenerableKind,
};
use fp_core::text::BIN;
use fp_core::AppError;
use fp_store::dupes::folder_set_key;
use fp_store::Store;

use crate::context::{context_from, parent};
use crate::dupsets::ensure_folders;
use crate::plan::{completed_scan, Builder, StoredPlan};

/// Files next to a folder that say how it is made.
const SIBLING_MARKERS: &[&str] = &[
    "package.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "Cargo.toml",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "requirements.txt",
    "pyproject.toml",
    "setup.py",
    "Pipfile",
    "poetry.lock",
    "tox.ini",
    "go.mod",
    "composer.json",
    "Gemfile",
    "Podfile",
    "bower.json",
    "pubspec.yaml",
    "Package.swift",
    "Cartfile",
    ".terraform.lock.hcl",
    "ruff.toml",
    ".ruff.toml",
];

/// Names of every file per folder, for the marker checks.
struct Markers {
    by_dir: HashMap<String, HashSet<String>>,
}

impl Markers {
    fn has(&self, dir: &str, name: &str) -> bool {
        self.by_dir.get(dir).is_some_and(|s| s.contains(name))
    }
    fn any(&self, dir: &str, names: &[&str]) -> bool {
        names.iter().any(|n| self.has(dir, n))
    }
}

/// Is folder `name` in `dir` regenerable? Returns its kind and how to
/// restore it.
fn regenerable(
    m: &Markers,
    root: &Path,
    dir: &str,
    name: &str,
) -> Option<(RegenerableKind, String)> {
    let full = if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    };
    let js = || {
        if m.has(dir, "pnpm-lock.yaml") {
            "pnpm install"
        } else if m.has(dir, "yarn.lock") {
            "yarn install"
        } else {
            "npm install"
        }
    };
    let gradle = [
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
    ];
    let python = ["requirements.txt", "pyproject.toml", "setup.py", "Pipfile"];
    let found = match name {
        "node_modules" if m.has(dir, "package.json") => {
            (RegenerableKind::Packages, js().to_string())
        }
        "bower_components" if m.has(dir, "bower.json") => {
            (RegenerableKind::Packages, "bower install".into())
        }
        ".terraform" if m.has(dir, ".terraform.lock.hcl") => {
            (RegenerableKind::Terraform, "terraform init".into())
        }
        "venv" | ".venv" => {
            if !(m.has(&full, "pyvenv.cfg") || m.any(dir, &python)) {
                return None;
            }
            let hint = if m.has(dir, "requirements.txt") {
                format!("python -m venv {name}, then pip install -r requirements.txt")
            } else if m.has(dir, "poetry.lock") {
                "poetry install".to_string()
            } else if m.any(dir, &["pyproject.toml", "setup.py"]) {
                format!("python -m venv {name}, then pip install -e .")
            } else {
                format!("python -m venv {name}, then install the packages again")
            };
            (RegenerableKind::PythonEnv, hint)
        }
        "__pycache__" | ".mypy_cache" | ".pytest_cache" => (
            RegenerableKind::Cache,
            "Nothing to do: Python creates it again when needed".into(),
        ),
        ".ruff_cache" if m.any(dir, &["pyproject.toml", "ruff.toml", ".ruff.toml"]) => (
            RegenerableKind::Cache,
            "Nothing to do: Ruff creates it again when needed".into(),
        ),
        ".tox" => (RegenerableKind::Cache, "tox".into()),
        ".gradle" if m.any(dir, &gradle) => (RegenerableKind::Cache, "gradle build".into()),
        "target" if m.has(dir, "Cargo.toml") => {
            (RegenerableKind::BuildOutput, "cargo build".into())
        }
        "target" if m.has(dir, "pom.xml") => (RegenerableKind::BuildOutput, "mvn package".into()),
        "build" | "dist" if m.has(dir, "package.json") => {
            (RegenerableKind::BuildOutput, "npm run build".into())
        }
        "build" if m.any(dir, &gradle) => (RegenerableKind::BuildOutput, "gradle build".into()),
        "build" | "dist" if m.any(dir, &["setup.py", "pyproject.toml"]) => {
            (RegenerableKind::BuildOutput, "python -m build".into())
        }
        ".next" | ".nuxt" if m.has(dir, "package.json") => {
            (RegenerableKind::BuildOutput, "npm run build".into())
        }
        ".turbo" | ".vite" | ".parcel-cache" | ".nx" | ".svelte-kit" | ".angular" | ".astro"
        | ".docusaurus" | "coverage" | ".nyc_output"
            if m.has(dir, "package.json") =>
        {
            (RegenerableKind::Cache, "npm run build".into())
        }
        ".dart_tool" if m.has(dir, "pubspec.yaml") => {
            (RegenerableKind::Packages, "dart pub get".into())
        }
        ".build" if m.has(dir, "Package.swift") => {
            (RegenerableKind::BuildOutput, "swift build".into())
        }
        "Build" if dir.rsplit('/').next() == Some("Carthage") && m.has(parent(dir), "Cartfile") => {
            (RegenerableKind::Vendor, "carthage bootstrap".into())
        }
        "DerivedData" if has_xcode_project(&fp_fs::scan::rel_to_path(root, dir)) => (
            RegenerableKind::BuildOutput,
            "Build the Xcode project again".into(),
        ),
        "Pods" if m.has(dir, "Podfile") => (RegenerableKind::Vendor, "pod install".into()),
        "vendor" if m.has(dir, "composer.json") => {
            (RegenerableKind::Vendor, "composer install".into())
        }
        "vendor" if m.has(dir, "go.mod") => (RegenerableKind::Vendor, "go mod vendor".into()),
        "vendor" if m.has(dir, "Gemfile") => (RegenerableKind::Vendor, "bundle install".into()),
        _ => return None,
    };
    Some(found)
}

fn has_xcode_project(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry.file_name().to_string_lossy().ends_with(".xcodeproj")
                && std::fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_dir())
                && std::fs::symlink_metadata(entry.path().join("project.pbxproj"))
                    .is_ok_and(|m| m.is_file())
        })
    })
}

const MIN_AGE: Duration = Duration::from_secs(7 * 86_400);

fn protected_content(name: &str, build_output: bool) -> bool {
    let name = name.to_ascii_lowercase();
    name == ".git"
        || name == ".hg"
        || name == ".svn"
        || name == ".ssh"
        || name == ".env"
        || name.starts_with(".env.")
        || name.contains("tfstate")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pdf")
        || name.ends_with(".docx")
        || (build_output
            && [
                ".js", ".jsx", ".ts", ".tsx", ".rs", ".py", ".java", ".swift", ".dart", ".md",
            ]
            .iter()
            .any(|ext| name.ends_with(ext)))
}

/// Validate the entire live tree, including entries omitted by the scan.
/// Unknown, changed, recent, linked, or potentially authored content is not
/// safe to offer as a whole-folder cleanup.
fn safe_tree(
    root: &Path,
    rel: &str,
    records: &HashMap<String, fp_store::files::FileRecord>,
    expected_count: u32,
) -> bool {
    let base = fp_fs::scan::rel_to_path(root, rel);
    let build_output = matches!(
        base.file_name().and_then(|n| n.to_str()),
        Some("build" | "dist")
    );
    let mut pending = vec![base.clone()];
    let mut count = 0usize;
    while let Some(dir) = pending.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            return false;
        };
        if !meta.is_dir()
            || !meta
                .modified()
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age >= MIN_AGE)
        {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            if protected_content(&entry.file_name().to_string_lossy(), build_output) {
                return false;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                return false;
            };
            if meta.is_dir() {
                pending.push(path);
            } else if meta.is_file() {
                let Ok(relative) = path.strip_prefix(root) else {
                    return false;
                };
                let key = relative
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let Some(record) = records.get(&key) else {
                    return false;
                };
                let modified = meta.modified().ok();
                if record.item.is_symlink
                    || record.item.is_placeholder
                    || meta.len() != record.item.size_bytes
                    || modified.map(fp_core::time::to_rfc3339) != record.item.modified_at
                    || !modified
                        .and_then(|t| SystemTime::now().duration_since(t).ok())
                        .is_some_and(|age| age >= MIN_AGE)
                {
                    return false;
                }
                count += 1;
            } else {
                return false;
            }
        }
    }
    count == expected_count as usize && !tracked_content(&base) && !in_use_or_unknown(&base)
}

fn tracked_content(path: &Path) -> bool {
    if !path.ancestors().any(|p| p.join(".git").exists()) {
        return false;
    }
    let mut git = Command::new("git");
    git.arg("-C").arg(path).args(["ls-files", "-z", "--", "."]);
    fp_fs::win::no_console(&mut git)
        .output()
        .map_or(true, |out| !out.status.success() || !out.stdout.is_empty())
}

#[cfg(windows)]
fn in_use_or_unknown(path: &Path) -> bool {
    fp_fs::win::tree_in_use_or_unknown(path)
}

#[cfg(not(windows))]
fn in_use_or_unknown(path: &Path) -> bool {
    // lsof's exit status 1 means no matching open files. Other failures
    // leave the state unknown and are treated as unsafe.
    Command::new("lsof")
        .args(["-n", "-P", "-F", "n", "+D"])
        .arg(path)
        .output()
        .map_or(true, |out| {
            !out.stdout.is_empty()
                || !out.stderr.is_empty()
                || !(out.status.success() || out.status.code() == Some(1))
        })
}

fn known_cache_tag(path: &Path) -> bool {
    let tag = path.join("CACHEDIR.TAG");
    if !std::fs::symlink_metadata(&tag).is_ok_and(|m| m.is_file() && m.len() <= 4096) {
        return false;
    }
    let mut text = String::new();
    std::fs::File::open(tag)
        .and_then(|f| f.take(4097).read_to_string(&mut text))
        .is_ok()
        && text.lines().next().map(str::trim_end)
            == Some("Signature: 8a477f597d28d172789f06886806bc55")
        && {
            let text = text.to_ascii_lowercase();
            text.lines().any(|line| {
                matches!(
                    line.trim(),
                    "# this file is a cache directory tag created by cargo."
                        | "# this file is a cache directory tag created by swiftpm."
                        | "# this file is a cache directory tag created by swift package manager."
                )
            })
        }
}

/// Top-most regenerable folders of a scan, biggest first.
pub fn regenerable_list(store: &Store, scan_id: &str) -> Result<RegenerableFolders, AppError> {
    let (scan, root) = completed_scan(store, scan_id)?;
    let rows = store.files_tree(scan_id)?;
    let mut by_dir: HashMap<String, HashSet<String>> = HashMap::new();
    let mut tagged = HashSet::new();
    for r in &rows {
        let (dir, name) = r.rel_path.rsplit_once('/').unwrap_or(("", &r.rel_path));
        let path = fp_fs::scan::rel_to_path(&root, &r.rel_path);
        if r.plain
            && (SIBLING_MARKERS.contains(&name) || name == "pyvenv.cfg")
            && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
        {
            by_dir
                .entry(dir.to_string())
                .or_default()
                .insert(name.to_string());
        }
        if name == "CACHEDIR.TAG"
            && r.plain
            && !dir.is_empty()
            && known_cache_tag(&fp_fs::scan::rel_to_path(&root, dir))
        {
            tagged.insert(dir.to_string());
        }
    }
    let m = Markers { by_dir };
    // Folder -> (kind, hint, bytes, files). Found per file: the first
    // qualifying folder segment from the top, so nested ones fold in.
    let mut found: HashMap<String, (RegenerableKind, String, u64, u32)> = HashMap::new();
    let mut no: HashSet<String> = HashSet::new();
    for r in &rows {
        let dir = parent(&r.rel_path);
        if dir.is_empty() {
            continue;
        }
        let mut end = 0usize;
        for seg in dir.split('/') {
            let start = end;
            end = start + seg.len();
            let here = &dir[..end];
            let up = if start == 0 { "" } else { &dir[..start - 1] };
            end += 1; // skip the '/'
            if let Some(e) = found.get_mut(here) {
                e.2 += r.size;
                e.3 += 1;
                break;
            }
            if no.contains(here) {
                continue;
            }
            let candidate = regenerable(&m, &root, up, seg).or_else(|| {
                tagged.contains(here).then(|| {
                    (
                        RegenerableKind::Cache,
                        "Rebuild with Cargo or SwiftPM".into(),
                    )
                })
            });
            match candidate {
                Some((kind, hint)) => {
                    found.insert(here.to_string(), (kind, hint, r.size, 1));
                    break;
                }
                None => {
                    no.insert(here.to_string());
                }
            }
        }
    }
    let records: HashMap<_, _> = store
        .files_for_scan(scan_id)?
        .into_iter()
        .map(|r| (r.rel_path.clone(), r))
        .collect();
    let mut items: Vec<RegenerableFolder> = found
        .into_iter()
        .filter(|(rel, (_, _, _, count))| safe_tree(&root, rel, &records, *count))
        .map(|(rel, (kind, hint, bytes, files))| {
            let project = parent(&rel).to_string();
            let project_name = if project.is_empty() {
                scan.folder.display_name.clone()
            } else {
                project.rsplit('/').next().unwrap_or(&project).to_string()
            };
            RegenerableFolder {
                path: fp_fs::scan::rel_to_path(&root, &rel)
                    .to_string_lossy()
                    .into_owned(),
                name: rel.rsplit('/').next().unwrap_or(&rel).to_string(),
                rel_path: rel,
                kind,
                size_bytes: bytes,
                file_count: files,
                project_rel_path: project,
                project_name,
                restore_hint: hint,
            }
        })
        .collect();
    items.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then(a.rel_path.cmp(&b.rel_path))
    });
    Ok(RegenerableFolders {
        total_bytes: items.iter().map(|i| i.size_bytes).sum(),
        file_count: items.iter().map(|i| i.file_count).sum(),
        items,
    })
}

/// A requested folder path as a clean relative path (absolute paths inside
/// the scanned folder are accepted).
fn rel_of(root: &Path, raw: &str) -> Option<String> {
    let p = Path::new(raw.trim());
    let rel = if p.is_absolute() {
        let canon = fp_fs::paths::resolve_lenient(p);
        fp_fs::paths::strip_root(&canon, root)?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    } else {
        raw.trim().replace('\\', "/").trim_matches('/').to_string()
    };
    (!rel.is_empty() && !rel.split('/').any(|s| s == ".." || s == ".")).then_some(rel)
}

fn bad_folder(rel: &str) -> AppError {
    AppError::invalid_input(
        "That folder isn't in the list any more. Refresh the list and choose again.",
    )
    .with_details(serde_json::json!({ "folderPath": rel }))
}

fn check_paths(req: &FolderPathsRequest) -> Result<(), AppError> {
    if req.folder_paths.is_empty() {
        return Err(AppError::invalid_input("Choose at least one folder.")
            .with_details(serde_json::json!({ "field": "folderPaths" })));
    }
    Ok(())
}

/// Refuse a folder inside another chosen folder (or chosen twice).
fn no_nesting(rels: &[String]) -> Result<(), AppError> {
    for (i, a) in rels.iter().enumerate() {
        for b in &rels[i + 1..] {
            let nested =
                a == b || b.starts_with(&format!("{a}/")) || a.starts_with(&format!("{b}/"));
            if nested {
                return Err(AppError::invalid_input(
                    "A folder was chosen twice, or inside another chosen folder.",
                )
                .with_details(serde_json::json!({ "folderPath": b })));
            }
        }
    }
    Ok(())
}

/// Plan moving whole regenerable folders to the Trash. Only folders the list
/// shows, whole.
pub fn regenerable_preview(
    store: &Store,
    req: &FolderPathsRequest,
) -> Result<StoredPlan, AppError> {
    check_paths(req)?;
    let (scan, root) = completed_scan(store, &req.scan_id)?;
    let listed = regenerable_list(store, &req.scan_id)?;
    let mut rels = Vec::new();
    for raw in &req.folder_paths {
        let rel = rel_of(&root, raw).ok_or_else(|| bad_folder(raw))?;
        rels.push(rel);
    }
    no_nesting(&rels)?;
    let mut b = Builder::new(fp_core::dto::ConflictPolicy::KeepBoth);
    b.protect(store)?;
    b.noun = "folder";
    // Folders that are or contain something protected are left out (counted in the preview),
    // before the safety checks below are built from the list.
    rels.retain(|rel| !b.skip_protected(&fp_fs::scan::rel_to_path(&root, rel), None));
    if rels.is_empty() {
        return Err(AppError::new(
            fp_core::ErrorCode::PathNotAllowed,
            "Everything chosen is in or around something you protected, so nothing would change.",
        )
        .with_details(serde_json::json!({ "skippedUserProtected": b.protected_skipped() })));
    }
    for rel in &rels {
        let f = listed
            .items
            .iter()
            .find(|i| i.rel_path == *rel)
            .ok_or_else(|| bad_folder(rel))?;
        b.add_folder(rel, fp_fs::scan::rel_to_path(&root, rel), f.size_bytes);
    }
    let n = rels.len();
    let title = format!(
        "Move {n} dependency folder{} to {BIN}",
        if n == 1 { "" } else { "s" }
    );
    // Directory keepers with this sentinel identify regenerable plans for
    // revalidation; ordinary duplicate keepers are files with real sizes.
    let safety_checks = rels
        .iter()
        .map(|rel| (fp_fs::scan::rel_to_path(&root, rel), u64::MAX))
        .collect();
    b.finish(
        store,
        PlanKind::Duplicates,
        title,
        &format!("moved to the {BIN}"),
        vec![scan.folder.id],
        &req.scan_id,
        root,
        safety_checks,
    )
}

// ---------------------------------------------------- folder duplicates

const SETS_PAGE: u32 = 50;
const SETS_PAGE_MAX: u32 = 200;

/// A page of identical folders, most space to free first.
pub fn folder_duplicates_page(
    store: &Store,
    req: &FolderDuplicatesListRequest,
) -> Result<FolderDuplicatesPage, AppError> {
    let (_, root) = completed_scan(store, &req.scan_id)?;
    let offset = fp_store::files::parse_cursor(req.page.cursor.as_deref())?;
    let limit = req.page.limit.unwrap_or(SETS_PAGE).clamp(1, SETS_PAGE_MAX);
    ensure_folders(store, &req.scan_id)?;
    let key = folder_set_key(&req.scan_id);
    let (set_count, recoverable_bytes) = store.folder_set_totals(&key)?;
    let mut items = Vec::new();
    for row in store.folder_set_rows(&key, offset, limit)? {
        let mut members = store.folder_set_members(&key, &row.set_id)?;
        members.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then(a.0.cmp(&b.0)));
        let folders: Vec<DuplicateFolder> = members
            .into_iter()
            .map(|(rel, ctx)| DuplicateFolder {
                path: fp_fs::scan::rel_to_path(&root, &rel)
                    .to_string_lossy()
                    .into_owned(),
                name: rel.rsplit('/').next().unwrap_or(&rel).to_string(),
                rel_path: rel,
                context: context_from(&ctx),
            })
            .collect();
        items.push(FolderDuplicateSet {
            set_id: row.set_id,
            size_bytes: row.size,
            file_count: row.file_count,
            suggested_keep_rel_path: folders
                .first()
                .map(|f| f.rel_path.clone())
                .unwrap_or_default(),
            folders,
            recoverable_bytes: row.recoverable,
        });
    }
    Ok(FolderDuplicatesPage {
        items,
        next_cursor: (offset + limit < set_count).then(|| format!("o{}", offset + limit)),
        set_count,
        recoverable_bytes,
        checked: store.scan_dupes_checked(&req.scan_id)?,
    })
}

/// Plan moving whole duplicate folders to the Trash, always keeping at least
/// one copy of each set.
pub fn folder_duplicates_preview(
    store: &Store,
    req: &FolderPathsRequest,
) -> Result<StoredPlan, AppError> {
    check_paths(req)?;
    let (scan, root) = completed_scan(store, &req.scan_id)?;
    ensure_folders(store, &req.scan_id)?;
    let key = folder_set_key(&req.scan_id);
    let mut rels = Vec::new();
    for raw in &req.folder_paths {
        rels.push(rel_of(&root, raw).ok_or_else(|| bad_folder(raw))?);
    }
    no_nesting(&rels)?;
    let mut b = Builder::new(fp_core::dto::ConflictPolicy::KeepBoth);
    b.protect(store)?;
    b.noun = "folder";
    // Protected folders stay; their sets are handled as if the folder was not chosen.
    rels.retain(|rel| !b.skip_protected(&fp_fs::scan::rel_to_path(&root, rel), None));
    if rels.is_empty() {
        return Err(AppError::new(
            fp_core::ErrorCode::PathNotAllowed,
            "Everything chosen is in or around something you protected, so nothing would change.",
        )
        .with_details(serde_json::json!({ "skippedUserProtected": b.protected_skipped() })));
    }
    let mut by_set: HashMap<String, (Vec<String>, u64)> = HashMap::new();
    for rel in &rels {
        let set = store
            .folder_set_of(&key, rel)?
            .ok_or_else(|| bad_folder(rel))?;
        let e = by_set.entry(set.set_id).or_insert((vec![], set.size));
        e.0.push(rel.clone());
    }
    let mut sets: Vec<_> = by_set.into_iter().collect();
    sets.sort_by(|a, b| a.0.cmp(&b.0));
    for (set_id, (chosen, size)) in sets {
        let members = store.folder_set_members(&key, &set_id)?;
        if members.iter().all(|(m, _)| chosen.contains(m)) {
            return Err(
                AppError::invalid_input("At least one copy of each folder must be kept.")
                    .with_details(serde_json::json!({ "setId": set_id })),
            );
        }
        for (m, _) in members.iter().filter(|(m, _)| !chosen.contains(m)) {
            // The kept copy can't sit inside a folder being removed.
            if rels.iter().any(|r| m.starts_with(&format!("{r}/"))) {
                return Err(AppError::invalid_input(
                    "The copy that would be kept is inside a folder chosen for removal.",
                )
                .with_details(serde_json::json!({ "setId": set_id })));
            }
            b.folder_keepers.push(fp_fs::scan::rel_to_path(&root, m));
        }
        for rel in chosen {
            b.add_folder(&rel, fp_fs::scan::rel_to_path(&root, &rel), size);
        }
    }
    let n = rels.len();
    let title = format!(
        "Move {n} duplicate folder{} to {BIN}",
        if n == 1 { "" } else { "s" }
    );
    b.finish(
        store,
        PlanKind::Duplicates,
        title,
        &format!("moved to the {BIN}"),
        vec![scan.folder.id],
        &req.scan_id,
        root,
        vec![],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_project_folders_require_their_own_markers() {
        let dir = tempfile::tempdir().unwrap();
        let empty = Markers {
            by_dir: HashMap::new(),
        };
        let cases = [
            (".vite", "package.json"),
            ("coverage", "package.json"),
            (".dart_tool", "pubspec.yaml"),
            (".build", "Package.swift"),
            (".ruff_cache", "ruff.toml"),
        ];
        for (name, marker) in cases {
            assert!(regenerable(&empty, dir.path(), "", name).is_none());
            let markers = Markers {
                by_dir: HashMap::from([("".into(), HashSet::from([marker.into()]))]),
            };
            assert!(regenerable(&markers, dir.path(), "", name).is_some());
        }
        let markers = Markers {
            by_dir: HashMap::from([("".into(), HashSet::from(["Cartfile".into()]))]),
        };
        assert!(regenerable(&markers, dir.path(), "", "Carthage").is_none());
        assert!(regenerable(&markers, dir.path(), "Carthage", "Build").is_some());
        assert!(regenerable(&empty, dir.path(), "", "DerivedData").is_none());
        std::fs::create_dir(dir.path().join("App.xcodeproj")).unwrap();
        std::fs::write(dir.path().join("App.xcodeproj/project.pbxproj"), b"").unwrap();
        assert!(regenerable(&empty, dir.path(), "", "DerivedData").is_some());
    }
}
