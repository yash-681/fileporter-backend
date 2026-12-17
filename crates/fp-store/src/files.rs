//! Scanned file rows: batch insert during a scan, then filtered, sorted,
//! paged listing for the file browser.

use std::path::PathBuf;

use fp_core::dto::{FileItem, FileKind, FileListRequest, FileSortKey, Page, SortDirection};
use fp_core::{ids, AppError};
use fp_fs::scan::{rel_to_path, ScannedFile};
use rusqlite::{params, OptionalExtension, Row, ToSql};

use crate::{Store, StoreResult};

pub const DEFAULT_PAGE: u32 = 50;

/// `kind_totals`' result: `(kind, file_count, total_bytes)` per `FileKind`.
pub type KindTotals = Vec<(FileKind, u32, u64)>;
pub const MAX_PAGE: u32 = 500;

/// A file row joined with its scan root, so callers can build the real path.
#[derive(Debug, Clone)]
pub struct FileRecord {
    pub item: FileItem,
    pub rel_path: String,
    pub folder_id: String,
    pub root: PathBuf,
    pub is_hidden: bool,
    pub content_hash: Option<String>,
    /// First-64-KB hash prefix from a duplicate check (see `files_set_hashes`).
    pub partial_hash: Option<String>,
    /// Per-volume physical identity; shared by hard links in the same scan.
    pub file_identity: Option<String>,
    /// Number of hard links to this physical file across its volume.
    pub hard_link_count: Option<u64>,
    /// Bytes immediately freed if the file is deleted, where reported.
    pub private_bytes: Option<u64>,
    /// Same-volume identity shared by exact full clones.
    pub clone_identity: Option<String>,
}

impl FileRecord {
    pub fn abs_path(&self) -> PathBuf {
        rel_to_path(&self.root, &self.rel_path)
    }
}

fn kind_str(k: FileKind) -> &'static str {
    match k {
        FileKind::Document => "document",
        FileKind::Image => "image",
        FileKind::Video => "video",
        FileKind::Audio => "audio",
        FileKind::Archive => "archive",
        FileKind::Code => "code",
        FileKind::Other => "other",
    }
}

pub(crate) fn kind_from(s: &str) -> FileKind {
    match s {
        "document" => FileKind::Document,
        "image" => FileKind::Image,
        "video" => FileKind::Video,
        "audio" => FileKind::Audio,
        "archive" => FileKind::Archive,
        "code" => FileKind::Code,
        _ => FileKind::Other,
    }
}

/// Columns read by [`file_from_row`], in order.
pub(crate) const SELECT: &str =
    "SELECT fl.id, fl.name, fl.rel_path, fl.extension, fl.size_bytes, fl.created_at,
        fl.modified_at, fl.file_kind, fl.is_placeholder, fl.is_symlink, fl.is_hidden,
        fl.content_hash, g.id, g.path, fl.partial_hash, fl.allocated_bytes, fl.file_identity,
        fl.hard_link_count, fl.private_bytes, fl.clone_identity
    FROM files fl
    JOIN scans s ON s.id = fl.scan_id AND s.status NOT IN ('replaced', 'cancelled', 'failed')
    JOIN granted_folders g ON g.id = s.folder_id";

pub(crate) fn file_from_row(r: &Row<'_>) -> rusqlite::Result<FileRecord> {
    let rel_path: String = r.get(2)?;
    let root = PathBuf::from(r.get::<_, String>(13)?);
    let mut location: Vec<String> = rel_path.split('/').map(str::to_string).collect();
    location.pop(); // the file name itself
    let item = FileItem {
        id: r.get(0)?,
        name: r.get(1)?,
        path: rel_to_path(&root, &rel_path).to_string_lossy().into_owned(),
        location,
        extension: r.get(3)?,
        size_bytes: r.get::<_, i64>(4)? as u64,
        allocated_bytes: r
            .get::<_, Option<i64>>(15)?
            .map(|bytes| bytes.max(0) as u64),
        created_at: r.get(5)?,
        modified_at: r.get(6)?,
        file_kind: kind_from(&r.get::<_, String>(7)?),
        is_placeholder: r.get(8)?,
        is_symlink: r.get(9)?,
        // Filled in by `files_list` for the page it returns; a cheap,
        // bounded enrichment this base row mapping doesn't do itself.
        duplicate_group_id: None,
        is_suggested_keep: None,
    };
    Ok(FileRecord {
        item,
        rel_path,
        is_hidden: r.get(10)?,
        content_hash: r.get(11)?,
        partial_hash: r.get(14)?,
        file_identity: r.get(16)?,
        hard_link_count: r
            .get::<_, Option<i64>>(17)?
            .map(|count| count.max(0) as u64),
        private_bytes: r
            .get::<_, Option<i64>>(18)?
            .map(|bytes| bytes.max(0) as u64),
        clone_identity: r.get(19)?,
        folder_id: r.get(12)?,
        root,
    })
}

/// Duplicate groups of scan `?1`: `size_bytes, content_hash, n` (copies).
const DUP_KEYS: &str = "SELECT size_bytes, content_hash, COUNT(*) AS n FROM files
    WHERE scan_id = ?1 AND removed_at IS NULL AND content_hash IS NOT NULL
    GROUP BY size_bytes, content_hash HAVING COUNT(*) > 1";

/// Order of a duplicate group's files: the first is the copy suggested to
/// keep (oldest modified, then shortest path). Shared by `duplicates_list`
/// and the duplicate suggestions so both pick the same copy.
pub const KEEP_ORDER: &str =
    "fl.modified_at IS NULL, fl.modified_at, length(fl.rel_path), fl.rel_path";

/// Escape `%`, `_` and `\` for a `LIKE … ESCAPE '\'` pattern.
pub(crate) fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// A timestamp filter in the stored form (RFC 3339 UTC, whole seconds), so
/// it compares correctly as text.
fn time_filter(v: Option<&str>, field: &str) -> Result<Option<String>, AppError> {
    let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    fp_core::time::parse(v)
        .map(|t| Some(fp_core::time::to_rfc3339(t)))
        .ok_or_else(|| {
            AppError::invalid_input("Dates must look like 2026-03-31T00:00:00Z.")
                .with_details(serde_json::json!({ "field": field }))
        })
}

type SqlArgs = Vec<Box<dyn ToSql>>;

/// WHERE clause (over `files fl`) and its arguments for a listing.
fn list_filter(req: &FileListRequest) -> Result<(String, SqlArgs), AppError> {
    let mut sql = String::from("fl.scan_id = ? AND fl.removed_at IS NULL");
    let mut args: SqlArgs = vec![Box::new(req.scan_id.clone())];
    if let Some(kind) = req.kind {
        sql.push_str(" AND fl.file_kind = ?");
        args.push(Box::new(kind_str(kind)));
    }
    if let Some(q) = req
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        sql.push_str(" AND fl.name_key LIKE ? ESCAPE '\\'");
        args.push(Box::new(format!(
            "%{}%",
            like_escape(&fp_core::text::name_key(q))
        )));
    }
    if let (Some(lo), Some(hi)) = (req.min_size, req.max_size) {
        if lo > hi {
            return Err(AppError::invalid_input(
                "The smallest size must not be bigger than the largest.",
            )
            .with_details(serde_json::json!({ "field": "minSize" })));
        }
    }
    if let Some(lo) = req.min_size {
        sql.push_str(" AND fl.size_bytes >= ?");
        args.push(Box::new(lo.min(i64::MAX as u64) as i64));
    }
    if let Some(hi) = req.max_size {
        sql.push_str(" AND fl.size_bytes <= ?");
        args.push(Box::new(hi.min(i64::MAX as u64) as i64));
    }
    let after = time_filter(req.modified_after.as_deref(), "modifiedAfter")?;
    let before = time_filter(req.modified_before.as_deref(), "modifiedBefore")?;
    if let Some(a) = after {
        sql.push_str(" AND fl.modified_at >= ?");
        args.push(Box::new(a));
    }
    if let Some(b) = before {
        sql.push_str(" AND fl.modified_at < ?");
        args.push(Box::new(b));
    }
    if let Some(p) = req.path_prefix.as_deref() {
        push_path_prefix(&mut sql, &mut args, p)?;
    }
    Ok((sql, args))
}

/// Appends a `pathPrefix` scope: files whose relative path is exactly
/// `raw` (cleaned) or inside it. See [`fp_core::text::clean_path_prefix`].
pub(crate) fn push_path_prefix(
    sql: &mut String,
    args: &mut SqlArgs,
    raw: &str,
) -> Result<(), AppError> {
    if let Some(prefix) = fp_core::text::clean_path_prefix(raw)? {
        sql.push_str(" AND (fl.rel_path = ? OR fl.rel_path LIKE ? ESCAPE '\\')");
        let like = format!("{}/%", like_escape(&prefix));
        args.push(Box::new(prefix));
        args.push(Box::new(like));
    }
    Ok(())
}

/// A category tab sorted by size or date: have SQLite walk the sort
/// column's index (`files_live_size` / `files_live_modified`, which hold the
/// kind, so other kinds are skipped in the index) rather than sort the whole
/// category from `files_live_kind`. `+` keeps a term from being used to pick
/// an index.
fn steer_kind(cond: &str) -> String {
    cond.replace("fl.file_kind = ?", "+fl.file_kind = ?")
}

/// Cursors are opaque to the UI; internally `o<offset>`. Scan results don't
/// change after completion, so offsets are stable.
pub fn parse_cursor(c: Option<&str>) -> Result<u32, AppError> {
    match c {
        None => Ok(0),
        Some(c) => c
            .strip_prefix('o')
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| AppError::invalid_input("Invalid page cursor.")),
    }
}

impl Store {
    /// Insert scanned files for `scan_id` in one transaction.
    pub fn files_insert(&self, scan_id: &str, files: &[ScannedFile]) -> StoreResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO files(id, scan_id, rel_path, name, name_key, extension, size_bytes,
                    created_at, modified_at, file_kind, is_hidden, is_symlink, is_placeholder,
                    allocated_bytes, file_identity, hard_link_count, private_bytes, clone_identity)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            )?;
            for f in files {
                stmt.execute(params![
                    ids::new_id(ids::FILE),
                    scan_id,
                    f.rel_path,
                    f.name,
                    fp_core::text::name_key(&f.name),
                    f.extension,
                    f.size_bytes as i64,
                    f.created.map(fp_core::time::to_rfc3339),
                    f.modified.map(fp_core::time::to_rfc3339),
                    kind_str(f.kind),
                    f.is_hidden,
                    f.is_symlink,
                    f.is_placeholder,
                    f.allocated_bytes
                        .and_then(|bytes| i64::try_from(bytes).ok()),
                    f.file_identity,
                    f.hard_link_count
                        .and_then(|count| i64::try_from(count).ok()),
                    f.private_bytes.and_then(|bytes| i64::try_from(bytes).ok()),
                    f.clone_identity,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// One page of a scan's files. Returns `Ok(Err(..))` for bad input so the
    /// caller can tell validation errors from database errors.
    ///
    /// The first page (no cursor) also carries `total`: how many files match
    /// the filters. It's one `COUNT(*)` with the same conditions, answered
    /// from the scan's indexes; later pages leave it out to stay fast.
    ///
    /// Every sort reads the page from an index instead of sorting the whole
    /// scan (measured on a 194K-file scan with SQLite 3.46):
    /// - name and location: the planner walks `files_live_name` /
    ///   `files_scan_path` by itself;
    /// - size and modified: see [`Store::sort_bound`] (60-200 ms -> <1 ms);
    /// - kind: `files_live_kind` ascending; descending, kind by kind
    ///   (see [`Store::files_page_by_kind`]).
    pub fn files_list(
        &self,
        req: &FileListRequest,
    ) -> StoreResult<Result<Page<FileItem>, AppError>> {
        let offset = match parse_cursor(req.page.cursor.as_deref()) {
            Ok(o) => o,
            Err(e) => return Ok(Err(e)),
        };
        let limit = req.page.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let (cond, args) = match list_filter(req) {
            Ok(f) => f,
            Err(e) => return Ok(Err(e)),
        };
        let sort = req.sort.unwrap_or(FileSortKey::Name);
        let desc = match sort {
            FileSortKey::Largest => true,
            _ => req.direction.unwrap_or(SortDirection::Asc) == SortDirection::Desc,
        };
        let dir = if desc { "DESC" } else { "ASC" };
        // Fetch one extra row to know whether there is a next page.
        let want = limit + 1;
        let (mut items, total) = if sort == FileSortKey::Kind && desc {
            self.files_page_by_kind(&cond, &args, desc, offset, want, req.page.cursor.is_none())?
        } else {
            let total = if req.page.cursor.is_none() {
                let refs: Vec<&dyn ToSql> = args.iter().map(|a| a.as_ref()).collect();
                let n: i64 = self.read().query_row(
                    &format!("SELECT COUNT(*) FROM files fl WHERE {cond}"),
                    refs.as_slice(),
                    |r| r.get(0),
                )?;
                Some(n as u64)
            } else {
                None
            };
            let (order, bound_col) = match sort {
                FileSortKey::Size | FileSortKey::Largest => (
                    format!("fl.size_bytes {dir}, fl.name_key ASC"),
                    Some("fl.size_bytes"),
                ),
                // Files without a timestamp sort last either way.
                FileSortKey::Modified => (
                    format!("fl.modified_at {dir} NULLS LAST, fl.name_key ASC"),
                    Some("fl.modified_at"),
                ),
                FileSortKey::Location => (format!("fl.rel_path {dir}"), None),
                FileSortKey::Kind => ("fl.file_kind ASC, fl.name_key ASC".to_string(), None),
                FileSortKey::Name => (format!("fl.name_key {dir}"), None),
            };
            let mut cond = cond;
            let mut args = args;
            if let Some(col) = bound_col {
                if let Some(b) = self.sort_bound(&cond, &args, col, desc, offset + limit)? {
                    cond = steer_kind(&cond);
                    cond.push_str(&format!(" AND {col} {} ?", if desc { ">=" } else { "<=" }));
                    args.push(Box::new(b));
                }
            }
            let sql = format!("{SELECT} WHERE {cond} ORDER BY {order}, fl.id ASC LIMIT ? OFFSET ?");
            args.push(Box::new(want));
            args.push(Box::new(offset));
            let conn = self.read();
            let mut stmt = conn.prepare(&sql)?;
            let refs: Vec<&dyn ToSql> = args.iter().map(|a| a.as_ref()).collect();
            let items: Vec<FileItem> = stmt
                .query_map(refs.as_slice(), file_from_row)?
                .map(|r| r.map(|f| f.item))
                .collect::<Result<_, _>>()?;
            (items, total)
        };
        let next_cursor = (items.len() > limit as usize).then(|| {
            items.truncate(limit as usize);
            format!("o{}", offset + limit)
        });
        if self.scan_dupes_checked(&req.scan_id)? {
            let ids: Vec<String> = items.iter().map(|f| f.id.clone()).collect();
            let flags =
                self.file_duplicate_flags(&crate::dupes::folder_set_key(&req.scan_id), &ids)?;
            for f in &mut items {
                if let Some((group_id, is_keep)) = flags.get(&f.id) {
                    f.duplicate_group_id = Some(group_id.clone());
                    f.is_suggested_keep = Some(*is_keep);
                }
            }
        }
        Ok(Ok(Page {
            items,
            next_cursor,
            total,
        }))
    }

    /// For a sort on one column (size, modified): that column's value in the
    /// row at position `last` (0-based) of the sorted list, which the page
    /// (rows `last - limit ..= last`, ties broken by name) can't go past.
    /// Found by walking the column's index (a single-column order SQLite
    /// reads straight from the index), then the page is read with
    /// `col >= value` (`<=` ascending): a range of that index, sorted by
    /// name only within it. SQLite 3.46 otherwise sorts every row of the
    /// scan for `ORDER BY col, name_key, id`, even with the index there.
    ///
    /// `None` when there's no such row (the list ends sooner) or it has no
    /// value (a missing timestamp: those sort last): the page then needs no
    /// bound.
    fn sort_bound(
        &self,
        cond: &str,
        args: &SqlArgs,
        col: &str,
        desc: bool,
        last: u32,
    ) -> StoreResult<Option<rusqlite::types::Value>> {
        let dir = if desc { "DESC" } else { "ASC" };
        let cond = steer_kind(cond);
        let sql = format!(
            "SELECT {col} FROM files fl WHERE {cond} AND {col} IS NOT NULL
             ORDER BY {col} {dir} LIMIT 1 OFFSET ?"
        );
        let mut refs: Vec<&dyn ToSql> = args.iter().map(|a| a.as_ref()).collect();
        refs.push(&last);
        Ok(self
            .read()
            .query_row(&sql, refs.as_slice(), |r| r.get(0))
            .optional()?)
    }

    /// A page sorted by kind (then name), read kind by kind: how many rows
    /// each kind has (from the kind indexes), then only the kinds the page
    /// reaches, each in name order from `files_live_kind`. A plain
    /// `ORDER BY file_kind DESC, name_key` sorted the whole scan (220 ms;
    /// now ~12 ms, the counts).
    /// Also returns the total (the sum of the counts) when asked.
    fn files_page_by_kind(
        &self,
        cond: &str,
        args: &SqlArgs,
        desc: bool,
        offset: u32,
        want: u32,
        with_total: bool,
    ) -> StoreResult<(Vec<FileItem>, Option<u64>)> {
        let refs: Vec<&dyn ToSql> = args.iter().map(|a| a.as_ref()).collect();
        let mut counts: Vec<(String, u64)> = {
            let conn = self.read();
            let mut stmt = conn.prepare(&format!(
                "SELECT fl.file_kind, COUNT(*) FROM files fl WHERE {cond}
                 GROUP BY fl.file_kind ORDER BY fl.file_kind"
            ))?;
            let rows = stmt
                .query_map(refs.as_slice(), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        if desc {
            counts.reverse();
        }
        let total = with_total.then(|| counts.iter().map(|c| c.1).sum());
        let sql = format!(
            "{SELECT} WHERE {cond} AND fl.file_kind = ?
             ORDER BY fl.name_key ASC, fl.id ASC LIMIT ? OFFSET ?"
        );
        let mut skip = u64::from(offset);
        let mut items = Vec::new();
        let conn = self.read();
        let mut stmt = conn.prepare(&sql)?;
        for (kind, n) in counts {
            if skip >= n {
                skip -= n;
                continue;
            }
            let left = i64::from(want) - items.len() as i64;
            if left <= 0 {
                break;
            }
            let mut r = refs.clone();
            let skip_now = skip as i64;
            r.push(&kind);
            r.push(&left);
            r.push(&skip_now);
            for f in stmt.query_map(r.as_slice(), file_from_row)? {
                items.push(f?.item);
            }
            skip = 0;
        }
        Ok((items, total))
    }

    /// A file by ID, only if its folder is still granted.
    /// Every file in a scan, by relative path.
    pub fn files_for_scan(&self, scan_id: &str) -> StoreResult<Vec<FileRecord>> {
        let conn = self.read();
        let mut stmt = conn.prepare(&format!(
            "{SELECT} WHERE fl.scan_id = ?1 AND fl.removed_at IS NULL ORDER BY fl.rel_path"
        ))?;
        let rows = stmt
            .query_map(params![scan_id], file_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Every file in a scan by relative path, read 5,000 rows at a time so a
    /// big scan never sits in memory whole (the connection isn't held between
    /// chunks).
    pub fn files_iter(&self, scan_id: &str) -> ScanFiles<'_> {
        ScanFiles {
            store: self,
            scan_id: scan_id.to_string(),
            after: None,
            buf: Vec::new().into_iter(),
            done: false,
        }
    }

    fn files_after(
        &self,
        scan_id: &str,
        after: Option<&str>,
        limit: u32,
    ) -> StoreResult<Vec<FileRecord>> {
        let conn = self.read();
        let mut stmt = conn.prepare_cached(&format!(
            "{SELECT} WHERE fl.scan_id = ?1 AND fl.removed_at IS NULL AND fl.rel_path > ?2
             ORDER BY fl.rel_path LIMIT ?3"
        ))?;
        let rows = stmt
            .query_map(params![scan_id, after.unwrap_or(""), limit], file_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// A file moved within the scanned folder (by relative path).
    pub fn file_move_rel(&self, scan_id: &str, from: &str, to: &str) -> StoreResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        row_move(&tx, scan_id, from, to)?;
        tx.commit()?;
        Ok(())
    }

    /// Mark a file gone from (or back in) the scanned folder.
    pub fn file_set_removed(&self, scan_id: &str, rel: &str, removed: bool) -> StoreResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        row_set_removed(&tx, scan_id, rel, removed, &fp_core::time::now())?;
        tx.commit()?;
        Ok(())
    }

    /// A copy of `from` now exists at `to` in the same folder.
    pub fn file_copy_rel(&self, scan_id: &str, from: &str, to: &str) -> StoreResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        row_copy(&tx, scan_id, from, scan_id, to)?;
        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------------- duplicates

    /// Sizes worth hashing, ascending, with how many files have each: sizes
    /// shared by at least two files that aren't empty, symlinks or cloud
    /// placeholders. Small (one pair per size), so callers can then load the
    /// files a few sizes at a time with [`Store::dup_candidates_between`].
    pub fn dup_sizes(&self, scan_id: &str) -> StoreResult<Vec<(u64, u32)>> {
        let conn = self.read();
        let mut stmt = conn.prepare(
            "SELECT size_bytes, COUNT(*) FROM files WHERE scan_id = ?1 AND removed_at IS NULL
               AND size_bytes > 0 AND is_symlink = 0 AND is_placeholder = 0
             GROUP BY size_bytes HAVING COUNT(*) > 1 ORDER BY size_bytes",
        )?;
        let rows = stmt
            .query_map(params![scan_id], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Hashing candidates with `lo <= size <= hi`, by size then path. Includes
    /// sizes held by a single file in that range; callers group by size.
    pub fn dup_candidates_between(
        &self,
        scan_id: &str,
        lo: u64,
        hi: u64,
    ) -> StoreResult<Vec<FileRecord>> {
        let conn = self.read();
        let mut stmt = conn.prepare_cached(&format!(
            "{SELECT} WHERE fl.scan_id = ?1 AND fl.removed_at IS NULL
               AND fl.size_bytes BETWEEN ?2 AND ?3
               AND fl.is_symlink = 0 AND fl.is_placeholder = 0
             ORDER BY fl.size_bytes, fl.rel_path"
        ))?;
        let rows = stmt
            .query_map(params![scan_id, lo as i64, hi as i64], file_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Record `(file id, first-64-KB hash, full hash)` in one transaction.
    pub fn files_set_hashes(
        &self,
        hashes: &[(String, Option<String>, Option<String>)],
    ) -> StoreResult<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let now = fp_core::time::now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE files SET partial_hash = ?2, content_hash = ?3, hashed_at = ?4 WHERE id = ?1",
            )?;
            for (id, partial, full) in hashes {
                stmt.execute(params![id, partial, full, full.as_ref().map(|_| &now)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Duplicate groups (files sharing size and full hash): how many groups,
    /// files in them, and bytes freed by keeping one copy of each.
    pub fn dup_totals(&self, scan_id: &str) -> StoreResult<(u32, u32, u64)> {
        Ok(self.read().query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(n), 0), COALESCE(SUM(size_bytes * (n - 1)), 0)
                 FROM ({DUP_KEYS})"
            ),
            params![scan_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64)),
        )?)
    }

    /// One page of duplicate groups as `(size, hash, copies)`, most space
    /// to free first.
    pub fn dup_group_keys(
        &self,
        scan_id: &str,
        offset: u32,
        limit: u32,
    ) -> StoreResult<Vec<(u64, String, u32)>> {
        let conn = self.read();
        let mut stmt = conn.prepare(&format!(
            "SELECT size_bytes, content_hash, n FROM ({DUP_KEYS})
             ORDER BY size_bytes * (n - 1) DESC, size_bytes DESC, content_hash
             LIMIT ?2 OFFSET ?3"
        ))?;
        let rows = stmt
            .query_map(params![scan_id, limit, offset], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Files of one duplicate group: the copy to suggest keeping first
    /// (oldest modified, then shortest path), then the rest by path, at most
    /// `limit` in all (`None`: every file).
    pub fn dup_group_files(
        &self,
        scan_id: &str,
        size: u64,
        hash: &str,
        limit: Option<u32>,
    ) -> StoreResult<Vec<FileRecord>> {
        let conn = self.read();
        let base = format!(
            "{SELECT} WHERE fl.scan_id = ?1 AND fl.size_bytes = ?2 AND fl.content_hash = ?3
               AND fl.removed_at IS NULL"
        );
        let mut keep = conn.prepare_cached(&format!("{base} ORDER BY {KEEP_ORDER} LIMIT 1"))?;
        let Some(first) = keep
            .query_row(params![scan_id, size as i64, hash], file_from_row)
            .optional()?
        else {
            return Ok(vec![]);
        };
        let rest_limit = limit.map_or(-1, |l| i64::from(l.saturating_sub(1)));
        // `+rel_path`: sort the group's few rows instead of letting SQLite
        // walk the whole scan in path-index order (85 ms -> <1 ms per group).
        let mut rest = conn.prepare_cached(&format!(
            "{base} AND fl.id <> ?4 ORDER BY +fl.rel_path LIMIT ?5"
        ))?;
        let mut files = vec![first];
        let id = files[0].item.id.clone();
        for r in rest.query_map(
            params![scan_id, size as i64, hash, id, rest_limit],
            file_from_row,
        )? {
            files.push(r?);
        }
        Ok(files)
    }

    /// Every file of each duplicate group that contains one of `file_ids`.
    pub fn dup_groups_for_files(
        &self,
        scan_id: &str,
        file_ids: &[String],
    ) -> StoreResult<Vec<Vec<FileRecord>>> {
        let mut keys: Vec<(u64, String)> = Vec::new();
        {
            let conn = self.read();
            let mut stmt = conn.prepare_cached(
                "SELECT size_bytes, content_hash FROM files
                 WHERE id = ?1 AND scan_id = ?2 AND removed_at IS NULL AND content_hash IS NOT NULL",
            )?;
            for id in file_ids {
                if let Some(k) = stmt
                    .query_row(params![id, scan_id], |r| {
                        Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
                    })
                    .optional()?
                {
                    keys.push(k);
                }
            }
        }
        keys.sort();
        keys.dedup();
        let mut groups = Vec::new();
        for (size, hash) in keys {
            let files = self.dup_group_files(scan_id, size, &hash, None)?;
            if files.len() > 1 {
                groups.push(files);
            }
        }
        Ok(groups)
    }

    pub fn scan_mark_dupes_checked(&self, scan_id: &str) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE scans SET dupes_checked_at = ?2 WHERE id = ?1",
            params![scan_id, fp_core::time::now()],
        )?;
        Ok(())
    }

    pub fn scan_dupes_checked(&self, scan_id: &str) -> StoreResult<bool> {
        Ok(self
            .read()
            .query_row(
                "SELECT dupes_checked_at IS NOT NULL FROM scans WHERE id = ?1",
                params![scan_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// File count and bytes per kind for a scan. `path_prefix`, if given,
    /// scopes this to a subfolder (see [`fp_core::text::clean_path_prefix`]).
    pub fn kind_totals(
        &self,
        scan_id: &str,
        path_prefix: Option<&str>,
    ) -> StoreResult<Result<KindTotals, AppError>> {
        let mut sql =
            "SELECT file_kind, COUNT(*), COALESCE(SUM(size_bytes), 0) FROM files fl WHERE fl.scan_id = ?1 AND fl.removed_at IS NULL".to_string();
        let mut args: SqlArgs = vec![Box::new(scan_id.to_string())];
        if let Some(p) = path_prefix {
            if let Err(e) = push_path_prefix(&mut sql, &mut args, p) {
                return Ok(Err(e));
            }
        }
        sql.push_str(" GROUP BY file_kind");
        let conn = self.read();
        let mut stmt = conn.prepare(&sql)?;
        let refs: Vec<&dyn ToSql> = args.iter().map(|a| a.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |r| {
                Ok((
                    kind_from(&r.get::<_, String>(0)?),
                    r.get::<_, u32>(1)?,
                    r.get::<_, i64>(2)? as u64,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Ok(rows))
    }

    pub fn file_get(&self, file_id: &str) -> StoreResult<Option<FileRecord>> {
        Ok(self
            .read()
            .query_row(
                &format!(
                    "{SELECT} WHERE fl.id = ?1 AND fl.removed_at IS NULL AND g.revoked_at IS NULL"
                ),
                params![file_id],
                file_from_row,
            )
            .optional()?)
    }

    /// The given files of one scan, in request order; `None` for an ID that
    /// isn't a current file of that scan (or whose folder was revoked).
    pub fn files_get_in_scan(
        &self,
        scan_id: &str,
        file_ids: &[String],
    ) -> StoreResult<Vec<Option<FileRecord>>> {
        let conn = self.read();
        let mut stmt = conn.prepare_cached(&format!(
            "{SELECT} WHERE fl.id = ?1 AND fl.scan_id = ?2 AND fl.removed_at IS NULL AND g.revoked_at IS NULL"
        ))?;
        let mut out = Vec::with_capacity(file_ids.len());
        for id in file_ids {
            out.push(
                stmt.query_row(params![id, scan_id], file_from_row)
                    .optional()?,
            );
        }
        Ok(out)
    }

    pub fn files_count(&self, scan_id: &str) -> StoreResult<u32> {
        Ok(self.read().query_row(
            "SELECT COUNT(*) FROM files WHERE scan_id = ?1 AND removed_at IS NULL",
            params![scan_id],
            |r| r.get(0),
        )?)
    }
}

/// Iterator from [`Store::files_iter`].
pub struct ScanFiles<'a> {
    store: &'a Store,
    scan_id: String,
    after: Option<String>,
    buf: std::vec::IntoIter<FileRecord>,
    done: bool,
}

impl Iterator for ScanFiles<'_> {
    type Item = StoreResult<FileRecord>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(f) = self.buf.next() {
            return Some(Ok(f));
        }
        if self.done {
            return None;
        }
        match self
            .store
            .files_after(&self.scan_id, self.after.as_deref(), 5000)
        {
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
            Ok(page) => {
                self.done = page.len() < 5000;
                self.after = page.last().map(|f| f.rel_path.clone());
                self.buf = page.into_iter();
                self.buf.next().map(Ok)
            }
        }
    }
}

// ------------------------------------------------- single-row edits
//
// `(scan_id, rel_path)` is unique over live *and* removed rows. When a file
// lands on a path that already has a row (a Replace: the file that was there
// went to the Trash, its row only marked removed), that row is parked first:
// renamed to [`parked_rel`] and marked removed. It then can't be revived
// with stale size/hash in place of the new file, nor block the move, and an
// undo that restores the replaced file finds it again (see
// [`row_set_removed`]). A path holds at most one parked row; a newer replace
// drops the older one.

/// Where the removed row of a replaced file at `rel` is kept. Real relative
/// paths never start with `/`, so this can't clash with a file, and it falls
/// outside every folder range (`rel >= 'p/' AND rel < 'p0'`).
pub fn parked_rel(rel: &str) -> String {
    format!("/{rel}")
}

fn live_row(conn: &rusqlite::Connection, scan_id: &str, rel: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "SELECT 1 FROM files WHERE scan_id = ?1 AND rel_path = ?2 AND removed_at IS NULL",
    )?
    .exists(params![scan_id, rel])
}

/// Park whatever row holds `rel` (see above).
fn park(conn: &rusqlite::Connection, scan_id: &str, rel: &str) -> rusqlite::Result<()> {
    let parked = parked_rel(rel);
    let held = conn
        .prepare_cached("SELECT 1 FROM files WHERE scan_id = ?1 AND rel_path = ?2")?
        .exists(params![scan_id, rel])?;
    if !held {
        return Ok(());
    }
    conn.prepare_cached("DELETE FROM files WHERE scan_id = ?1 AND rel_path = ?2")?
        .execute(params![scan_id, parked])?;
    conn.prepare_cached(
        "UPDATE files SET rel_path = ?3, removed_at = COALESCE(removed_at, ?4)
         WHERE scan_id = ?1 AND rel_path = ?2",
    )?
    .execute(params![scan_id, rel, parked, fp_core::time::now()])?;
    Ok(())
}

/// The live row at `from` now sits at `to`; a row already at `to` (the
/// replaced file) is parked.
pub(crate) fn row_move(
    conn: &rusqlite::Connection,
    scan_id: &str,
    from: &str,
    to: &str,
) -> rusqlite::Result<usize> {
    if from == to || !live_row(conn, scan_id, from)? {
        return Ok(0);
    }
    park(conn, scan_id, to)?;
    let name = to.rsplit('/').next().unwrap_or(to);
    conn.prepare_cached(
        "UPDATE files SET rel_path = ?3, name = ?4, name_key = ?5
         WHERE scan_id = ?1 AND rel_path = ?2 AND removed_at IS NULL",
    )?
    .execute(params![
        scan_id,
        from,
        to,
        name,
        fp_core::text::name_key(name)
    ])
}

/// A file now at `to` in `to_scan` is a copy of `from` in `from_scan` (the
/// same scan for a copy, another for a move between folders, whose source
/// row may already be marked removed). A row already at `to` is parked.
pub(crate) fn row_copy(
    conn: &rusqlite::Connection,
    from_scan: &str,
    from: &str,
    to_scan: &str,
    to: &str,
) -> rusqlite::Result<usize> {
    let src_id: Option<String> = conn
        .prepare_cached(
            "SELECT id FROM files WHERE scan_id = ?1 AND rel_path = ?2
             ORDER BY removed_at IS NOT NULL LIMIT 1",
        )?
        .query_row(params![from_scan, from], |r| r.get(0))
        .optional()?;
    let Some(src_id) = src_id else { return Ok(0) };
    if from_scan == to_scan && from == to {
        return Ok(0);
    }
    park(conn, to_scan, to)?;
    let name = to.rsplit('/').next().unwrap_or(to);
    conn.prepare_cached(
        "INSERT INTO files(id, scan_id, rel_path, name, name_key, extension, size_bytes, created_at,
            modified_at, file_kind, is_hidden, is_symlink, is_placeholder, content_hash, hashed_at,
            partial_hash)
         SELECT ?3, ?4, ?5, ?6, ?7, extension, size_bytes, created_at, modified_at, file_kind,
            is_hidden, is_symlink, is_placeholder, content_hash, hashed_at, partial_hash
         FROM files WHERE id = ?1 AND scan_id = ?2",
    )?
    .execute(params![
        src_id,
        from_scan,
        ids::new_id(ids::FILE),
        to_scan,
        to,
        name,
        fp_core::text::name_key(name)
    ])
}

/// Mark the file at `rel` removed, or back. Back with no row at `rel` takes
/// the parked row of a file replaced there (an undo restoring it).
pub(crate) fn row_set_removed(
    conn: &rusqlite::Connection,
    scan_id: &str,
    rel: &str,
    removed: bool,
    now: &str,
) -> rusqlite::Result<usize> {
    if removed {
        return conn
            .prepare_cached(
                "UPDATE files SET removed_at = ?3
                 WHERE scan_id = ?1 AND rel_path = ?2 AND removed_at IS NULL",
            )?
            .execute(params![scan_id, rel, now]);
    }
    let n = conn
        .prepare_cached(
            "UPDATE files SET removed_at = NULL
             WHERE scan_id = ?1 AND rel_path = ?2 AND removed_at IS NOT NULL",
        )?
        .execute(params![scan_id, rel])?;
    let held = conn
        .prepare_cached("SELECT 1 FROM files WHERE scan_id = ?1 AND rel_path = ?2")?
        .exists(params![scan_id, rel])?;
    if n > 0 || held {
        return Ok(n);
    }
    conn.prepare_cached(
        "UPDATE files SET rel_path = ?2, removed_at = NULL WHERE scan_id = ?1 AND rel_path = ?3",
    )?
    .execute(params![scan_id, rel, parked_rel(rel)])
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use fp_core::dto::{FileKind, FileListRequest, FileSortKey, PageRequest, SortDirection};
    use fp_fs::scan::ScannedFile;

    use crate::scans::{ScanCounts, ScanStatus};
    use crate::Store;

    fn file(rel: &str, size: u64, kind: FileKind, mtime: Option<u64>) -> ScannedFile {
        let name = rel.rsplit('/').next().unwrap().to_string();
        ScannedFile {
            rel_path: rel.into(),
            extension: name.rsplit_once('.').map(|(_, e)| e.to_lowercase()),
            name,
            size_bytes: size,
            allocated_bytes: None,
            file_identity: None,
            hard_link_count: None,
            private_bytes: None,
            clone_identity: None,
            created: None,
            modified: mtime.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
            kind,
            is_hidden: false,
            is_symlink: false,
            is_placeholder: false,
        }
    }

    /// A rescan replaces the old rows and the file gives the space back
    /// (incremental auto-vacuum + WAL truncation), instead of growing.
    #[test]
    fn rescans_do_not_grow_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let s = Store::open(&db).unwrap();
        let f = s.folder_grant(Path::new("/x"), "x").unwrap();
        let rows: Vec<ScannedFile> = (0..5000)
            .map(|i| {
                file(
                    &format!("deep/folder/name/file-{i:05}.txt"),
                    i,
                    FileKind::Document,
                    None,
                )
            })
            .collect();
        let counts = ScanCounts {
            files: 5000,
            folders: 3,
            bytes: 0,
            skipped: 0,
            ..Default::default()
        };
        let on_disk = || -> u64 {
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                // Not DirEntry::metadata: on Windows that is the directory
                // listing's copy, which isn't updated while the file is open.
                .map(|e| std::fs::metadata(e.path()).unwrap().len())
                .sum()
        };
        let mut sizes = Vec::new();
        for round in 0..3 {
            let id = format!("scan-{round}");
            s.scan_create(&id, &format!("op-{round}"), &f.id, false)
                .unwrap();
            for chunk in rows.chunks(2000) {
                s.files_insert(&id, chunk).unwrap();
            }
            s.scan_complete(&id, counts.clone()).unwrap();
            sizes.push(on_disk());
        }
        let free: i64 = s
            .conn()
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(free, 0, "freed pages returned");
        assert!(
            sizes[2] < sizes[0] * 3 / 2,
            "rescans stay about one scan's size: {sizes:?}"
        );
        // Aborting a scan gives its rows back too.
        s.scan_create("scan-x", "op-x", &f.id, false).unwrap();
        s.files_insert("scan-x", &rows).unwrap();
        s.scan_abort("scan-x", ScanStatus::Cancelled).unwrap();
        assert!(on_disk() < sizes[0] * 3 / 2);
    }

    #[test]
    fn allocated_scan_total_counts_hard_links_once() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Home").unwrap();
        s.scan_create("scan-links", "op", &folder.id, false)
            .unwrap();

        let mut first = file("first.bin", 1000, FileKind::Other, None);
        first.allocated_bytes = Some(512);
        first.file_identity = Some("device:file".into());
        first.hard_link_count = Some(2);
        first.private_bytes = Some(256);
        let mut second = file("second.bin", 1000, FileKind::Other, None);
        second.allocated_bytes = Some(512);
        second.file_identity = first.file_identity.clone();
        second.hard_link_count = first.hard_link_count;
        second.private_bytes = first.private_bytes;
        s.files_insert("scan-links", &[first, second]).unwrap();
        s.scan_complete(
            "scan-links",
            ScanCounts {
                files: 2,
                bytes: 2000,
                ..Default::default()
            },
        )
        .unwrap();

        let summary = s.scan_latest().unwrap().unwrap();
        assert_eq!(summary.total_bytes, 2000);
        assert_eq!(summary.allocated_bytes, Some(512));
        assert_eq!(summary.private_bytes, Some(256));
    }

    #[test]
    fn allocated_scan_total_keeps_clone_private_allocation_in_upper_bound() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Home").unwrap();
        s.scan_create("scan-clones", "op", &folder.id, false)
            .unwrap();

        let mut first = file("clone-a.bin", 1000, FileKind::Other, None);
        first.allocated_bytes = Some(1024);
        first.hard_link_count = Some(1);
        first.clone_identity = Some("device:clone".into());
        first.private_bytes = Some(64);
        let mut second = file("clone-b.bin", 1000, FileKind::Other, None);
        second.allocated_bytes = Some(1024);
        second.hard_link_count = Some(1);
        second.clone_identity = first.clone_identity.clone();
        second.private_bytes = Some(32);
        s.files_insert("scan-clones", &[first, second]).unwrap();
        s.scan_complete(
            "scan-clones",
            ScanCounts {
                files: 2,
                bytes: 2000,
                ..Default::default()
            },
        )
        .unwrap();

        let summary = s.scan_latest().unwrap().unwrap();
        assert_eq!(summary.allocated_bytes, Some(2048));
        assert_eq!(summary.private_bytes, Some(96));
    }

    #[test]
    fn partial_clone_sharing_is_reported_as_allocation_bounds() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Home").unwrap();
        s.scan_create("scan-partial-clones", "op", &folder.id, false)
            .unwrap();

        let mut first = file("clone-a.bin", 1000, FileKind::Other, None);
        first.allocated_bytes = Some(1024);
        first.hard_link_count = Some(1);
        first.private_bytes = Some(640);
        let mut second = file("clone-b.bin", 1000, FileKind::Other, None);
        second.allocated_bytes = Some(1024);
        second.hard_link_count = Some(1);
        second.private_bytes = Some(512);
        s.files_insert("scan-partial-clones", &[first, second])
            .unwrap();
        s.scan_complete(
            "scan-partial-clones",
            ScanCounts {
                files: 2,
                bytes: 2000,
                ..Default::default()
            },
        )
        .unwrap();

        let summary = s.scan_latest().unwrap().unwrap();
        assert_eq!(summary.private_bytes, Some(1152));
        assert_eq!(summary.allocated_bytes, Some(2048));
        assert!(summary.private_bytes.unwrap() <= summary.allocated_bytes.unwrap());
    }

    #[test]
    fn allocated_scan_total_is_unknown_if_platform_metadata_is_missing() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Home").unwrap();
        s.scan_create("scan-unknown", "op", &folder.id, false)
            .unwrap();
        s.files_insert(
            "scan-unknown",
            &[file("file.bin", 1000, FileKind::Other, None)],
        )
        .unwrap();
        s.scan_complete(
            "scan-unknown",
            ScanCounts {
                files: 1,
                bytes: 1000,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(
            s.scan_latest().unwrap().unwrap().allocated_bytes,
            None,
            "unavailable allocation data must not look like zero bytes"
        );
    }

    #[test]
    fn private_total_is_unknown_for_links_outside_scan() {
        let s = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = s.folder_grant(dir.path(), "Home").unwrap();
        s.scan_create("scan-external-link", "op", &folder.id, false)
            .unwrap();
        let mut entry = file("linked.bin", 1000, FileKind::Other, None);
        entry.allocated_bytes = Some(1024);
        entry.private_bytes = Some(1024);
        entry.file_identity = Some("device:file".into());
        entry.hard_link_count = Some(2);
        s.files_insert("scan-external-link", &[entry]).unwrap();
        s.scan_complete("scan-external-link", ScanCounts::default())
            .unwrap();
        let summary = s.scan_latest().unwrap().unwrap();
        assert_eq!(summary.allocated_bytes, Some(1024));
        assert_eq!(summary.private_bytes, None);
    }

    fn setup() -> (Store, String) {
        let s = Store::open_in_memory().unwrap();
        let f = s
            .folder_grant(Path::new("/Users/alex/Downloads"), "Downloads")
            .unwrap();
        s.scan_create("scan-1", "op-1", &f.id, false).unwrap();
        s.files_insert(
            "scan-1",
            &[
                file(
                    "Work/Q3 Board Deck.pptx",
                    8_400_000,
                    FileKind::Document,
                    Some(300),
                ),
                file("IMG_4021.heic", 3_100_000, FileKind::Image, Some(100)),
                file(
                    "Re\u{301}sume\u{301}.pdf",
                    180_000,
                    FileKind::Document,
                    None,
                ),
                file("100%_done.txt", 10, FileKind::Document, Some(200)),
                file("notes.txt", 20, FileKind::Document, Some(50)),
            ],
        )
        .unwrap();
        s.scan_complete(
            "scan-1",
            ScanCounts {
                files: 5,
                folders: 1,
                bytes: 11_680_030,
                skipped: 0,
                ..Default::default()
            },
        )
        .unwrap();
        (s, f.id)
    }

    fn req(f: impl FnOnce(&mut FileListRequest)) -> FileListRequest {
        let mut r = FileListRequest {
            scan_id: "scan-1".into(),
            page: PageRequest::default(),
            ..Default::default()
        };
        f(&mut r);
        r
    }

    fn names(s: &Store, r: FileListRequest) -> Vec<String> {
        s.files_list(&r)
            .unwrap()
            .unwrap()
            .items
            .into_iter()
            .map(|i| i.name)
            .collect()
    }

    #[test]
    fn default_sort_is_name_case_insensitive() {
        let (s, _) = setup();
        assert_eq!(
            names(&s, req(|_| {})),
            vec![
                "100%_done.txt",
                "IMG_4021.heic",
                "notes.txt",
                "Q3 Board Deck.pptx",
                "Re\u{301}sume\u{301}.pdf"
            ]
        );
    }

    #[test]
    fn path_prefix_scopes_to_a_subfolder() {
        let (s, _) = setup();
        assert_eq!(
            names(&s, req(|r| r.path_prefix = Some("Work".into()))),
            vec!["Q3 Board Deck.pptx"]
        );
        // Case-insensitive (SQLite's default LIKE), leading/trailing slashes
        // and a `.` segment are ignored.
        assert_eq!(
            names(&s, req(|r| r.path_prefix = Some("/work/./".into()))),
            vec!["Q3 Board Deck.pptx"]
        );
        // No match.
        assert!(names(&s, req(|r| r.path_prefix = Some("Elsewhere".into()))).is_empty());
        // Empty / root-only is no scope at all.
        assert_eq!(names(&s, req(|r| r.path_prefix = Some("".into()))).len(), 5);
    }

    #[test]
    fn path_prefix_rejects_traversal() {
        let (s, _) = setup();
        let err = s
            .files_list(&req(|r| r.path_prefix = Some("../etc".into())))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, fp_core::ErrorCode::InvalidInput);
    }

    #[test]
    fn kind_totals_can_be_scoped_to_a_subfolder() {
        let (s, _) = setup();
        let whole = s.kind_totals("scan-1", None).unwrap().unwrap();
        let total_files: u32 = whole.iter().map(|(_, n, _)| n).sum();
        assert_eq!(total_files, 5);

        let scoped = s.kind_totals("scan-1", Some("Work")).unwrap().unwrap();
        assert_eq!(scoped, vec![(FileKind::Document, 1, 8_400_000)]);

        let err = s
            .kind_totals("scan-1", Some("../etc"))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, fp_core::ErrorCode::InvalidInput);
    }

    #[test]
    fn sort_by_size_desc_and_modified_nulls_last() {
        let (s, _) = setup();
        let by_size = names(
            &s,
            req(|r| {
                r.sort = Some(FileSortKey::Size);
                r.direction = Some(SortDirection::Desc);
            }),
        );
        assert_eq!(by_size[0], "Q3 Board Deck.pptx");
        let by_mod = names(
            &s,
            req(|r| {
                r.sort = Some(FileSortKey::Modified);
                r.direction = Some(SortDirection::Desc);
            }),
        );
        assert_eq!(by_mod.first().unwrap(), "Q3 Board Deck.pptx");
        assert_eq!(by_mod.last().unwrap(), "Re\u{301}sume\u{301}.pdf");
    }

    #[test]
    fn filter_and_unicode_insensitive_search() {
        let (s, _) = setup();
        assert_eq!(
            names(&s, req(|r| r.kind = Some(FileKind::Image))),
            vec!["IMG_4021.heic"]
        );
        // NFC query matches the NFD-stored name.
        assert_eq!(names(&s, req(|r| r.query = Some("RÉSUMÉ".into()))).len(), 1);
        // LIKE wildcards in the query are literal.
        assert_eq!(
            names(&s, req(|r| r.query = Some("%_".into()))),
            vec!["100%_done.txt"]
        );
        assert!(names(&s, req(|r| r.query = Some("zzz".into()))).is_empty());
    }

    #[test]
    fn size_and_date_filters_largest_and_total() {
        let (s, _) = setup();
        let page = |f: &dyn Fn(&mut FileListRequest)| {
            let mut r = req(|_| {});
            f(&mut r);
            s.files_list(&r).unwrap()
        };
        // Total on the first page counts every match, not just the page.
        let p = page(&|r| r.page.limit = Some(2)).unwrap();
        assert_eq!((p.items.len(), p.total), (2, Some(5)));
        let p2 = page(&|r| {
            r.page.limit = Some(2);
            r.page.cursor = p.next_cursor.clone();
        })
        .unwrap();
        assert_eq!(p2.total, None, "only the first page counts");
        // Total follows kind, search and size filters.
        let p = page(&|r| r.kind = Some(FileKind::Document)).unwrap();
        assert_eq!(p.total, Some(4));
        let p = page(&|r| r.query = Some("txt".into())).unwrap();
        assert_eq!(p.total, Some(2));
        let p = page(&|r| {
            r.min_size = Some(20);
            r.max_size = Some(3_100_000);
        })
        .unwrap();
        let mut got: Vec<_> = p.items.iter().map(|i| i.name.as_str()).collect();
        got.sort();
        assert_eq!(
            got,
            ["IMG_4021.heic", "Re\u{301}sume\u{301}.pdf", "notes.txt"]
        );
        assert_eq!(p.total, Some(3));
        assert!(page(&|r| r.min_size = Some(4_000_000)).unwrap().items.len() == 1);
        assert!(page(&|r| {
            r.min_size = Some(10);
            r.max_size = Some(1);
        })
        .is_err());
        // Dates: after is inclusive, before exclusive, undated files left out.
        let p = page(&|r| {
            r.modified_after = Some("1970-01-01T00:01:40Z".into());
            r.modified_before = Some("1970-01-01T00:05:00Z".into());
        })
        .unwrap();
        let mut got: Vec<_> = p.items.iter().map(|i| i.name.as_str()).collect();
        got.sort();
        assert_eq!(got, ["100%_done.txt", "IMG_4021.heic"]);
        // Other offsets are normalised to UTC.
        let p = page(&|r| r.modified_after = Some("1970-01-01T01:03:00+01:00".into())).unwrap();
        assert_eq!(p.items.len(), 2, "200 s and 300 s");
        let e = page(&|r| r.modified_before = Some("last tuesday".into())).unwrap_err();
        assert_eq!(e.details.unwrap()["field"], "modifiedBefore");
        // "largest" ignores the direction.
        let p = page(&|r| {
            r.sort = Some(FileSortKey::Largest);
            r.direction = Some(SortDirection::Asc);
        })
        .unwrap();
        assert_eq!(p.items[0].name, "Q3 Board Deck.pptx");
        assert_eq!(p.items[4].name, "100%_done.txt");
    }

    #[test]
    fn paging_with_cursor() {
        let (s, _) = setup();
        let p1 = s
            .files_list(&req(|r| r.page.limit = Some(2)))
            .unwrap()
            .unwrap();
        assert_eq!(p1.items.len(), 2);
        let c = p1.next_cursor.clone().unwrap();
        let p2 = s
            .files_list(&req(|r| {
                r.page.limit = Some(2);
                r.page.cursor = Some(c);
            }))
            .unwrap()
            .unwrap();
        let p3 = s
            .files_list(&req(|r| {
                r.page.limit = Some(2);
                r.page.cursor = p2.next_cursor.clone();
            }))
            .unwrap()
            .unwrap();
        assert_eq!(p3.items.len(), 1);
        assert!(p3.next_cursor.is_none());
        let bad = s
            .files_list(&req(|r| r.page.cursor = Some("nope".into())))
            .unwrap();
        assert!(bad.is_err());
    }

    #[test]
    fn items_have_paths_and_locations() {
        let (s, _) = setup();
        let page = s
            .files_list(&req(|r| r.query = Some("deck".into())))
            .unwrap()
            .unwrap();
        let deck = &page.items[0];
        assert_eq!(deck.location, vec!["Work"]);
        assert_eq!(
            Path::new(&deck.path),
            Path::new("/Users/alex/Downloads/Work/Q3 Board Deck.pptx")
        );
        assert_eq!(deck.modified_at.as_deref(), Some("1970-01-01T00:05:00Z"));
        let rec = s.file_get(&deck.id).unwrap().unwrap();
        assert_eq!(rec.rel_path, "Work/Q3 Board Deck.pptx");
    }

    #[test]
    fn new_scan_replaces_old_and_abort_cleans_up() {
        let (s, folder) = setup();
        assert_eq!(s.scan_latest().unwrap().unwrap().scan_id, "scan-1");

        s.scan_create("scan-2", "op-2", &folder, false).unwrap();
        s.files_insert("scan-2", &[file("a.txt", 1, FileKind::Document, None)])
            .unwrap();
        s.scan_abort("scan-2", ScanStatus::Cancelled).unwrap();
        assert_eq!(s.files_count("scan-2").unwrap(), 0);
        assert_eq!(
            s.scan_latest().unwrap().unwrap().scan_id,
            "scan-1",
            "cancelled scan keeps the old results"
        );

        s.scan_create("scan-3", "op-3", &folder, false).unwrap();
        s.files_insert("scan-3", &[file("b.txt", 1, FileKind::Document, None)])
            .unwrap();
        s.scan_complete(
            "scan-3",
            ScanCounts {
                files: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(s.scan_latest().unwrap().unwrap().scan_id, "scan-3");
        assert_eq!(
            s.files_count("scan-1").unwrap(),
            0,
            "older scan's rows are removed"
        );
        assert!(s.scan_get("scan-1").unwrap().is_none());
    }

    #[test]
    fn interrupted_scans_are_reconciled() {
        let (s, folder) = setup();
        s.scan_create("scan-9", "op-9", &folder, false).unwrap();
        s.files_insert("scan-9", &[file("x.txt", 1, FileKind::Document, None)])
            .unwrap();
        assert_eq!(s.scans_reconcile_interrupted().unwrap(), 1);
        // Marking is all startup does; the rows go with the next purge
        // (background maintenance).
        assert_eq!(s.scan_get("scan-9").unwrap().unwrap().status, "failed");
        assert!(s.scans_purge().unwrap() > 0);
        assert_eq!(s.files_count("scan-9").unwrap(), 0);
        assert_eq!(s.scan_get("scan-9").unwrap().unwrap().status, "failed");
    }

    #[test]
    fn revoked_folder_hides_files() {
        let (s, folder) = setup();
        let id = s.files_list(&req(|_| {})).unwrap().unwrap().items[0]
            .id
            .clone();
        assert!(s.file_get(&id).unwrap().is_some());
        s.folder_revoke(&folder).unwrap();
        assert!(s.file_get(&id).unwrap().is_none());
        assert!(s.scan_latest().unwrap().is_none());
    }

    /// `files_list` reports `duplicateGroupId` / `isSuggestedKeep` once a
    /// scan's duplicate check finished, matching the default keep order
    /// (oldest modified first), and leaves files outside any group alone.
    #[test]
    fn duplicate_flags_appear_after_a_finished_check() {
        let (s, _) = setup();
        let items = s.files_list(&req(|_| {})).unwrap().unwrap().items;
        let notes = items
            .iter()
            .find(|f| f.name == "notes.txt")
            .unwrap()
            .id
            .clone();
        let hundred = items
            .iter()
            .find(|f| f.name == "100%_done.txt")
            .unwrap()
            .id
            .clone();
        // Before the check: no flags at all, even though the rows exist.
        assert_eq!(items[0].duplicate_group_id, None);

        s.scan_mark_dupes_checked("scan-1").unwrap();
        let key = crate::dupes::folder_set_key("scan-1");
        for fid in [&notes, &hundred] {
            s.conn()
                .execute(
                    "INSERT INTO dup_members(set_key, group_id, file_id, context)
                     VALUES (?1, 'g1', ?2, 'folder')",
                    rusqlite::params![key, fid],
                )
                .unwrap();
        }

        let items = s.files_list(&req(|_| {})).unwrap().unwrap().items;
        let notes_item = items.iter().find(|f| f.id == notes).unwrap();
        let hundred_item = items.iter().find(|f| f.id == hundred).unwrap();
        assert_eq!(notes_item.duplicate_group_id.as_deref(), Some("g1"));
        assert_eq!(hundred_item.duplicate_group_id.as_deref(), Some("g1"));
        // notes.txt (mtime 50) is older than 100%_done.txt (mtime 200), so
        // the default keep order (oldest first) suggests keeping notes.txt.
        assert_eq!(notes_item.is_suggested_keep, Some(true));
        assert_eq!(hundred_item.is_suggested_keep, Some(false));
        // A file the check never grouped stays untouched.
        let img = items.iter().find(|f| f.name == "IMG_4021.heic").unwrap();
        assert_eq!(img.duplicate_group_id, None);
        assert_eq!(img.is_suggested_keep, None);
    }

    /// Every sort, read a few rows at a time, gives the same order as
    /// sorting everything, including ties (equal sizes and dates), missing
    /// dates (always last) and a category filter: the page bounds of
    /// `sort_bound` and the kind-by-kind pages don't skip or repeat rows.
    #[test]
    fn paged_sorts_match_a_full_sort() {
        let s = Store::open_in_memory().unwrap();
        let f = s.folder_grant(Path::new("/x"), "x").unwrap();
        let kinds = [
            FileKind::Document,
            FileKind::Image,
            FileKind::Video,
            FileKind::Code,
        ];
        let rows: Vec<ScannedFile> = (0..240u64)
            .map(|i| {
                let mtime = (i % 7 != 0).then_some(1_000 + (i * 13) % 9);
                let kind = kinds[(i * 7 % 11 % 4) as usize];
                file(
                    &format!("d{}/f{:03}.bin", i % 5, (i * 37) % 240),
                    (i * 11) % 6,
                    kind,
                    mtime,
                )
            })
            .collect();
        s.scan_create("scan-1", "op-1", &f.id, false).unwrap();
        s.files_insert("scan-1", &rows).unwrap();
        s.scan_complete("scan-1", ScanCounts::default()).unwrap();

        let kind_of = |k: FileKind| super::kind_str(k);
        let expected = |sort: FileSortKey, desc: bool, only: Option<FileKind>| -> Vec<String> {
            let mut v: Vec<&ScannedFile> = rows
                .iter()
                .filter(|r| only.is_none_or(|k| r.kind == k))
                .collect();
            let name = |r: &ScannedFile| r.name.to_lowercase();
            v.sort_by(|a, b| {
                use std::cmp::Ordering;
                let dir = |o: Ordering| if desc { o.reverse() } else { o };
                let key = match sort {
                    FileSortKey::Name => dir(name(a).cmp(&name(b))),
                    FileSortKey::Location => dir(a.rel_path.cmp(&b.rel_path)),
                    FileSortKey::Size => dir(a.size_bytes.cmp(&b.size_bytes)),
                    FileSortKey::Largest => b.size_bytes.cmp(&a.size_bytes),
                    FileSortKey::Kind => dir(kind_of(a.kind).cmp(kind_of(b.kind))),
                    FileSortKey::Modified => match (a.modified, b.modified) {
                        (Some(x), Some(y)) => dir(x.cmp(&y)),
                        (x, y) => x.is_none().cmp(&y.is_none()),
                    },
                };
                key.then_with(|| name(a).cmp(&name(b)))
            });
            v.into_iter().map(|r| r.name.clone()).collect()
        };
        let paged = |sort: FileSortKey, desc: bool, only: Option<FileKind>| -> Vec<String> {
            let mut out = Vec::new();
            let mut cursor = None;
            loop {
                let page = s
                    .files_list(&req(|r| {
                        r.sort = Some(sort);
                        r.direction = Some(if desc {
                            SortDirection::Desc
                        } else {
                            SortDirection::Asc
                        });
                        r.kind = only;
                        r.page = PageRequest {
                            cursor: cursor.clone(),
                            limit: Some(7),
                        };
                    }))
                    .unwrap()
                    .unwrap();
                if cursor.is_none() {
                    assert_eq!(page.total, Some(expected(sort, desc, only).len() as u64));
                }
                out.extend(page.items.into_iter().map(|i| i.name));
                match page.next_cursor {
                    Some(c) => cursor = Some(c),
                    None => return out,
                }
            }
        };
        for sort in [
            FileSortKey::Name,
            FileSortKey::Location,
            FileSortKey::Size,
            FileSortKey::Largest,
            FileSortKey::Kind,
            FileSortKey::Modified,
        ] {
            for desc in [false, true] {
                for only in [None, Some(FileKind::Image), Some(FileKind::Video)] {
                    assert_eq!(
                        paged(sort, desc, only),
                        expected(sort, desc, only),
                        "{sort:?} desc={desc} kind={only:?}"
                    );
                }
            }
        }
    }
}
