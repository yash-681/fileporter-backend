//! Registry of running jobs (scans, applies, undos, transfers) so any of them
//! can be cancelled by ID, plus a progress-event throttle, plus the running
//! duplicate checks (one per scan and scope).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fp_core::dto::{DuplicateExclusions, DuplicateScope, OperationStatus};
use fp_core::events::{self, OpCompleted, OpProgress};
use fp_core::{ids, AppError, AppResult};
use fp_store::Store;
use tokio_util::sync::CancellationToken;

use crate::events::{emit, EventSink};

#[derive(Default)]
pub struct JobRegistry {
    running: Mutex<HashMap<String, CancellationToken>>,
    /// Duplicate checks running now, so a screen opened mid-check can
    /// follow it instead of starting a second one.
    pub dup_checks: DupChecks,
}

impl JobRegistry {
    /// Register a job and get the token its task must watch.
    pub fn start(&self, id: &str) -> CancellationToken {
        let token = CancellationToken::new();
        self.lock().insert(id.to_string(), token.clone());
        token
    }

    /// Request cancellation. Returns `false` if no such job is running
    /// (already finished or unknown) — cancelling is idempotent.
    pub fn cancel(&self, id: &str) -> bool {
        match self.lock().get(id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Remove a finished job.
    pub fn finish(&self, id: &str) {
        self.lock().remove(id);
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, CancellationToken>> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Running junk jobs (scans, previews, cleanups, Optimize). They share one
/// "stop" so the UI needs no job ids: `junk_cancel` stops whatever is running.
#[derive(Default)]
pub struct JunkJobs {
    running: Mutex<Vec<(u64, Arc<AtomicBool>)>>,
    next: AtomicU64,
}

/// A running junk job; it is removed from the registry when dropped.
pub struct JunkJob {
    id: u64,
    flag: Arc<AtomicBool>,
    jobs: Arc<JunkJobs>,
}

impl JunkJobs {
    pub fn begin(self: &Arc<Self>) -> JunkJob {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let flag = Arc::new(AtomicBool::new(false));
        self.lock().push((id, flag.clone()));
        JunkJob {
            id,
            flag,
            jobs: self.clone(),
        }
    }

    /// Ask every running junk job to stop. Returns how many were running.
    pub fn cancel_all(&self) -> u32 {
        let list = self.lock();
        for (_, flag) in list.iter() {
            flag.store(true, Ordering::Relaxed);
        }
        u32::try_from(list.len()).unwrap_or(u32::MAX)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(u64, Arc<AtomicBool>)>> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl JunkJob {
    pub fn flag(&self) -> &AtomicBool {
        &self.flag
    }
}

impl Drop for JunkJob {
    fn drop(&mut self) {
        self.jobs.lock().retain(|(id, _)| *id != self.id);
    }
}

struct DupCheck {
    scan_id: String,
    scope: DuplicateScope,
    operation_id: String,
    progress: Option<OpProgress>,
}

/// Running duplicate checks keyed by (scan, scope), with the last
/// `op://progress` each one sent.
#[derive(Default)]
pub struct DupChecks {
    running: Mutex<Vec<DupCheck>>,
}

impl DupChecks {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<DupCheck>> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The check running for this scan and scope, or a new entry with
    /// `new_op()` as its ID. `true` if the entry is new (start the job).
    pub(crate) fn claim(
        &self,
        scan_id: &str,
        scope: DuplicateScope,
        new_op: impl FnOnce() -> String,
    ) -> (String, bool) {
        let mut running = self.lock();
        if let Some(c) = running
            .iter()
            .find(|c| c.scan_id == scan_id && c.scope == scope)
        {
            return (c.operation_id.clone(), false);
        }
        let op = new_op();
        running.push(DupCheck {
            scan_id: scan_id.to_string(),
            scope,
            operation_id: op.clone(),
            progress: None,
        });
        (op, true)
    }

    /// Operation ID and last progress of the check running for this scan
    /// and scope.
    pub fn status(
        &self,
        scan_id: &str,
        scope: DuplicateScope,
    ) -> Option<(String, Option<OpProgress>)> {
        self.lock()
            .iter()
            .find(|c| c.scan_id == scan_id && c.scope == scope)
            .map(|c| (c.operation_id.clone(), c.progress.clone()))
    }

    pub(crate) fn record(&self, progress: OpProgress) {
        if let Some(c) = self
            .lock()
            .iter_mut()
            .find(|c| c.operation_id == progress.operation_id)
        {
            c.progress = Some(progress);
        }
    }

    /// Forget a check (it ended). Idempotent.
    pub(crate) fn finish(&self, operation_id: &str) {
        self.lock().retain(|c| c.operation_id != operation_id);
    }
}

/// Passes a duplicate check's events on, keeping its last `op://progress`
/// in the registry. The entry is removed *before* `op://completed` goes out,
/// so a screen that asks right after the end never sees it still running.
struct RecordingSink {
    inner: Arc<dyn EventSink>,
    jobs: Arc<JobRegistry>,
    op: String,
}

impl EventSink for RecordingSink {
    fn emit_json(&self, event: &str, payload: serde_json::Value) {
        let ours = payload.get("operationId").and_then(|v| v.as_str()) == Some(self.op.as_str());
        if ours && event == events::OP_PROGRESS {
            if let Ok(p) = serde_json::from_value::<OpProgress>(payload.clone()) {
                self.jobs.dup_checks.record(p);
            }
        } else if ours && event == events::OP_COMPLETED {
            self.jobs.dup_checks.finish(&self.op);
        }
        self.inner.emit_json(event, payload);
    }
}

/// Clears a duplicate check from both registries however its thread ends
/// (completed, failed, cancelled or panicked).
struct DupCheckGuard {
    jobs: Arc<JobRegistry>,
    op: String,
}

impl Drop for DupCheckGuard {
    fn drop(&mut self) {
        self.jobs.dup_checks.finish(&self.op);
        self.jobs.finish(&self.op);
    }
}

/// Start a duplicate check of `scan_id` on its own thread, unless one for the
/// same scan and scope is already running: then that one's operation ID is
/// returned and nothing new starts. `(operation ID, started now)`.
/// The scan must exist and be completed (the check reports a failure if not).
pub fn start_duplicate_check(
    store: Arc<Store>,
    jobs: Arc<JobRegistry>,
    sink: Arc<dyn EventSink>,
    scan_id: &str,
    scope: DuplicateScope,
    ex: DuplicateExclusions,
) -> AppResult<(String, bool)> {
    let (op, fresh) = jobs
        .dup_checks
        .claim(scan_id, scope, || ids::new_id(ids::OPERATION));
    if !fresh {
        return Ok((op, false));
    }
    let token = jobs.start(&op);
    let (scan, op2, jobs2) = (scan_id.to_string(), op.clone(), jobs.clone());
    let spawned = std::thread::Builder::new()
        .name("duplicate-check".into())
        .spawn(move || {
            let _guard = DupCheckGuard {
                jobs: jobs2.clone(),
                op: op2.clone(),
            };
            let rec = RecordingSink {
                inner: sink.clone(),
                jobs: jobs2.clone(),
                op: op2.clone(),
            };
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                fp_organize::duplicates::find_scoped(&store, &rec, &op2, &scan, scope, &ex, &token)
            }));
            if run.is_err() {
                tracing::error!(operation_id = %op2, "duplicate check panicked");
                jobs2.dup_checks.finish(&op2);
                emit(
                    &*sink,
                    events::OP_COMPLETED,
                    &OpCompleted {
                        operation_id: op2.clone(),
                        status: OperationStatus::Failed,
                        succeeded: 0,
                        failed: 0,
                        skipped: 0,
                        detail: "The duplicate check stopped unexpectedly. Try again.".into(),
                        error: None,
                    },
                );
            }
        });
    if let Err(e) = spawned {
        jobs.dup_checks.finish(&op);
        jobs.finish(&op);
        return Err(AppError::from_io(&e));
    }
    Ok((op, true))
}

/// Lets a job emit progress at most once per `every` (default 100 ms ≈ 10/s),
/// as the contract promises. Final events bypass the throttle.
pub struct Throttle {
    every: Duration,
    last: Option<Instant>,
}

impl Default for Throttle {
    fn default() -> Self {
        Self::new(Duration::from_millis(100))
    }
}

impl Throttle {
    pub fn new(every: Duration) -> Self {
        Self { every, last: None }
    }

    pub fn ready(&mut self) -> bool {
        let now = Instant::now();
        match self.last {
            Some(t) if now.duration_since(t) < self.every => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_flips_token_and_is_idempotent() {
        let jobs = JobRegistry::default();
        let token = jobs.start("op-1");
        assert!(jobs.is_running("op-1"));
        assert!(jobs.cancel("op-1"));
        assert!(token.is_cancelled());
        assert!(jobs.cancel("op-1"));
        jobs.finish("op-1");
        assert!(!jobs.cancel("op-1"));
        assert!(!jobs.is_running("op-1"));
    }

    #[test]
    fn duplicate_checks_are_one_per_scan_and_scope() {
        let checks = DupChecks::default();
        let (a, fresh) = checks.claim("scan-1", DuplicateScope::Scan, || "op-a".into());
        assert!(fresh);
        let (b, fresh) = checks.claim("scan-1", DuplicateScope::Scan, || "op-b".into());
        assert_eq!((b.as_str(), fresh), ("op-a", false));
        let (c, fresh) = checks.claim("scan-1", DuplicateScope::AllFolders, || "op-c".into());
        assert_eq!((c.as_str(), fresh), ("op-c", true));
        checks.record(OpProgress {
            operation_id: a.clone(),
            phase: events::OpPhase::Hashing,
            completed: 4,
            total: None,
            bytes_done: None,
            bytes_total: None,
        });
        let (op, p) = checks.status("scan-1", DuplicateScope::Scan).unwrap();
        assert_eq!((op.as_str(), p.unwrap().completed), ("op-a", 4));
        checks.finish(&a);
        checks.finish(&a);
        assert!(checks.status("scan-1", DuplicateScope::Scan).is_none());
        assert!(checks
            .status("scan-1", DuplicateScope::AllFolders)
            .is_some());
    }

    #[test]
    fn throttle_limits_rate() {
        let mut t = Throttle::new(Duration::from_secs(60));
        assert!(t.ready());
        assert!(!t.ready());
    }
}

#[cfg(test)]
mod junk_job_tests {
    use super::*;

    #[test]
    fn cancel_stops_every_running_junk_job_and_finished_jobs_leave_the_list() {
        let jobs = Arc::new(JunkJobs::default());
        assert_eq!(jobs.cancel_all(), 0, "nothing running: nothing to do");
        let a = jobs.begin();
        let b = jobs.begin();
        assert!(!a.flag().load(Ordering::Relaxed) && !b.flag().load(Ordering::Relaxed));
        assert_eq!(jobs.cancel_all(), 2);
        assert!(a.flag().load(Ordering::Relaxed) && b.flag().load(Ordering::Relaxed));
        drop(a);
        assert_eq!(jobs.cancel_all(), 1);
        drop(b);
        assert_eq!(jobs.cancel_all(), 0);
        // A job started after a cancel is not affected by it.
        let c = jobs.begin();
        assert!(!c.flag().load(Ordering::Relaxed));
    }
}
