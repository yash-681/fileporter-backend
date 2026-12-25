//! Assistant suggestions for one completed scan: large, temporary,
//! duplicate and old files, paged across kinds, dismissed ones left out.
//! Nothing here changes files; acting on a suggestion goes through
//! `cleanup_preview` and the normal plan / apply / undo flow.

use std::time::{Duration, SystemTime};

use fp_core::dto::{
    DismissalsChanged, ScanSuggestionTotals, SuggestionItem, SuggestionKind, SuggestionTotal,
    SuggestionsListRequest, SuggestionsPage, SuggestionsRestoreRequest, SuggestionsTotalsRequest,
    LARGE_FILE_BYTES, OLD_FILE_DAYS,
};
use fp_core::{time, AppError};
use fp_store::suggestions::{SuggestionQuery, SuggestionRow};
use fp_store::Store;

use crate::plan::completed_scan;
use crate::protect::Protected;

const PAGE: u32 = 50;
const PAGE_MAX: u32 = 200;
/// `.fporter-part` files younger than this may still be resumed.
const PART_MAX_AGE: Duration = Duration::from_secs(7 * 86_400);
/// Most IDs per dismiss / restore call.
pub const MAX_IDS: usize = 10_000;
/// Most scan IDs per `suggestions_totals` call.
pub const MAX_SCAN_IDS: usize = 500;

const ALL: [SuggestionKind; 5] = [
    SuggestionKind::Large,
    SuggestionKind::Temporary,
    SuggestionKind::Installer,
    SuggestionKind::Duplicates,
    SuggestionKind::Old,
];

fn invalid(msg: &str, field: &str) -> AppError {
    AppError::invalid_input(msg).with_details(serde_json::json!({ "field": field }))
}

/// "1.2 GB", "530 MB", "12 KB" (decimal units, like Finder).
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if n < 1000 {
        return format!("{n} bytes");
    }
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

fn reason(kind: SuggestionKind, r: &SuggestionRow, days: u32) -> String {
    match kind {
        SuggestionKind::Large => format!("Large file ({})", human_bytes(r.size)),
        SuggestionKind::Temporary => match r.extension.as_deref() {
            Some("fporter-part") => "Unfinished FilePorter transfer, more than 7 days old".into(),
            _ => "Temporary or incomplete download".into(),
        },
        SuggestionKind::Installer => {
            "Installer or disk image in Downloads or Desktop; check whether you still need it"
                .into()
        }
        SuggestionKind::Duplicates => match (&r.keep_name, r.copies) {
            (Some(k), Some(n)) => format!("Identical copy of “{k}” ({n} copies)"),
            (Some(k), None) => format!("Identical copy of “{k}”"),
            _ => "Identical copy of another file".into(),
        },
        SuggestionKind::Old => match r.modified_at.as_deref().and_then(crate::plan::local_date) {
            Some(d) => format!("Not changed since {d}"),
            None => format!("Not changed in over {days} days"),
        },
    }
}

fn item(kind: SuggestionKind, r: SuggestionRow, days: u32) -> SuggestionItem {
    let mut location: Vec<String> = r.rel_path.split('/').map(str::to_owned).collect();
    location.pop();
    SuggestionItem {
        reason: reason(kind, &r, days),
        suggestion_id: r.suggestion_id.clone(),
        kind,
        path: r.abs_path().to_string_lossy().into_owned(),
        file_id: r.file_id,
        name: r.name,
        location,
        size_bytes: r.size,
        modified_at: r.modified_at,
        keep_file_id: r.keep_id,
    }
}

fn large_bytes(v: Option<u64>) -> Result<u64, AppError> {
    let large = v.unwrap_or(LARGE_FILE_BYTES);
    if large < 1_000_000 {
        return Err(invalid(
            "The large-file size must be at least 1,000,000 bytes.",
            "largeFileBytes",
        ));
    }
    Ok(large)
}

fn old_days(v: Option<u32>) -> Result<u32, AppError> {
    let days = v.unwrap_or(OLD_FILE_DAYS);
    if !(30..=36_500).contains(&days) {
        return Err(invalid(
            "The age must be between 30 and 36,500 days.",
            "olderThanDays",
        ));
    }
    Ok(days)
}

const CHUNK: u32 = 1_000;

/// Rows of one kind that are not protected: skip `skip` of them, take up to
/// `want` (all when `None`). Walks the store in chunks so only protected rows
/// are dropped.
fn unprotected_rows(
    store: &Store,
    kind: SuggestionKind,
    q: &SuggestionQuery,
    prot: &Protected,
    mut skip: u32,
    want: Option<u32>,
) -> Result<Vec<SuggestionRow>, AppError> {
    let mut out = Vec::new();
    let mut offset = 0u32;
    loop {
        let rows = store.suggestion_rows(kind, q, offset, CHUNK)?;
        let n = rows.len() as u32;
        for r in rows {
            if prot.blocks_src(&r.abs_path()) {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            out.push(r);
            if want.is_some_and(|w| out.len() as u32 >= w) {
                return Ok(out);
            }
        }
        if n < CHUNK {
            return Ok(out);
        }
        offset += n;
    }
}

/// Every kind's totals for one completed scan, in [`ALL`] order: what both
/// `list` (for its `totals` field) and `suggestions_totals` report. Returns
/// `(totals, duplicatesChecked)`.
fn scan_totals(
    store: &Store,
    scan_id: &str,
    large: u64,
    days: u32,
    now: SystemTime,
    prot: &Protected,
) -> Result<(Vec<SuggestionTotal>, bool), AppError> {
    completed_scan(store, scan_id)?;
    let q = SuggestionQuery {
        scan_id: scan_id.to_string(),
        large_bytes: large,
        old_before: time::to_rfc3339(now - Duration::from_secs(u64::from(days) * 86_400)),
        part_before: time::to_rfc3339(now - PART_MAX_AGE),
    };
    let duplicates_checked = store.scan_dupes_checked(scan_id)?;
    let mut totals = Vec::with_capacity(ALL.len());
    for &k in &ALL {
        let (count, bytes) = if k == SuggestionKind::Duplicates && !duplicates_checked {
            (0, 0)
        } else if !prot.is_empty() {
            let rows = unprotected_rows(store, k, &q, prot, 0, None)?;
            (rows.len() as u32, rows.iter().map(|r| r.size).sum())
        } else {
            store.suggestion_totals(k, &q)?
        };
        totals.push(SuggestionTotal {
            kind: k,
            count,
            bytes,
        });
    }
    Ok((totals, duplicates_checked))
}

/// Per-scan suggestion totals in one call, for badges and empty states that
/// would otherwise call `list` once per indexed location. Unknown or
/// unavailable scans report `error` instead of failing the whole call.
pub fn totals(
    store: &Store,
    req: &SuggestionsTotalsRequest,
) -> Result<Vec<ScanSuggestionTotals>, AppError> {
    if req.scan_ids.is_empty() || req.scan_ids.len() > MAX_SCAN_IDS {
        return Err(invalid("Pass between 1 and 500 scan IDs.", "scanIds"));
    }
    let large = large_bytes(req.large_file_bytes)?;
    let days = old_days(req.older_than_days)?;
    let now = SystemTime::now();
    let prot = Protected::load(store)?;
    Ok(req
        .scan_ids
        .iter()
        .map(
            |scan_id| match scan_totals(store, scan_id, large, days, now, &prot) {
                Ok((totals, duplicates_checked)) => ScanSuggestionTotals {
                    scan_id: scan_id.clone(),
                    totals: Some(totals),
                    duplicates_checked: Some(duplicates_checked),
                    error: None,
                },
                Err(error) => ScanSuggestionTotals {
                    scan_id: scan_id.clone(),
                    totals: None,
                    duplicates_checked: None,
                    error: Some(error),
                },
            },
        )
        .collect())
}

/// One page of suggestions, kinds in request order.
pub fn list(store: &Store, req: &SuggestionsListRequest) -> Result<SuggestionsPage, AppError> {
    let kinds: Vec<SuggestionKind> = match &req.kinds {
        Some(k) if k.is_empty() => return Err(invalid("Choose at least one kind.", "kinds")),
        Some(k) => {
            let mut seen = Vec::new();
            for x in k {
                if seen.contains(x) {
                    return Err(invalid("Each kind can be listed once.", "kinds"));
                }
                seen.push(*x);
            }
            seen
        }
        None => ALL.to_vec(),
    };
    let large = large_bytes(req.large_file_bytes)?;
    let days = old_days(req.older_than_days)?;
    let offset = fp_store::files::parse_cursor(req.page.cursor.as_deref())?;
    let limit = req.page.limit.unwrap_or(PAGE).clamp(1, PAGE_MAX);
    let now = SystemTime::now();
    let prot = Protected::load(store)?;
    let q = SuggestionQuery {
        scan_id: req.scan_id.clone(),
        large_bytes: large,
        old_before: time::to_rfc3339(now - Duration::from_secs(u64::from(days) * 86_400)),
        part_before: time::to_rfc3339(now - PART_MAX_AGE),
    };
    let (all_totals, duplicates_checked) =
        scan_totals(store, &req.scan_id, large, days, now, &prot)?;
    let totals: Vec<SuggestionTotal> = kinds
        .iter()
        .map(|k| {
            all_totals
                .iter()
                .find(|t| t.kind == *k)
                .cloned()
                .unwrap_or(SuggestionTotal {
                    kind: *k,
                    count: 0,
                    bytes: 0,
                })
        })
        .collect();
    // Walk the kinds as one list: skip `offset`, take `limit`.
    let mut items = Vec::new();
    let mut skip = offset;
    for t in &totals {
        if items.len() as u32 >= limit {
            break;
        }
        if skip >= t.count {
            skip -= t.count;
            continue;
        }
        let want = limit - items.len() as u32;
        let rows = if prot.is_empty() {
            store.suggestion_rows(t.kind, &q, skip, want)?
        } else {
            unprotected_rows(store, t.kind, &q, &prot, skip, Some(want))?
        };
        for r in rows {
            items.push(item(t.kind, r, days));
        }
        skip = 0;
    }
    let grand: u32 = totals.iter().map(|t| t.count).sum();
    let end = offset + items.len() as u32;
    Ok(SuggestionsPage {
        next_cursor: (!items.is_empty() && end < grand).then(|| format!("o{end}")),
        items,
        totals,
        duplicates_checked,
    })
}

fn check_ids(ids: &[String]) -> Result<(), AppError> {
    if ids.is_empty() || ids.len() > MAX_IDS {
        return Err(invalid(
            "Pass between 1 and 10,000 suggestion IDs.",
            "suggestionIds",
        ));
    }
    if let Some(bad) = ids
        .iter()
        .find(|id| !id.starts_with("sg-") || id.len() != 35)
    {
        return Err(AppError::invalid_input("That suggestion ID isn't valid.")
            .with_details(serde_json::json!({ "field": "suggestionIds", "value": bad })));
    }
    Ok(())
}

pub fn dismiss(store: &Store, ids: &[String]) -> Result<DismissalsChanged, AppError> {
    check_ids(ids)?;
    Ok(DismissalsChanged {
        changed: store.suggestions_dismiss(ids)?,
        dismissed_total: store.suggestions_dismissed_count()?,
    })
}

pub fn restore(
    store: &Store,
    req: &SuggestionsRestoreRequest,
) -> Result<DismissalsChanged, AppError> {
    let changed = match (&req.suggestion_ids, req.all) {
        (Some(_), Some(true)) => {
            return Err(invalid(
                "Pass either suggestionIds or all, not both.",
                "all",
            ))
        }
        (None, Some(true)) => store.suggestions_restore(None)?,
        (Some(ids), _) => {
            check_ids(ids)?;
            store.suggestions_restore(Some(ids))?
        }
        (None, _) => {
            return Err(invalid(
                "Pass the suggestion IDs to restore, or all: true.",
                "suggestionIds",
            ))
        }
    };
    Ok(DismissalsChanged {
        changed,
        dismissed_total: store.suggestions_dismissed_count()?,
    })
}

#[cfg(test)]
mod tests {
    use super::{human_bytes, reason};
    use fp_core::dto::SuggestionKind;
    use fp_store::suggestions::SuggestionRow;

    #[test]
    fn bytes() {
        assert_eq!(human_bytes(999), "999 bytes");
        assert_eq!(human_bytes(1_234_567), "1.2 MB");
        assert_eq!(human_bytes(530_000_000), "530 MB");
        assert_eq!(human_bytes(2_000_000_000_000_000), "2000 TB");
    }

    fn row(modified_at: Option<&str>) -> SuggestionRow {
        SuggestionRow {
            suggestion_id: "s1".into(),
            file_id: "f1".into(),
            name: "old.txt".into(),
            rel_path: "old.txt".into(),
            root: "/root".into(),
            size: 10,
            modified_at: modified_at.map(str::to_owned),
            extension: None,
            keep_id: None,
            keep_name: None,
            copies: None,
        }
    }

    #[test]
    fn old_reason_uses_the_local_calendar_date_not_the_utc_one() {
        // Just after midnight UTC on 1 Jan is still 31 Dec in a negative
        // offset; a bare UTC slice (the old behaviour) would wrongly say
        // "since 2026-01-01" in that timezone.
        let r = row(Some("2026-01-01T02:00:00Z"));
        let local = crate::plan::local_date("2026-01-01T02:00:00Z").unwrap();
        assert_eq!(
            reason(SuggestionKind::Old, &r, 180),
            format!("Not changed since {local}")
        );
    }

    #[test]
    fn old_reason_falls_back_without_a_modified_time() {
        assert_eq!(
            reason(SuggestionKind::Old, &row(None), 180),
            "Not changed in over 180 days"
        );
    }
}
