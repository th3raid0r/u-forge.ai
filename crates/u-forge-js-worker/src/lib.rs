//! One disposable native child per Rig JS invocation. No model or graph bindings.

use std::{path::Path, time::Duration};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use wire::FRAME;

/// Per script, including calls from nested macros and refused attempts.
pub const MAX_CALLS: u32 = 1_000;
pub const MAX_CODE_BYTES: usize = 64 * 1024;
/// QuickJS runtime heap, shared by the program, wire text and decoded values.
pub const HEAP_BYTES: usize = 8 << 20;
/// Fixed failure sent in a Rig `done` frame, never a user exception.
pub const OUTPUT_LIMIT_ERROR: &str = "output limit exceeded";

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone, Copy)]
pub enum Failure {
    #[error("native JavaScript isolation unavailable")]
    Unavailable,
    #[error("worker deadline exceeded; reduce the work, including time spent awaiting calls")]
    Timeout,
    #[error("worker protocol violation")]
    Protocol,
    #[error("worker reached 1,000 host calls; narrow the query or reuse earlier reads")]
    CallLimit,
    #[error("worker console limit exceeded; use at most 16 messages and 4 KiB total")]
    ConsoleLimit,
    #[error("worker frame exceeds 8 MiB; send less data at once")]
    FrameLimit,
    #[error("worker budget exceeded")]
    Limit,
    #[error("worker stopped unexpectedly; try reducing CPU and memory use")]
    Gone,
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod controller;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod wire;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use controller::Worker;

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub struct Worker;

impl Worker {
    /// Use only a trusted, packaged helper. Never resolve an executable via PATH.
    pub fn spawn(program: &Path, timeout: Duration) -> Result<Self, Failure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if program.is_absolute() {
            return Self::start(program, timeout);
        }
        let _ = (program, timeout);
        Err(Failure::Unavailable)
    }
}
