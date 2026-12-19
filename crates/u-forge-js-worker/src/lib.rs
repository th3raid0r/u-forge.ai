//! One disposable native child per Rig JS invocation. No model or graph bindings.

use std::{path::Path, time::Duration};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use wire::FRAME;

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone, Copy)]
pub enum Failure {
    #[error("native JavaScript isolation unavailable")]
    Unavailable,
    #[error("worker deadline exceeded")]
    Timeout,
    #[error("worker protocol violation")]
    Protocol,
    #[error("worker budget exceeded")]
    Limit,
    #[error("worker stopped")]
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
