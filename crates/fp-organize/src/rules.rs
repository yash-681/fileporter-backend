//! Folder rules: validation, matching against a scan, and plans.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use fp_core::dto::{
    ActionKind, ConflictPolicy, PlanKind, Rule, RuleAction, RuleCondition, RuleMatch,
    RulePreviewRequest, RuleTrigger,
};
use fp_core::{names, time, AppError, ErrorCode};
use fp_store::files::FileRecord;
use fp_store::Store;

use crate::plan::{completed_scan, dest_folder, key, local_date, Builder, StoredPlan, PLAN_TTL};

/// How long an automatic suggestion (from a triggered rule) stays open.
pub const SUGGESTION_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// `"HH:MM"` (24-hour) as minutes after midnight.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn bad(field: &str, msg: &str) -> AppError {
    AppError::invalid_input(msg).with_details(serde_json::json!({ "field": field }))
}

/// What's wrong with a folder or file name segment a rule may create (see
/// [`fp_core::names`]), or `None`.
fn segment_problem(s: &str) -> Option<&'static str> {
    let t = s.trim();
    if t.len() > 255 {
        return Some("A name can be at most 255 characters.");
    }
    names::problem(t)
}

/// Check a rule before saving or previewing; returns it tidied (trimmed
/// name, values and extensions).
pub fn validate(store: &Store, rule: &Rule) -> Result<Rule, AppError> {
    let mut r = rule.clone();
    r.name = r.name.trim().to_string();
    if r.name.is_empty() || r.name.chars().count() > 100 {
        return Err(bad("name", "Give the rule a name (up to 100 characters)."));
    }
    if r.conditions.is_empty() {
        return Err(bad("conditions", "A rule needs at least one condition."));
    }
    for c in &mut r.conditions {
        let values = match c {
            RuleCondition::NameContains { values } | RuleCondition::NameStartsWith { values } => {
                Some(values)
            }
            RuleCondition::Extension { values } => {
                for v in values.iter_mut() {
                    *v = v.trim().trim_start_matches('.').to_lowercase();
                }
                Some(values)
            }
            RuleCondition::OlderThan { days } if *days == 0 => {
                return Err(bad("conditions", "“Older than” needs at least 1 day."))
            }
            RuleCondition::LargerThan { bytes } if *bytes == 0 => {
                return Err(bad("conditions", "“Larger than” needs a size above 0."))
            }
            RuleCondition::Kind { values } if values.is_empty() => {
                return Err(bad("conditions", "Pick at least one file type."))
            }
            _ => None,
        };
        if let Some(values) = values {
            for v in values.iter_mut() {
                *v = v.trim().to_string();
            }
            values.retain(|v| !v.is_empty());
            if values.is_empty() {
                return Err(bad(
                    "conditions",
                    "Each condition needs at least one value.",
                ));
            }
        }
    }
    if let RuleTrigger::Daily { time } = &mut r.trigger {
        let Some(mins) = parse_hhmm(time) else {
            return Err(bad(
                "trigger",
                "Give the daily time as hours and minutes, like 09:30.",
            ));
        };
        *time = format!("{:02}:{:02}", mins / 60, mins % 60);
    }
    match &r.action {
        RuleAction::Move {
            dest_folder_id,
            destination,
        }
        | RuleAction::Copy {
            dest_folder_id,
            destination,
        } => {
            store.folder_get(dest_folder_id)?.ok_or_else(|| {
                AppError::new(
                    ErrorCode::PathNotAllowed,
                    "Choose a destination folder you've given FilePorter access to.",
                )
                .with_details(serde_json::json!({ "field": "action" }))
            })?;
            if let Some(msg) = destination.iter().find_map(|s| segment_problem(s)) {
                return Err(bad("action", &format!("Check the folder names. {msg}")));
            }
        }
        RuleAction::Rename { pattern } => {
            if let Some(msg) = segment_problem(pattern) {
                return Err(bad("action", &format!("Check the new name. {msg}")));
            }
            if !["{name}", "{n}", "{date}"]
                .iter()
                .any(|p| pattern.contains(p))
            {
                return Err(bad(
                    "action",
                    "Include {name}, {n} or {date} in the pattern so files get different names.",
                ));
            }
        }
    }
    Ok(r)
}

fn lower(s: &str) -> String {
    fp_core::text::name_key(s)
}

/// Does `f` match the rule's conditions (all of them, or any one)?
pub fn matches(rule: &Rule, f: &FileRecord, now: SystemTime) -> bool {
    let name = lower(&f.item.name);
    let test = |c: &RuleCondition| match c {
        RuleCondition::NameContains { values } => values.iter().any(|v| name.contains(&lower(v))),
        RuleCondition::NameStartsWith { values } => {
            values.iter().any(|v| name.starts_with(&lower(v)))
        }
        RuleCondition::Extension { values } => {
            let ext = f
                .item
                .extension
                .as_deref()
                .map(str::to_lowercase)
                .unwrap_or_default();
            values.contains(&ext)
        }
        RuleCondition::OlderThan { days } => f
            .item
            .modified_at
            .as_deref()
            .and_then(time::parse)
            .is_some_and(|m| m + Duration::from_secs(u64::from(*days) * 86_400) < now),
        RuleCondition::LargerThan { bytes } => f.item.size_bytes > *bytes,
        RuleCondition::Kind { values } => values.contains(&f.item.file_kind),
    };
    match rule.match_mode {
        RuleMatch::All => rule.conditions.iter().all(test),
        RuleMatch::Any => rule.conditions.iter().any(test),
    }
}

/// New name from a rename pattern: `{name}` (without extension), `{ext}`,
/// `{date}` (modified, YYYY-MM-DD in local time, like the date folders) and
/// `{n}` (1, 2, …). The extension is kept when the pattern doesn't place
/// `{ext}` itself. The result is made safe as a name on every system
/// ([`names::sanitize`]): a file `aux.c` renamed `{name}` becomes `aux_.c`.
pub fn render_name(pattern: &str, f: &FileRecord, n: u32) -> String {
    // Keep the extension as written ("TXT" stays "TXT").
    let known = f.item.extension.clone().unwrap_or_default();
    let (stem, ext) = match f.item.name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !known.is_empty() && e.eq_ignore_ascii_case(&known) => {
            (s.to_string(), e.to_string())
        }
        _ => (f.item.name.clone(), String::new()),
    };
    let date = f
        .item
        .modified_at
        .as_deref()
        .and_then(local_date)
        .unwrap_or_else(|| "undated".into());
    let mut out = pattern
        .replace("{name}", &stem)
        .replace("{ext}", &ext)
        .replace("{date}", &date)
        .replace("{n}", &n.to_string());
    if !pattern.contains("{ext}") && !ext.is_empty() {
        out = format!("{out}.{ext}");
    }
    names::sanitize(out.trim())
}

pub fn preview(store: &Store, req: &RulePreviewRequest) -> Result<StoredPlan, AppError> {
    let rule = store
        .rule_get(&req.rule_id)?
        .ok_or_else(|| AppError::not_found("That rule no longer exists."))?;
    let rule = validate(store, &rule)?;
    build(
        store,
        &rule,
        &req.scan_id,
        req.conflict_policy.unwrap_or(ConflictPolicy::KeepBoth),
        &[],
        PLAN_TTL,
    )
}

/// A triggered rule's automatic preview of a scan. Files an earlier
/// triggered rule (lower `order`, passed in `earlier`) matches are left to
/// that rule, so two rules never suggest moving the same file. Clashes keep
/// both files. `Ok(None)` when there is nothing to do (no plan is stored).
pub fn preview_triggered(
    store: &Store,
    rule: &Rule,
    scan_id: &str,
    earlier: &[Rule],
) -> Result<Option<StoredPlan>, AppError> {
    let rule = validate(store, rule)?;
    let sp = build(
        store,
        &rule,
        scan_id,
        ConflictPolicy::KeepBoth,
        earlier,
        SUGGESTION_TTL,
    )?;
    if sp.plan.action_count == 0 {
        // Stored by `finish`; nobody will open it.
        store.plan_expire(&sp.plan.plan_id)?;
        return Ok(None);
    }
    Ok(Some(sp))
}

fn build(
    store: &Store,
    rule: &Rule,
    scan_id: &str,
    policy: ConflictPolicy,
    earlier: &[Rule],
    ttl: Duration,
) -> Result<StoredPlan, AppError> {
    let (scan, root) = completed_scan(store, scan_id)?;
    let mut folder_ids = vec![scan.folder.id.clone()];
    let (kind, dest, verb): (ActionKind, Option<PathBuf>, &str) = match &rule.action {
        RuleAction::Move {
            dest_folder_id,
            destination,
        }
        | RuleAction::Copy {
            dest_folder_id,
            destination,
        } => {
            folder_ids.push(dest_folder_id.clone());
            let base = dest_folder(store, dest_folder_id)?;
            let dir = destination.iter().fold(base, |p, s| p.join(s.trim()));
            if matches!(rule.action, RuleAction::Move { .. }) {
                (ActionKind::Move, Some(dir), "moved")
            } else {
                (ActionKind::Copy, Some(dir), "copied")
            }
        }
        RuleAction::Rename { .. } => (ActionKind::Rename, None, "renamed"),
    };
    let mut b = Builder::new(policy);
    b.protect(store)?;
    let now = SystemTime::now();
    let mut n = 0u32;
    for f in store.files_iter(scan_id) {
        let f = f?;
        if f.item.is_symlink
            || !matches(rule, &f, now)
            || earlier.iter().any(|e| matches(e, &f, now))
        {
            continue;
        }
        let src = fp_fs::scan::rel_to_path(&root, &f.rel_path);
        let dst = match (&rule.action, &dest) {
            (RuleAction::Rename { pattern }, _) => {
                n += 1;
                let new = render_name(pattern, &f, n);
                if new == f.item.name || segment_problem(&new).is_some() {
                    continue;
                }
                src.with_file_name(new)
            }
            (_, Some(dir)) => {
                // Already there.
                if src.parent().is_some_and(|p| key(p) == key(dir)) {
                    continue;
                }
                dir.join(&f.item.name)
            }
            _ => continue,
        };
        if b.skip_protected(&src, Some(&dst)) || b.skip_online_only(&f, kind, &src, &dst) {
            continue;
        }
        b.add(&f, kind, src, Some(dst));
    }
    b.finish_with_ttl(
        store,
        PlanKind::Rule,
        rule.name.clone(),
        verb,
        folder_ids,
        scan_id,
        root,
        vec![],
        ttl,
    )
}

#[cfg(test)]
mod tests {
    use super::parse_hhmm;

    #[test]
    fn daily_times() {
        assert_eq!(parse_hhmm("09:30"), Some(570));
        assert_eq!(parse_hhmm("9:05"), Some(545));
        assert_eq!(parse_hhmm("23:59"), Some(1439));
        for bad in ["24:00", "12:60", "12", "12:5", "ab:cd", "", "123:00"] {
            assert_eq!(parse_hhmm(bad), None, "{bad}");
        }
    }
}
