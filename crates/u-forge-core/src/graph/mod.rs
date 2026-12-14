//! SQLite-backed knowledge graph storage.
mod chunks;
mod edges;
pub(crate) mod edit;
mod fts;
mod nodes;
mod positions;
mod projection;
mod storage;
mod traversal;
mod vector_space;

pub(crate) use fts::{Rebuild, RepairGuard};
pub(crate) use vector_space::EmbeddingLaneAccess;

pub use storage::{
    DEFAULT_EMBEDDING_CONTEXT_TOKENS, EMBEDDING_DIMENSIONS, GraphStats,
    HIGH_QUALITY_EMBEDDING_DIMENSIONS, KnowledgeGraphStorage, MAX_CHUNK_TOKENS,
};
