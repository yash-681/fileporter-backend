//! Junk and app-cache cleanup: preview, apply, undo, expiry sweep, recovery.
//!
//! Works on rule-defined locations in the user's profile, outside granted
//! folders, so it keeps its own plan and journal tables (`junk_*`) instead of
//! the scan-record based organize pipeline. Everything that changes the disk
//! goes through [`fp_fs::sink::Sink`], which re-validates each path and its
//! identity. Rebuildable caches are quarantined (undoable for a few days,
//! then removed); user-visible data goes to the Trash; tool rules run the
//! owning tool. Journal rows are written before an item is touched.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use fp_core::dto::BUSY_LISTED;
use fp_core::dto::{
    JunkAppProblem, JunkApplyResult, JunkBusyItem, JunkHandling, JunkMode, JunkPlan, JunkPlanGroup,
    JunkPreviewRequest, JunkReasonCount, JunkRisk, JunkSweepResult, JunkUndoResult,
};
use fp_core::text::BIN;
use fp_core::{ids, time, AppError, ErrorCode};
use fp_fs::junk_rules::{self, Rule, RuleEnv, Select};
use fp_fs::junk_scan::{self, ScanConfig};
#[cfg(any(target_os = "macos", windows))]
use fp_fs::orphans;
use fp_fs::orphans::OrphanApp;
use fp_fs::policy::{owner_name_ok, Identity, Policy, Tri};
use fp_fs::sink::{self, Sink, SinkError};
use fp_fs::tool_runner;
use fp_store::junk::{JunkItemRow, JunkPlanRow};
use fp_store::Store;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

/// How long a preview stays valid.
pub const PLAN_TTL: Duration = Duration::from_secs(30 * 60);
/// How long quarantined items stay undoable.
pub const QUARANTINE_DAYS: u32 = 7;
/// Refuse plans bigger than this; pick fewer rules.
pub const MAX_ITEMS: usize = 20_000;
const TOOL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Everything preview/apply need from the machine; tests substitute it.
pub struct Ctx<'a> {
    pub rules: &'a [Rule],
    pub env: &'a RuleEnv,
    pub policy: &'a Policy,
    pub platform: junk_rules::Platform,
    pub now: SystemTime,
    pub owner_probe: &'a (dyn Fn(&str) -> Tri + Sync),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredMode {
    Quarantine,
    Trash,
    Review,
}

/// The mode a location ends up with once the user's choice is applied. Tools keep running as tools.
fn choose(base: StoredMode, handling: Option<JunkHandling>) -> StoredMode {
    match handling {
        None => base,
        Some(JunkHandling::Trash) => StoredMode::Trash,
        Some(JunkHandling::ReviewFolder) => StoredMode::Review,
    }
}

fn shown_mode(m: StoredMode) -> JunkMode {
    match m {
        StoredMode::Quarantine => JunkMode::Quarantine,
        StoredMode::Trash => JunkMode::Trash,
        StoredMode::Review => JunkMode::ReviewFolder,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    rule_id: String,
    root: PathBuf,
    src: PathBuf,
    mode: StoredMode,
    bytes: u64,
    identity: Identity,
    owner: Option<String>,
    /// Windows: `src` is an app's folder, and its own uninstaller removes it.
    #[serde(default)]
    uninstall: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolEntry {
    rule_id: String,
    tool: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    entries: Vec<Entry>,
    tools: Vec<ToolEntry>,
}

fn looks_like_bundle_id(name: &str) -> bool {
    name.contains('.')
        && name.split('.').count() >= 2
        && name.split('.').all(|s| !s.is_empty())
        && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && owner_name_ok(name)
}

fn owner_for(rule: &Rule, child: &str) -> Option<String> {
    rule.owner.clone().or_else(|| {
        (rule.owner_from_child && looks_like_bundle_id(child)).then(|| child.to_string())
    })
}

fn invalid(msg: &str) -> AppError {
    AppError::invalid_input(msg).with_details(serde_json::json!({ "field": "ids" }))
}

fn ts(t: SystemTime) -> String {
    time::to_rfc3339(t)
}

fn proper_ancestor(a: &Path, b: &Path) -> bool {
    a != b && b.starts_with(a)
}

/// Build and save a preview for the selected rule ids.
pub fn preview(store: &Store, ctx: &Ctx, req: &JunkPreviewRequest) -> Result<JunkPlan, AppError> {
    preview_cancellable(store, ctx, req, &AtomicBool::new(false))
}

/// `/Users/me/Library/x` as `~/Library/x` (macOS) for display.
/// A path for display, with the home folder as `~` and this system's own separators.
pub(crate) fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.to_string_lossy()),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// [`preview`] that stops when `cancel` is set. Nothing is saved or changed
/// then, and the error is `E_CANCELLED`.
pub fn preview_cancellable(
    store: &Store,
    ctx: &Ctx,
    req: &JunkPreviewRequest,
    cancel: &AtomicBool,
) -> Result<JunkPlan, AppError> {
    let mut seen = HashSet::new();
    if req.ids.is_empty() || req.ids.iter().any(|id| !seen.insert(id.as_str())) {
        return Err(invalid("Choose at least one distinct location."));
    }
    let mut chosen: Vec<Rule> = Vec::new();
    for id in &req.ids {
        let Some(rule) = junk_rules::find(ctx.rules, id) else {
            return Err(invalid("Choose known junk location ids."));
        };
        chosen.push(rule.clone());
    }
    let report = junk_scan::scan(&ScanConfig {
        rules: &chosen,
        env: ctx.env,
        now: ctx.now,
        cancel,
        workers: 4,
    });
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::cancelled());
    }

    let mut owner_cache: HashMap<String, Tri> = HashMap::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut tools: Vec<ToolEntry> = Vec::new();
    let mut groups: Vec<JunkPlanGroup> = Vec::new();

    for (rule, rep) in chosen.iter().zip(&report.reports) {
        let mut group = JunkPlanGroup {
            id: rule.id.clone(),
            label: rule.label.clone(),
            location: junk_rules::display_root(rule, ctx.platform),
            risk: match rule.risk {
                junk_rules::Risk::Safe => JunkRisk::Safe,
                junk_rules::Risk::Review => JunkRisk::Review,
            },
            mode: match rule.mode {
                junk_rules::Mode::Tool => JunkMode::Tool,
                junk_rules::Mode::Quarantine => {
                    shown_mode(choose(StoredMode::Quarantine, req.handling))
                }
                junk_rules::Mode::Trash => shown_mode(choose(StoredMode::Trash, req.handling)),
            },
            item_count: 0,
            bytes: 0,
            sample: Vec::new(),
            skipped_count: 0,
            owner_busy_count: 0,
            busy: Vec::new(),
            tool: None,
        };
        if rep.status == junk_scan::Status::Unavailable {
            groups.push(group);
            continue;
        }
        if rule.select == Select::None {
            let tool = rule.tool.clone().unwrap_or_default();
            if tool_runner::resolve(tool_runner::TOOLS, &tool).is_ok() {
                group.tool = Some(tool.clone());
                group.item_count = 1;
                group.bytes = rep.total_bytes;
                tools.push(ToolEntry {
                    rule_id: rule.id.clone(),
                    tool,
                });
            } else {
                group.skipped_count = 1; // tool not installed
            }
            groups.push(group);
            continue;
        }
        let mode = choose(
            match rule.mode {
                junk_rules::Mode::Quarantine => StoredMode::Quarantine,
                _ => StoredMode::Trash,
            },
            req.handling,
        );
        for c in &rep.candidates {
            if !c.old_enough || c.partial {
                group.skipped_count += 1;
                continue;
            }
            let Ok(identity) = ctx.policy.check_target(&rep.root, &c.path) else {
                group.skipped_count += 1;
                continue;
            };
            let owner = owner_for(rule, &c.name);
            if let Some(o) = &owner {
                let state = *owner_cache
                    .entry(o.clone())
                    .or_insert_with(|| (ctx.owner_probe)(o));
                if state != Tri::No {
                    group.owner_busy_count += 1;
                    if group.busy.len() < BUSY_LISTED {
                        group.busy.push(JunkBusyItem {
                            name: c.name.clone(),
                            app: o.clone(),
                            app_name: fp_fs::policy::app_display_name(o),
                            location: format!(
                                "{}/{}",
                                group.location.trim_end_matches(['/', '\\']),
                                c.name
                            ),
                            bytes: c.bytes,
                        });
                    }
                }
            }
            group.item_count += 1;
            group.bytes = group.bytes.saturating_add(c.bytes);
            if group.sample.len() < 5 {
                group.sample.push(c.name.clone());
            }
            entries.push(Entry {
                rule_id: rule.id.clone(),
                root: rep.root.clone(),
                src: c.path.clone(),
                mode,
                bytes: c.bytes,
                identity,
                owner,
                uninstall: false,
            });
        }
        groups.push(group);
    }

    // No entry may contain or equal another (overlapping rules).
    let mut paths: Vec<&PathBuf> = entries.iter().map(|e| &e.src).collect();
    paths.sort();
    if paths
        .windows(2)
        .any(|w| w[0] == w[1] || proper_ancestor(w[0], w[1]))
    {
        return Err(AppError::invalid_input("Selected locations overlap."));
    }
    let total_items = entries.len() + tools.len();
    if total_items == 0 {
        return Err(AppError::invalid_input(
            "Nothing eligible was found in the selected locations.",
        ));
    }
    if total_items > MAX_ITEMS {
        return Err(AppError::invalid_input(
            "Too many items in one plan; choose fewer locations.",
        ));
    }

    let plan_id = ids::new_id("jplan");
    let expires = ctx.now + PLAN_TTL;
    let total_bytes: u64 = groups.iter().map(|g| g.bytes).fold(0, u64::saturating_add);
    let stored = serde_json::to_string(&Stored { entries, tools })
        .map_err(|e| AppError::internal(e.to_string()))?;
    store.junk_plans_prune(&ts(ctx.now))?;
    store.junk_plan_insert(&JunkPlanRow {
        id: plan_id.clone(),
        created_at: ts(ctx.now),
        expires_at: ts(expires),
        status: "open".into(),
        payload: stored,
    })?;
    Ok(JunkPlan {
        plan_id,
        expires_at: ts(expires),
        item_count: u32::try_from(total_items).unwrap_or(u32::MAX),
        total_bytes,
        quarantine_days: QUARANTINE_DAYS,
        groups,
    })
}

/// Find leftover app data for the current user. Returns the leftovers and the
/// number of installed apps compared against.
pub fn detect_orphans(
    env: &RuleEnv,
    now: SystemTime,
    cancel: &AtomicBool,
) -> Result<(Vec<OrphanApp>, u32), AppError> {
    #[cfg(target_os = "macos")]
    {
        let inv = orphans::installed_inventory_macos(&env.home);
        // An empty inventory means the app folders could not be read: unknown
        // means keep, so report nothing rather than everything.
        if inv.is_empty() {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                "Could not read the list of installed apps.",
            ));
        }
        let n = u32::try_from(inv.len()).unwrap_or(u32::MAX);
        let found = orphans::detect_macos(&env.home, &inv, now, orphans::MAC_MIN_AGE_DAYS, cancel);
        // Second check (D5): Spotlight sees apps on other drives and in places the folder scan skips.
        let found = orphans::second_check(found, &orphans::spotlight_bundle, cancel);
        Ok((found, n))
    }
    #[cfg(windows)]
    {
        let inv = orphans::installed_inventory_windows();
        // As on a Mac: without a list of what is installed, everything would look left over.
        if inv.products() == 0 {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                "Could not read the list of installed apps.",
            ));
        }
        let roots: Vec<PathBuf> = [env.appdata.clone(), env.local_appdata.clone()]
            .into_iter()
            .flatten()
            .collect();
        Ok((
            orphans::detect_windows(&roots, &inv, now, orphans::WIN_MIN_AGE_DAYS, cancel),
            inv.products(),
        ))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (env, now, cancel);
        Err(AppError::new(
            ErrorCode::PathNotAllowed,
            "Leftover detection is not available on this computer.",
        ))
    }
}

/// Preview cleaning the chosen leftover apps. Review-only: everything goes to
/// the Trash, nothing is preselected, and each location is re-validated by
/// the deletion policy and bound to its identity like a rule item.
pub fn preview_orphans(
    store: &Store,
    ctx: &Ctx,
    detected: &[OrphanApp],
    chosen: &[String],
) -> Result<JunkPlan, AppError> {
    preview_orphans_with(store, ctx, detected, chosen, None)
}

/// [`preview_orphans`] with the user's choice of where the data goes.
pub fn preview_orphans_with(
    store: &Store,
    ctx: &Ctx,
    detected: &[OrphanApp],
    chosen: &[String],
    handling: Option<JunkHandling>,
) -> Result<JunkPlan, AppError> {
    let mut seen = HashSet::new();
    if chosen.is_empty() || chosen.iter().any(|id| !seen.insert(id.as_str())) {
        return Err(
            AppError::invalid_input("Choose at least one distinct leftover app.")
                .with_details(serde_json::json!({ "field": "orphanApps" })),
        );
    }
    let mut entries = Vec::new();
    let mut groups = Vec::new();
    for id in chosen {
        let Some(app) = detected.iter().find(|a| &a.id == id) else {
            return Err(
                AppError::invalid_input("Choose leftover apps from the latest scan.")
                    .with_details(serde_json::json!({ "field": "orphanApps" })),
            );
        };
        let mut group = JunkPlanGroup {
            id: app.id.clone(),
            label: format!("Leftover data of {}", app.id),
            location: format!("{} location(s)", app.locations.len()),
            risk: JunkRisk::Review,
            mode: shown_mode(choose(StoredMode::Trash, handling)),
            item_count: 0,
            bytes: 0,
            sample: Vec::new(),
            skipped_count: 0,
            owner_busy_count: 0,
            busy: Vec::new(),
            tool: None,
        };
        // macOS leftovers are named by bundle id, which is also the owner to
        // check for a running process at apply time.
        let owner = cfg!(target_os = "macos").then(|| app.id.clone());
        if let Some(o) = &owner {
            if (ctx.owner_probe)(o) != Tri::No {
                group.owner_busy_count = 1;
                group.busy.push(JunkBusyItem {
                    name: app.id.clone(),
                    app: o.clone(),
                    app_name: fp_fs::policy::app_display_name(o),
                    location: app
                        .locations
                        .first()
                        .map(|l| tilde(&l.path, &ctx.env.home))
                        .unwrap_or_default(),
                    bytes: app.bytes,
                });
            }
        }
        for l in &app.locations {
            if l.partial {
                group.skipped_count += 1;
                continue;
            }
            let Ok(identity) = ctx.policy.check_target(&l.root, &l.path) else {
                group.skipped_count += 1;
                continue;
            };
            group.item_count += 1;
            group.bytes = group.bytes.saturating_add(l.bytes);
            if group.sample.len() < 5 {
                group.sample.push(
                    l.path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
            }
            entries.push(Entry {
                rule_id: format!("orphan:{}", app.id),
                root: l.root.clone(),
                src: l.path.clone(),
                mode: choose(StoredMode::Trash, handling),
                bytes: l.bytes,
                identity,
                owner: owner.clone(),
                uninstall: false,
            });
        }
        groups.push(group);
    }
    if entries.is_empty() {
        return Err(AppError::invalid_input(
            "Nothing eligible was found for the selected apps.",
        ));
    }
    if entries.len() > MAX_ITEMS {
        return Err(AppError::invalid_input(
            "Too many items in one plan; choose fewer apps.",
        ));
    }
    let plan_id = ids::new_id("jplan");
    let expires = ctx.now + PLAN_TTL;
    let total_bytes: u64 = groups.iter().map(|g| g.bytes).fold(0, u64::saturating_add);
    let n = entries.len();
    let stored = serde_json::to_string(&Stored {
        entries,
        tools: Vec::new(),
    })
    .map_err(|e| AppError::internal(e.to_string()))?;
    store.junk_plans_prune(&ts(ctx.now))?;
    store.junk_plan_insert(&JunkPlanRow {
        id: plan_id.clone(),
        created_at: ts(ctx.now),
        expires_at: ts(expires),
        status: "open".into(),
        payload: stored,
    })?;
    Ok(JunkPlan {
        plan_id,
        expires_at: ts(expires),
        item_count: u32::try_from(n).unwrap_or(u32::MAX),
        total_bytes,
        quarantine_days: QUARANTINE_DAYS,
        groups,
    })
}

/// An app whose own uninstaller removes it (Windows).
pub struct Uninstall {
    pub name: String,
    /// Its folder; empty when unknown.
    pub dir: PathBuf,
    pub bytes: u64,
}

/// One app the user chose to remove, with the things to remove (the app and its files).
pub struct AppGroupInput {
    /// Set when the app itself was chosen and has to be uninstalled. Runs before `items`.
    pub uninstall: Option<Uninstall>,
    pub app_id: String,
    pub label: String,
    /// Checked against running processes at preview and again at apply time.
    pub owner: String,
    /// (folder holding it, the thing itself, size)
    pub items: Vec<(PathBuf, PathBuf, u64)>,
}

/// Plan for removing apps: Trash (default) or the review folder, never the holding folder.
/// `junk_apply` runs it and `junk_undo` reverses it, like any other junk plan.
pub fn preview_apps(
    store: &Store,
    ctx: &Ctx,
    apps: &[AppGroupInput],
    handling: Option<JunkHandling>,
) -> Result<JunkPlan, AppError> {
    let mode = choose(StoredMode::Trash, handling.or(Some(JunkHandling::Trash)));
    let mut entries = Vec::new();
    let mut groups = Vec::new();
    for app in apps {
        let mut group = JunkPlanGroup {
            id: app.app_id.clone(),
            label: app.label.clone(),
            location: format!(
                "{} item(s)",
                app.items.len() + usize::from(app.uninstall.is_some())
            ),
            risk: JunkRisk::Review,
            mode: shown_mode(mode),
            item_count: 0,
            bytes: 0,
            sample: Vec::new(),
            skipped_count: 0,
            owner_busy_count: 0,
            busy: Vec::new(),
            tool: None,
        };
        if (ctx.owner_probe)(&app.owner) == Tri::Yes {
            group.owner_busy_count = 1;
            group.busy.push(JunkBusyItem {
                name: app.label.clone(),
                app: app.owner.clone(),
                app_name: fp_fs::policy::app_display_name(&app.owner),
                location: app
                    .items
                    .first()
                    .map(|(_, p, _)| p)
                    .or(app.uninstall.as_ref().map(|u| &u.dir))
                    .map(|p| tilde(p, &ctx.env.home))
                    .unwrap_or_default(),
                bytes: app
                    .items
                    .iter()
                    .map(|(_, _, b)| *b)
                    .chain(app.uninstall.as_ref().map(|u| u.bytes))
                    .fold(0, u64::saturating_add),
            });
        }
        if let Some(u) = &app.uninstall {
            group.item_count += 1;
            group.bytes = group.bytes.saturating_add(u.bytes);
            group.sample.push(u.name.clone());
            // Nothing here is deleted by FilePorter, so there is no path to check: the app is
            // looked up again by its id right before its uninstaller runs.
            entries.push(Entry {
                rule_id: format!("app:{}", app.app_id),
                root: PathBuf::new(),
                src: u.dir.clone(),
                mode,
                bytes: u.bytes,
                identity: Identity {
                    dev: 0,
                    ino: 0,
                    kind: fp_fs::policy::EntryKind::Dir,
                },
                owner: Some(app.owner.clone()),
                uninstall: true,
            });
        }
        for (root, path, bytes) in &app.items {
            let Ok(identity) = ctx.policy.check_target(root, path) else {
                group.skipped_count += 1;
                continue;
            };
            group.item_count += 1;
            group.bytes = group.bytes.saturating_add(*bytes);
            if group.sample.len() < 5 {
                group.sample.push(
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
            }
            entries.push(Entry {
                rule_id: format!("app:{}", app.app_id),
                root: root.clone(),
                src: path.clone(),
                mode,
                bytes: *bytes,
                identity,
                owner: Some(app.owner.clone()),
                uninstall: false,
            });
        }
        groups.push(group);
    }
    if entries.is_empty() {
        return Err(AppError::invalid_input(
            "Nothing can be removed for the selected apps.",
        ));
    }
    if entries.len() > MAX_ITEMS {
        return Err(AppError::invalid_input(
            "Too many items in one plan; choose fewer apps.",
        ));
    }
    let plan_id = ids::new_id("jplan");
    let expires = ctx.now + PLAN_TTL;
    let total_bytes: u64 = groups.iter().map(|g| g.bytes).fold(0, u64::saturating_add);
    let n = entries.len();
    let stored = serde_json::to_string(&Stored {
        entries,
        tools: Vec::new(),
    })
    .map_err(|e| AppError::internal(e.to_string()))?;
    store.junk_plans_prune(&ts(ctx.now))?;
    store.junk_plan_insert(&JunkPlanRow {
        id: plan_id.clone(),
        created_at: ts(ctx.now),
        expires_at: ts(expires),
        status: "open".into(),
        payload: stored,
    })?;
    Ok(JunkPlan {
        plan_id,
        expires_at: ts(expires),
        item_count: u32::try_from(n).unwrap_or(u32::MAX),
        total_bytes,
        quarantine_days: QUARANTINE_DAYS,
        groups,
    })
}

/// Apply a saved plan once.
pub fn apply(
    store: &Store,
    sink: &Sink,
    quarantine_dir: &Path,
    ctx: &Ctx,
    plan_id: &str,
    op_id: &str,
    cancel: &AtomicBool,
) -> Result<JunkApplyResult, AppError> {
    let row = store
        .junk_plan_get(plan_id)?
        .ok_or_else(|| AppError::not_found("That preview no longer exists. Preview again."))?;
    if row.status != "open" || row.expires_at < ts(ctx.now) {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            "That preview expired. Preview again.",
        ));
    }
    let stored: Stored = serde_json::from_str(&row.payload).map_err(|_| {
        AppError::new(
            ErrorCode::PlanStale,
            "That preview can't be read. Preview again.",
        )
    })?;
    // Claim the plan before touching anything: a plan applies at most once.
    if !store.junk_plan_mark_applied(plan_id)? {
        return Err(AppError::new(
            ErrorCode::PlanStale,
            "That preview was already applied.",
        ));
    }
    store.junk_op_create(op_id, plan_id, &ts(ctx.now))?;

    let mut out = JunkApplyResult {
        op_id: op_id.to_string(),
        moved: 0,
        skipped: 0,
        failed: 0,
        quarantined_bytes: 0,
        trashed_bytes: 0,
        reviewed_bytes: 0,
        review_folder: None,
        uninstalled: 0,
        uninstalled_bytes: 0,
        tools_run: 0,
        cancelled: false,
        skipped_reasons: Vec::new(),
        app_problems: Vec::new(),
    };
    let mut reasons: BTreeMap<String, u32> = BTreeMap::new();
    let expires = ts(ctx.now + Duration::from_secs(u64::from(QUARANTINE_DAYS) * 86_400));
    let mut owner_cache: HashMap<String, Tri> = HashMap::new();
    let mut seq: u32 = 0;
    // Apps whose uninstaller has run: it may have taken some of their files along.
    let mut uninstalled: HashSet<&str> = HashSet::new();

    for e in &stored.entries {
        if cancel.load(Ordering::Relaxed) {
            out.cancelled = true;
            break;
        }
        let this = seq;
        seq += 1;
        let (mode_str, name) = match e.mode {
            _ if e.uninstall => ("uninstall", e.src.file_name().unwrap_or_default()),
            StoredMode::Quarantine => ("quarantine", e.src.file_name().unwrap_or_default()),
            StoredMode::Trash => ("trash", e.src.file_name().unwrap_or_default()),
            StoredMode::Review => ("review", e.src.file_name().unwrap_or_default()),
        };
        let planned_dest = (e.mode == StoredMode::Quarantine && !e.uninstall)
            .then(|| sink::quarantine_path(quarantine_dir, op_id, this, name));
        store.junk_item_insert(&JunkItemRow {
            op_id: op_id.into(),
            seq: this,
            rule_id: e.rule_id.clone(),
            root: e.root.to_string_lossy().into_owned(),
            src: e.src.to_string_lossy().into_owned(),
            mode: mode_str.into(),
            bytes: e.bytes,
            state: "pending".into(),
            dest: planned_dest
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            quarantine_expires_at: None,
            note: None,
        })?;

        let mut skip = |store: &Store, why: &str| -> Result<(), AppError> {
            store.junk_item_set(op_id, this, "skipped", None, None, Some(why))?;
            *reasons.entry(why.to_string()).or_default() += 1;
            Ok(())
        };
        // The app comes first in its group. While it is still installed it needs its files.
        let app_id = e.rule_id.strip_prefix("app:");
        if app_id.is_some_and(|id| out.app_problems.iter().any(|p| p.app_id == id)) {
            skip(
                store,
                "The app itself wasn’t removed, so its files were left alone",
            )?;
            out.skipped += 1;
            continue;
        }
        let the_app = app_id.filter(|_| e.uninstall || fp_fs::finder::is_app(&e.src));
        // The owning app must be definitely closed (unknown means keep).
        if let Some(o) = &e.owner {
            let state = *owner_cache
                .entry(o.clone())
                .or_insert_with(|| (ctx.owner_probe)(o));
            if state != Tri::No {
                skip(
                    store,
                    "The app that owns it is open or could not be checked",
                )?;
                out.skipped += 1;
                if let Some(id) = the_app {
                    out.app_problems.push(JunkAppProblem {
                        app_id: id.into(),
                        reason: "It is open. Quit it, then try again".into(),
                    });
                }
                continue;
            }
        }
        let went_along = app_id.is_some_and(|id| uninstalled.contains(id))
            && std::fs::symlink_metadata(&e.src).is_err();
        if e.uninstall || went_along {
            let done = if went_along {
                Ok(())
            } else {
                sink.uninstall(app_id.unwrap_or_default(), &e.src)
            };
            match done {
                Ok(()) => {
                    out.moved += 1;
                    out.uninstalled += u32::from(e.uninstall);
                    out.uninstalled_bytes = out.uninstalled_bytes.saturating_add(e.bytes);
                    uninstalled.extend(app_id);
                    store.junk_item_set(op_id, this, "uninstalled", None, None, None)?;
                }
                Err(err) => {
                    let (state, why) = classify(&err);
                    tracing::warn!(app = app_id, reason = %why, "an app was not uninstalled");
                    store.junk_item_set(op_id, this, state, None, None, Some(&why))?;
                    out.app_problems.push(JunkAppProblem {
                        app_id: app_id.unwrap_or_default().into(),
                        reason: why.clone(),
                    });
                    if state == "skipped" {
                        *reasons.entry(why).or_default() += 1;
                        out.skipped += 1;
                    } else {
                        out.failed += 1;
                    }
                }
            }
            continue;
        }
        let mode = match e.mode {
            StoredMode::Quarantine => sink::Mode::Quarantine,
            StoredMode::Trash => sink::Mode::Trash,
            StoredMode::Review => sink::Mode::Review,
        };
        match run_with_retry(|| sink.execute(&e.root, &e.src, &e.identity, mode, this)) {
            Ok(o) => {
                out.moved += 1;
                match o.mode {
                    sink::Mode::Quarantine => {
                        out.quarantined_bytes = out.quarantined_bytes.saturating_add(e.bytes);
                        let d = o.dest.as_ref().map(|p| p.to_string_lossy().into_owned());
                        store.junk_item_set(
                            op_id,
                            this,
                            "quarantined",
                            d.as_deref(),
                            Some(&expires),
                            None,
                        )?;
                    }
                    sink::Mode::Review => {
                        out.reviewed_bytes = out.reviewed_bytes.saturating_add(e.bytes);
                        if out.review_folder.is_none() {
                            out.review_folder =
                                sink.review_dir().map(|d| d.to_string_lossy().into_owned());
                        }
                        let d = o.dest.as_ref().map(|p| p.to_string_lossy().into_owned());
                        store.junk_item_set(op_id, this, "reviewed", d.as_deref(), None, None)?;
                    }
                    _ => {
                        out.trashed_bytes = out.trashed_bytes.saturating_add(e.bytes);
                        let d = o.dest.as_ref().map(|p| p.to_string_lossy().into_owned());
                        let note = d
                            .is_none()
                            .then(|| format!("Find it in the {BIN} to restore it"));
                        store.junk_item_set(
                            op_id,
                            this,
                            "trashed",
                            d.as_deref(),
                            None,
                            note.as_deref(),
                        )?;
                    }
                }
            }
            Err(err) => {
                let (state, mut why) = classify(&err);
                // Still there: `the_app` was looked up before the attempt.
                if let Some(id) = the_app.filter(|_| fp_fs::finder::is_app(&e.src)) {
                    if mode == sink::Mode::Review && fp_fs::apps::needs_admin(&e.src) {
                        why = "macOS only lets this app go to the Trash".into();
                    }
                    // The system's own sentence, without "trash failed" in front.
                    if let SinkError::Trash(said) = &err {
                        why.clone_from(said);
                    }
                    tracing::warn!(app = id, reason = %why, "an app was not removed");
                    out.app_problems.push(JunkAppProblem {
                        app_id: id.into(),
                        reason: why.clone(),
                    });
                }
                store.junk_item_set(op_id, this, state, None, None, Some(&why))?;
                if state == "skipped" {
                    *reasons.entry(why).or_default() += 1;
                    out.skipped += 1;
                } else {
                    out.failed += 1;
                }
            }
        }
    }

    for t in &stored.tools {
        if cancel.load(Ordering::Relaxed) {
            out.cancelled = true;
            break;
        }
        let this = seq;
        seq += 1;
        store.junk_item_insert(&JunkItemRow {
            op_id: op_id.into(),
            seq: this,
            rule_id: t.rule_id.clone(),
            root: String::new(),
            src: t.tool.clone(),
            mode: "tool".into(),
            bytes: 0,
            state: "pending".into(),
            dest: None,
            quarantine_expires_at: None,
            note: None,
        })?;
        match tool_runner::run(&t.tool, TOOL_TIMEOUT) {
            Ok(run) if run.ok() => {
                out.tools_run += 1;
                store.junk_item_set(
                    op_id,
                    this,
                    "tool_done",
                    None,
                    None,
                    Some(&run.output_tail),
                )?;
            }
            Ok(run) => {
                out.failed += 1;
                let why = if run.timed_out {
                    "The tool timed out".to_string()
                } else {
                    run.output_tail
                };
                store.junk_item_set(op_id, this, "failed", None, None, Some(&why))?;
            }
            Err(e) => {
                out.skipped += 1;
                let why = e.to_string();
                store.junk_item_set(op_id, this, "skipped", None, None, Some(&why))?;
                *reasons.entry(why).or_default() += 1;
            }
        }
    }
    store.junk_op_finish(op_id, &ts(ctx.now))?;
    out.skipped_reasons = reasons
        .into_iter()
        .map(|(reason, count)| JunkReasonCount { reason, count })
        .collect();
    Ok(out)
}

fn run_with_retry<T>(mut f: impl FnMut() -> Result<T, SinkError>) -> Result<T, SinkError> {
    let mut delay = 100;
    for attempt in 0..3 {
        match f() {
            Err(SinkError::Io(e)) if fp_core::error::is_file_in_use(&e) && attempt < 2 => {
                std::thread::sleep(Duration::from_millis(delay));
                delay *= 2;
            }
            other => return other,
        }
    }
    unreachable!("the last attempt always returns")
}

/// Map a sink error to a journal state and a reason a person can read.
fn classify(e: &SinkError) -> (&'static str, String) {
    use fp_fs::policy::Refusal;
    match e {
        SinkError::Refused(Refusal::IdentityChanged) => {
            ("skipped", "It changed after the preview".into())
        }
        SinkError::Refused(Refusal::Unreadable) => ("skipped", "It is already gone".into()),
        SinkError::Refused(Refusal::UserProtected) => ("skipped", "You protected it".into()),
        SinkError::Refused(_) => ("skipped", "It is not safe to remove".into()),
        SinkError::CrossVolume => (
            "skipped",
            "It is on a different drive than the holding folder".into(),
        ),
        SinkError::Io(io) if fp_core::error::is_file_in_use(io) => {
            ("skipped", "It is in use".into())
        }
        SinkError::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied => {
            ("skipped", "Access is restricted".into())
        }
        SinkError::Finder(why) if why.declined() => ("skipped", why.to_string()),
        other => ("failed", other.to_string()),
    }
}

/// Put back what an operation moved, where that is still possible.
pub fn undo(store: &Store, sink: &Sink, op_id: &str) -> Result<JunkUndoResult, AppError> {
    if !store.junk_op_exists(op_id)? {
        return Err(AppError::not_found("That cleanup no longer exists."));
    }
    let mut out = JunkUndoResult {
        restored: 0,
        not_undoable: 0,
        uninstalled: 0,
        failed: 0,
    };
    for item in store.junk_items_for_op(op_id)? {
        let src = Path::new(&item.src);
        let result = match (item.state.as_str(), item.dest.as_deref()) {
            ("quarantined", Some(d)) => Some(sink.restore(Path::new(d), src)),
            ("trashed", Some(d)) => Some(sink.restore_trashed(Path::new(d), src)),
            ("reviewed", Some(d)) => Some(sink.restore_reviewed(Path::new(d), src)),
            _ => None,
        };
        match result {
            None => {
                // Nothing to put back: tool runs, expired items, and moves
                // whose location is unknown. Skipped, failed and already
                // restored items never changed anything.
                if matches!(
                    item.state.as_str(),
                    "quarantined" | "trashed" | "reviewed" | "tool_done" | "purged" | "uninstalled"
                ) {
                    out.not_undoable += 1;
                    out.uninstalled += u32::from(item.state == "uninstalled");
                }
            }
            Some(Ok(())) => {
                out.restored += 1;
                store.junk_item_set(op_id, item.seq, "restored", None, None, None)?;
            }
            Some(Err(e)) => {
                out.failed += 1;
                store.junk_item_set(
                    op_id,
                    item.seq,
                    &item.state,
                    None,
                    item.quarantine_expires_at.as_deref(),
                    Some(&format!("Could not restore: {e}")),
                )?;
            }
        }
    }
    Ok(out)
}

/// Remove quarantined items whose undo window has ended.
pub fn sweep(store: &Store, sink: &Sink, now: SystemTime) -> Result<JunkSweepResult, AppError> {
    let due = store.junk_items_due(&ts(now))?;
    purge_items(store, sink, due, "Removed after the undo window")
}

/// Remove what the named cleanups set aside right now, giving up their undo window.
/// Only items still held in the quarantine are touched; trashed items and other
/// cleanups are left alone. The user asks for this explicitly (never automatic).
pub fn release(store: &Store, sink: &Sink, op_ids: &[String]) -> Result<JunkSweepResult, AppError> {
    if op_ids.is_empty() || op_ids.len() > 50 {
        return Err(
            AppError::invalid_input("Choose between 1 and 50 clean-ups.")
                .with_details(serde_json::json!({ "field": "opIds" })),
        );
    }
    let wanted: HashSet<&str> = op_ids.iter().map(String::as_str).collect();
    // Everything held, whatever its expiry; then only the named cleanups.
    let held: Vec<_> = store
        .junk_items_due("9999-12-31T23:59:59Z")?
        .into_iter()
        .filter(|i| wanted.contains(i.op_id.as_str()))
        .collect();
    purge_items(store, sink, held, "Removed on request")
}

fn purge_items(
    store: &Store,
    sink: &Sink,
    items: Vec<JunkItemRow>,
    note: &str,
) -> Result<JunkSweepResult, AppError> {
    let mut out = JunkSweepResult {
        purged: 0,
        purged_bytes: 0,
        failed: 0,
        quarantined_bytes: 0,
    };
    let mut ops = HashSet::new();
    for item in items {
        let Some(dest) = item.dest.as_deref() else {
            continue;
        };
        match sink.purge_quarantined(Path::new(dest)) {
            Ok(()) => {}
            Err(SinkError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                out.failed += 1;
                tracing::warn!(error = %e, "could not purge a quarantined item");
                continue;
            }
        }
        store.junk_item_set(&item.op_id, item.seq, "purged", None, None, Some(note))?;
        out.purged += 1;
        out.purged_bytes = out.purged_bytes.saturating_add(item.bytes);
        ops.insert(item.op_id);
    }
    for op in ops {
        sink.remove_empty_op_dir(&op);
    }
    out.quarantined_bytes = store.junk_quarantined_bytes()?;
    Ok(out)
}

/// Resolve items left `pending` by a crash, from what is on disk.
pub fn recover(store: &Store, quarantine_dir: &Path, now: SystemTime) -> Result<u32, AppError> {
    let expires = ts(now + Duration::from_secs(u64::from(QUARANTINE_DAYS) * 86_400));
    let mut n = 0;
    for item in store.junk_items_pending()? {
        let src_exists = std::fs::symlink_metadata(&item.src).is_ok();
        let dest = item.dest.clone().or_else(|| {
            Path::new(&item.src).file_name().map(|name| {
                sink::quarantine_path(quarantine_dir, &item.op_id, item.seq, name)
                    .to_string_lossy()
                    .into_owned()
            })
        });
        let dest_exists = item.mode == "quarantine"
            && dest
                .as_deref()
                .is_some_and(|d| std::fs::symlink_metadata(d).is_ok());
        let in_bin = format!("Recovered after an interruption; find it in the {BIN}");
        let (state, exp, note) = match (item.mode.as_str(), src_exists, dest_exists) {
            ("quarantine", false, true) => (
                "quarantined",
                Some(expires.as_str()),
                "Recovered after an interruption",
            ),
            ("trash", false, _) => ("trashed", None, in_bin.as_str()),
            ("uninstall", false, _) if !item.src.is_empty() => {
                ("uninstalled", None, "Recovered after an interruption")
            }
            (_, true, _) => ("failed", None, "Interrupted before it was moved"),
            _ => ("failed", None, "Interrupted; its state is unknown"),
        };
        store.junk_item_set(
            &item.op_id,
            item.seq,
            state,
            dest.as_deref(),
            exp,
            Some(note),
        )?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp_fs::finder::FinderError;
    use fp_fs::junk_rules::{parse, Platform};
    use std::fs;
    use std::sync::Mutex;

    struct Fx {
        _t: tempfile::TempDir,
        home: PathBuf,
        q: PathBuf,
        bin: PathBuf,
        store: Store,
        env: RuleEnv,
        policy: Policy,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let base = fp_fs::paths::canonicalize(t.path()).unwrap();
        let home = base.join("home");
        let caches = home.join("Library/Caches");
        fs::create_dir_all(caches.join("com.old.app")).unwrap();
        fs::create_dir_all(caches.join("com.busy.app")).unwrap();
        fs::create_dir_all(caches.join("plain")).unwrap();
        fs::write(caches.join("com.old.app/a"), vec![1u8; 8000]).unwrap();
        fs::write(caches.join("com.busy.app/b"), vec![1u8; 6000]).unwrap();
        fs::write(caches.join("plain/c"), vec![1u8; 4000]).unwrap();
        fs::create_dir_all(home.join("Documents")).unwrap();
        fs::write(home.join("Documents/keep.txt"), b"precious").unwrap();
        let q = base.join("quarantine");
        let bin = base.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let env = RuleEnv {
            home: home.clone(),
            local_appdata: None,
            appdata: None,
            temp: None,
        };
        let policy = Policy::with_home(&home);
        Fx {
            store: Store::open_in_memory().unwrap(),
            _t: t,
            home,
            q,
            bin,
            env,
            policy,
        }
    }

    fn rules() -> Vec<Rule> {
        parse(
            r#"
[[rule]]
id="caches"
label="Caches"
root="~/Library/Caches"
owner_from_child=true
risk="safe"
mode="quarantine"
rebuild_note="n"

[[rule]]
id="data"
label="Data"
root="~/Library/Data"
risk="review"
mode="trash"
rebuild_note="n"

[[rule]]
id="docs"
label="Docs"
root="~/Documents"
risk="safe"
mode="quarantine"
rebuild_note="n"

[[rule]]
id="tooled"
label="Tooled"
root="~/Library/Caches/plain"
select="none"
mode="tool"
tool="brew-cleanup"
risk="safe"
rebuild_note="n"
"#,
            Platform::Macos,
        )
        .unwrap()
    }

    fn probe_busy(o: &str) -> Tri {
        if o == "com.busy.app" {
            Tri::Yes
        } else {
            Tri::No
        }
    }

    fn ctx<'a>(
        f: &'a Fx,
        rules: &'a [Rule],
        now: SystemTime,
        probe: &'a (dyn Fn(&str) -> Tri + Sync),
    ) -> Ctx<'a> {
        Ctx {
            rules,
            env: &f.env,
            policy: &f.policy,
            platform: Platform::Macos,
            now,
            owner_probe: probe,
        }
    }

    fn trash_fn(bin: PathBuf, record: bool) -> impl Fn(&Path) -> Result<Option<PathBuf>, String> {
        let n = Mutex::new(0u32);
        move |p: &Path| {
            let mut c = n.lock().unwrap();
            *c += 1;
            let dest = bin.join(format!(
                "{}-{}",
                *c,
                p.file_name().unwrap().to_string_lossy()
            ));
            fs::rename(p, &dest).map_err(|e| e.to_string())?;
            Ok(record.then_some(dest))
        }
    }

    fn ids(v: &[&str]) -> JunkPreviewRequest {
        JunkPreviewRequest {
            handling: None,
            ids: v.iter().map(|s| s.to_string()).collect(),
            orphan_apps: None,
        }
    }

    #[test]
    fn preview_rejects_bad_selections() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        for bad in [ids(&[]), ids(&["nope"]), ids(&["caches", "caches"])] {
            assert!(preview(&f.store, &c, &bad).is_err());
        }
    }

    #[test]
    fn preview_lists_groups_and_flags_busy_owners_without_touching_anything() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        assert_eq!(plan.item_count, 3);
        assert_eq!(plan.groups[0].owner_busy_count, 1);
        let busy = &plan.groups[0].busy;
        assert_eq!(
            busy.len(),
            1,
            "the blocked entry is listed, not only counted"
        );
        assert!(!busy[0].name.is_empty() && !busy[0].app.is_empty());
        assert!(!busy[0].name.contains('/'), "names only, never a full path");
        assert!(plan.total_bytes > 0 && plan.quarantine_days == 7);
        assert!(f.home.join("Library/Caches/com.old.app/a").exists());
    }

    #[test]
    fn protected_rule_roots_produce_no_plan() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let err = preview(&f.store, &c, &ids(&["docs"])).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
        assert!(f.home.join("Documents/keep.txt").exists());
    }

    #[test]
    fn apply_quarantines_skips_busy_apps_journals_and_undo_restores() {
        let f = fx();
        let rs = rules();
        let now = SystemTime::now();
        let c = ctx(&f, &rs, now, &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let cancel = AtomicBool::new(false);
        let r = apply(&f.store, &s, &f.q, &c, &plan.plan_id, "op1", &cancel).unwrap();
        assert_eq!((r.moved, r.skipped, r.failed), (2, 1, 0));
        assert!(r.quarantined_bytes > 0);
        let caches = f.home.join("Library/Caches");
        assert!(!caches.join("com.old.app").exists() && !caches.join("plain").exists());
        assert!(
            caches.join("com.busy.app/b").exists(),
            "busy app's cache must stay"
        );
        assert!(caches.exists());
        let rows = f.store.junk_items_for_op("op1").unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.state != "pending"));
        assert_eq!(
            f.store.junk_quarantined_bytes().unwrap(),
            r.quarantined_bytes
        );
        // A plan applies once.
        assert!(apply(&f.store, &s, &f.q, &c, &plan.plan_id, "op2", &cancel).is_err());

        let u = undo(&f.store, &s, "op1").unwrap();
        assert_eq!((u.restored, u.failed), (2, 0));
        assert!(caches.join("com.old.app/a").exists() && caches.join("plain/c").exists());
        assert_eq!(f.store.junk_quarantined_bytes().unwrap(), 0);
        // Undo twice is harmless.
        assert_eq!(undo(&f.store, &s, "op1").unwrap().restored, 0);
    }

    #[test]
    fn protected_by_the_user_is_left_out_of_the_preview_and_never_removed_by_apply() {
        let f = fx();
        let rs = rules();
        let now = SystemTime::now();
        let keep = f.home.join("Library/Caches/plain");
        let guarded = Policy::with_home(&f.home).with_user_protected(std::slice::from_ref(&keep));
        let mk = |policy: &'static Policy| Ctx {
            rules: &rs,
            env: &f.env,
            policy,
            platform: Platform::Macos,
            now,
            owner_probe: &probe_busy,
        };
        let guarded: &'static Policy = Box::leak(Box::new(guarded));
        // Left out of the preview, counted as skipped.
        let plan = preview(&f.store, &mk(guarded), &ids(&["caches"])).unwrap();
        assert_eq!(plan.item_count, 2);
        assert_eq!(plan.groups[0].skipped_count, 1);
        // Protected after the preview was made: apply still refuses it.
        let open: &'static Policy = Box::leak(Box::new(Policy::with_home(&f.home)));
        let plan = preview(&f.store, &mk(open), &ids(&["caches"])).unwrap();
        assert_eq!(plan.item_count, 3);
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(guarded, &f.q, "opP", &trash).unwrap();
        let cancel = AtomicBool::new(false);
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &mk(guarded),
            &plan.plan_id,
            "opP",
            &cancel,
        )
        .unwrap();
        assert!(keep.join("c").exists(), "the protected folder must stay");
        assert_eq!((r.moved, r.failed), (1, 0));
        let rows = f.store.junk_items_for_op("opP").unwrap();
        assert!(rows.iter().any(|r| r.src.ends_with("plain")
            && r.state == "skipped"
            && r.note.as_deref() == Some("You protected it")));
    }

    #[test]
    fn unknown_owner_state_keeps_the_item() {
        let f = fx();
        let rs = rules();
        let unknown = |_: &str| Tri::Unknown;
        let c = ctx(&f, &rs, SystemTime::now(), &unknown);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        // The two reverse-DNS folders are kept; only the plain-named one moves.
        assert_eq!((r.moved, r.skipped), (1, 2));
        assert!(f.home.join("Library/Caches/com.old.app/a").exists());
    }

    #[test]
    fn changed_or_swapped_items_are_skipped_not_deleted() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let caches = f.home.join("Library/Caches");
        fs::remove_dir_all(caches.join("plain")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(f.home.join("Documents"), caches.join("plain")).unwrap();
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(r.skipped >= 1);
        assert!(f.home.join("Documents/keep.txt").exists());
        #[cfg(unix)]
        assert!(fs::symlink_metadata(caches.join("plain"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn expired_plans_are_refused() {
        let f = fx();
        let rs = rules();
        let now = SystemTime::now();
        let c = ctx(&f, &rs, now, &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let later = ctx(
            &f,
            &rs,
            now + PLAN_TTL + Duration::from_secs(5),
            &probe_busy,
        );
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let err = apply(
            &f.store,
            &s,
            &f.q,
            &later,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::PlanStale);
        assert!(f.home.join("Library/Caches/plain/c").exists());
    }

    #[test]
    fn a_cancelled_preview_saves_nothing_and_says_cancelled() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let err = preview_cancellable(&f.store, &c, &ids(&["caches"]), &AtomicBool::new(true))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(f.home.join("Library/Caches/com.old.app/a").exists());
        // Not cancelled: the same call works and saves a plan.
        assert!(
            preview_cancellable(&f.store, &c, &ids(&["caches"]), &AtomicBool::new(false)).is_ok()
        );
    }

    #[test]
    fn cancel_before_start_moves_nothing() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(true),
        )
        .unwrap();
        assert!(r.cancelled && r.moved == 0);
        assert!(f.home.join("Library/Caches/plain/c").exists());
    }

    #[test]
    fn trash_mode_goes_to_trash_and_undo_depends_on_known_destination() {
        for known in [true, false] {
            let f = fx();
            fs::create_dir_all(f.home.join("Library/Data/thing")).unwrap();
            fs::write(f.home.join("Library/Data/thing/x"), vec![1u8; 1000]).unwrap();
            let rs = rules();
            let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
            let plan = preview(&f.store, &c, &ids(&["data"])).unwrap();
            assert_eq!(plan.groups[0].mode, JunkMode::Trash);
            let trash = trash_fn(f.bin.clone(), known);
            let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
            let r = apply(
                &f.store,
                &s,
                &f.q,
                &c,
                &plan.plan_id,
                "op1",
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!((r.moved, r.quarantined_bytes > 0), (1, false));
            assert!(r.trashed_bytes > 0);
            assert!(!f.home.join("Library/Data/thing").exists());
            let u = undo(&f.store, &s, "op1").unwrap();
            if known {
                assert_eq!(u.restored, 1);
                assert!(f.home.join("Library/Data/thing/x").exists());
            } else {
                assert_eq!((u.restored, u.not_undoable), (0, 1));
            }
        }
    }

    #[test]
    fn windows_user_data_goes_to_the_recycle_bin_and_comes_back() {
        let f = fx();
        fs::create_dir_all(f.home.join("Library/Data/thing")).unwrap();
        fs::write(f.home.join("Library/Data/thing/x"), vec![1u8; 1000]).unwrap();
        let rs = rules();
        let mut c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        c.platform = Platform::Windows;
        let plan = preview(&f.store, &c, &ids(&["data"])).unwrap();
        assert_eq!(plan.groups[0].mode, JunkMode::Trash);
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = run(&f, &s, &c, &plan, "op1");
        assert_eq!((r.moved, r.quarantined_bytes), (1, 0));
        assert!(r.trashed_bytes > 0);
        assert!(!f.home.join("Library/Data/thing").exists());
        let u = undo(&f.store, &s, "op1").unwrap();
        assert_eq!((u.restored, u.not_undoable), (1, 0));
        assert!(f.home.join("Library/Data/thing/x").exists());
    }

    fn run(f: &Fx, s: &Sink, c: &Ctx, plan: &JunkPlan, op: &str) -> JunkApplyResult {
        let go = AtomicBool::new(false);
        apply(&f.store, s, &f.q, c, &plan.plan_id, op, &go).unwrap()
    }

    fn with_handling(v: &[&str], h: JunkHandling) -> JunkPreviewRequest {
        JunkPreviewRequest {
            handling: Some(h),
            ..ids(v)
        }
    }

    #[test]
    fn the_users_choice_of_trash_beats_the_holding_folder() {
        let f = fx();
        let rs = rules();
        let now = SystemTime::now();
        let c = ctx(&f, &rs, now, &probe_busy);
        // Default for this rule: the holding folder.
        let d = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        assert_eq!(d.groups[0].mode, JunkMode::Quarantine);
        // The user picked Trash: everything selected goes to the Trash, nothing is held.
        let plan = preview(
            &f.store,
            &c,
            &with_handling(&["caches"], JunkHandling::Trash),
        )
        .unwrap();
        assert_eq!(plan.groups[0].mode, JunkMode::Trash);
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(r.trashed_bytes > 0, "moved to the Trash");
        assert_eq!(
            r.quarantined_bytes, 0,
            "nothing was put in the holding folder"
        );
        assert!(!f.q.join("op1").exists());
        assert!(fs::read_dir(&f.bin).unwrap().count() >= 2);
    }

    #[test]
    fn the_users_choice_of_review_folder_puts_items_where_they_can_see_them_and_undo_restores() {
        let f = fx();
        let rs = rules();
        let now = SystemTime::now();
        let c = ctx(&f, &rs, now, &probe_busy);
        let review = f.home.join("Desktop/FilePorter Review");
        let plan = preview(
            &f.store,
            &c,
            &with_handling(&["caches"], JunkHandling::ReviewFolder),
        )
        .unwrap();
        assert_eq!(plan.groups[0].mode, JunkMode::ReviewFolder);
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash)
            .unwrap()
            .with_review_dir(&review);
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(r.reviewed_bytes > 0);
        assert_eq!((r.quarantined_bytes, r.trashed_bytes), (0, 0));
        assert_eq!(
            r.review_folder.as_deref(),
            Some(review.to_string_lossy().as_ref())
        );
        assert!(
            review.join("com.old.app/a").exists(),
            "a normal folder the user can open"
        );
        assert!(!f.home.join("Library/Caches/com.old.app").exists());
        // Undo puts everything back.
        let u = undo(&f.store, &s, "op1").unwrap();
        assert_eq!((u.restored, u.failed), (2, 0));
        assert!(f.home.join("Library/Caches/com.old.app/a").exists());
    }

    #[test]
    fn the_blocked_list_names_the_item_and_the_app_and_where_it_lives() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let b = &plan.groups[0].busy[0];
        assert!(
            b.location.ends_with(&format!("/{}", b.name)),
            "location: {}",
            b.location
        );
        assert!(b.bytes > 0);
    }

    #[test]
    fn release_removes_only_the_named_cleanups_now_and_says_so() {
        let f = fx();
        let rs = rules();
        let now = SystemTime::now();
        let c = ctx(&f, &rs, now, &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(r.quarantined_bytes > 0);
        // Nothing is due yet, and another clean-up's id releases nothing.
        assert_eq!(sweep(&f.store, &s, now).unwrap().purged, 0);
        let none = release(&f.store, &s, &["op-other".to_string()]).unwrap();
        assert_eq!(none.purged, 0);
        assert_eq!(none.quarantined_bytes, r.quarantined_bytes);
        // The named one goes now, with no waiting.
        let out = release(&f.store, &s, &["op1".to_string()]).unwrap();
        assert_eq!((out.purged, out.failed, out.quarantined_bytes), (2, 0, 0));
        assert!(!f.q.join("op1").exists());
        // It can no longer be undone, and says so.
        let u = undo(&f.store, &s, "op1").unwrap();
        assert_eq!((u.restored, u.not_undoable), (0, 2));
        // Bad input is refused.
        assert!(release(&f.store, &s, &[]).is_err());
    }

    fn app_input(f: &Fx, id: &str, name: &str) -> AppGroupInput {
        let apps = f.home.join("Applications");
        let app = apps.join(format!("{name}.app"));
        fs::create_dir_all(app.join("Contents")).unwrap();
        fs::write(
            app.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string></dict></plist>"
            ),
        )
        .unwrap();
        fs::write(app.join("Contents/bin"), vec![1u8; 9000]).unwrap();
        let cache = f.home.join("Library/Caches").join(id);
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("c"), vec![1u8; 3000]).unwrap();
        AppGroupInput {
            uninstall: None,
            app_id: id.into(),
            label: name.into(),
            owner: id.into(),
            items: vec![
                (apps, app, 9000),
                (f.home.join("Library/Caches"), cache, 3000),
            ],
        }
    }

    #[test]
    fn removing_an_app_goes_to_the_trash_and_can_be_undone() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let input = app_input(&f, "com.gone.app", "Gone");
        let plan = preview_apps(&f.store, &c, &[input], None).unwrap();
        assert_eq!(plan.item_count, 2);
        let total = plan.total_bytes;
        assert_eq!(plan.groups[0].mode, JunkMode::Trash);
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "opA", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "opA",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            (r.moved, r.failed, r.skipped, r.trashed_bytes),
            (2, 0, 0, total)
        );
        assert_eq!(r.quarantined_bytes, 0, "never the hidden holding folder");
        assert!(!f.home.join("Applications/Gone.app").exists());
        assert!(!f.home.join("Library/Caches/com.gone.app").exists());
        assert_eq!(fs::read_dir(&f.bin).unwrap().count(), 2);
        let u = undo(&f.store, &s, "opA").unwrap();
        assert_eq!(u.restored, 2);
        assert!(f.home.join("Applications/Gone.app/Contents/bin").exists());
        assert!(f.home.join("Library/Caches/com.gone.app/c").exists());
    }

    /// Stands in for Finder: moves apps into `bin`, or answers `refuse`. Counts how often it is asked.
    struct FakeFinder {
        bin: PathBuf,
        refuse: Option<FinderError>,
        asked: Mutex<Vec<PathBuf>>,
    }

    impl fp_fs::finder::AppMover for FakeFinder {
        fn trash(&self, app: &Path) -> Result<Option<PathBuf>, FinderError> {
            self.asked.lock().unwrap().push(app.to_path_buf());
            if let Some(why) = &self.refuse {
                return Err(why.clone());
            }
            let to = self.bin.join(app.file_name().unwrap());
            fs::rename(app, &to).unwrap();
            Ok(Some(to))
        }
        fn put_back(&self, trashed: &Path, original: &Path) -> Result<(), FinderError> {
            fs::rename(trashed, original).map_err(|_| FinderError::Failed)
        }
    }

    /// Stands in for Windows: "runs" an uninstaller, which here removes `takes`.
    struct FakeUninstaller {
        answer: Result<(), FinderError>,
        takes: Vec<PathBuf>,
        asked: Mutex<Vec<(String, PathBuf)>>,
    }

    impl fp_fs::finder::AppMover for FakeUninstaller {
        fn trash(&self, _: &Path) -> Result<Option<PathBuf>, FinderError> {
            panic!("a Windows app never goes to the Recycle Bin itself")
        }
        fn put_back(&self, _: &Path, _: &Path) -> Result<(), FinderError> {
            panic!("nor back from it")
        }
        fn uninstall(&self, id: &str, dir: &Path) -> Result<(), FinderError> {
            self.asked.lock().unwrap().push((id.into(), dir.into()));
            self.answer.clone()?;
            for p in &self.takes {
                fs::remove_dir_all(p).unwrap();
            }
            Ok(())
        }
    }

    /// An installed Windows app with a cache and settings in folders of its own.
    fn win_input(f: &Fx, name: &str) -> (AppGroupInput, [PathBuf; 3]) {
        let dir = f.home.join("Programs").join(name);
        let base = f.home.join("Library/Data");
        let (cache, data) = (
            base.join(format!("{name}-cache")),
            base.join(format!("{name}-data")),
        );
        for p in [&dir, &cache, &data] {
            fs::create_dir_all(p).unwrap();
            fs::write(p.join("f"), vec![1u8; 3000]).unwrap();
        }
        let input = AppGroupInput {
            uninstall: Some(Uninstall {
                name: name.into(),
                dir: dir.clone(),
                bytes: 9000,
            }),
            app_id: format!("hkcu:{name}"),
            label: name.into(),
            owner: format!("hkcu:{name}"),
            items: vec![
                (base.clone(), cache.clone(), 3000),
                (base, data.clone(), 2000),
            ],
        };
        (input, [dir, cache, data])
    }

    #[test]
    fn a_windows_app_is_uninstalled_and_no_undo_is_offered() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let (input, [dir, cache, data]) = win_input(&f, "Slack");
        let plan = preview_apps(&f.store, &c, &[input], None).unwrap();
        assert_eq!((plan.item_count, plan.total_bytes), (3, 14_000));
        assert!(dir.exists(), "a preview changes nothing");
        let trash = trash_fn(f.bin.clone(), true);
        // Its uninstaller takes the cache along; the settings are left to FilePorter.
        let win = FakeUninstaller {
            answer: Ok(()),
            takes: vec![dir.clone(), cache.clone()],
            asked: Mutex::default(),
        };
        let s = Sink::new(&f.policy, &f.q, "opW", &trash)
            .unwrap()
            .with_app_mover(&win);
        let r = run(&f, &s, &c, &plan, "opW");
        assert_eq!((r.moved, r.skipped, r.failed), (3, 0, 0));
        assert_eq!(
            (r.uninstalled, r.uninstalled_bytes, r.trashed_bytes),
            (1, 12_000, 2000)
        );
        assert_eq!(
            *win.asked.lock().unwrap(),
            [("hkcu:Slack".to_string(), dir)]
        );
        let op = &crate::junk_history::history(&f.store, &|id| id.into(), 5)
            .unwrap()
            .operations[0];
        assert_eq!(
            (op.items, op.uninstalled_items, op.undoable_items),
            (3, 2, 1)
        );
        assert!(!op.can_undo, "the app itself can't come back");
        // Nothing offers it, but asking anyway only returns the settings.
        let u = undo(&f.store, &s, "opW").unwrap();
        assert_eq!(
            (u.restored, u.not_undoable, u.uninstalled, u.failed),
            (1, 2, 2, 0)
        );
        assert!(data.join("f").exists() && !cache.exists());
    }

    #[test]
    fn a_windows_app_that_stays_keeps_its_files() {
        for (answer, state) in [
            (FinderError::NotConfirmed, "skipped"),
            (FinderError::Unfinished, "skipped"),
            (FinderError::Uninstaller, "failed"),
            (FinderError::NoUninstaller, "failed"),
        ] {
            let f = fx();
            let rs = rules();
            let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
            let (input, places) = win_input(&f, "Slack");
            let plan = preview_apps(&f.store, &c, &[input], None).unwrap();
            let trash = trash_fn(f.bin.clone(), true);
            let win = FakeUninstaller {
                answer: Err(answer.clone()),
                takes: vec![],
                asked: Mutex::default(),
            };
            let s = Sink::new(&f.policy, &f.q, "opS", &trash)
                .unwrap()
                .with_app_mover(&win);
            let r = run(&f, &s, &c, &plan, "opS");
            assert_eq!((r.moved, r.uninstalled, r.skipped + r.failed), (0, 0, 3));
            assert_eq!(r.failed, u32::from(state == "failed"));
            assert_eq!(r.app_problems[0].reason, answer.to_string());
            assert!(places.iter().all(|p| p.join("f").exists()));
            // Without anyone to ask (as in tests), nothing is run at all.
            let (again, _) = win_input(&f, "Other");
            let plan = preview_apps(&f.store, &c, &[again], None).unwrap();
            let s = Sink::new(&f.policy, &f.q, "opT", &trash).unwrap();
            assert_eq!(run(&f, &s, &c, &plan, "opT").moved, 0);
        }
    }

    /// Trash that macOS refuses for apps, like one that belongs to the system.
    fn locked_apps(bin: PathBuf) -> impl Fn(&Path) -> Result<Option<PathBuf>, String> {
        let trash = trash_fn(bin, true);
        move |p: &Path| {
            if fp_fs::finder::is_app(p) {
                return Err("you don’t have permission to access it".into());
            }
            trash(p)
        }
    }

    #[test]
    fn a_system_app_goes_through_finder_and_its_files_follow() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let plan =
            preview_apps(&f.store, &c, &[app_input(&f, "com.sys.app", "Sys")], None).unwrap();
        let trash = locked_apps(f.bin.clone());
        let finder = FakeFinder {
            bin: f.bin.clone(),
            refuse: None,
            asked: Mutex::default(),
        };
        let s = Sink::new(&f.policy, &f.q, "opF", &trash)
            .unwrap()
            .with_app_mover(&finder);
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "opF",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((r.moved, r.failed, r.skipped), (2, 0, 0));
        assert!(r.app_problems.is_empty());
        assert_eq!(
            finder.asked.lock().unwrap().len(),
            1,
            "asked for the app only, not for its files"
        );
        assert!(!f.home.join("Applications/Sys.app").exists());
        assert_eq!(undo(&f.store, &s, "opF").unwrap().restored, 2);
        assert!(f.home.join("Applications/Sys.app/Contents/bin").exists());
    }

    #[test]
    fn an_app_that_stays_keeps_its_files_and_says_why() {
        for (refuse, state) in [
            (Some(FinderError::Cancelled), "skipped"),
            (Some(FinderError::NotAllowed), "failed"),
            (None, "failed"),
        ] {
            let f = fx();
            let rs = rules();
            let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
            let apps = [
                app_input(&f, "com.sys.app", "Sys"),
                app_input(&f, "com.other.app", "Other"),
            ];
            let plan = preview_apps(&f.store, &c, &apps, None).unwrap();
            // Only Sys is locked; Other goes the normal way and must not be held up by it.
            let normal = trash_fn(f.bin.clone(), true);
            let trash = move |p: &Path| {
                if p.ends_with("Sys.app") {
                    Err("no permission".to_string())
                } else {
                    normal(p)
                }
            };
            let finder = FakeFinder {
                bin: f.bin.clone(),
                refuse: refuse.clone(),
                asked: Mutex::default(),
            };
            let mut s = Sink::new(&f.policy, &f.q, "opK", &trash).unwrap();
            if refuse.is_some() {
                s = s.with_app_mover(&finder);
            }
            let r = apply(
                &f.store,
                &s,
                &f.q,
                &c,
                &plan.plan_id,
                "opK",
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(r.moved, 2, "Other and its cache");
            assert_eq!(r.app_problems.len(), 1);
            assert_eq!(r.app_problems[0].app_id, "com.sys.app");
            if let Some(why) = refuse {
                assert_eq!(r.app_problems[0].reason, why.to_string());
            }
            assert!(f.home.join("Applications/Sys.app").exists());
            assert!(
                f.home.join("Library/Caches/com.sys.app/c").exists(),
                "its files stay with it"
            );
            let items = f.store.junk_items_for_op("opK").unwrap();
            assert_eq!(
                (items[0].state.as_str(), items[1].state.as_str()),
                (state, "skipped")
            );
        }
    }

    #[test]
    fn finder_is_only_asked_about_apps() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let mut input = app_input(&f, "com.sys.app", "Sys");
        input.items.remove(0); // only its cache
        let plan = preview_apps(&f.store, &c, &[input], None).unwrap();
        let trash = |_: &Path| Err("no permission".to_string());
        let finder = FakeFinder {
            bin: f.bin.clone(),
            refuse: None,
            asked: Mutex::default(),
        };
        let s = Sink::new(&f.policy, &f.q, "opN", &trash)
            .unwrap()
            .with_app_mover(&finder);
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "opN",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((r.moved, r.failed), (0, 1));
        assert!(finder.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn an_open_app_is_listed_as_blocked_and_nothing_of_it_is_touched() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let open = app_input(&f, "com.busy.app", "Busy");
        let other = app_input(&f, "com.other.app", "Other");
        let plan = preview_apps(&f.store, &c, &[open, other], None).unwrap();
        let busy = &plan.groups[0];
        assert_eq!(busy.owner_busy_count, 1);
        assert_eq!(busy.busy[0].app, "com.busy.app");
        assert!(
            busy.busy[0]
                .location
                .replace(std::path::MAIN_SEPARATOR, "/")
                .starts_with("~/Applications/Busy.app"),
            "{:?}",
            busy.busy[0]
        );
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "opB", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "opB",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((r.moved, r.skipped), (2, 2));
        assert!(
            f.home.join("Applications/Busy.app").exists(),
            "an open app stays"
        );
        assert!(!f.home.join("Applications/Other.app").exists());
    }

    #[test]
    fn app_removal_can_use_the_review_folder_and_refuses_protected_targets() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let mut input = app_input(&f, "com.gone.app", "Gone");
        // Something outside its folder must be refused, not planned.
        input
            .items
            .push((f.home.join("Library/Caches"), f.home.join("Documents"), 8));
        let plan = preview_apps(&f.store, &c, &[input], Some(JunkHandling::ReviewFolder)).unwrap();
        assert_eq!(plan.groups[0].mode, JunkMode::ReviewFolder);
        assert_eq!((plan.item_count, plan.groups[0].skipped_count), (2, 1));
        // Nothing eligible at all is an error, not an empty plan.
        let bad = AppGroupInput {
            uninstall: None,
            app_id: "x".into(),
            label: "x".into(),
            owner: "x".into(),
            items: vec![(f.home.join("Library/Caches"), f.home.join("Documents"), 8)],
        };
        assert!(preview_apps(&f.store, &c, &[bad], None).is_err());
    }

    #[test]
    fn sweep_purges_only_after_the_window_and_tidies_up() {
        let f = fx();
        let rs = rules();
        let now = SystemTime::now();
        let c = ctx(&f, &rs, now, &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        let early = sweep(&f.store, &s, now + Duration::from_secs(6 * 86_400)).unwrap();
        assert_eq!(early.purged, 0);
        assert_eq!(early.quarantined_bytes, r.quarantined_bytes);
        let late = sweep(&f.store, &s, now + Duration::from_secs(8 * 86_400)).unwrap();
        assert_eq!(
            (late.purged, late.failed, late.quarantined_bytes),
            (2, 0, 0)
        );
        assert!(!f.q.join("op1").exists());
        // Purged items can no longer be restored, and say so.
        let u = undo(&f.store, &s, "op1").unwrap();
        assert_eq!((u.restored, u.not_undoable), (0, 2));
        // Busy app's cache was never touched.
        assert!(f.home.join("Library/Caches/com.busy.app/b").exists());
    }

    #[test]
    fn recover_resolves_pending_rows_from_disk() {
        let f = fx();
        f.store
            .junk_op_create("opx", "p", "2026-01-01T00:00:00Z")
            .unwrap();
        let mk = |seq: u32, src: PathBuf, mode: &str| JunkItemRow {
            op_id: "opx".into(),
            seq,
            rule_id: "caches".into(),
            root: String::new(),
            src: src.to_string_lossy().into_owned(),
            mode: mode.into(),
            bytes: 10,
            state: "pending".into(),
            dest: None,
            quarantine_expires_at: None,
            note: None,
        };
        // 0: moved before the crash. 1: never moved.
        let moved_src = f.home.join("Library/Caches/gone");
        let dest = sink::quarantine_path(&f.q, "opx", 0, std::ffi::OsStr::new("gone"));
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, b"x").unwrap();
        f.store
            .junk_item_insert(&mk(0, moved_src, "quarantine"))
            .unwrap();
        f.store
            .junk_item_insert(&mk(1, f.home.join("Library/Caches/plain"), "quarantine"))
            .unwrap();
        assert_eq!(recover(&f.store, &f.q, SystemTime::now()).unwrap(), 2);
        let rows = f.store.junk_items_for_op("opx").unwrap();
        assert_eq!(rows[0].state, "quarantined");
        assert!(rows[0].quarantine_expires_at.is_some());
        assert_eq!(rows[1].state, "failed");
        assert!(f.store.junk_items_pending().unwrap().is_empty());
    }

    #[test]
    fn tool_rules_are_previewed_but_never_run_in_these_tests() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        match preview(&f.store, &c, &ids(&["tooled"])) {
            Ok(p) => assert_eq!(p.groups[0].tool.as_deref(), Some("brew-cleanup")),
            Err(e) => assert_eq!(e.code, ErrorCode::InvalidInput), // brew not installed
        }
    }

    #[test]
    fn bundle_id_detection() {
        for ok in ["com.apple.Safari", "org.mozilla.firefox", "a.b"] {
            assert!(looks_like_bundle_id(ok), "{ok}");
        }
        for bad in [
            "Homebrew", "pip", ".hidden", "a..b", "a b.c", "9.x", "x.", "",
        ] {
            assert!(!looks_like_bundle_id(bad), "{bad}");
        }
    }

    /// Manual check with the real macOS Trash: `cargo test -p fp-organize
    /// real_trash -- --ignored`. Sends a temp folder to the Trash through the
    /// sink, then restores it.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses the real Trash"]
    fn real_trash_round_trip() {
        let f = fx();
        fs::create_dir_all(f.home.join("Library/Data/real-trash-test")).unwrap();
        fs::write(
            f.home.join("Library/Data/real-trash-test/x"),
            vec![7u8; 2000],
        )
        .unwrap();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["data"])).unwrap();
        let trash = |p: &Path| fp_fs::trash::move_to_trash(p);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(r.moved, 1);
        let row = &f.store.junk_items_for_op("op1").unwrap()[0];
        let dest = row.dest.clone().expect("macOS reports the Trash location");
        println!("in Trash at {dest}");
        assert!(Path::new(&dest).exists());
        assert_eq!(undo(&f.store, &s, "op1").unwrap().restored, 1);
        assert!(f.home.join("Library/Data/real-trash-test/x").exists());
        assert!(!Path::new(&dest).exists());
    }

    #[cfg(unix)]
    fn free_kb(p: &Path) -> u64 {
        let out = std::process::Command::new("df")
            .arg("-k")
            .arg(p)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines()
            .nth(1)
            .unwrap()
            .split_whitespace()
            .nth(3)
            .unwrap()
            .parse()
            .unwrap()
    }

    /// Manual check that the sweep really frees disk space: `cargo test -p
    /// fp-organize real_disk -- --ignored --nocapture`.
    #[cfg(unix)]
    #[test]
    #[ignore = "writes and removes 300 MB"]
    fn real_disk_space_is_freed_by_the_sweep() {
        use std::io::Write;
        let f = fx();
        let caches = f.home.join("Library/Caches");
        let before_write = free_kb(&caches);
        let mut file = fs::File::create(caches.join("com.big.app.bin")).unwrap();
        let block: Vec<u8> = (0..1_048_576u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        for _ in 0..300 {
            file.write_all(&block).unwrap();
        }
        file.sync_all().unwrap();
        drop(file);
        let written = free_kb(&caches);
        let rs = rules();
        let now = SystemTime::now();
        let c = ctx(&f, &rs, now, &probe_busy);
        let plan = preview(&f.store, &c, &ids(&["caches"])).unwrap();
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        let quarantined = free_kb(&caches);
        sweep(&f.store, &s, now + Duration::from_secs(8 * 86_400)).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let swept = free_kb(&caches);
        println!("free KB: start={before_write} after_write={written} after_quarantine={quarantined} after_sweep={swept}");
        assert!(
            written + 250_000 < before_write,
            "the file should consume space"
        );
        assert!(
            quarantined.abs_diff(written) < 100_000,
            "quarantine only renames"
        );
        assert!(
            swept > quarantined + 250_000,
            "the sweep must free the 300 MB"
        );
    }

    fn fake_orphan(f: &Fx, id: &str, kinds: &[(&str, &str)]) -> OrphanApp {
        let mut locations = Vec::new();
        for (dir, name) in kinds {
            let root = f.home.join(dir);
            let path = root.join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("d"), vec![1u8; 3000]).unwrap();
            locations.push(fp_fs::orphans::Location {
                path,
                root,
                kind: fp_fs::orphans::Kind::Caches,
                bytes: 3000,
                newest_modified: None,
                partial: false,
            });
        }
        OrphanApp {
            id: id.into(),
            bytes: 3000 * kinds.len() as u64,
            locations,
            newest_modified: None,
            evidence: vec![],
        }
    }

    #[test]
    fn orphan_preview_apply_trashes_review_only_and_undo_restores() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let app = fake_orphan(
            &f,
            "com.gone.Tool",
            &[
                ("Library/Caches", "com.gone.Tool"),
                ("Library/Logs", "com.gone.Tool"),
            ],
        );
        let plan = preview_orphans(
            &f.store,
            &c,
            std::slice::from_ref(&app),
            &["com.gone.Tool".into()],
        )
        .unwrap();
        assert_eq!(plan.item_count, 2);
        assert_eq!(plan.groups[0].risk, JunkRisk::Review);
        assert_eq!(plan.groups[0].mode, JunkMode::Trash);
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((r.moved, r.quarantined_bytes), (2, 0));
        assert!(r.trashed_bytes >= 6000);
        assert!(!f.home.join("Library/Caches/com.gone.Tool").exists());
        assert_eq!(undo(&f.store, &s, "op1").unwrap().restored, 2);
        assert!(f.home.join("Library/Logs/com.gone.Tool/d").exists());
    }

    #[test]
    fn orphan_preview_rejects_unknown_duplicate_and_protected_locations() {
        let f = fx();
        let rs = rules();
        let c = ctx(&f, &rs, SystemTime::now(), &probe_busy);
        let app = fake_orphan(&f, "com.gone.Tool", &[("Library/Caches", "com.gone.Tool")]);
        let list = std::slice::from_ref(&app);
        for bad in [
            vec![],
            vec!["com.unknown.App".to_string()],
            vec!["com.gone.Tool".to_string(), "com.gone.Tool".to_string()],
        ] {
            assert!(preview_orphans(&f.store, &c, list, &bad).is_err());
        }
        // A location the policy protects (Documents) is skipped, leaving nothing.
        let mut evil = app.clone();
        evil.locations[0].root = f.home.join("Documents");
        evil.locations[0].path = f.home.join("Documents/keep.txt");
        assert!(preview_orphans(&f.store, &c, &[evil], &["com.gone.Tool".into()]).is_err());
        assert!(f.home.join("Documents/keep.txt").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn orphan_owner_running_skips_on_apply() {
        let f = fx();
        let rs = rules();
        let busy = |o: &str| {
            if o == "com.busy.Tool" {
                Tri::Yes
            } else {
                Tri::No
            }
        };
        let c = ctx(&f, &rs, SystemTime::now(), &busy);
        let app = fake_orphan(&f, "com.busy.Tool", &[("Library/Caches", "com.busy.Tool")]);
        let plan = preview_orphans(&f.store, &c, &[app], &["com.busy.Tool".into()]).unwrap();
        assert_eq!(plan.groups[0].owner_busy_count, 1);
        assert_eq!(plan.groups[0].busy.len(), 1);
        assert_eq!(plan.groups[0].busy[0].app, "com.busy.Tool");
        let trash = trash_fn(f.bin.clone(), true);
        let s = Sink::new(&f.policy, &f.q, "op1", &trash).unwrap();
        let r = apply(
            &f.store,
            &s,
            &f.q,
            &c,
            &plan.plan_id,
            "op1",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((r.moved, r.skipped), (0, 1));
        assert!(f.home.join("Library/Caches/com.busy.Tool/d").exists());
    }
}
