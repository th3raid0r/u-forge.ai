//! Rank nodes from FTS5, standard semantic and optional HQ chunk matches.
//!
//! [`search_hybrid_response`] reports each stage separately. Only FTS5 sees
//! the sanitized query. A missing or failed stage doesn't change the weights
//! or enable a disabled path: pure semantic search can return no results.
//!
//! Reciprocal rank fusion (Cormack, Clarke & Buettcher, SIGIR 2009) adds
//! `weight / (60 + zero_based_rank)` per matching lane to each chunk. Weights
//! are `1 - alpha` for FTS5, `alpha` for Standard and `alpha * hq_semantic_boost`
//! for HQ. Sum the chunk scores per node and hydrate the top nodes. An optional
//! reranker scores those nodes using metadata, edge evidence and matched text.
//! Keep fused scores if reranking is unavailable or returns invalid results.

mod chat;
mod evidence;
mod pipeline;
mod request;
pub use chat::{ChatContext, ChatExcerpt};
pub use evidence::{GraphHit, GraphSearchEvidence, GraphSearchMode};
pub use pipeline::{Reranking, RetrievalLane, admission_denied, rank_contribution, rerank};
pub use request::GraphSearchRequest;
mod sanitize;

pub use sanitize::fts5_sanitize;

use std::collections::HashMap;

use anyhow::Result;
use tracing::instrument;

use crate::KnowledgeGraph;
use crate::queue::{CancellationToken, InferenceQueue};
use crate::types::{Edge, ObjectId, ObjectMetadata, TextChunk};

// ── Public configuration ──────────────────────────────────────────────────────

/// Configuration for [`search_hybrid`].
///
/// All fields have sensible defaults via [`HybridSearchConfig::default`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HybridSearchConfig {
    /// Weight between FTS5 and semantic search.
    ///
    /// - `0.0` → pure FTS (semantic stage skipped entirely)
    /// - `1.0` → pure semantic (FTS stage skipped entirely)
    /// - `0.5` → equal FTS and Standard weights before any HQ contribution
    ///
    /// Values outside `[0.0, 1.0]` are clamped at call time.
    pub alpha: f32,

    /// Number of FTS5 chunk candidates to retrieve before merging.
    ///
    /// Larger values give wider coverage of the chunk pool at the cost of
    /// slightly more CPU in the merge phase.
    pub fts_limit: usize,

    /// Number of ANN semantic chunk candidates to retrieve before merging.
    pub semantic_limit: usize,

    /// Request cross-encoder reranking after node aggregation.
    pub rerank: bool,

    /// Maximum nodes to hydrate before reranking (default 3).
    pub limit: usize,

    /// HQ weight relative to Standard at the same rank. Defaults to 3.0;
    /// set to 1.0 for equal contributions.
    pub hq_semantic_boost: f32,
}

impl From<&crate::ChatConfig> for HybridSearchConfig {
    fn from(chat: &crate::ChatConfig) -> Self {
        Self {
            alpha: chat.alpha,
            fts_limit: chat.fts_limit,
            semantic_limit: chat.semantic_limit,
            rerank: chat.rerank,
            limit: chat.search_limit,
            hq_semantic_boost: chat.hq_semantic_boost,
        }
    }
}

impl Default for HybridSearchConfig {
    fn default() -> Self {
        Self::from(&crate::ChatConfig::default())
    }
}

// ── Public result types ───────────────────────────────────────────────────────

/// A single node result from [`search_hybrid`].
///
/// Contains the context for one knowledge graph node. Full chunks remain
/// available for UI display, while [`Self::matched_chunks`] gives LLM callers a
/// smaller retrieval-focused context made only from chunks that matched FTS or
/// vector search.
#[derive(Debug, Clone)]
pub struct NodeSearchResult {
    /// Full metadata for the matched knowledge graph node.
    pub node: ObjectMetadata,

    /// Stable citation spelling in the searched world, not an editable field.
    pub handle: String,

    /// All text chunks belonging to this node, in storage order.
    pub chunks: Vec<TextChunk>,

    /// Chunks that directly contributed retrieval evidence for this result,
    /// sorted by descending chunk-level RRF score.
    pub matched_chunks: Vec<MatchedChunk>,

    /// All edges incident on this node (both incoming and outgoing).
    pub edges: Vec<Edge>,

    /// Endpoint summaries keyed by [`ObjectId`] for rendering relationships.
    pub connected_node_names: HashMap<ObjectId, ConnectedNode>,

    /// Aggregated relevance score (higher = more relevant).
    ///
    /// This is the sum of RRF chunk scores for all chunks belonging to this
    /// node that appeared in the FTS5 and/or semantic search results.
    /// When reranking is applied, this is replaced by the cross-encoder score.
    pub score: f32,

    /// Provenance — which search paths contributed evidence for this node.
    pub sources: SearchSources,
}

impl NodeSearchResult {
    /// Total token count across all chunks belonging to this node.
    pub fn total_tokens(&self) -> usize {
        self.chunks.iter().map(|c| c.token_count).sum()
    }

    /// Total token count across chunks that actually matched the query.
    pub fn matched_tokens(&self) -> usize {
        self.matched_chunks.iter().map(|c| c.token_count).sum()
    }
}

/// A chunk that contributed retrieval evidence for a [`NodeSearchResult`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct MatchedChunk {
    /// Chunk identifier.
    pub id: crate::types::ChunkId,

    /// Chunk text returned by the search backend.
    pub content: String,

    /// Conservative token estimate for the matched chunk content.
    pub token_count: usize,

    /// Chunk-level RRF score; absent for first-match keyword grouping.
    pub score: Option<f32>,

    /// Zero-based position in each lane before fusion.
    pub fts_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
    pub hq_semantic_rank: Option<usize>,

    /// SQLite's native FTS5 rank (lower is better), not the RRF contribution.
    pub fts_score: Option<f64>,

    /// Standard semantic distance if this chunk matched the semantic path.
    pub semantic_distance: Option<f32>,

    /// High-quality semantic distance if this chunk matched the HQ path.
    pub hq_semantic_distance: Option<f32>,
}

/// Lightweight summary of a node connected via an edge.
///
/// Used in [`NodeSearchResult::connected_node_names`] to provide enough
/// context for display without loading full node metadata for every neighbour.
#[derive(Debug, Clone)]
pub struct ConnectedNode {
    /// Display name of the connected node.
    pub name: String,

    /// Object type (e.g. "character", "location").
    pub object_type: String,
}

/// Tracks which search paths contributed evidence for a [`NodeSearchResult`].
///
/// At the node level, these represent the *best* (lowest rank / closest
/// distance) values observed across all chunks belonging to the node.
#[derive(Debug, Clone, Default)]
pub struct SearchSources {
    /// Best (lowest) 0-based FTS5 rank position among the node's chunks,
    /// if any chunk was found by the FTS path.
    pub fts_rank: Option<usize>,

    /// Lowest Standard cosine distance for the node (0 = identical direction).
    pub semantic_distance: Option<f32>,

    /// Best (lowest) cosine distance among the node's chunks from the
    /// HQ lane, if available.
    pub hq_semantic_distance: Option<f32>,

    /// Cross-encoder relevance score assigned by the reranker, if reranking
    /// was applied (higher = more relevant).
    pub rerank_score: Option<f32>,
}

/// Result of attempting one search stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStageStatus {
    Applied,
    IntentionallySkipped,
    Unavailable,
    Failed,
}

/// Structured, safe-to-display outcome for one retrieval or ranking stage.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SearchStageOutcome {
    pub status: SearchStageStatus,
    pub diagnostic: Option<String>,
}

impl SearchStageOutcome {
    pub fn applied() -> Self {
        Self {
            status: SearchStageStatus::Applied,
            diagnostic: None,
        }
    }

    pub fn skipped(diagnostic: impl Into<String>) -> Self {
        Self {
            status: SearchStageStatus::IntentionallySkipped,
            diagnostic: Some(diagnostic.into()),
        }
    }

    pub fn unavailable(diagnostic: impl Into<String>) -> Self {
        Self {
            status: SearchStageStatus::Unavailable,
            diagnostic: Some(diagnostic.into()),
        }
    }

    pub fn failed(diagnostic: impl Into<String>) -> Self {
        Self {
            status: SearchStageStatus::Failed,
            diagnostic: Some(diagnostic.into()),
        }
    }
}

/// Outcomes for every independently degradable hybrid-search stage.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SearchStageOutcomes {
    pub fts: SearchStageOutcome,
    pub standard_semantic: SearchStageOutcome,
    pub high_quality_semantic: SearchStageOutcome,
    pub reranking: SearchStageOutcome,
}

/// Whether a candidate window is known to have excluded additional matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowEnd {
    Exhausted,
    Truncated,
    /// A top-k vector read filled its budget. Raising k can change the
    /// selected neighbors at tied distances, so don't infer another row.
    AtLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct SearchWindow {
    pub count: usize,
    pub limit: usize,
    pub end: WindowEnd,
}

impl SearchWindow {
    pub fn take<T>(items: &mut Vec<T>, limit: usize) -> Self {
        let end = if items.len() > limit {
            items.truncate(limit);
            WindowEnd::Truncated
        } else {
            WindowEnd::Exhausted
        };
        Self {
            count: items.len(),
            limit,
            end,
        }
    }
}

/// Applied lanes report their chunk windows even for zero matches. A missing
/// window means no usable response; see the corresponding stage outcome.
/// Node selection is over these candidates, not over the entire graph.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SearchCoverage {
    pub fts: Option<SearchWindow>,
    pub standard_semantic: Option<SearchWindow>,
    pub high_quality_semantic: Option<SearchWindow>,
    pub nodes: SearchWindow,
    /// Winners that disappeared between retrieval and hydration.
    pub missing_nodes: usize,
}

/// Structured hybrid-search response for UI and API consumers.
#[derive(Debug, Clone)]
pub struct SearchResponse {
    pub query: String,
    pub results: Vec<NodeSearchResult>,
    pub outcomes: SearchStageOutcomes,
    pub coverage: SearchCoverage,
}

impl SearchSources {
    /// Human-readable bracketed label indicating which paths contributed.
    ///
    /// Examples: `"[FTS]"`, `"[SEM]"`, `"[FTS+SEM+HQ]"`, `"[FTS+SEM+HQ+RR]"`.
    pub fn label(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(4);
        if self.fts_rank.is_some() {
            parts.push("FTS");
        }
        if self.semantic_distance.is_some() {
            parts.push("SEM");
        }
        if self.hq_semantic_distance.is_some() {
            parts.push("HQ");
        }
        if self.rerank_score.is_some() {
            parts.push("RR");
        }
        if parts.is_empty() {
            "[?]".to_string()
        } else {
            format!("[{}]", parts.join("+"))
        }
    }
}

// ── Main entry point ──────────────────────────────────────────────────────────

/// Return ranked nodes and stage outcomes. Inspect the outcomes to distinguish
/// no matches from disabled, deferred or unavailable retrieval. Use
/// [`search_hybrid_response_with_cancellation`] to share a parent token.
#[instrument(
    skip_all,
    fields(query_bytes = query.len(), alpha = config.alpha, limit = config.limit)
)]
pub async fn search_hybrid_response(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
    query: &str,
    config: &HybridSearchConfig,
) -> Result<SearchResponse> {
    search_hybrid_response_with_cancellation(
        graph,
        queue,
        hq_queue,
        query,
        config,
        CancellationToken::new(),
    )
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchCaller {
    User,
    UserHighQuality,
    Unbound,
}

/// Search from the desktop's independent user query. Unlike a tool search,
/// it never borrows an active chat reservation.
pub async fn search_user_hybrid_response_with_cancellation(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
    query: &str,
    config: &HybridSearchConfig,
    cancellation: CancellationToken,
) -> Result<SearchResponse> {
    tracing::debug!(
        query_bytes = query.len(),
        caller = "user",
        "Starting hybrid search"
    );
    pipeline::execute(pipeline::SearchRequest::new(
        graph,
        queue,
        hq_queue,
        query,
        config,
        cancellation,
        SearchCaller::User,
    ))
    .await
}

/// Run the complete search pipeline under one parent cancellation token.
/// No stream overlap. Only queue views bound by AgentChat can borrow a pause.
pub async fn search_hybrid_response_with_cancellation(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
    query: &str,
    config: &HybridSearchConfig,
    cancellation: CancellationToken,
) -> Result<SearchResponse> {
    tracing::debug!(
        query_bytes = query.len(),
        caller = "unbound",
        "Starting hybrid search"
    );
    pipeline::execute(pipeline::SearchRequest::new(
        graph,
        queue,
        hq_queue,
        query,
        config,
        cancellation,
        SearchCaller::Unbound,
    ))
    .await
}

/// Compatibility entry point for callers that only need ranked nodes.
pub async fn search_hybrid(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
    query: &str,
    config: &HybridSearchConfig,
) -> Result<Vec<NodeSearchResult>> {
    Ok(
        search_hybrid_response(graph, queue, hq_queue, query, config)
            .await?
            .results,
    )
}

pub async fn search_hybrid_with_cancellation(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
    query: &str,
    config: &HybridSearchConfig,
    cancellation: CancellationToken,
) -> Result<Vec<NodeSearchResult>> {
    Ok(search_hybrid_response_with_cancellation(
        graph,
        queue,
        hq_queue,
        query,
        config,
        cancellation,
    )
    .await?
    .results)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use tempfile::TempDir;

    use crate::ai::embeddings::{EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType};
    use crate::lemonade::{
        BuiltProvider, Capability, ProviderSlot, RerankDocument, RerankProvider,
    };
    use crate::queue::InferenceQueueBuilder;
    use crate::types::ChunkType;
    use crate::{EmbeddingSpace, KnowledgeGraph, ObjectBuilder};

    // ── Mock embedding provider ───────────────────────────────────────────────
    //
    // Produces a deterministic 768-dim vector that varies by text content.
    // No Lemonade Server required.

    struct MockEmbeddingProvider(&'static str);

    struct MockHqEmbeddingProvider(&'static str);

    struct RecordingEmbeddingProvider {
        queries: Arc<Mutex<Vec<String>>>,
    }

    fn mock_embedding(text: &str, dimensions: usize) -> Vec<f32> {
        let seed = text.len() as f32 + text.chars().next().unwrap_or('a') as u32 as f32;
        (0..dimensions)
            .map(|index| ((seed + index as f32) % 1000.0) / 1000.0)
            .collect()
    }

    #[async_trait]
    impl EmbeddingProvider for MockEmbeddingProvider {
        async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
            Ok(mock_embedding(text, 768))
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            let mut out = Vec::new();
            for t in &texts {
                out.push(self.embed(t).await?);
            }
            Ok(out)
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(768)
        }
        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }
        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }
        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(EmbeddingSpace::fixture(self.0, self.dimensions().unwrap()))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    #[async_trait]
    impl EmbeddingProvider for MockHqEmbeddingProvider {
        async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
            Ok(mock_embedding(text, 2560))
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            Ok(texts
                .iter()
                .map(|text| mock_embedding(text, 2560))
                .collect())
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(2560)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(EmbeddingSpace::fixture(self.0, self.dimensions().unwrap()))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    #[async_trait]
    impl EmbeddingProvider for RecordingEmbeddingProvider {
        async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
            self.queries.lock().unwrap().push(text.to_string());
            Ok(mock_embedding(text, 768))
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            Ok(texts.iter().map(|text| mock_embedding(text, 768)).collect())
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(768)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(EmbeddingSpace::fixture(
                "mock-embed",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    struct KeywordRerankProvider {
        keyword: &'static str,
    }

    struct FailingEmbeddingProvider;

    struct FailingHqEmbeddingProvider;

    #[async_trait]
    impl EmbeddingProvider for FailingEmbeddingProvider {
        async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
            anyhow::bail!("secret embedding backend detail")
        }

        async fn embed_batch(&self, _texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            anyhow::bail!("secret embedding backend detail")
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(768)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(EmbeddingSpace::fixture(
                "mock-embed",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    struct WrongDimensionEmbeddingProvider;

    struct CancellingEmbeddingProvider {
        cancellation: CancellationToken,
    }

    #[async_trait]
    impl EmbeddingProvider for CancellingEmbeddingProvider {
        async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
            self.cancellation.cancel();
            std::future::pending().await
        }

        async fn embed_batch(&self, _texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            anyhow::bail!("batch embedding is not used by this test provider")
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(768)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(EmbeddingSpace::fixture(
                "mock-embed",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    #[async_trait]
    impl EmbeddingProvider for FailingHqEmbeddingProvider {
        async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
            anyhow::bail!("secret HQ embedding backend detail")
        }

        async fn embed_batch(&self, _texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            anyhow::bail!("secret HQ embedding backend detail")
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(2560)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(EmbeddingSpace::fixture(
                "mock-hq",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    #[async_trait]
    impl EmbeddingProvider for WrongDimensionEmbeddingProvider {
        async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
            Ok(vec![1.0])
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            Ok(texts.into_iter().map(|_| vec![1.0]).collect())
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(768)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(EmbeddingSpace::fixture(
                "mock-embed",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    struct FailingRerankProvider;

    struct CancellingRerankProvider {
        cancellation: CancellationToken,
    }

    struct RecordingRerankProvider {
        queries: Arc<Mutex<Vec<String>>>,
    }

    #[derive(Clone, Copy, Debug)]
    enum MalformedRerankKind {
        Empty,
        DuplicateIndex,
        OutOfBoundsIndex,
        NonFiniteScore,
    }

    struct MalformedRerankProvider {
        kind: MalformedRerankKind,
    }

    #[async_trait]
    impl RerankProvider for FailingRerankProvider {
        async fn rerank(
            &self,
            _query: &str,
            _documents: Vec<String>,
            _top_n: Option<usize>,
        ) -> anyhow::Result<Vec<RerankDocument>> {
            anyhow::bail!("secret reranker backend detail")
        }
    }

    #[async_trait]
    impl RerankProvider for CancellingRerankProvider {
        async fn rerank(
            &self,
            _query: &str,
            _documents: Vec<String>,
            _top_n: Option<usize>,
        ) -> anyhow::Result<Vec<RerankDocument>> {
            self.cancellation.cancel();
            std::future::pending().await
        }
    }

    #[async_trait]
    impl RerankProvider for RecordingRerankProvider {
        async fn rerank(
            &self,
            query: &str,
            documents: Vec<String>,
            _top_n: Option<usize>,
        ) -> anyhow::Result<Vec<RerankDocument>> {
            self.queries.lock().unwrap().push(query.to_string());
            Ok(documents
                .into_iter()
                .enumerate()
                .map(|(index, document)| RerankDocument {
                    index,
                    score: 1.0 - index as f32 * 0.1,
                    document: Some(document),
                })
                .collect())
        }
    }

    #[async_trait]
    impl RerankProvider for MalformedRerankProvider {
        async fn rerank(
            &self,
            _query: &str,
            documents: Vec<String>,
            _top_n: Option<usize>,
        ) -> anyhow::Result<Vec<RerankDocument>> {
            if matches!(self.kind, MalformedRerankKind::Empty) {
                return Ok(Vec::new());
            }
            let len = documents.len();
            Ok(documents
                .into_iter()
                .enumerate()
                .map(|(position, document)| {
                    let index = match self.kind {
                        MalformedRerankKind::DuplicateIndex if position + 1 == len => 0,
                        MalformedRerankKind::OutOfBoundsIndex if position + 1 == len => len,
                        _ => position,
                    };
                    let score = match self.kind {
                        MalformedRerankKind::NonFiniteScore if position == 0 => f32::NAN,
                        _ => 1.0 - position as f32 * 0.1,
                    };
                    RerankDocument {
                        index,
                        score,
                        document: Some(document),
                    }
                })
                .collect())
        }
    }

    #[async_trait]
    impl RerankProvider for KeywordRerankProvider {
        async fn rerank(
            &self,
            _query: &str,
            documents: Vec<String>,
            top_n: Option<usize>,
        ) -> anyhow::Result<Vec<RerankDocument>> {
            let keyword = self.keyword.to_ascii_lowercase();
            let mut ranked: Vec<RerankDocument> = documents
                .into_iter()
                .enumerate()
                .map(|(index, document)| RerankDocument {
                    index,
                    score: if document.to_ascii_lowercase().contains(&keyword) {
                        1.0
                    } else {
                        0.1
                    },
                    document: Some(document),
                })
                .collect();
            ranked.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            if let Some(limit) = top_n {
                ranked.truncate(limit);
            }
            Ok(ranked)
        }
    }

    // ── Test fixtures ─────────────────────────────────────────────────────────

    /// Build a graph pre-populated with a handful of objects, edges, chunks,
    /// and mock embeddings so every search path has something to find.
    fn make_graph_with_data() -> (KnowledgeGraph, TempDir) {
        let tmp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(tmp.path()).unwrap();

        let wizard_id = ObjectBuilder::character("Gandalf".to_string())
            .with_description(
                "A wizard of great power who guides the Fellowship of the Ring.".to_string(),
            )
            .add_to_graph(&graph)
            .unwrap();

        let hobbit_id = ObjectBuilder::character("Frodo".to_string())
            .with_description(
                "A brave hobbit tasked with destroying the One Ring in Mount Doom.".to_string(),
            )
            .add_to_graph(&graph)
            .unwrap();

        let shire_id = ObjectBuilder::location("The Shire".to_string())
            .with_description(
                "A peaceful rural homeland inhabited by hobbits in northwest Middle-earth."
                    .to_string(),
            )
            .add_to_graph(&graph)
            .unwrap();

        let city_id = ObjectBuilder::location("Minas Tirith".to_string())
            .with_description(
                "The great white tower city and capital of Gondor, seat of the Stewards."
                    .to_string(),
            )
            .add_to_graph(&graph)
            .unwrap();

        // Edges — give the graph some topology for edge / connected-node tests.
        graph
            .connect_objects_str(wizard_id, hobbit_id, "mentors")
            .unwrap();
        graph
            .connect_objects_str(hobbit_id, shire_id, "lives_in")
            .unwrap();
        graph
            .connect_objects_str(hobbit_id, city_id, "traveled_to")
            .unwrap();
        graph
            .connect_objects_str(city_id, shire_id, "trade_route")
            .unwrap();

        // Add explicit searchable chunks.
        graph
            .add_text_chunk(
                wizard_id,
                "Gandalf wielded the wizard staff with ancient arcane magic.".to_string(),
                ChunkType::Description,
            )
            .unwrap();
        graph
            .add_text_chunk(
                wizard_id,
                "Gandalf later studied old maps and weathered travel journals.".to_string(),
                ChunkType::UserNote,
            )
            .unwrap();
        graph
            .add_text_chunk(
                hobbit_id,
                "Frodo carried the One Ring on a perilous journey to Mount Doom.".to_string(),
                ChunkType::Description,
            )
            .unwrap();
        graph
            .add_text_chunk(
                shire_id,
                "The Shire is a tranquil hobbit homeland with rolling green hills.".to_string(),
                ChunkType::Description,
            )
            .unwrap();
        graph
            .add_text_chunk(
                city_id,
                "Minas Tirith stands as the last fortress of Gondor against darkness.".to_string(),
                ChunkType::Description,
            )
            .unwrap();

        // Populate the vec index with deterministic mock embeddings so that the
        // semantic ANN path has data to query against.
        for oid in [wizard_id, hobbit_id, shire_id, city_id] {
            for chunk in graph.get_text_chunks(oid).unwrap() {
                let embedding = mock_embedding(&chunk.content, 768);
                graph
                    .upsert_chunk_embedding(
                        &EmbeddingSpace::fixture("mock-embed", 768),
                        chunk.id,
                        &embedding,
                    )
                    .unwrap();
            }
        }

        (graph, tmp)
    }

    fn populate_hq_embeddings(graph: &KnowledgeGraph) {
        for object in graph.get_all_objects().unwrap() {
            for chunk in graph.get_text_chunks(object.id).unwrap() {
                let embedding = mock_embedding(&chunk.content, 2560);
                graph
                    .upsert_chunk_embedding_hq(
                        &EmbeddingSpace::fixture("mock-hq", 2560),
                        chunk.id,
                        &embedding,
                    )
                    .unwrap();
            }
        }
    }

    fn make_embed_queue() -> InferenceQueue {
        let built = BuiltProvider {
            name: "mock-embed".to_string(),
            capability: Capability::Embedding,
            provider: ProviderSlot::Embedding(Arc::new(MockEmbeddingProvider("mock-embed"))),
            weight: 100,
        };
        InferenceQueueBuilder::new().with_provider(built).build()
    }

    fn make_queue_no_workers() -> InferenceQueue {
        InferenceQueueBuilder::new().build()
    }

    fn make_custom_embed_queue(provider: Arc<dyn EmbeddingProvider>) -> InferenceQueue {
        make_named_embed_queue("mock-embed", provider)
    }

    fn make_named_embed_queue(name: &str, provider: Arc<dyn EmbeddingProvider>) -> InferenceQueue {
        let built = BuiltProvider {
            name: name.to_string(),
            capability: Capability::Embedding,
            provider: ProviderSlot::Embedding(provider),
            weight: 100,
        };
        InferenceQueueBuilder::new().with_provider(built).build()
    }

    fn make_custom_rerank_queue(provider: Arc<dyn RerankProvider>) -> InferenceQueue {
        let built = BuiltProvider {
            name: "mock-rerank".to_string(),
            capability: Capability::Reranking,
            provider: ProviderSlot::Rerank(provider),
            weight: 100,
        };
        InferenceQueueBuilder::new().with_provider(built).build()
    }

    fn make_failing_rerank_queue() -> InferenceQueue {
        make_custom_rerank_queue(Arc::new(FailingRerankProvider))
    }

    fn make_cancelling_rerank_queue(cancellation: CancellationToken) -> InferenceQueue {
        let built = BuiltProvider {
            name: "mock-rerank".to_string(),
            capability: Capability::Reranking,
            provider: ProviderSlot::Rerank(Arc::new(CancellingRerankProvider { cancellation })),
            weight: 100,
        };
        InferenceQueueBuilder::new().with_provider(built).build()
    }

    fn make_keyword_rerank_queue(keyword: &'static str) -> InferenceQueue {
        make_custom_rerank_queue(Arc::new(KeywordRerankProvider { keyword }))
    }

    fn make_recording_queue(
        embedding_queries: Arc<Mutex<Vec<String>>>,
        reranking_queries: Arc<Mutex<Vec<String>>>,
    ) -> InferenceQueue {
        InferenceQueueBuilder::new()
            .with_providers(vec![
                BuiltProvider {
                    name: "mock-embed".to_string(),
                    capability: Capability::Embedding,
                    provider: ProviderSlot::Embedding(Arc::new(RecordingEmbeddingProvider {
                        queries: embedding_queries,
                    })),
                    weight: 100,
                },
                BuiltProvider {
                    name: "mock-rerank".to_string(),
                    capability: Capability::Reranking,
                    provider: ProviderSlot::Rerank(Arc::new(RecordingRerankProvider {
                        queries: reranking_queries,
                    })),
                    weight: 100,
                },
            ])
            .build()
    }

    // ── Tests ─────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn hybrid_fallback_scores_the_ranked_fts_prefix_but_semantic_only_skips_it() {
        let dir = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(dir.path()).unwrap();
        let queue = InferenceQueueBuilder::new().build();
        let add = |name: &str, text: &str| {
            let node = ObjectBuilder::location(name.into())
                .add_to_graph(&graph)
                .unwrap();
            let chunks = graph
                .add_text_chunk(node, text.into(), ChunkType::UserNote)
                .unwrap();
            (node, chunks[0])
        };
        let story = add(
            "City",
            "The Vault stands at the edge of the city by the river",
        );
        let focus = add("Archive", "Vault Vault Vault");

        let scored = graph.search_chunks_fts_scored("Vault", 2).unwrap();
        for fts_limit in [1, 2] {
            let config = HybridSearchConfig {
                alpha: 0.5,
                fts_limit,
                rerank: false,
                ..Default::default()
            };
            let response = search_hybrid_response(&graph, &queue, None, "Vault?", &config)
                .await
                .unwrap();
            assert_eq!(response.outcomes.fts.status, SearchStageStatus::Applied);
            assert_eq!(
                response.outcomes.standard_semantic.status,
                SearchStageStatus::Unavailable
            );
            assert_eq!(response.results.len(), fts_limit);
            let window = response.coverage.fts.unwrap();
            assert_eq!(window.count, fts_limit);
            assert_eq!(
                window.end,
                if fts_limit == 1 {
                    WindowEnd::Truncated
                } else {
                    WindowEnd::Exhausted
                }
            );
            assert_eq!(response.coverage.standard_semantic, None);
            for (rank, result) in response.results.iter().enumerate() {
                let (node, chunk) = [focus, story][rank];
                assert_eq!(result.node.id, node);
                assert_eq!(result.sources.fts_rank, Some(rank));
                assert_eq!(result.matched_chunks.len(), 1);
                let evidence = &result.matched_chunks[0];
                assert_eq!(evidence.id, chunk);
                assert_eq!(evidence.fts_rank, Some(rank));
                assert_eq!(evidence.fts_score, Some(scored[rank].3));
                assert_eq!(evidence.semantic_rank, None);
                assert_eq!(evidence.hq_semantic_rank, None);
                let score = 0.5 / (60.0 + rank as f32);
                assert!((evidence.score.unwrap() - score).abs() < f32::EPSILON);
                assert!((result.score - score).abs() < f32::EPSILON);
            }
        }

        let semantic_only = HybridSearchConfig {
            alpha: 1.0,
            ..Default::default()
        };
        let response = search_hybrid_response(&graph, &queue, None, "Vault?", &semantic_only)
            .await
            .unwrap();
        assert_eq!(
            response.outcomes.fts.status,
            SearchStageStatus::IntentionallySkipped
        );
        assert!(response.results.is_empty());
    }

    #[tokio::test]
    async fn test_hybrid_returns_edges_and_connected_names() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_embed_queue();

        let config = HybridSearchConfig {
            rerank: false,
            limit: 4,
            ..Default::default()
        };

        // "hobbit ring journey" should strongly match Frodo, who has 3 edges.
        let results = search_hybrid(&graph, &queue, None, "hobbit ring journey", &config)
            .await
            .unwrap();

        let frodo = results.iter().find(|r| r.node.name == "Frodo");
        assert!(frodo.is_some(), "Expected Frodo in search results");
        let frodo = frodo.unwrap();

        // Frodo has edges: mentors (Gandalf), lives_in (Shire), traveled_to (Minas Tirith).
        assert!(
            frodo.edges.len() >= 3,
            "Expected at least 3 edges for Frodo, got {}",
            frodo.edges.len()
        );

        // Connected nodes should include Gandalf, The Shire, and Minas Tirith.
        let connected_names: Vec<&str> = frodo
            .connected_node_names
            .values()
            .map(|cn| cn.name.as_str())
            .collect();
        assert!(
            connected_names.contains(&"Gandalf"),
            "Expected Gandalf in Frodo's connected nodes, got: {connected_names:?}"
        );
        assert!(
            connected_names.contains(&"The Shire"),
            "Expected The Shire in Frodo's connected nodes, got: {connected_names:?}"
        );
        assert!(
            connected_names.contains(&"Minas Tirith"),
            "Expected Minas Tirith in Frodo's connected nodes, got: {connected_names:?}"
        );
    }

    #[tokio::test]
    async fn single_lane_modes_exclude_the_other_source_even_when_available() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_embed_queue();
        for alpha in [0.0, 1.0] {
            let config = HybridSearchConfig {
                alpha,
                rerank: false,
                ..Default::default()
            };
            let results = search_hybrid(&graph, &queue, None, "hobbit", &config)
                .await
                .unwrap();
            assert!(!results.is_empty());
            for hit in results {
                assert_eq!(hit.sources.fts_rank.is_some(), alpha == 0.0);
                assert_eq!(hit.sources.semantic_distance.is_some(), alpha == 1.0);
            }
        }
    }

    #[tokio::test]
    async fn dual_semantic_lanes_preserve_independent_evidence() {
        let (graph, _tmp) = make_graph_with_data();
        populate_hq_embeddings(&graph);
        let standard_queue = make_embed_queue();
        let hq_queue =
            make_named_embed_queue("mock-hq", Arc::new(MockHqEmbeddingProvider("mock-hq")));

        let response = search_hybrid_response(
            &graph,
            &standard_queue,
            Some(&hq_queue),
            "hobbit homeland hills peaceful",
            &HybridSearchConfig {
                alpha: 1.0,
                rerank: false,
                limit: 4,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(
            response.outcomes.fts.status,
            SearchStageStatus::IntentionallySkipped
        );
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Applied
        );
        assert_eq!(
            response.outcomes.high_quality_semantic.status,
            SearchStageStatus::Applied
        );
        assert!(!response.results.is_empty());
        assert!(response.results.iter().all(|result| {
            result.sources.semantic_distance.is_some()
                && result.sources.hq_semantic_distance.is_some()
                && result.matched_chunks.iter().all(|chunk| {
                    chunk.semantic_distance.is_some()
                        && chunk.hq_semantic_distance.is_some()
                        && chunk.semantic_rank.is_some()
                        && chunk.hq_semantic_rank.is_some()
                        && chunk.fts_score.is_none()
                })
        }));
    }

    #[tokio::test]
    async fn unavailable_query_keeps_compatible_hq_retrieval() -> Result<()> {
        use crate::lemonade::{ProviderFactory, QualityTier, SelectedModel, model_fixture};
        use serde_json::json;
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

        // Only the dimension probe reaches this offline service. The ordinary
        // queue rejects the oversized query before dispatching inference.
        let _guard = crate::lemonade::serving_admission::SHARED_OWNER_TEST
            .lock()
            .await;
        let model = "embed-gemma-300m-FLM";
        let checkpoint = "embed-gemma:300m";
        let server = MockServer::start().await;
        let row = model_fixture::row(model, "flm", "embeddings", checkpoint);
        for (route, reply) in [
            (format!("/v1/models/user.{model}"), row.clone()),
            (format!("/v1/models/{model}"), row),
            (
                "/v1/health".into(),
                json!({"status":"ok", "all_models_loaded":[{
                    "model_name":model,"recipe":"flm","device":"npu","checkpoint":checkpoint,"recipe_options":{"ctx_size":2048}
                }]}),
            ),
            (
                "/v1/load".into(),
                json!({"status":"success","model_name":model,"recipe":"flm","checkpoint":checkpoint}),
            ),
            (
                "/v1/embeddings".into(),
                json!({"object":"list","model":checkpoint,
                "data":[{"index":0,"object":"embedding","embedding":vec![1.0;768]}],
                "usage":{"prompt_tokens":1,"total_tokens":1}}),
            ),
        ] {
            Mock::given(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_json(reply))
                .mount(&server)
                .await;
        }
        let selected = SelectedModel {
            model_id: model.into(),
            recipe: "flm".into(),
            backend: None,
            checkpoint: checkpoint.into(),
            quality_tier: QualityTier::Standard,
            load_opts: crate::lemonade::ModelLoadOptions {
                ctx_size: Some(2048),
                ..Default::default()
            },
            max_context_window: None,
            tool_capable: false,
            reasoning_capable: false,
            diagnostics: Vec::new(),
        };
        let provider = ProviderFactory::build(
            &selected,
            Capability::Embedding,
            &format!("{}/v1", server.uri()),
            1,
            &[],
        )
        .await?;
        let queue = InferenceQueueBuilder::new().with_provider(provider).build();
        let tmp = TempDir::new()?;
        let graph = KnowledgeGraph::new(tmp.path())?;
        let node = ObjectBuilder::location("Harbor".into()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(node, "Port".into(), ChunkType::UserNote)?[0];
        graph.upsert_chunk_embedding(queue.embedding_space().unwrap(), chunk, &vec![1.0; 768])?;
        populate_hq_embeddings(&graph);
        let hq = make_named_embed_queue("mock-hq", Arc::new(MockHqEmbeddingProvider("mock-hq")));
        let config = HybridSearchConfig {
            alpha: 1.0,
            rerank: false,
            ..Default::default()
        };
        let response =
            search_hybrid_response(&graph, &queue, Some(&hq), &"a".repeat(65_537), &config).await?;
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert_eq!(response.coverage.standard_semantic, None);
        assert_eq!(
            response.outcomes.high_quality_semantic.status,
            SearchStageStatus::Applied
        );
        assert_eq!(response.results[0].matched_chunks[0].id, chunk);
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|req| req.url.path() == "/v1/embeddings")
                .count(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn width_drift_reports_the_unavailable_stage_even_without_a_worker() {
        let (graph, tmp) = make_graph_with_data();
        populate_hq_embeddings(&graph);
        drop(graph);
        let standard = make_embed_queue();
        let offline = make_queue_no_workers();
        let hq = make_named_embed_queue("mock-hq", Arc::new(MockHqEmbeddingProvider("mock-hq")));
        for unavailable_standard in [true, false] {
            let mut config = crate::StorageConfig {
                db_path: tmp.path().to_owned(),
                ..Default::default()
            };
            if unavailable_standard {
                config.embedding_dimensions += 1;
            } else {
                config.high_quality_embedding_dimensions += 1;
            }
            let graph = KnowledgeGraph::with_storage_config(&config).unwrap();
            let response = search_hybrid_response(
                &graph,
                if unavailable_standard {
                    &offline
                } else {
                    &standard
                },
                Some(&hq),
                "wizard",
                &HybridSearchConfig {
                    alpha: 0.5,
                    rerank: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let outcomes = response.outcomes;
            assert_eq!(outcomes.fts.status, SearchStageStatus::Applied);
            assert_eq!(
                outcomes.high_quality_semantic.status,
                SearchStageStatus::Unavailable
            );
            let affected = if unavailable_standard {
                assert!(
                    outcomes
                        .high_quality_semantic
                        .diagnostic
                        .unwrap()
                        .contains("standard")
                );
                outcomes.standard_semantic
            } else {
                assert_eq!(
                    outcomes.standard_semantic.status,
                    SearchStageStatus::Applied
                );
                outcomes.high_quality_semantic
            };
            assert_eq!(affected.status, SearchStageStatus::Unavailable);
            assert!(affected.diagnostic.unwrap().contains("dimension mismatch"));
            assert!(!response.results.is_empty());
            assert!(
                response
                    .results
                    .iter()
                    .all(|r| r.sources.hq_semantic_distance.is_none())
            );
        }
    }

    #[tokio::test]
    async fn semantic_space_mismatch_requires_standard_eligibility_for_hq() {
        let (graph, _tmp) = make_graph_with_data();
        populate_hq_embeddings(&graph);

        for incompatible_standard in [true, false] {
            let standard_name = if incompatible_standard {
                "other-standard"
            } else {
                "mock-embed"
            };
            let hq_name = if incompatible_standard {
                "mock-hq"
            } else {
                "other-hq"
            };
            let standard_queue = make_named_embed_queue(
                standard_name,
                Arc::new(MockEmbeddingProvider(standard_name)),
            );
            let hq_queue =
                make_named_embed_queue(hq_name, Arc::new(MockHqEmbeddingProvider(hq_name)));

            let response = search_hybrid_response(
                &graph,
                &standard_queue,
                Some(&hq_queue),
                "hobbit",
                &HybridSearchConfig {
                    alpha: 1.0,
                    rerank: false,
                    limit: 4,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            assert_eq!(
                response.outcomes.high_quality_semantic.status,
                SearchStageStatus::Unavailable
            );
            if incompatible_standard {
                assert_eq!(
                    response.outcomes.standard_semantic.status,
                    SearchStageStatus::Unavailable
                );
                assert!(
                    response
                        .outcomes
                        .high_quality_semantic
                        .diagnostic
                        .unwrap()
                        .contains("standard")
                );
                // Pure semantic mode must not silently substitute HQ or FTS.
                assert!(response.results.is_empty());
            } else {
                assert_eq!(
                    response.outcomes.standard_semantic.status,
                    SearchStageStatus::Applied
                );
                assert!(!response.results.is_empty());
                assert!(response.results.iter().all(|result| {
                    result.sources.semantic_distance.is_some()
                        && result.sources.hq_semantic_distance.is_none()
                }));
            }
        }
    }

    #[tokio::test]
    async fn semantic_failure_preserves_results_from_the_other_lane() {
        let (graph, _tmp) = make_graph_with_data();
        populate_hq_embeddings(&graph);

        for failing_standard in [true, false] {
            let standard_provider: Arc<dyn EmbeddingProvider> = if failing_standard {
                Arc::new(FailingEmbeddingProvider)
            } else {
                Arc::new(MockEmbeddingProvider("mock-embed"))
            };
            let hq_provider: Arc<dyn EmbeddingProvider> = if failing_standard {
                Arc::new(MockHqEmbeddingProvider("mock-hq"))
            } else {
                Arc::new(FailingHqEmbeddingProvider)
            };
            let standard_queue = make_named_embed_queue("mock-embed", standard_provider);
            let hq_queue = make_named_embed_queue("mock-hq", hq_provider);

            let response = search_hybrid_response(
                &graph,
                &standard_queue,
                Some(&hq_queue),
                "hobbit",
                &HybridSearchConfig {
                    alpha: 1.0,
                    rerank: false,
                    limit: 4,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            let (standard_status, hq_status) = if failing_standard {
                (SearchStageStatus::Failed, SearchStageStatus::Applied)
            } else {
                (SearchStageStatus::Applied, SearchStageStatus::Failed)
            };
            assert_eq!(response.outcomes.standard_semantic.status, standard_status);
            assert_eq!(response.outcomes.high_quality_semantic.status, hq_status);
            assert!(!response.results.is_empty());
            assert!(response.results.iter().all(|result| {
                result.sources.semantic_distance.is_some() != failing_standard
                    && result.sources.hq_semantic_distance.is_some() == failing_standard
            }));
        }
    }

    #[tokio::test]
    async fn test_hybrid_tracks_matched_chunks_separately_from_full_context() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_queue_no_workers();

        let config = HybridSearchConfig {
            alpha: 0.0,
            rerank: false,
            limit: 1,
            ..Default::default()
        };

        let results = search_hybrid(&graph, &queue, None, "wizard staff", &config)
            .await
            .unwrap();

        let gandalf = results
            .iter()
            .find(|result| result.node.name == "Gandalf")
            .expect("Expected Gandalf in FTS results");

        assert!(gandalf.chunks.len() > gandalf.matched_chunks.len());
        assert_eq!(gandalf.matched_chunks.len(), 1);
        assert!(gandalf.matched_chunks[0].content.contains("wizard staff"));
        assert!(gandalf.matched_tokens() < gandalf.total_tokens());
    }

    #[tokio::test]
    async fn test_sqlite_hybrid_search_applies_reranking() {
        let tmp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(tmp.path()).unwrap();

        let archivist = ObjectBuilder::character("Foundation Archivist".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(
                archivist,
                "Foundation records describe public Encyclopedia planning.".to_string(),
                ChunkType::Imported,
            )
            .unwrap();

        let vault_keeper = ObjectBuilder::character("Vault Keeper".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(
                vault_keeper,
                "Foundation vault protocol protects the hidden crisis archive.".to_string(),
                ChunkType::Imported,
            )
            .unwrap();

        let queue = make_keyword_rerank_queue("vault protocol");
        let response = search_hybrid_response(
            &graph,
            &queue,
            None,
            "Foundation",
            &HybridSearchConfig {
                alpha: 0.0,
                rerank: true,
                fts_limit: 10,
                limit: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let results = &response.results;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].node.id, vault_keeper);
        assert_eq!(results[0].sources.rerank_score, Some(1.0));
        assert_eq!(results[1].sources.rerank_score, Some(0.1));
        let evidence = response.into_evidence(
            GraphSearchMode::Hybrid {
                alpha: 0.0,
                rerank: true,
            },
            false,
        );
        assert_eq!(
            evidence.outcomes.reranking.status,
            SearchStageStatus::Applied
        );
        let winner = &evidence.hits[0];
        assert_eq!((winner.rank, winner.id), (1, vault_keeper));
        assert_eq!(winner.rerank_score, Some(1.0));
        assert_eq!(winner.rrf_score, Some(1.0 / 61.0));
    }

    #[tokio::test]
    async fn overlapping_graph_evidence_keeps_query_and_projected_chunk_identity() -> Result<()> {
        let tmp = TempDir::new()?;
        let graph = KnowledgeGraph::new(tmp.path())?;
        let mut records = HashMap::new();
        for description in ["Iron gate", "Salt pier"] {
            let id = ObjectBuilder::location("Echo [North]".into())
                .with_description(description.into())
                .add_to_graph(&graph)?;
            records.insert(id, description);
        }
        graph.refresh_search(&CancellationToken::new())?;
        for &id in records.keys() {
            for chunk in graph.get_text_chunks(id)? {
                graph.upsert_chunk_embedding(
                    &EmbeddingSpace::fixture("mock-embed", 768),
                    chunk.id,
                    &mock_embedding(&chunk.content, 768),
                )?;
            }
        }

        let queue = make_embed_queue();
        let ranked = async |query: &str, alpha| {
            search_hybrid_response(
                &graph,
                &queue,
                None,
                query,
                &HybridSearchConfig {
                    alpha,
                    rerank: false,
                    ..Default::default()
                },
            )
            .await
        };
        let fts = HybridSearchConfig::default()
            .words(Some(2))
            .run_words(&graph, "Echo [North]", &CancellationToken::new())?
            .into_evidence(GraphSearchMode::Fts, false);
        let semantic = ranked("northern refuge", 1.0)
            .await?
            .into_evidence(GraphSearchMode::Semantic, false);
        let hybrid = ranked("Echo?", 0.5).await?.into_evidence(
            GraphSearchMode::Hybrid {
                alpha: 0.5,
                rerank: false,
            },
            false,
        );
        assert_eq!(fts.query, "Echo [North]");
        assert_eq!(semantic.query, "northern refuge");
        assert_eq!(hybrid.query, "Echo?");
        let mut merged = HashMap::new();
        for response in [&fts, &semantic, &hybrid] {
            assert_eq!(response.hits.len(), 2);
            let serialized = serde_json::to_value(response)?;
            assert_eq!(serialized["scope"], "graph");
            for (index, hit) in response.hits.iter().enumerate() {
                assert_eq!(hit.query_id, response.query_id);
                assert_eq!(hit.rank, index + 1);
                assert_eq!(hit.name, "Echo [North]");
                assert_eq!(hit.object_type, "location");
                assert_eq!(serialized["hits"][index]["id"], hit.id.to_string());
                assert_eq!(serialized["hits"][index]["handle"], hit.handle);
                assert_eq!(
                    graph.resolve_citation_handle(graph.world_id()?, &hit.handle)?,
                    Some(hit.id)
                );
                assert_eq!(graph.get_object(hit.id)?.unwrap().name, hit.name);
                let chunk = &hit.matched_chunks[0];
                assert_eq!(graph.get_text_chunks(hit.id)?[0].id, chunk.id);
                assert!(
                    chunk
                        .content
                        .contains(&format!("/properties/description: {}", records[&hit.id]))
                );
                assert_eq!(
                    chunk.fts_score.is_some(),
                    response.requested != GraphSearchMode::Semantic
                );
                assert_eq!(
                    chunk.semantic_distance.is_some(),
                    response.requested != GraphSearchMode::Fts
                );
                merged
                    .entry(hit.id)
                    .or_insert_with(std::collections::HashSet::new)
                    .insert(hit.query_id);
            }
        }
        assert_eq!(merged.len(), 2);
        assert!(merged.values().all(|queries| queries.len() == 3));
        Ok(())
    }

    #[tokio::test]
    async fn hybrid_limits_distinct_nodes_in_score_order() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_embed_queue();
        let config = HybridSearchConfig {
            rerank: false,
            limit: 3,
            ..Default::default()
        };
        let results = search_hybrid(
            &graph,
            &queue,
            None,
            "Gandalf OR Frodo OR Shire OR Minas",
            &config,
        )
        .await
        .unwrap();

        assert_eq!(results.len(), 3);
        let ids: std::collections::HashSet<_> = results.iter().map(|r| r.node.id).collect();
        assert_eq!(ids.len(), results.len());
        assert!(
            results
                .windows(2)
                .all(|pair| pair[0].score >= pair[1].score)
        );
    }

    #[tokio::test]
    async fn coverage_separates_capped_lanes_node_truncation_and_failed_queries() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_embed_queue();
        let config = HybridSearchConfig {
            semantic_limit: 2,
            limit: 0,
            rerank: false,
            ..Default::default()
        };
        let limited = search_hybrid_response(&graph, &queue, None, "wizard", &config)
            .await
            .unwrap();
        assert!(limited.results.is_empty());
        assert_eq!(limited.coverage.nodes.end, WindowEnd::Truncated);
        let semantic = limited.coverage.standard_semantic.unwrap();
        assert_eq!(semantic.count, 2);
        assert_eq!(semantic.end, WindowEnd::AtLimit);
        assert_eq!(limited.coverage.high_quality_semantic, None);

        let failed = search_hybrid_response(
            &graph,
            &make_custom_embed_queue(Arc::new(FailingEmbeddingProvider)),
            None,
            "wizard",
            &HybridSearchConfig {
                alpha: 1.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(failed.results.is_empty());
        assert_eq!(
            failed.outcomes.standard_semantic.status,
            SearchStageStatus::Failed
        );
        assert_eq!(failed.coverage.standard_semantic, None);
        assert_eq!(failed.coverage.fts, None);
    }

    #[tokio::test]
    async fn test_hybrid_empty_graph_returns_empty() {
        let tmp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(tmp.path()).unwrap();
        let queue = make_embed_queue();

        let config = HybridSearchConfig {
            rerank: false,
            ..Default::default()
        };

        let response = search_hybrid_response(&graph, &queue, None, "anything at all", &config)
            .await
            .unwrap();

        assert!(response.results.is_empty());
        assert_eq!(response.coverage.nodes.end, WindowEnd::Exhausted);
        for lane in [response.coverage.fts, response.coverage.standard_semantic] {
            let window = lane.unwrap();
            assert_eq!(window.count, 0);
            assert_eq!(window.end, WindowEnd::Exhausted);
        }
    }

    #[tokio::test]
    async fn structured_response_distinguishes_applied_skipped_and_unavailable_stages() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_queue_no_workers();
        let config = HybridSearchConfig {
            alpha: 0.5,
            rerank: true,
            ..Default::default()
        };

        let response = search_hybrid_response(&graph, &queue, None, "wizard", &config)
            .await
            .unwrap();

        assert!(!response.results.is_empty());
        assert_eq!(response.outcomes.fts.status, SearchStageStatus::Applied);
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert_eq!(
            response.outcomes.high_quality_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert_eq!(
            response.outcomes.reranking.status,
            SearchStageStatus::Unavailable
        );

        let fts_only = HybridSearchConfig {
            alpha: 0.0,
            rerank: false,
            ..Default::default()
        };
        let response = search_hybrid_response(&graph, &queue, None, "wizard", &fts_only)
            .await
            .unwrap();
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::IntentionallySkipped
        );
        assert_eq!(
            response.outcomes.high_quality_semantic.status,
            SearchStageStatus::IntentionallySkipped
        );
        assert_eq!(
            response.outcomes.reranking.status,
            SearchStageStatus::IntentionallySkipped
        );
    }

    #[tokio::test]
    async fn empty_and_punctuation_only_queries_skip_only_fts() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_embed_queue();
        let config = HybridSearchConfig {
            rerank: false,
            ..Default::default()
        };

        for query in ["", "?!?!!!"] {
            let response = search_hybrid_response(&graph, &queue, None, query, &config)
                .await
                .unwrap();

            assert_eq!(response.query, query);
            assert_eq!(
                response.outcomes.fts.status,
                SearchStageStatus::IntentionallySkipped
            );
            assert_eq!(
                response.outcomes.standard_semantic.status,
                SearchStageStatus::Applied
            );
            assert_eq!(
                response.outcomes.high_quality_semantic.status,
                SearchStageStatus::Unavailable
            );
            assert_eq!(
                response.outcomes.reranking.status,
                SearchStageStatus::IntentionallySkipped
            );
            assert!(
                response
                    .results
                    .iter()
                    .all(|result| result.sources.fts_rank.is_none())
            );
        }
    }

    #[tokio::test]
    async fn space_mismatch_retains_fts_results_and_reports_unavailable_lane() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_named_embed_queue(
            "other-embed",
            Arc::new(MockEmbeddingProvider("other-embed")),
        );
        let config = HybridSearchConfig {
            rerank: false,
            ..Default::default()
        };

        let response = search_hybrid_response(&graph, &queue, None, "wizard", &config)
            .await
            .unwrap();

        assert!(!response.results.is_empty());
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert!(
            response
                .results
                .iter()
                .all(|result| result.sources.fts_rank.is_some()
                    && result.sources.semantic_distance.is_none())
        );
    }

    #[tokio::test]
    async fn only_fts_sanitizes_the_original_query() {
        let (graph, _tmp) = make_graph_with_data();
        let embedding_queries = Arc::new(Mutex::new(Vec::new()));
        let reranking_queries = Arc::new(Mutex::new(Vec::new()));
        let queue = make_recording_queue(embedding_queries.clone(), reranking_queries.clone());
        let query = "wizard?!";

        let response = search_hybrid_response(
            &graph,
            &queue,
            None,
            query,
            &HybridSearchConfig {
                rerank: true,
                limit: 4,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(response.outcomes.fts.status, SearchStageStatus::Applied);
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Applied
        );
        assert_eq!(
            response.outcomes.reranking.status,
            SearchStageStatus::Applied
        );
        assert_eq!(*embedding_queries.lock().unwrap(), vec![query.to_string()]);
        assert_eq!(*reranking_queries.lock().unwrap(), vec![query.to_string()]);
        assert!(
            response.results.iter().any(|result| {
                result.sources.fts_rank.is_some() && result.node.name == "Gandalf"
            })
        );
    }

    #[tokio::test]
    async fn pre_cancelled_search_preserves_supersession() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_embed_queue();
        let cancellation = CancellationToken::new();
        cancellation.supersede();

        let error = search_hybrid_response_with_cancellation(
            &graph,
            &queue,
            None,
            "wizard",
            &HybridSearchConfig::default(),
            cancellation,
        )
        .await
        .unwrap_err();

        assert!(matches!(
            error.downcast_ref::<crate::queue::InferenceError>(),
            Some(crate::queue::InferenceError::Superseded)
        ));
    }

    #[tokio::test]
    async fn cancellation_during_embedding_terminates_search() {
        let (graph, _tmp) = make_graph_with_data();
        let cancellation = CancellationToken::new();
        let queue = make_custom_embed_queue(Arc::new(CancellingEmbeddingProvider {
            cancellation: cancellation.clone(),
        }));

        let error = search_hybrid_response_with_cancellation(
            &graph,
            &queue,
            None,
            "wizard",
            &HybridSearchConfig {
                rerank: false,
                ..Default::default()
            },
            cancellation,
        )
        .await
        .unwrap_err();

        assert!(matches!(
            error.downcast_ref::<crate::queue::InferenceError>(),
            Some(crate::queue::InferenceError::Cancelled)
        ));
    }

    #[tokio::test]
    async fn cancellation_during_reranking_terminates_search() {
        let (graph, _tmp) = make_graph_with_data();
        let cancellation = CancellationToken::new();
        let queue = make_cancelling_rerank_queue(cancellation.clone());

        let error = search_hybrid_response_with_cancellation(
            &graph,
            &queue,
            None,
            "wizard",
            &HybridSearchConfig {
                alpha: 0.0,
                rerank: true,
                ..Default::default()
            },
            cancellation,
        )
        .await
        .unwrap_err();

        assert!(matches!(
            error.downcast_ref::<crate::queue::InferenceError>(),
            Some(crate::queue::InferenceError::Cancelled)
        ));
    }

    #[tokio::test]
    async fn embedding_failure_retains_fts_results_and_reports_safe_outcome() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_custom_embed_queue(Arc::new(FailingEmbeddingProvider));
        let config = HybridSearchConfig {
            rerank: false,
            ..Default::default()
        };

        let response = search_hybrid_response(&graph, &queue, None, "wizard", &config)
            .await
            .unwrap();

        assert!(!response.results.is_empty());
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Failed
        );
        assert!(
            !response
                .outcomes
                .standard_semantic
                .diagnostic
                .as_deref()
                .unwrap()
                .contains("secret")
        );
    }

    #[tokio::test]
    async fn ann_failure_retains_fts_results_and_reports_failed_stage() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_custom_embed_queue(Arc::new(WrongDimensionEmbeddingProvider));
        let config = HybridSearchConfig {
            rerank: false,
            ..Default::default()
        };

        let response = search_hybrid_response(&graph, &queue, None, "wizard", &config)
            .await
            .unwrap();

        assert!(!response.results.is_empty());
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Failed
        );
        assert!(
            response
                .results
                .iter()
                .all(|result| result.sources.fts_rank.is_some())
        );
    }

    #[tokio::test]
    async fn rerank_failure_retains_rrf_results_and_reports_safe_outcome() {
        let (graph, _tmp) = make_graph_with_data();
        let queue = make_failing_rerank_queue();
        let config = HybridSearchConfig {
            alpha: 0.0,
            rerank: true,
            ..Default::default()
        };

        let response = search_hybrid_response(&graph, &queue, None, "wizard", &config)
            .await
            .unwrap();

        assert!(!response.results.is_empty());
        assert_eq!(
            response.outcomes.reranking.status,
            SearchStageStatus::Failed
        );
        assert!(
            !response
                .outcomes
                .reranking
                .diagnostic
                .as_deref()
                .unwrap()
                .contains("secret")
        );
        assert!(
            response
                .results
                .iter()
                .all(|result| result.sources.rerank_score.is_none())
        );
    }

    #[tokio::test]
    async fn malformed_rerank_variants_leave_the_complete_rrf_order_unchanged() {
        let (graph, _tmp) = make_graph_with_data();
        let query = "Gandalf OR Frodo OR Shire OR Minas";
        let baseline = search_hybrid_response(
            &graph,
            &make_queue_no_workers(),
            None,
            query,
            &HybridSearchConfig {
                alpha: 0.0,
                rerank: false,
                fts_limit: 20,
                limit: 4,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(baseline.results.len() >= 2);
        let expected: Vec<_> = baseline
            .results
            .iter()
            .map(|result| (result.node.id, result.score))
            .collect();

        for kind in [
            MalformedRerankKind::Empty,
            MalformedRerankKind::DuplicateIndex,
            MalformedRerankKind::OutOfBoundsIndex,
            MalformedRerankKind::NonFiniteScore,
        ] {
            let queue = make_custom_rerank_queue(Arc::new(MalformedRerankProvider { kind }));
            let response = search_hybrid_response(
                &graph,
                &queue,
                None,
                query,
                &HybridSearchConfig {
                    alpha: 0.0,
                    rerank: true,
                    fts_limit: 20,
                    limit: 4,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            assert_eq!(
                response.outcomes.reranking.status,
                SearchStageStatus::Failed,
                "unexpected outcome for {kind:?}"
            );
            assert_eq!(
                response
                    .results
                    .iter()
                    .map(|result| (result.node.id, result.score))
                    .collect::<Vec<_>>(),
                expected,
                "malformed {kind:?} response changed the RRF results"
            );
            assert!(
                response
                    .results
                    .iter()
                    .all(|result| result.sources.rerank_score.is_none())
            );
        }
    }

    #[test]
    fn test_search_sources_label() {
        let fts_only = SearchSources {
            fts_rank: Some(0),
            ..Default::default()
        };
        assert_eq!(fts_only.label(), "[FTS]");

        let sem_only = SearchSources {
            semantic_distance: Some(0.3),
            ..Default::default()
        };
        assert_eq!(sem_only.label(), "[SEM]");

        let both = SearchSources {
            fts_rank: Some(2),
            semantic_distance: Some(0.1),
            ..Default::default()
        };
        assert_eq!(both.label(), "[FTS+SEM]");

        let all_three = SearchSources {
            fts_rank: Some(0),
            semantic_distance: Some(0.05),
            rerank_score: Some(0.98),
            ..Default::default()
        };
        assert_eq!(all_three.label(), "[FTS+SEM+RR]");

        let all_four = SearchSources {
            fts_rank: Some(0),
            semantic_distance: Some(0.05),
            hq_semantic_distance: Some(0.03),
            rerank_score: Some(0.98),
        };
        assert_eq!(all_four.label(), "[FTS+SEM+HQ+RR]");

        let empty = SearchSources::default();
        assert_eq!(empty.label(), "[?]");
    }
}
