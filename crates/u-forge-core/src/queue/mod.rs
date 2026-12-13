//! Inference request queue — async job dispatch to AI providers.
//!
//! Ordinary Lemonade embedding and reranking go directly from bounded
//! producers to shared serving admission. There is no per-device predispatch
//! queue, EWMA training or stealing on these routes. The private native pilot
//! keeps its own typed driver. Custom embedding adapters retain the worker
//! dispatcher and its retirement guarantees.
//!
//! Other capabilities use Tokio background tasks draining a shared
//! `Mutex<VecDeque<_>>` with a `Notify` per capability. Only one worker can pop
//! a job; other busy workers do not represent independent physical capacity.
//!
//! # Race-free wakeup
//!
//! The worker loop registers a [`Notified`](tokio::sync::futures::Notified) future
//! **before** checking the queue.  This prevents the classic lost-wakeup race:
//!
//! ```text
//! loop {
//!     let notified = queue.notify.notified();   // register first
//!     if let Some(job) = queue.try_pop() {       // then check
//!         drop(notified);
//!         process(job).await;
//!     } else {
//!         notified.await;                        // sleep if nothing found
//!     }
//! }
//! ```
//!
//! If a job is pushed between `notified()` and `try_pop()`, the deque will be
//! non-empty and the worker processes it immediately.  If the push happens after
//! `try_pop()` returns `None` but before `.await`, the stored `Notify` permit
//! ensures the worker wakes on the next poll.
//!
//! # Usage
//!
//! ```no_run
//! # use u_forge_core::queue::InferenceQueueBuilder;
//! # async fn run() -> anyhow::Result<()> {
//! # let built_providers = vec![];
//! # let wav_bytes: Vec<u8> = Vec::new();
//! let queue = InferenceQueueBuilder::new()
//!     .with_providers(built_providers)
//!     .build();
//!
//! // The selected service owns device placement.
//! let vec = queue.embed("The kingdom fell at dawn.").await?;
//!
//! // Transcription goes to whichever of NPU / GPU is free first
//! let text = queue.transcribe(wav_bytes, "session.wav").await?;
//!
//! // TTS goes to the CPU
//! let audio = queue.synthesize("Welcome, adventurer!", None).await?;
//! # Ok(()) }
//! ```
//!
//! Fabric admission policy and recovery are internal to the adapters. Queue
//! submitters cannot acquire leases or claim a provider is quiescent:
//!
//! ```compile_fail,E0603
//! use u_forge_core::queue::admission::FabricAdmission;
//! ```

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "staged for #112/#113 adapter wiring")
)]
pub(crate) mod admission;
mod builder;
mod dispatch;
mod jobs;
mod lifecycle;
mod retrieval;
#[cfg(test)]
mod retrieval_tests;
mod telemetry;
mod weighted;
mod workers;

pub use builder::InferenceQueueBuilder;
pub use dispatch::{InferenceQueue, QueueStats};
pub use lifecycle::{
    CancellationToken, InferenceError, InferenceJob, InferenceResult, JobCompletion,
    StreamingInferenceJob, TimeoutClass,
};
pub use telemetry::{LatencySummary, QueueCounters};
