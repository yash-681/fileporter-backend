//! Categories, plan → apply, History and undo.

use fp_core::dto::{
    ApplyRequest, ApplySelectedRequest, CategoriesSummaryRequest, CategorizeCount,
    CategorizePreviewRequest, CategorySummary, DeviceCounts, DeviceState, DuplicateExclusions,
    DuplicateGroupRef, DuplicateTotals, DuplicatesCheckStatus, DuplicatesFindRequest,
    DuplicatesListRequest, DuplicatesPage, DuplicatesPreviewRequest, FolderDuplicatesListRequest,
    FolderDuplicatesPage, FolderPathsRequest, FolderSpace, HistoryListRequest, HistoryPruneRequest,
    HistoryPruneResult, IdRequest, JobStarted, OperationDetail, OperationDetailRequest,
    OperationSummary, OverviewSummary, Page, PageRequest, Plan, PlanActionsRequest, PlannedAction,
    RegenerableFolders, Rule, RulePreviewRequest, RuleSuggestion, RulesReorderRequest, ScanRef,
    SpaceInsightsPreviewRequest, UndoRequest,
};
use fp_core::{ids, AppError, AppResult};
use fp_organize::apply::{self, Env};
use fp_organize::{cleanup, duplicates, history, plan, rules, undo};
use tauri::{AppHandle, Manager, Runtime, State};

use super::blocking;
use crate::events::TauriSink;
use crate::state::AppState;

/// Category totals of a scan, in `ALL_KINDS` order.
fn category_totals(
    store: &fp_store::Store,
    scan_id: &str,
    path_prefix: Option<&str>,
) -> AppResult<Vec<CategorySummary>> {
    let mut out: Vec<CategorySummary> = store
        .kind_totals(scan_id, path_prefix)??
        .into_iter()
        .map(|(kind, file_count, total_bytes)| CategorySummary {
            kind,
            file_count,
            total_bytes,
        })
        .collect();
    out.sort_by_key(|c| plan::ALL_KINDS.iter().position(|k| *k == c.kind));
    Ok(out)
}

#[tauri::command]
pub async fn categories_summary(
    state: State<'_, AppState>,
    req: CategoriesSummaryRequest,
) -> AppResult<Vec<CategorySummary>> {
    let store = state.store.clone();
    blocking(move || {
        store
            .scan_get(&req.scan_id)?
            .filter(|s| s.status == "completed")
            .ok_or_else(|| {
                AppError::not_found(
                    "Those scan results are no longer available. Scan the folder again.",
                )
            })?;
        category_totals(&store, &req.scan_id, req.path_prefix.as_deref())
    })
    .await
}

/// Everything the Overview screen shows, in one call.
#[tauri::command]
pub async fn overview_summary(state: State<'_, AppState>) -> AppResult<OverviewSummary> {
    let store = state.store.clone();
    let duplicate_exclusions = exclusions(&state);
    // Reachability lives in the sharing node (not the database).
    let devices = match state.sharing.now() {
        Some(node) => {
            let list = node.devices_list();
            DeviceCounts {
                paired: list
                    .iter()
                    .filter(|d| matches!(d.state, DeviceState::Trusted | DeviceState::Unavailable))
                    .count() as u32,
                online: list
                    .iter()
                    .filter(|d| d.state == DeviceState::Trusted)
                    .count() as u32,
            }
        }
        None => DeviceCounts {
            paired: store.devices_trusted()?.len() as u32,
            online: 0,
        },
    };
    blocking(move || overview(&store, devices, &duplicate_exclusions)).await
}

pub(crate) fn overview(
    store: &fp_store::Store,
    devices: DeviceCounts,
    duplicate_exclusions: &DuplicateExclusions,
) -> AppResult<OverviewSummary> {
    let latest_scan = store.scan_latest()?;
    let (categories, duplicates) = match &latest_scan {
        Some(s) => {
            let dups = if store.scan_dupes_checked(&s.scan_id)? {
                let page = duplicates::page_with(
                    store,
                    &DuplicatesListRequest {
                        scan_id: s.scan_id.clone(),
                        page: PageRequest {
                            cursor: None,
                            limit: Some(1),
                        },
                        ..Default::default()
                    },
                    duplicate_exclusions,
                )?;
                Some(DuplicateTotals {
                    group_count: page.group_count,
                    file_count: page.file_count,
                    recoverable_bytes: page.recoverable_bytes,
                })
            } else {
                None
            };
            (category_totals(store, &s.scan_id, None)?, dups)
        }
        None => (Vec::new(), None),
    };
    let last_transfer = store
        .transfers_list(&PageRequest {
            cursor: None,
            limit: Some(1),
        })??
        .items
        .into_iter()
        .next();
    let recent_history = history::list(
        store,
        &HistoryListRequest {
            page: PageRequest {
                cursor: None,
                limit: Some(5),
            },
            ..Default::default()
        },
    )?
    .items;
    let folders = store
        .folders_list()?
        .into_iter()
        .map(|f| {
            let space = f
                .path
                .is_dir()
                .then(|| fp_fs::disk::space(&f.path).ok())
                .flatten();
            FolderSpace {
                folder_id: f.id,
                display_name: f.display_name,
                available: space.is_some(),
                free_bytes: space.map(|s| s.free),
                total_bytes: space.map(|s| s.total),
            }
        })
        .collect();
    Ok(OverviewSummary {
        latest_scan,
        categories,
        duplicates,
        devices,
        last_transfer,
        recent_history,
        folders,
        lifetime: store.lifetime_totals()?,
    })
}

#[tauri::command]
pub async fn categorize_preview(
    state: State<'_, AppState>,
    req: CategorizePreviewRequest,
) -> AppResult<Plan> {
    let store = state.store.clone();
    blocking(move || {
        let _ = store.plans_prune(&fp_core::time::now());
        Ok(plan::categorize(&store, &req)?.into_preview())
    })
    .await
}

/// Same match as `categorize_preview`, without writing a plan row: for
/// badges and counts that don't need a full preview.
#[tauri::command]
pub async fn categorize_count(
    state: State<'_, AppState>,
    req: CategorizePreviewRequest,
) -> AppResult<CategorizeCount> {
    let store = state.store.clone();
    blocking(move || {
        let (action_count, total_bytes) = plan::categorize_count(&store, &req)?;
        Ok(CategorizeCount {
            action_count,
            total_bytes,
        })
    })
    .await
}

#[tauri::command]
pub async fn space_insights_preview(
    state: State<'_, AppState>,
    req: SpaceInsightsPreviewRequest,
) -> AppResult<Plan> {
    let store = state.store.clone();
    blocking(move || {
        let _ = store.plans_prune(&fp_core::time::now());
        Ok(fp_organize::insights_cleanup::preview(&store, &req)?.into_preview())
    })
    .await
}

#[tauri::command]
pub async fn operation_apply<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: ApplyRequest,
) -> AppResult<JobStarted> {
    let store = state.store.clone();
    let sp = blocking(move || {
        let sp = plan::StoredPlan::load(&store, &req.plan_id)?;
        apply::check_ready(&store, &sp, req.confirm_replace)?;
        if !store.plan_take(&req.plan_id)? {
            return Err(AppError::invalid_input(
                "These changes were already applied.",
            ));
        }
        Ok(sp)
    })
    .await?;
    start_apply(app, state, sp)
}

#[tauri::command]
pub async fn operation_apply_selected<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: ApplySelectedRequest,
) -> AppResult<JobStarted> {
    let store = state.store.clone();
    let sp = blocking(move || {
        let sp = plan::StoredPlan::load(&store, &req.plan_id)?.select_actions(&req.action_ids)?;
        apply::check_ready(&store, &sp, req.confirm_replace)?;
        if !store.plan_take(&req.plan_id)? {
            return Err(AppError::invalid_input(
                "These changes were already applied.",
            ));
        }
        Ok(sp)
    })
    .await?;
    start_apply(app, state, sp)
}

fn start_apply<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    sp: plan::StoredPlan,
) -> AppResult<JobStarted> {
    let op = ids::new_id(ids::OPERATION);
    let token = state.jobs.start(&op);
    let (store, trash, op2) = (state.store.clone(), state.trash.clone(), op.clone());
    tracing::info!(operation_id = %op, actions = sp.plan.action_count, "apply started");
    let quiet = state.watch.pause();
    tauri::async_runtime::spawn_blocking(move || {
        let _quiet = quiet;
        let sink = TauriSink(app.clone());
        let env = Env {
            store: &store,
            sink: &sink,
            trash: &*trash,
        };
        apply::apply(&env, &op2, &sp, &token);
        app.state::<AppState>().jobs.finish(&op2);
    });
    Ok(JobStarted { operation_id: op })
}

/// Remove the file-by-file record of finished operations older than
/// `olderThanDays`. They stay in History (counts kept) but can't be undone.
#[tauri::command]
pub async fn history_prune(
    state: State<'_, AppState>,
    req: HistoryPruneRequest,
) -> AppResult<HistoryPruneResult> {
    if req.older_than_days == 0 || req.older_than_days > 36_500 {
        return Err(AppError::invalid_input("Choose 1 day or more.")
            .with_details(serde_json::json!({ "field": "olderThanDays" })));
    }
    let store = state.store.clone();
    blocking(move || {
        let cutoff = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(
                u64::from(req.older_than_days) * 86_400,
            ))
            .unwrap_or(std::time::UNIX_EPOCH);
        let pruned = store.history_prune(&fp_core::time::to_rfc3339(cutoff))?;
        tracing::info!(pruned, days = req.older_than_days, "History cleaned up");
        Ok(HistoryPruneResult { pruned })
    })
    .await
}

#[tauri::command]
pub async fn history_list(
    state: State<'_, AppState>,
    req: Option<HistoryListRequest>,
) -> AppResult<Page<OperationSummary>> {
    let store = state.store.clone();
    blocking(move || history::list(&store, &req.unwrap_or_default())).await
}

#[tauri::command]
pub async fn operation_detail(
    state: State<'_, AppState>,
    req: OperationDetailRequest,
) -> AppResult<OperationDetail> {
    let store = state.store.clone();
    blocking(move || history::detail(&store, &req)).await
}

/// A page of a previewed plan's actions (previews include only the first 100).
#[tauri::command]
pub async fn plan_actions(
    state: State<'_, AppState>,
    req: PlanActionsRequest,
) -> AppResult<Page<PlannedAction>> {
    let store = state.store.clone();
    blocking(move || plan::actions_page(&store, &req)).await
}

#[tauri::command]
pub async fn operation_undo<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: UndoRequest,
) -> AppResult<JobStarted> {
    if state.jobs.is_running(&req.id) {
        return Err(AppError::new(
            fp_core::ErrorCode::UndoUnavailable,
            "This operation is still running.",
        ));
    }
    let store = state.store.clone();
    let chk = blocking(move || undo::check_items(&store, &req.id, req.item_ids.as_deref())).await?;
    let op = ids::new_id(ids::OPERATION);
    let token = state.jobs.start(&op);
    let (store, trash, op2) = (state.store.clone(), state.trash.clone(), op.clone());
    tracing::info!(operation_id = %op, undo_of = %chk.op.id, partial = chk.partial, "undo started");
    let quiet = state.watch.pause();
    tauri::async_runtime::spawn_blocking(move || {
        let _quiet = quiet;
        let sink = TauriSink(app.clone());
        let env = Env {
            store: &store,
            sink: &sink,
            trash: &*trash,
        };
        undo::undo(&env, &op2, &chk, &token);
        app.state::<AppState>().jobs.finish(&op2);
    });
    Ok(JobStarted { operation_id: op })
}

// ------------------------------------------------------------ duplicates

/// The user's duplicate exclusions (none if settings can't be read).
fn exclusions(state: &AppState) -> DuplicateExclusions {
    state
        .store
        .settings_get(&state.default_settings)
        .map(|s| s.duplicate_exclusions)
        .unwrap_or_default()
}

/// Start a duplicate check, or join the one already running for this scan and
/// scope: its operation ID is returned and no second check starts (leaving
/// the Duplicates screen and coming back must not double the work).
#[tauri::command]
pub async fn duplicates_find<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    req: DuplicatesFindRequest,
) -> AppResult<JobStarted> {
    let store = state.store.clone();
    let scan_id = req.scan_id.clone();
    blocking(move || {
        store
            .scan_get(&scan_id)?
            .filter(|s| s.status == "completed")
            .ok_or_else(|| {
                AppError::not_found(
                    "Those scan results are no longer available. Scan the folder again.",
                )
            })?;
        Ok(())
    })
    .await?;
    let scope = req.scope.unwrap_or_default();
    let (op, started) = crate::jobs::start_duplicate_check(
        state.store.clone(),
        state.jobs.clone(),
        std::sync::Arc::new(TauriSink(app)),
        &req.scan_id,
        scope,
        exclusions(&state),
    )?;
    if started {
        tracing::info!(operation_id = %op, ?scope, "duplicate check started");
    } else {
        tracing::info!(operation_id = %op, ?scope, "duplicate check already running");
    }
    Ok(JobStarted { operation_id: op })
}

/// The duplicate check running for a scan and scope, with its last progress;
/// `null` if none is running.
#[tauri::command]
pub async fn duplicates_check_status(
    state: State<'_, AppState>,
    req: DuplicatesFindRequest,
) -> AppResult<Option<DuplicatesCheckStatus>> {
    Ok(state
        .jobs
        .dup_checks
        .status(&req.scan_id, req.scope.unwrap_or_default())
        .map(|(operation_id, progress)| DuplicatesCheckStatus {
            operation_id,
            progress,
        }))
}

#[tauri::command]
pub async fn duplicates_list(
    state: State<'_, AppState>,
    req: DuplicatesListRequest,
) -> AppResult<DuplicatesPage> {
    let store = state.store.clone();
    let ex = exclusions(&state);
    blocking(move || duplicates::page_with(&store, &req, &ex)).await
}

#[tauri::command]
pub async fn duplicates_preview(
    state: State<'_, AppState>,
    req: DuplicatesPreviewRequest,
) -> AppResult<Plan> {
    let store = state.store.clone();
    let ex = exclusions(&state);
    blocking(move || {
        let _ = store.plans_prune(&fp_core::time::now());
        Ok(duplicates::preview_with(&store, &req, &ex)?.into_preview())
    })
    .await
}

/// Keep every copy of a group: hidden from the default list, also after a
/// rescan.
#[tauri::command]
pub async fn duplicates_keep_group(
    state: State<'_, AppState>,
    req: DuplicateGroupRef,
) -> AppResult<()> {
    let store = state.store.clone();
    blocking(move || duplicates::keep_group(&store, &req, true)).await
}

#[tauri::command]
pub async fn duplicates_unkeep_group(
    state: State<'_, AppState>,
    req: DuplicateGroupRef,
) -> AppResult<()> {
    let store = state.store.clone();
    blocking(move || duplicates::keep_group(&store, &req, false)).await
}

#[tauri::command]
pub async fn regenerable_folders_list(
    state: State<'_, AppState>,
    req: ScanRef,
) -> AppResult<RegenerableFolders> {
    let store = state.store.clone();
    blocking(move || cleanup::regenerable_list(&store, &req.scan_id)).await
}

#[tauri::command]
pub async fn regenerable_folders_preview(
    state: State<'_, AppState>,
    req: FolderPathsRequest,
) -> AppResult<Plan> {
    let store = state.store.clone();
    blocking(move || {
        let _ = store.plans_prune(&fp_core::time::now());
        Ok(cleanup::regenerable_preview(&store, &req)?.into_preview())
    })
    .await
}

#[tauri::command]
pub async fn folder_duplicates_list(
    state: State<'_, AppState>,
    req: FolderDuplicatesListRequest,
) -> AppResult<FolderDuplicatesPage> {
    let store = state.store.clone();
    blocking(move || cleanup::folder_duplicates_page(&store, &req)).await
}

#[tauri::command]
pub async fn folder_duplicates_preview(
    state: State<'_, AppState>,
    req: FolderPathsRequest,
) -> AppResult<Plan> {
    let store = state.store.clone();
    blocking(move || {
        let _ = store.plans_prune(&fp_core::time::now());
        Ok(cleanup::folder_duplicates_preview(&store, &req)?.into_preview())
    })
    .await
}

// ----------------------------------------------------------------- rules

#[tauri::command]
pub async fn rules_list(state: State<'_, AppState>) -> AppResult<Vec<Rule>> {
    let store = state.store.clone();
    blocking(move || Ok(store.rules_list()?)).await
}

#[tauri::command]
pub async fn rules_save(state: State<'_, AppState>, req: Rule) -> AppResult<Rule> {
    let store = state.store.clone();
    blocking(move || {
        let rule = rules::validate(&store, &req)?;
        store.rule_save(&rule)?
    })
    .await
}

#[tauri::command]
pub async fn rules_delete(state: State<'_, AppState>, req: IdRequest) -> AppResult<()> {
    let store = state.store.clone();
    blocking(move || {
        if store.rule_delete(&req.id)? {
            Ok(())
        } else {
            Err(AppError::not_found("That rule no longer exists."))
        }
    })
    .await
}

#[tauri::command]
pub async fn rules_preview(state: State<'_, AppState>, req: RulePreviewRequest) -> AppResult<Plan> {
    let store = state.store.clone();
    blocking(move || {
        let _ = store.plans_prune(&fp_core::time::now());
        Ok(rules::preview(&store, &req)?.into_preview())
    })
    .await
}

/// Put the rules in a new order (every rule ID, first to last).
#[tauri::command]
pub async fn rules_reorder(
    state: State<'_, AppState>,
    req: RulesReorderRequest,
) -> AppResult<Vec<Rule>> {
    let store = state.store.clone();
    blocking(move || store.rules_reorder(&req.ids)?).await
}

/// Open previews made by triggered rules, newest first.
#[tauri::command]
pub async fn rules_suggestions(state: State<'_, AppState>) -> AppResult<Vec<RuleSuggestion>> {
    let store = state.store.clone();
    blocking(move || Ok(store.rule_suggestions_list()?)).await
}
