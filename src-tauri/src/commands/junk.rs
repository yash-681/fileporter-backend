//! Junk and app-cache cleanup: preview, apply, undo and the quarantine sweep.
//! Locations are chosen by rule id (from `junk_scan`), never by path.

use std::path::PathBuf;
use std::time::SystemTime;

use fp_core::dto::{
    AppIcons, AppIconsRequest, AppsList, AppsPreviewRequest, JunkApplyRequest, JunkApplyResult,
    JunkCancelResult, JunkHistory, JunkOptimizeResult, JunkPlan, JunkPreviewRequest,
    JunkReasonCount, JunkReleaseRequest, JunkStatus, JunkSweepResult, JunkUndoRequest,
    JunkUndoResult, OrphanApp, OrphanScanSummary, SystemCleanRequest, SystemCleanResult,
    SystemJunkItem, SystemJunkSummary,
};
use fp_core::{ids, AppError, AppResult, ErrorCode};
use fp_fs::junk_rules::{self, Platform, RuleEnv};
use fp_fs::policy::{owner_running, Policy};
use fp_fs::sink::Sink;
use fp_organize::junk::{self, Ctx};
use fp_organize::junk_history;
use tauri::State;

use super::blocking;
use crate::state::AppState;

fn unsupported() -> AppError {
    AppError::new(
        ErrorCode::PathNotAllowed,
        "Junk cleanup is not available on this computer.",
    )
}

fn quarantine_dir(state: &AppState) -> AppResult<PathBuf> {
    state
        .quarantine_dir
        .clone()
        .ok_or_else(|| AppError::internal("The holding folder for cleanup is not set up."))
}

/// Give a sink the review folder on the Desktop (for "Move to review folder").
fn with_review(sink: Sink<'_>) -> Sink<'_> {
    match fp_organize::undo::review_dir_global() {
        Some(dir) => sink.with_review_dir(&dir),
        None => sink,
    }
}

/// Run `f` with the machine context for the current user.
fn with_ctx<T>(store: &fp_store::Store, f: impl FnOnce(&Ctx) -> AppResult<T>) -> AppResult<T> {
    let platform = Platform::current().ok_or_else(unsupported)?;
    let env = RuleEnv::current().ok_or_else(unsupported)?;
    let policy = Policy::for_current_user()
        .ok_or_else(unsupported)?
        .with_user_protected(&super::protect::load(store)?);
    let ctx = Ctx {
        rules: junk_rules::current(),
        env: &env,
        policy: &policy,
        platform,
        now: SystemTime::now(),
        owner_probe: &owner_running,
    };
    f(&ctx)
}

/// Apps the system owns go through Finder, which asks for the password. Never while the
/// Trash is a test folder: a test must not reach the real Finder.
fn with_mover(sink: Sink<'_>) -> Sink<'_> {
    if cfg!(test) || crate::state::trash_override().is_some() {
        return sink;
    }
    sink.with_app_mover(&fp_fs::finder::Finder)
}

fn sink_err(e: fp_fs::sink::SinkError) -> AppError {
    AppError::internal(format!("Cleanup could not start: {e}"))
}

/// Path shown to the user: relative to the home folder or AppData, never absolute.
fn display_location(env: &RuleEnv, path: &std::path::Path) -> String {
    let rel = |base: &std::path::Path, prefix: &str| {
        path.strip_prefix(base).ok().map(|r| {
            let sep = if cfg!(windows) { "\\" } else { "/" };
            let parts: Vec<_> = r
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            format!("{prefix}{sep}{}", parts.join(sep))
        })
    };
    env.local_appdata
        .as_deref()
        .and_then(|b| rel(b, "%LOCALAPPDATA%"))
        .or_else(|| env.appdata.as_deref().and_then(|b| rel(b, "%APPDATA%")))
        .or_else(|| rel(&env.home, "~"))
        .unwrap_or_else(|| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

fn ts(t: Option<SystemTime>) -> Option<String> {
    t.map(fp_core::time::to_rfc3339)
}

#[tauri::command]
pub async fn junk_orphans_scan(state: State<'_, AppState>) -> AppResult<OrphanScanSummary> {
    let job = state.junk_jobs.begin();
    blocking(move || {
        let measured_at = fp_core::time::now();
        let Some(env) = RuleEnv::current().filter(|_| Platform::current().is_some()) else {
            return Ok(OrphanScanSummary {
                supported: false,
                measured_at,
                installed_count: 0,
                total_bytes: 0,
                apps: Vec::new(),
            });
        };
        let (apps, installed) = junk::detect_orphans(&env, SystemTime::now(), job.flag())?;
        if job.flag().load(std::sync::atomic::Ordering::Relaxed) {
            return Err(AppError::cancelled());
        }
        let total = apps.iter().map(|a| a.bytes).fold(0u64, u64::saturating_add);
        Ok(OrphanScanSummary {
            supported: true,
            measured_at,
            installed_count: installed,
            total_bytes: total,
            apps: apps
                .into_iter()
                .map(|a| OrphanApp {
                    bytes: a.bytes,
                    locations: a
                        .locations
                        .iter()
                        .map(|l| display_location(&env, &l.path))
                        .collect(),
                    last_modified: ts(a.newest_modified),
                    evidence: a.evidence,
                    id: a.id,
                })
                .collect(),
        })
    })
    .await
}

#[tauri::command]
pub async fn junk_preview(
    state: State<'_, AppState>,
    req: JunkPreviewRequest,
) -> AppResult<JunkPlan> {
    let store = state.store.clone();
    let job = state.junk_jobs.begin();
    blocking(move || {
        with_ctx(&store, |ctx| {
            match req.orphan_apps.as_deref().filter(|a| !a.is_empty()) {
                Some(apps) => {
                    if !req.ids.is_empty() {
                        return Err(AppError::invalid_input(
                            "Choose locations or leftover apps, not both.",
                        ));
                    }
                    let (detected, _) = junk::detect_orphans(ctx.env, ctx.now, job.flag())?;
                    if job.flag().load(std::sync::atomic::Ordering::Relaxed) {
                        return Err(AppError::cancelled());
                    }
                    junk::preview_orphans_with(&store, ctx, &detected, apps, req.handling)
                }
                None => junk::preview_cancellable(&store, ctx, &req, job.flag()),
            }
        })
    })
    .await
}

/// Installed apps and the files each one leaves behind (read-only).
#[tauri::command]
pub async fn apps_list(state: State<'_, AppState>) -> AppResult<AppsList> {
    let store = state.store.clone();
    let job = state.junk_jobs.begin();
    blocking(move || {
        with_ctx(&store, |ctx| {
            Ok(fp_organize::apps::list(&store, ctx, job.flag()))
        })
    })
    .await
}

/// Icons of installed apps as small PNG data URLs (separate from `apps_list` so the list is not delayed).
#[tauri::command]
pub async fn apps_icons(state: State<'_, AppState>, req: AppIconsRequest) -> AppResult<AppIcons> {
    let store = state.store.clone();
    blocking(move || with_ctx(&store, |ctx| fp_organize::apps::icons(ctx, &req.app_ids))).await
}

/// Plan removing chosen apps (and chosen leftovers). Apply with `junk_apply`, undo with `junk_undo`.
#[tauri::command]
pub async fn apps_preview(
    state: State<'_, AppState>,
    req: AppsPreviewRequest,
) -> AppResult<JunkPlan> {
    let store = state.store.clone();
    blocking(move || with_ctx(&store, |ctx| fp_organize::apps::preview(&store, ctx, &req))).await
}

#[tauri::command]
pub async fn junk_apply(
    state: State<'_, AppState>,
    req: JunkApplyRequest,
) -> AppResult<JunkApplyResult> {
    let (store, trash, qdir) = (
        state.store.clone(),
        state.trash.clone(),
        quarantine_dir(&state)?,
    );
    let job = state.junk_jobs.begin();
    blocking(move || {
        with_ctx(&store, |ctx| {
            let op = ids::new_id(ids::OPERATION);
            let sink = with_mover(with_review(
                Sink::new(ctx.policy, &qdir, &op, &*trash).map_err(sink_err)?,
            ));
            let out = junk::apply(&store, &sink, &qdir, ctx, &req.plan_id, &op, job.flag());
            // What was measured is out of date now, whatever the outcome.
            let _ = store.junk_index_mark_all_stale();
            out
        })
    })
    .await
}

#[tauri::command]
pub async fn junk_undo(
    state: State<'_, AppState>,
    req: JunkUndoRequest,
) -> AppResult<JunkUndoResult> {
    let (store, trash, qdir) = (
        state.store.clone(),
        state.trash.clone(),
        quarantine_dir(&state)?,
    );
    blocking(move || {
        with_ctx(&store, |ctx| {
            let sink = with_mover(with_review(
                Sink::new(ctx.policy, &qdir, "undo", &*trash).map_err(sink_err)?,
            ));
            let out = junk::undo(&store, &sink, &req.op_id);
            let _ = store.junk_index_mark_all_stale();
            out
        })
    })
    .await
}

#[tauri::command]
pub async fn junk_sweep(state: State<'_, AppState>) -> AppResult<JunkSweepResult> {
    let (store, trash, qdir) = (
        state.store.clone(),
        state.trash.clone(),
        quarantine_dir(&state)?,
    );
    blocking(move || {
        with_ctx(&store, |ctx| {
            let sink = Sink::new(ctx.policy, &qdir, "sweep", &*trash).map_err(sink_err)?;
            let out = junk::sweep(&store, &sink, SystemTime::now());
            let _ = store.junk_index_mark_all_stale();
            out
        })
    })
    .await
}

/// Remove what the named cleanups set aside, now. The user asks for this
/// explicitly; it gives up the undo window for those items.
#[tauri::command]
pub async fn junk_release(
    state: State<'_, AppState>,
    req: JunkReleaseRequest,
) -> AppResult<JunkSweepResult> {
    let (store, trash, qdir) = (
        state.store.clone(),
        state.trash.clone(),
        quarantine_dir(&state)?,
    );
    blocking(move || {
        with_ctx(&store, |ctx| {
            let sink = Sink::new(ctx.policy, &qdir, "release", &*trash).map_err(sink_err)?;
            let out = junk::release(&store, &sink, &req.op_ids);
            let _ = store.junk_index_mark_all_stale();
            out
        })
    })
    .await
}

/// A visible tidy-up: finish interrupted cleanups, remove set-aside items whose
/// undo window ended, measure again. Reports each step; removes nothing new.
#[tauri::command]
pub async fn junk_optimize(state: State<'_, AppState>) -> AppResult<JunkOptimizeResult> {
    let (store, trash, qdir) = (
        state.store.clone(),
        state.trash.clone(),
        quarantine_dir(&state)?,
    );
    let job = state.junk_jobs.begin();
    blocking(move || {
        with_ctx(&store, |ctx| {
            let sink = Sink::new(ctx.policy, &qdir, "optimize", &*trash).map_err(sink_err)?;
            junk_history::optimize(
                &store,
                &sink,
                &qdir,
                ctx.rules,
                ctx.env,
                SystemTime::now(),
                job.flag(),
            )
        })
    })
    .await
}

/// Stop whatever junk scan, preview, cleanup or Optimize is running. Safe to
/// call at any time: with nothing running it does nothing.
#[tauri::command]
pub async fn junk_cancel(state: State<'_, AppState>) -> AppResult<JunkCancelResult> {
    Ok(JunkCancelResult {
        stopped_jobs: state.junk_jobs.cancel_all(),
    })
}

/// Past cleanups from the journal, newest first.
#[tauri::command]
pub async fn junk_history(state: State<'_, AppState>) -> AppResult<JunkHistory> {
    let store = state.store.clone();
    blocking(move || {
        let sys = privileged::rules_for(sys_os()).unwrap_or_default();
        let label_of = |id: &str| -> String {
            if let Some(rule) = junk_rules::find(junk_rules::current(), id) {
                rule.label.clone()
            } else if let Some(rule) = sys.iter().find(|r| r.id == id) {
                rule.label.clone()
            } else {
                id.strip_prefix("orphan:").unwrap_or(id).to_string()
            }
        };
        junk_history::history(&store, &label_of, junk_history::HISTORY_LIMIT)
    })
    .await
}

// ---- system locations (administrator rights) ----

use fp_fs::elevate::{self, ElevError};
use fp_fs::privileged::{self, Entry, HelperCtx, Request, Response, SysEnv, Trust};

fn sys_os() -> privileged::Os {
    if cfg!(windows) {
        privileged::Os::Windows
    } else {
        privileged::Os::Macos
    }
}

fn sys_env() -> SysEnv {
    SysEnv {
        system_root: std::env::var_os("SystemRoot").map(PathBuf::from),
        program_data: std::env::var_os("ProgramData").map(PathBuf::from),
    }
}

/// Measure every system rule without administrator rights (metadata only).
fn measure_system() -> AppResult<Vec<(privileged::SystemRule, Response)>> {
    let rules = privileged::rules_for(sys_os()).map_err(AppError::internal)?;
    let policy = Policy::for_current_user().ok_or_else(unsupported)?;
    let env = sys_env();
    let ctx = HelperCtx {
        rules: &rules,
        env: &env,
        policy: &policy,
        trust: Trust::PRODUCTION,
        now: SystemTime::now(),
    };
    Ok(rules
        .iter()
        .map(|r| {
            (
                r.clone(),
                privileged::handle(
                    &ctx,
                    &Request::Measure {
                        rule_id: r.id.clone(),
                    },
                ),
            )
        })
        .collect())
}

#[tauri::command]
pub async fn junk_system_scan() -> AppResult<SystemJunkSummary> {
    blocking(|| {
        let measured_at = fp_core::time::now();
        let enabled = privileged::HELPER_ENABLED;
        if !enabled || Platform::current().is_none() {
            return Ok(SystemJunkSummary {
                supported: false,
                helper_enabled: false,
                measured_at,
                total_bytes: 0,
                items: Vec::new(),
            });
        }
        let env = sys_env();
        let mut total = 0u64;
        let mut items = Vec::new();
        for (rule, resp) in measure_system()? {
            let location = privileged::expand_root(&rule, &env)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| rule.root.clone());
            let (status, bytes, count, note) = match &resp {
                Response::Measured {
                    total_bytes,
                    entries,
                } => (
                    JunkStatus::Measured,
                    *total_bytes,
                    entries.len() as u32,
                    None,
                ),
                Response::Refused { reason } => {
                    (JunkStatus::Unavailable, 0, 0, Some(reason.clone()))
                }
                Response::Purged { .. } => (JunkStatus::Unavailable, 0, 0, None),
            };
            total = total.saturating_add(bytes);
            items.push(SystemJunkItem {
                id: rule.id,
                label: rule.label,
                location,
                status,
                total_bytes: bytes,
                entry_count: count,
                min_age_days: rule.min_age_days,
                rebuild_note: rule.rebuild_note,
                note,
            });
        }
        Ok(SystemJunkSummary {
            supported: true,
            helper_enabled: enabled,
            measured_at,
            total_bytes: total,
            items,
        })
    })
    .await
}

/// Remove the chosen system locations. One administrator prompt covers all.
#[tauri::command]
pub async fn junk_system_clean(
    state: State<'_, AppState>,
    req: SystemCleanRequest,
) -> AppResult<SystemCleanResult> {
    let store = state.store.clone();
    blocking(move || {
        if !privileged::HELPER_ENABLED {
            return Err(unsupported());
        }
        let mut seen = std::collections::HashSet::new();
        if req.ids.is_empty() || req.ids.iter().any(|i| !seen.insert(i.as_str())) {
            return Err(
                AppError::invalid_input("Choose at least one distinct location.")
                    .with_details(serde_json::json!({ "field": "ids" })),
            );
        }
        // Measured here (no rights needed); the helper re-checks everything.
        let measured = measure_system()?;
        let mut requests = Vec::new();
        let mut planned: Vec<(String, Vec<Entry>)> = Vec::new();
        // Entries the user protected are never sent to the helper; they are
        // journaled as skipped below.
        let user_policy = Policy::for_current_user()
            .ok_or_else(unsupported)?
            .with_user_protected(&super::protect::load(&store)?);
        let mut protected: Vec<(String, Entry)> = Vec::new();
        for id in &req.ids {
            let Some((_, resp)) = measured.iter().find(|(r, _)| &r.id == id) else {
                return Err(AppError::invalid_input("Choose known system locations.")
                    .with_details(serde_json::json!({ "field": "ids" })));
            };
            if let Response::Measured { entries, .. } = resp {
                let root = measured
                    .iter()
                    .find(|(r, _)| &r.id == id)
                    .and_then(|(r, _)| privileged::expand_root(r, &sys_env()))
                    .unwrap_or_default();
                let (kept, held): (Vec<Entry>, Vec<Entry>) = entries
                    .iter()
                    .cloned()
                    .partition(|e| !user_policy.user_protects(&root.join(&e.name)));
                protected.extend(held.into_iter().map(|e| (id.clone(), e)));
                let entries = &kept;
                if !entries.is_empty() {
                    requests.push(Request::Purge {
                        rule_id: id.clone(),
                        entries: entries
                            .iter()
                            .map(|e| privileged::PurgeEntry {
                                name: e.name.clone(),
                                identity: e.identity,
                            })
                            .collect(),
                    });
                    planned.push((id.clone(), entries.clone()));
                }
            }
        }
        if requests.is_empty() {
            return Err(AppError::invalid_input(if protected.is_empty() {
                "Nothing eligible was found in the selected locations."
            } else {
                "Everything eligible in the selected locations is protected by you."
            }));
        }
        let responses =
            match elevate::run_elevated(&requests, "FilePorter wants to remove system junk files.")
            {
                Ok(r) => r,
                Err(ElevError::Cancelled) => {
                    return Ok(SystemCleanResult {
                        op_id: String::new(),
                        removed: 0,
                        removed_bytes: 0,
                        skipped: 0,
                        cancelled: true,
                        skipped_reasons: Vec::new(),
                    })
                }
                Err(ElevError::Unsupported) => return Err(unsupported()),
                Err(ElevError::Failed(m)) => return Err(AppError::internal(m)),
            };
        // Journal what the helper reported.
        let now = fp_core::time::now();
        let op = ids::new_id(ids::OPERATION);
        store.junk_op_create(&op, &format!("system:{}", req.ids.join(",")), &now)?;
        let mut out = SystemCleanResult {
            op_id: op.clone(),
            removed: 0,
            removed_bytes: 0,
            skipped: 0,
            cancelled: false,
            skipped_reasons: Vec::new(),
        };
        let mut reasons: std::collections::BTreeMap<String, u32> = Default::default();
        let mut seq = 0u32;
        for ((id, entries), resp) in planned.iter().zip(responses.iter().chain(std::iter::repeat(
            &Response::Refused {
                reason: "no answer".into(),
            },
        ))) {
            let skipped: std::collections::HashMap<&str, &str> = match resp {
                Response::Purged { skipped, .. } => skipped
                    .iter()
                    .map(|s| (s.name.as_str(), s.reason.as_str()))
                    .collect(),
                Response::Refused { reason } => entries
                    .iter()
                    .map(|e| (e.name.as_str(), reason.as_str()))
                    .collect(),
                Response::Measured { .. } => entries
                    .iter()
                    .map(|e| (e.name.as_str(), "unexpected answer"))
                    .collect(),
            };
            let root = measured
                .iter()
                .find(|(r, _)| &r.id == id)
                .and_then(|(r, _)| privileged::expand_root(r, &sys_env()))
                .unwrap_or_default();
            for e in entries {
                let (state, note) = match skipped.get(e.name.as_str()) {
                    Some(why) => {
                        out.skipped += 1;
                        *reasons.entry((*why).to_string()).or_default() += 1;
                        ("skipped", Some((*why).to_string()))
                    }
                    None => {
                        out.removed += 1;
                        out.removed_bytes = out.removed_bytes.saturating_add(e.bytes);
                        (
                            "purged",
                            Some("Removed with administrator rights; not undoable".to_string()),
                        )
                    }
                };
                store.junk_item_insert(&fp_store::junk::JunkItemRow {
                    op_id: op.clone(),
                    seq,
                    rule_id: id.clone(),
                    root: root.to_string_lossy().into_owned(),
                    src: root.join(&e.name).to_string_lossy().into_owned(),
                    mode: "purge".into(),
                    bytes: e.bytes,
                    state: state.into(),
                    dest: None,
                    quarantine_expires_at: None,
                    note,
                })?;
                seq += 1;
            }
        }
        for (id, e) in &protected {
            let root = measured
                .iter()
                .find(|(r, _)| &r.id == id)
                .and_then(|(r, _)| privileged::expand_root(r, &sys_env()))
                .unwrap_or_default();
            out.skipped += 1;
            *reasons.entry("You protected it".to_string()).or_default() += 1;
            store.junk_item_insert(&fp_store::junk::JunkItemRow {
                op_id: op.clone(),
                seq,
                rule_id: id.clone(),
                root: root.to_string_lossy().into_owned(),
                src: root.join(&e.name).to_string_lossy().into_owned(),
                mode: "purge".into(),
                bytes: e.bytes,
                state: "skipped".into(),
                dest: None,
                quarantine_expires_at: None,
                note: Some("You protected it".into()),
            })?;
            seq += 1;
        }
        store.junk_op_finish(&op, &fp_core::time::now())?;
        out.skipped_reasons = reasons
            .into_iter()
            .map(|(reason, count)| JunkReasonCount { reason, count })
            .collect();
        Ok(out)
    })
    .await
}
