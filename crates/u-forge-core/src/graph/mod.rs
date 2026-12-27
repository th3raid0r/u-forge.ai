//! SQLite-backed knowledge graph storage.

use crate::CanvasRows;

impl KnowledgeGraphStorage {
    pub(crate) fn display_rows(&self) -> anyhow::Result<CanvasRows> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tracing::trace!(name: "graph_snapshot_full_read", table = "nodes", "Read all nodes");
        let objects = Self::get_all_objects_on(&tx)?;
        tracing::trace!(name: "graph_snapshot_full_read", table = "edges", "Read all edges");
        let edges = Self::get_all_edges_on(&tx)?;
        tracing::trace!(name: "graph_snapshot_full_read", table = "node_positions", "Read all saved positions");
        let positions = Self::load_layout_on(&tx)?;
        tx.commit()?;
        Ok(CanvasRows {
            objects,
            edges,
            positions,
        })
    }
}

mod activation;
pub use activation::{PreviousSchemas, SchemaPreview, migration};
mod chunks;
mod edges;
pub(crate) mod edit;
mod fts;
pub mod handoff;
mod nodes;
mod positions;
mod projection;
pub mod read;
mod storage;
mod traversal;
mod vector_space;
pub mod viewpoint;

pub use fts::vector_bytes;
pub(crate) use fts::{Rebuild, RepairGuard};
pub(crate) use vector_space::EmbeddingLaneAccess;

pub use storage::{
    DEFAULT_EMBEDDING_CONTEXT_TOKENS, EMBEDDING_DIMENSIONS, GraphStats,
    HIGH_QUALITY_EMBEDDING_DIMENSIONS, KnowledgeGraphStorage, MAX_CHUNK_TOKENS,
    register_sqlite_vec,
};
