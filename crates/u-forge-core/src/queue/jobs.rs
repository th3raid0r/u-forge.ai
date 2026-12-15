//! Internal job types and the `WorkQueue<T>` primitive.

use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

use parking_lot::Mutex;
use tokio::sync::{Notify, SemaphorePermit, mpsc, oneshot};

use crate::lemonade::{
    ChatCompletionResponse, ChatRequest, KokoroVoice, RerankDocument, StreamToken,
};

use super::admission::EmbeddingOrigin;
use super::lifecycle::{CancellationToken, InferenceError, InferenceResult, OneShotReporter};
use super::telemetry::QueueMetrics;

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

pub(super) struct JobContext {
    pub(super) id: u64,
    pub(super) cancellation: CancellationToken,
    pub(super) enqueued_at: Instant,
    pub(super) metrics: Arc<QueueMetrics>,
    bulk_embedding_demand: Option<Arc<SemaphorePermit<'static>>>,
}

impl JobContext {
    pub(super) fn new(cancellation: CancellationToken, metrics: Arc<QueueMetrics>) -> Self {
        metrics.submitted();
        Self {
            id: NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed),
            cancellation,
            enqueued_at: Instant::now(),
            metrics,
            bulk_embedding_demand: None,
        }
    }

    /// Count this submission until it retires locally, not just until the
    /// producer stops awaiting it. This is local demand, not a backend lease.
    pub(super) fn with_bulk_embedding_demand(
        mut self,
        demand: Arc<SemaphorePermit<'static>>,
    ) -> Self {
        self.bulk_embedding_demand = Some(demand);
        self
    }

    pub(super) fn on_receiver_drop(&self) -> InferenceError {
        // A bulk job can be abandoned without cancelling its parent's token.
        if self.bulk_embedding_demand.is_none() {
            self.cancellation.cancel();
        }
        self.cancellation.error()
    }

    pub(super) fn begin(&self) -> Instant {
        self.metrics
            .started(self.enqueued_at.elapsed().as_micros() as u64);
        Instant::now()
    }
}

// ── Internal job types ────────────────────────────────────────────────────────

/// An ad hoc embedding or one bounded bulk batch (including a one-text tail).
pub(super) enum EmbedJob {
    Single {
        context: JobContext,
        text: String,
        origin: EmbeddingOrigin,
        response: oneshot::Sender<InferenceResult<Vec<f32>>>,
    },
    Batch {
        context: JobContext,
        texts: Vec<String>,
        response: oneshot::Sender<InferenceResult<Vec<Vec<f32>>>>,
    },
}

impl EmbedJob {
    pub(super) fn retire_pending(self) {
        match self {
            Self::Single {
                context, response, ..
            } => {
                OneShotReporter::retire_pending(context, response, "embedding");
            }
            Self::Batch {
                context, response, ..
            } => {
                OneShotReporter::retire_pending(context, response, "embedding");
            }
        }
    }
}

/// A single audio transcription job.
pub(super) struct TranscribeJob {
    pub(super) context: JobContext,
    pub(super) audio_bytes: Vec<u8>,
    pub(super) filename: String,
    pub(super) response: oneshot::Sender<InferenceResult<String>>,
}

/// A single text-to-speech synthesis job.
pub(super) struct SynthesizeJob {
    pub(super) context: JobContext,
    pub(super) text: String,
    /// Explicit voice override; `None` uses the provider's default voice.
    pub(super) voice: Option<KokoroVoice>,
    pub(super) response: oneshot::Sender<InferenceResult<Vec<u8>>>,
}

/// A single LLM chat-completion job.
pub(super) struct GenerateJob {
    pub(super) context: JobContext,
    pub(super) request: ChatRequest,
    pub(super) response: oneshot::Sender<InferenceResult<ChatCompletionResponse>>,
}

/// A streaming LLM job. The worker owns the job until the complete stream has
/// been forwarded or the receiver is cancelled.
pub(super) struct GenerateStreamJob {
    pub(super) context: JobContext,
    pub(super) request: ChatRequest,
    pub(super) response: mpsc::Sender<InferenceResult<StreamToken>>,
    pub(super) completion: oneshot::Sender<InferenceResult<()>>,
}

/// A single document reranking job.
pub(super) struct RerankJob {
    pub(super) context: JobContext,
    pub(super) query: String,
    pub(super) documents: Vec<String>,
    pub(super) top_n: Option<usize>,
    pub(super) response: oneshot::Sender<InferenceResult<Vec<RerankDocument>>>,
}

// ── MPMC work-queue primitive ─────────────────────────────────────────────────

/// A thread-safe multi-producer / multi-consumer work queue.
///
/// Built from a `parking_lot::Mutex<VecDeque<T>>` plus a `tokio::sync::Notify`
/// to wake sleeping workers when new jobs arrive.  No additional crates needed.
pub(super) struct WorkQueue<T> {
    pub(super) queue: Mutex<VecDeque<T>>,
    pub(super) notify: Notify,
}

impl<T> WorkQueue<T> {
    pub(super) fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            notify: Notify::new(),
        }
    }

    /// Push a job and wake **one** waiting worker.
    pub(super) fn push(&self, job: T) {
        self.enqueue(job);
        self.notify.notify_one();
    }

    /// Push without waking a worker; the dispatcher notifies after unlocking.
    pub(super) fn enqueue(&self, job: T) {
        self.queue.lock().push_back(job);
    }

    /// Try to pop the next job without blocking.
    pub(super) fn try_pop(&self) -> Option<T> {
        self.queue.lock().pop_front()
    }

    /// Current number of pending jobs (for monitoring / metrics).
    pub(super) fn pending(&self) -> usize {
        self.queue.lock().len()
    }
}
