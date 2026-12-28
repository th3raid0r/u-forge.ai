//! Graph-specific, serializable evidence. Neither the hydrated neighborhood
//! nor unrelated chunks are needed to identify a hit and reopen the node.

use serde::Serialize;
use uuid::Uuid;

use super::{MatchedChunk, SearchCoverage, SearchResponse, SearchStageOutcomes};
use crate::types::{ObjectId, ObjectMetadata};

/// Requested operation, separate from which stages actually ran.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum GraphSearchMode {
    Fts,
    Semantic,
    Hybrid { alpha: f32, rerank: bool },
}

/// One invocation against the current graph. Keep the query ID when merging
/// overlapping hits, including repeated calls with identical query text.
#[derive(Debug, Serialize)]
#[serde(tag = "scope", rename = "graph")]
pub struct GraphSearchEvidence {
    pub query_id: Uuid,
    pub query: String,
    pub requested: GraphSearchMode,
    pub generation_slot_fallback: bool,
    pub outcomes: SearchStageOutcomes,
    pub coverage: SearchCoverage,
    pub hits: Vec<GraphHit>,
}

#[derive(Debug, Serialize)]
pub struct GraphHit {
    pub query_id: Uuid,
    /// One-based final position, unlike zero-based retrieval lane ranks.
    pub rank: usize,
    pub id: ObjectId,
    pub name: String,
    pub handle: String,
    pub object_type: String,
    pub schema_name: Option<String>,
    pub rrf_score: Option<f32>,
    pub rerank_score: Option<f32>,
    /// Original chunk IDs and text, including any projected path citations.
    pub matched_chunks: Vec<MatchedChunk>,
}

impl GraphHit {
    pub(super) fn new(
        query_id: Uuid,
        rank: usize,
        node: ObjectMetadata,
        handle: String,
        matched_chunks: Vec<MatchedChunk>,
    ) -> Self {
        Self {
            query_id,
            rank,
            id: node.id,
            name: node.name,
            handle,
            object_type: node.object_type,
            schema_name: node.schema_name,
            rrf_score: None,
            rerank_score: None,
            matched_chunks,
        }
    }
}

impl SearchResponse {
    /// Project a ranked response without another graph read. A rerank score
    /// replaces the display score, but not the evidence used to select nodes.
    pub fn into_evidence(
        self,
        requested: GraphSearchMode,
        generation_slot_fallback: bool,
    ) -> GraphSearchEvidence {
        let query_id = Uuid::new_v4();
        let hits = self
            .results
            .into_iter()
            .enumerate()
            .map(|(index, result)| {
                let mut hit = GraphHit::new(
                    query_id,
                    index + 1,
                    result.node,
                    result.handle,
                    result.matched_chunks,
                );
                hit.rrf_score = hit.matched_chunks.iter().map(|chunk| chunk.score).sum();
                hit.rerank_score = result.sources.rerank_score;
                hit
            })
            .collect();
        GraphSearchEvidence {
            query_id,
            query: self.query,
            requested,
            generation_slot_fallback,
            outcomes: self.outcomes,
            coverage: self.coverage,
            hits,
        }
    }
}
