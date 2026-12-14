//! Shared FIFO for generic workers or the single staged worker. Ordinary
//! service routes have no consumers here and never signal worker retirement.

use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::Notify;

use super::jobs::{EmbedJob, WorkQueue};

pub(super) struct EmbedDispatcher {
    pub(super) queue: Arc<WorkQueue<EmbedJob>>,
    #[cfg(target_os = "linux")]
    pub(super) admitted_search:
        Option<Arc<crate::lemonade::embedding::admitted::AdmittedEmbedding>>,
    // None means no worker route. Some(0) means its last worker exited.
    live_workers: Mutex<Option<usize>>,
    retired: Notify,
}

impl EmbedDispatcher {
    /// Count the whole cohort before any spawned task can exit.
    pub(super) fn new(workers: usize) -> Self {
        Self {
            queue: Arc::new(WorkQueue::new()),
            #[cfg(target_os = "linux")]
            admitted_search: None,
            live_workers: Mutex::new((workers != 0).then_some(workers)),
            retired: Notify::new(),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn admitted(
        provider: Arc<crate::lemonade::embedding::admitted::AdmittedEmbedding>,
    ) -> Self {
        Self {
            admitted_search: Some(provider),
            ..Self::new(1)
        }
    }

    pub(super) fn worker_lifetime(self: &Arc<Self>) -> EmbedWorkerLifetime {
        EmbedWorkerLifetime(Arc::clone(self))
    }

    pub(super) async fn retired(&self) {
        let retired = self.retired.notified();
        if *self.live_workers.lock() == Some(0) {
            return;
        }
        retired.await;
    }

    pub(super) fn submit(&self, job: EmbedJob) {
        // Serialize enqueue with the last exit, not with provider execution.
        let live = self.live_workers.lock();
        if matches!(*live, None | Some(0)) {
            drop(live);
            job.retire_pending();
            return;
        }
        self.queue.enqueue(job);
        drop(live);
        self.queue.notify.notify_one();
    }

    pub(super) fn pending(&self) -> usize {
        self.queue.pending()
    }

    #[cfg(test)]
    pub(super) fn worker_count(&self) -> usize {
        self.live_workers.lock().unwrap_or_default()
    }
}

pub(super) struct EmbedWorkerLifetime(Arc<EmbedDispatcher>);

impl Drop for EmbedWorkerLifetime {
    fn drop(&mut self) {
        let dispatcher = &self.0;
        {
            let mut live = dispatcher.live_workers.lock();
            let count = live.as_mut().expect("registered embedding worker");
            *count -= 1;
            if *count != 0 {
                return;
            }
        }
        // No more consumers or inserts. Complete jobs and return permits
        // outside the locks, including on panic or pre-poll task shutdown.
        dispatcher.retired.notify_waiters();
        while let Some(job) = dispatcher.queue.try_pop() {
            job.retire_pending();
        }
    }
}
