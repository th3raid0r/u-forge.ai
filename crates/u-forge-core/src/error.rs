//! Typed errors exposed across u-forge subsystem boundaries.
//!
//! Internal fallible operations generally use [`anyhow::Error`]. Dimension and
//! embedding-space errors remain typed because callers discriminate them.
//! [`AppError`] is a generic application error enum; no HTTP framework or
//! response conversion is part of the current workspace.

/// Vector access requires the stored, configured and provider widths to agree.
/// A profile change does not prevent opening the graph or using FTS.
#[derive(Debug, thiserror::Error)]
#[error(
    "embedding dimension mismatch for vec table '{table}': \
     database width is {stored}, requested width is {expected}. \
     Use keyword search until the selected model has finished indexing."
)]
pub struct EmbeddingDimensionMismatch {
    /// The `vec0` virtual table whose schema diverges (e.g. `"chunks_vec"`).
    pub table: String,
    /// Dimensions recorded in the current database snapshot.
    pub stored: usize,
    /// Dimensions required by the provider or a fixed-layout caller.
    pub expected: usize,
}

/// Returned when vectors already stored in a lane were produced by a
/// different embedding function than the current queue.
#[derive(Debug, thiserror::Error)]
#[error(
    "embedding space mismatch for lane '{lane}' (stored model: '{stored}', active model: '{current}'). Use keyword search until indexing finishes for the active model."
)]
pub struct EmbeddingSpaceMismatch {
    pub lane: String,
    pub stored: String,
    pub current: String,
}

/// Returned for a populated lane without a provable recorded identity, or for invalid identity metadata.
#[derive(Debug, thiserror::Error)]
#[error(
    "embedding identity for lane '{lane}' is missing or unverified. Existing vectors are preserved. Use keyword search until a verified model rebuilds this index."
)]
pub struct UnidentifiedEmbeddingSpace {
    pub lane: String,
}

/// Inference began before an explicit reset replaced the lane generation.
#[derive(Debug, thiserror::Error)]
#[error("the {lane} embedding index changed during inference. Retry with its active model.")]
pub(crate) struct EmbeddingLaneChanged {
    pub lane: &'static str,
}

/// Generic application-level error categories.
///
/// The enum currently has no transport-specific response conversion.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// The requested resource was not found.
    #[error("Not found: {0}")]
    NotFound(String),
    /// The request was malformed or contained invalid data.
    #[error("Bad request: {0}")]
    BadRequest(String),
    /// An unexpected internal error occurred.
    #[error("Internal error: {0}")]
    Internal(#[from] anyhow::Error),
}
