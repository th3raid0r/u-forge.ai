//! Weighted embedding dispatcher — routes jobs to the worker with the
//! shortest predicted completion time, with work-stealing for idle workers.
//!
//! # Dispatch (submit-time routing)
//!
//! Each worker slot tracks an EWMA of its job duration.  When a job arrives,
//! the dispatcher picks the worker with the lowest predicted completion time:
//!
//! ```text
//! cost(worker) = (pending_jobs + 1) × ewma_duration_us
//! ```
//!
//! When no timing data is available yet (`ewma_us == 0`), cost falls back to
//! `pending_jobs` so burst jobs spread evenly before warmup completes.
//!
//! The static `weight` field is used only as a tiebreaker when costs are equal.
//!
//! # Work stealing
//!
//! A fast device (GPU) may drain its local queue long before a slow device
//! (NPU) drains its backlog.  Without stealing, the fast device would sleep
//! while the slow one grinds on for tens of seconds.
//!
//! Whenever a worker finishes a job and finds its own queue empty, it calls
//! [`WeightedEmbedDispatcher::steal_from_busiest`] to grab one job from the
//! most-loaded other worker's queue.  The steal loop runs without sleeping, so
//! the fast worker keeps processing until all queues are empty.
//!
//! A `global_notify` is also broadcast on every `submit()`.  Idle workers
//! listen on both their own queue Notify and the global one, so they wake
//! immediately when any new work arrives — even if it lands in another
//! worker's queue.
//!
//! # EWMA update rule (in `run_embed_worker`)
//!
//! After each single-text job completes (success or final retry failure):
//!
//! ```text
//! new_ewma = old_ewma / 2 + elapsed_us / 2        (α = 0.5)
//! ```
//!
//! On the first sample (`old_ewma == 0`), `new_ewma = elapsed_us` directly.
//!
//! # Priority order (default weights — tiebreaker only)
//!
//! | Device | Default weight |
//! |--------|---------------|
//! | NPU    | 100           |
//! | GPU    | 50            |
//! | CPU    | 10            |

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use parking_lot::Mutex;
use tokio::sync::Notify;

use super::jobs::{EmbedJob, WorkQueue};

// ── WeightedWorkerSlot ────────────────────────────────────────────────────────

struct WeightedWorkerSlot {
    queue: Arc<WorkQueue<EmbedJob>>,
    weight: u32,
    /// Human-readable device name (e.g. "NPU", "GPU").  Emitted as a span
    /// field (`selected_worker_id`) by [`WeightedEmbedDispatcher::submit`].
    name: String,

    /// EWMA job duration in microseconds.  `0` = no completed job yet.
    ewma_us: Arc<AtomicU64>,
}

// ── WeightedEmbedDispatcher ───────────────────────────────────────────────────

/// Weighted dispatcher for embedding jobs.
///
/// Construct via [`WeightedEmbedDispatcher::new`], register workers with
/// [`add_worker`](Self::add_worker), wrap in an `Arc`, then pass to both
/// [`InferenceQueue`](super::dispatch::InferenceQueue) and each
/// [`spawn_embed_worker`](super::workers::spawn_embed_worker) task.
pub(super) struct WeightedEmbedDispatcher {
    workers: Vec<WeightedWorkerSlot>,
    // User search cannot sit behind a bulk worker before its admission wait
    // starts. Only a claim-aware lane can submit directly to admission.
    #[cfg(target_os = "linux")]
    pub(super) admitted_search:
        Option<Arc<crate::lemonade::embedding::admitted::AdmittedEmbedding>>,
    // Serialize the final worker's exit with enqueue. Slots remain stealable
    // while any worker is alive, even if their original worker has exited.
    live_workers: Mutex<usize>,
    retired: Notify,
    /// Broadcast on every `submit()`.  Idle workers sleep on this in addition
    /// to their per-queue Notify, so they wake immediately when work lands in
    /// *any* worker's queue — enabling work stealing.
    pub(super) global_notify: Arc<Notify>,
}

impl WeightedEmbedDispatcher {
    pub(super) fn new() -> Self {
        Self {
            workers: Vec::new(),
            #[cfg(target_os = "linux")]
            admitted_search: None,
            live_workers: Mutex::new(0),
            retired: Notify::new(),
            global_notify: Arc::new(Notify::new()),
        }
    }

    /// Register a new worker.
    ///
    /// Returns `(queue, ewma_us)` for the worker task.
    pub(super) fn add_worker(
        &mut self,
        weight: u32,
        name: impl Into<String>,
    ) -> (Arc<WorkQueue<EmbedJob>>, Arc<AtomicU64>) {
        let queue = Arc::new(WorkQueue::<EmbedJob>::new());
        let ewma_us = Arc::new(AtomicU64::new(0));

        self.workers.push(WeightedWorkerSlot {
            queue: Arc::clone(&queue),
            weight,
            name: name.into(),
            ewma_us: Arc::clone(&ewma_us),
        });

        // Count every registered slot before any spawned task can exit.
        *self.live_workers.get_mut() += 1;
        (queue, ewma_us)
    }

    /// Own one registered slot's lifetime, including before its first poll.
    pub(super) fn worker_lifetime(self: &Arc<Self>) -> EmbedWorkerLifetime {
        EmbedWorkerLifetime(Arc::clone(self))
    }

    /// Wake bulk producers waiting for demand if their dispatcher retires.
    /// An unconfigured dispatcher has no worker lifetime to retire.
    pub(super) async fn retired(&self) {
        let retired = self.retired.notified();
        if !self.workers.is_empty() && *self.live_workers.lock() == 0 {
            return;
        }
        retired.await;
    }

    /// Submit a job to the worker with the lowest predicted completion time.
    ///
    /// Returns the name of the selected worker for tracing, or retires the
    /// job immediately if no worker can pop or steal it.
    pub(super) fn submit(&self, job: EmbedJob) -> Option<&str> {
        let live = self.live_workers.lock();
        if *live == 0 {
            drop(live);
            job.retire_pending();
            return None;
        }

        let target = self
            .workers
            .iter()
            .min_by(|a, b| {
                let ca = estimated_cost(a);
                let cb = estimated_cost(b);
                ca.cmp(&cb).then(b.weight.cmp(&a.weight))
            })
            .expect("workers is non-empty");

        target.queue.enqueue(job);
        drop(live);
        target.queue.notify.notify_one();
        // Wake any idle worker so it can steal if the chosen worker is slow.
        self.global_notify.notify_one();
        Some(&target.name)
    }

    /// Try to steal one job from the most-loaded worker other than `my_queue`.
    ///
    /// Returns `None` if all other queues are empty.  There is a benign TOCTOU
    /// race between the `pending()` check and `try_pop()`; the worst case is a
    /// spurious `None` that causes the caller to check again next iteration.
    pub(super) fn steal_from_busiest(
        &self,
        my_queue: &Arc<WorkQueue<EmbedJob>>,
    ) -> Option<EmbedJob> {
        let target = self
            .workers
            .iter()
            .filter(|w| !Arc::ptr_eq(&w.queue, my_queue))
            .max_by_key(|w| w.queue.pending())?;

        target.queue.try_pop()
    }

    /// Total pending embedding jobs across all worker queues.
    pub(super) fn pending(&self) -> usize {
        self.workers.iter().map(|w| w.queue.pending()).sum()
    }
}

pub(super) struct EmbedWorkerLifetime(Arc<WeightedEmbedDispatcher>);

impl Drop for EmbedWorkerLifetime {
    fn drop(&mut self) {
        let dispatcher = &self.0;
        {
            let mut live = dispatcher.live_workers.lock();
            *live -= 1;
            if *live != 0 {
                return;
            }
        }
        // No job can be inserted, popped or stolen after the last worker
        // retires. Send completions and release permits outside the locks.
        dispatcher.retired.notify_waiters();
        for worker in &dispatcher.workers {
            while let Some(job) = worker.queue.try_pop() {
                job.retire_pending();
            }
        }
    }
}

/// Predicted time (μs) until a newly dispatched job would complete.
fn estimated_cost(slot: &WeightedWorkerSlot) -> u64 {
    let ewma = slot.ewma_us.load(Ordering::Relaxed);
    let pending = slot.queue.pending() as u64;
    if ewma == 0 {
        // Evidence decision (inference_lifecycle benchmark): the zero/fallback
        // cold run stays within the same makespan band as the otherwise
        // identical preseeded 1 ms/4 ms mock run. Static device seeds would
        // encode machine-specific assumptions without a demonstrated win, so
        // cold workers continue to spread by pending depth and weight.
        pending
    } else {
        (pending + 1) * ewma
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use tokio::sync::oneshot;

    use super::*;
    use crate::queue::jobs::{EmbedJob, JobContext};
    use crate::queue::lifecycle::{CancellationToken, InferenceResult};
    use crate::queue::telemetry::QueueMetrics;

    fn make_job() -> (
        EmbedJob,
        tokio::sync::oneshot::Receiver<InferenceResult<Vec<f32>>>,
    ) {
        let (tx, rx) = oneshot::channel();
        (
            EmbedJob::Single {
                context: JobContext::new(
                    CancellationToken::new(),
                    Arc::new(QueueMetrics::default()),
                ),
                text: "test".into(),
                origin: crate::queue::admission::EmbeddingOrigin::AdHoc,
                response: tx,
            },
            rx,
        )
    }

    #[test]
    fn test_empty_dispatcher_pending_is_zero() {
        let d = WeightedEmbedDispatcher::new();
        assert_eq!(d.pending(), 0);
    }

    #[test]
    fn test_add_worker_returns_queue_and_ewma() {
        let mut d = WeightedEmbedDispatcher::new();
        let (_q, ewma) = d.add_worker(100, "NPU");
        assert_eq!(ewma.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn test_single_worker_receives_job() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q, _ewma) = d.add_worker(100, "NPU");
        let (job, _rx) = make_job();
        d.submit(job);
        assert_eq!(q.pending(), 1);
        assert_eq!(d.pending(), 1);
    }

    // ── Pre-warmup (ewma == 0) ────────────────────────────────────────────────

    #[test]
    fn test_no_data_prefers_highest_weight_when_all_empty() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, _) = d.add_worker(100, "NPU");
        let (q_gpu, _) = d.add_worker(50, "GPU");
        let (job, _) = make_job();
        d.submit(job);
        assert_eq!(q_npu.pending(), 1, "NPU wins weight tiebreak");
        assert_eq!(q_gpu.pending(), 0);
    }

    #[test]
    fn test_no_data_burst_spreads_across_workers() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, _) = d.add_worker(100, "NPU");
        let (q_gpu, _) = d.add_worker(50, "GPU");
        let (j1, _) = make_job();
        let (j2, _) = make_job();
        d.submit(j1);
        d.submit(j2);
        assert_eq!(q_npu.pending(), 1);
        assert_eq!(q_gpu.pending(), 1, "burst spreads");
    }

    #[test]
    fn test_no_data_routes_to_least_loaded() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, _) = d.add_worker(100, "NPU");
        let (q_gpu, _) = d.add_worker(50, "GPU");
        for _ in 0..3 {
            let (j, _) = make_job();
            q_npu.push(j);
        }
        let (j, _) = make_job();
        q_gpu.push(j);
        let (new_job, _) = make_job();
        d.submit(new_job);
        assert_eq!(q_npu.pending(), 3);
        assert_eq!(q_gpu.pending(), 2, "GPU wins (1 < 3)");
    }

    // ── Post-warmup (ewma > 0) ────────────────────────────────────────────────

    #[test]
    fn test_faster_worker_wins_when_both_empty() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, ewma_npu) = d.add_worker(100, "NPU");
        let (q_gpu, ewma_gpu) = d.add_worker(50, "GPU");
        ewma_npu.store(500_000, Ordering::Relaxed);
        ewma_gpu.store(50_000, Ordering::Relaxed);
        let (job, _) = make_job();
        d.submit(job);
        assert_eq!(q_npu.pending(), 0);
        assert_eq!(q_gpu.pending(), 1, "GPU wins (faster)");
    }

    #[test]
    fn test_npu_takes_overflow_at_equilibrium() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, ewma_npu) = d.add_worker(100, "NPU");
        let (q_gpu, ewma_gpu) = d.add_worker(50, "GPU");
        ewma_npu.store(500_000, Ordering::Relaxed);
        ewma_gpu.store(50_000, Ordering::Relaxed);
        for _ in 0..9 {
            let (j, _) = make_job();
            q_gpu.push(j);
        }
        let (job, _) = make_job();
        d.submit(job);
        // cost(NPU) = 1*500k, cost(GPU) = 10*50k = 500k → tie → NPU wins weight
        assert_eq!(q_npu.pending(), 1, "NPU takes overflow at equilibrium");
        assert_eq!(q_gpu.pending(), 9);
    }

    #[test]
    fn test_npu_does_not_take_overflow_before_saturation() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, ewma_npu) = d.add_worker(100, "NPU");
        let (q_gpu, ewma_gpu) = d.add_worker(50, "GPU");
        ewma_npu.store(500_000, Ordering::Relaxed);
        ewma_gpu.store(50_000, Ordering::Relaxed);
        for _ in 0..8 {
            let (j, _) = make_job();
            q_gpu.push(j);
        }
        let (job, _) = make_job();
        d.submit(job);
        // cost(GPU) = 9*50k = 450k < 500k = cost(NPU)
        assert_eq!(q_npu.pending(), 0);
        assert_eq!(q_gpu.pending(), 9, "GPU still cheaper");
    }

    // ── Work stealing ─────────────────────────────────────────────────────────

    #[test]
    fn test_steal_from_busiest_returns_job_from_other_queue() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, _) = d.add_worker(100, "NPU");
        let (q_gpu, _) = d.add_worker(50, "GPU");
        // Put two jobs in NPU's queue
        for _ in 0..2 {
            let (j, _) = make_job();
            q_npu.push(j);
        }
        // GPU steals one
        let stolen = d.steal_from_busiest(&q_gpu);
        assert!(stolen.is_some(), "GPU should steal from NPU");
        assert_eq!(q_npu.pending(), 1);
    }

    #[test]
    fn test_steal_does_not_steal_from_self() {
        let mut d = WeightedEmbedDispatcher::new();
        let (_q_npu, _) = d.add_worker(100, "NPU");
        let (q_gpu, _) = d.add_worker(50, "GPU");
        // Only GPU has work
        for _ in 0..2 {
            let (j, _) = make_job();
            q_gpu.push(j);
        }
        // GPU tries to steal from others — should find nothing (NPU is empty)
        let stolen = d.steal_from_busiest(&q_gpu);
        assert!(stolen.is_none(), "cannot steal from self");
        assert_eq!(q_gpu.pending(), 2, "GPU queue unchanged");
    }

    #[test]
    fn test_steal_returns_none_when_others_empty() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, _) = d.add_worker(100, "NPU");
        let (q_gpu, _) = d.add_worker(50, "GPU");
        // Both empty
        assert!(d.steal_from_busiest(&q_gpu).is_none());
        assert!(d.steal_from_busiest(&q_npu).is_none());
    }

    #[test]
    fn test_steal_picks_most_loaded_queue() {
        let mut d = WeightedEmbedDispatcher::new();
        let (q_npu, _) = d.add_worker(100, "NPU");
        let (q_gpu, _) = d.add_worker(50, "GPU");
        let (q_cpu, _) = d.add_worker(10, "CPU");
        // NPU: 5 jobs, GPU: 2 jobs
        for _ in 0..5 {
            let (j, _) = make_job();
            q_npu.push(j);
        }
        for _ in 0..2 {
            let (j, _) = make_job();
            q_gpu.push(j);
        }
        // CPU steals — should take from NPU (most loaded)
        let _ = d.steal_from_busiest(&q_cpu);
        assert_eq!(q_npu.pending(), 4, "NPU lost one job to CPU steal");
        assert_eq!(q_gpu.pending(), 2, "GPU unchanged");
    }
}
