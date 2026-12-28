//! Internal staged hybrid-search implementation.
//!
//! Each retrieval lane produces the same ranked chunk-evidence shape and owns
//! its stage outcome. Fusion and node aggregation are pure transformations;
//! hydration performs graph reads; reranking owns document construction,
//! response validation, and score application. The coordinator at the bottom
//! only sequences those stages and assembles the public response.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{Context, Result};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::{
    ConnectedNode, GraphHit, GraphSearchEvidence, GraphSearchMode, HybridSearchConfig,
    MatchedChunk, NodeSearchResult, SearchCaller, SearchCoverage, SearchResponse, SearchSources,
    SearchStageOutcome, SearchStageOutcomes, SearchWindow, WindowEnd, fts5_sanitize,
};
use crate::error::{
    EmbeddingDimensionMismatch, EmbeddingLaneChanged, EmbeddingSpaceMismatch,
    UnidentifiedEmbeddingSpace,
};
use crate::ingest::EmbeddingTarget;
use crate::lemonade::RerankDocument;
use crate::queue::{CancellationToken, InferenceError, InferenceQueue, TimeoutClass};
use crate::types::{ChunkId, ObjectId};
use crate::{EmbeddingSpace, KnowledgeGraph};

const RRF_K: f32 = 60.0;

/// Score one zero-based rank without mixing native scores across lanes.
pub fn rank_contribution(weight: f32, rank: usize) -> f32 {
    weight / (RRF_K + rank as f32)
}

/// Borrowed search dependencies plus the normalized, operation-owned inputs.
pub(super) struct SearchRequest<'a> {
    graph: &'a KnowledgeGraph,
    queue: Option<&'a InferenceQueue>,
    hq_queue: Option<&'a InferenceQueue>,
    query: &'a str,
    config: NormalizedSearchConfig,
    cancellation: CancellationToken,
    caller: SearchCaller,
}

impl<'a> SearchRequest<'a> {
    pub(super) fn new(
        graph: &'a KnowledgeGraph,
        queue: &'a InferenceQueue,
        hq_queue: Option<&'a InferenceQueue>,
        query: &'a str,
        config: &HybridSearchConfig,
        cancellation: CancellationToken,
        caller: SearchCaller,
    ) -> Self {
        Self {
            graph,
            queue: Some(queue),
            hq_queue,
            query,
            config: NormalizedSearchConfig::from(config),
            cancellation,
            caller,
        }
    }

    fn check_cancelled(&self) -> Result<()> {
        self.cancellation.check_cancelled()?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct NormalizedSearchConfig {
    alpha: f32,
    fts_limit: usize,
    semantic_limit: usize,
    rerank: bool,
    limit: usize,
    hq_semantic_boost: f32,
}

impl From<&HybridSearchConfig> for NormalizedSearchConfig {
    fn from(config: &HybridSearchConfig) -> Self {
        Self {
            alpha: config.alpha.clamp(0.0, 1.0),
            fts_limit: config.fts_limit,
            semantic_limit: config.semantic_limit,
            rerank: config.rerank,
            limit: config.limit,
            hq_semantic_boost: config.hq_semantic_boost,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetrievalLane {
    Fts,
    StandardSemantic,
    HighQualitySemantic,
}

impl RetrievalLane {
    fn tag(self) -> &'static str {
        match self {
            Self::Fts => "FTS",
            Self::StandardSemantic => "SEM",
            Self::HighQualitySemantic => "HQ",
        }
    }

    fn contribution_weight(self, config: NormalizedSearchConfig) -> f32 {
        match self {
            Self::Fts => 1.0 - config.alpha,
            Self::StandardSemantic => config.alpha,
            Self::HighQualitySemantic => config.alpha * config.hq_semantic_boost,
        }
    }
}

/// A UUID can be reused between independent lane reads. Its handle cannot.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Candidate {
    id: ObjectId,
    handle: String,
}

/// One normalized ranked chunk candidate from any retrieval lane.
#[derive(Debug)]
struct RankedChunkEvidence {
    lane: RetrievalLane,
    rank: usize,
    chunk_id: ChunkId,
    owner: Candidate,
    content: String,
    fts_score: Option<f64>,
    distance: Option<f32>,
}

/// Complete output of one independently degradable retrieval stage.
struct RetrievalStageResult {
    lane: RetrievalLane,
    evidence: Vec<RankedChunkEvidence>,
    outcome: SearchStageOutcome,
    window: Option<SearchWindow>,
    blocked_by: Option<RetrievalBlock>,
}

/// A query can be unavailable even though its embedding lane is compatible.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RetrievalBlock {
    LaneUnavailable,
    AdmissionDenied,
}

pub fn admission_denied(error: &InferenceError) -> bool {
    matches!(
        error,
        InferenceError::FabricBusy
            | InferenceError::FabricUncertain
            | InferenceError::TimedOut {
                class: TimeoutClass::QueueWait
            }
    )
}

impl RetrievalStageResult {
    fn empty(lane: RetrievalLane, outcome: SearchStageOutcome) -> Self {
        Self {
            lane,
            evidence: Vec::new(),
            outcome,
            window: None,
            blocked_by: None,
        }
    }

    fn applied(lane: RetrievalLane, mut evidence: Vec<RankedChunkEvidence>, limit: usize) -> Self {
        let mut window = SearchWindow::take(&mut evidence, limit);
        if lane != RetrievalLane::Fts && window.count == limit {
            window.end = WindowEnd::AtLimit;
        }
        Self {
            lane,
            evidence,
            window: Some(window),
            outcome: SearchStageOutcome::applied(),
            blocked_by: None,
        }
    }

    fn unavailable_lane(lane: RetrievalLane, outcome: SearchStageOutcome) -> Self {
        Self {
            blocked_by: Some(RetrievalBlock::LaneUnavailable),
            ..Self::empty(lane, outcome)
        }
    }

    fn deferred(lane: RetrievalLane) -> Self {
        let mut result = Self::empty(
            lane,
            SearchStageOutcome::unavailable(
                "semantic inference is busy or unavailable; retained other search results",
            ),
        );
        result.blocked_by = Some(RetrievalBlock::AdmissionDenied);
        result
    }

    fn log_candidates(&self) {
        debug!(lane = self.lane.tag(), count = self.evidence.len(),
            status = ?self.outcome.status, "Retrieval stage complete");
    }
}

#[derive(Debug, Clone, Copy)]
enum SemanticLane {
    Standard,
    HighQuality,
}

impl SemanticLane {
    fn retrieval_lane(self) -> RetrievalLane {
        match self {
            Self::Standard => RetrievalLane::StandardSemantic,
            Self::HighQuality => RetrievalLane::HighQualitySemantic,
        }
    }

    fn queue<'a>(self, request: &'a SearchRequest<'_>) -> Option<&'a InferenceQueue> {
        match self {
            Self::Standard => request.queue,
            Self::HighQuality => request.hq_queue,
        }
    }

    fn target(self) -> EmbeddingTarget {
        match self {
            Self::Standard => EmbeddingTarget::Standard,
            Self::HighQuality => EmbeddingTarget::HighQuality,
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Standard => "standard semantic",
            Self::HighQuality => "HQ semantic",
        }
    }

    fn disabled_outcome(self) -> SearchStageOutcome {
        SearchStageOutcome::skipped(format!(
            "{} search disabled by FTS-only mode",
            self.display_name()
        ))
    }

    fn missing_lane_outcome(self) -> SearchStageOutcome {
        SearchStageOutcome::unavailable(format!(
            "{} search unavailable because no compatible embedding lane exists",
            self.display_name()
        ))
    }

    fn missing_worker_outcome(self) -> SearchStageOutcome {
        SearchStageOutcome::unavailable(format!(
            "{} search unavailable because no compatible embedding worker exists",
            self.display_name()
        ))
    }

    fn unknown_identity_outcome(self) -> SearchStageOutcome {
        SearchStageOutcome::unavailable(format!(
            "{} search unavailable because the active workers do not share a verified embedding space. Select a verified compatible model or use keyword search.",
            self.display_name()
        ))
    }

    fn incompatible_outcome(self, error: &anyhow::Error) -> SearchStageOutcome {
        if let Some(mismatch) = error.downcast_ref::<EmbeddingDimensionMismatch>() {
            return SearchStageOutcome::unavailable(format!(
                "{} search unavailable: {mismatch}",
                self.display_name()
            ));
        }
        let reason = if error.is::<UnidentifiedEmbeddingSpace>() {
            "stored vector provenance is unknown. Use keyword search until a verified model rebuilds this index."
        } else if error.is::<EmbeddingLaneChanged>() {
            "the index changed during inference. Retry the search."
        } else if error.is::<EmbeddingSpaceMismatch>() {
            "the embedding space is incompatible. Use keyword search until the selected model has finished indexing."
        } else {
            "its embedding space could not be verified. Check the active model and its availability."
        };
        SearchStageOutcome::unavailable(format!(
            "{} search unavailable: {reason}",
            self.display_name()
        ))
    }

    fn embedding_failed_outcome(self) -> SearchStageOutcome {
        SearchStageOutcome::failed(format!(
            "{} query embedding failed; other available results were retained",
            self.display_name()
        ))
    }

    fn retrieval_failed_outcome(self) -> SearchStageOutcome {
        SearchStageOutcome::failed(format!(
            "{} retrieval failed; other available results were retained",
            self.display_name()
        ))
    }
}

fn retrieve_fts(request: &SearchRequest<'_>) -> RetrievalStageResult {
    let lane = RetrievalLane::Fts;
    if request.config.alpha == 1.0 {
        debug!("FTS5 stage skipped (alpha = 1.0)");
        return RetrievalStageResult::empty(
            lane,
            SearchStageOutcome::skipped("FTS5 disabled by pure-semantic mode"),
        );
    }

    if request.queue.is_some() {
        debug!(
            query_bytes = request.query.len(),
            limit = request.config.fts_limit,
            "Running FTS5 search"
        );
    }
    fts_stage(request.graph, request.query, request.config.fts_limit).unwrap_or_else(|error| {
        warn!(%error, "FTS5 search failed; retaining other search paths");
        RetrievalStageResult::empty(
            lane,
            SearchStageOutcome::failed(
                "FTS5 retrieval failed; other available results were retained",
            ),
        )
    })
}

fn fts_stage(graph: &KnowledgeGraph, query: &str, limit: usize) -> Result<RetrievalStageResult> {
    let lane = RetrievalLane::Fts;
    let Some(fts_query) = fts5_sanitize(query) else {
        return Ok(RetrievalStageResult::empty(
            lane,
            SearchStageOutcome::skipped(
                "FTS5 skipped because the query contained no searchable terms",
            ),
        ));
    };
    // One extra row in SQLite's stable order distinguishes an exact fit
    // from a truncated prefix. It is removed before grouping or fusion.
    let rows = graph
        .storage
        .cited_fts(&fts_query, limit.saturating_add(1))?;
    Ok(RetrievalStageResult::applied(
        lane,
        rows.into_iter()
            .enumerate()
            .map(
                |(rank, (chunk_id, id, content, score, handle))| RankedChunkEvidence {
                    lane,
                    rank,
                    chunk_id,
                    owner: Candidate { id, handle },
                    content,
                    fts_score: Some(score),
                    distance: None,
                },
            )
            .collect(),
        limit,
    ))
}

/// The keyword tool ranks by first matching chunk, not total RRF per node.
/// Keep every match within its original four-chunks-per-requested-node pool.
pub fn search_fts_evidence(
    graph: &KnowledgeGraph,
    query: &str,
    limit: usize,
) -> Result<GraphSearchEvidence> {
    let chunk_limit = limit.saturating_mul(4);
    let fts = fts_stage(graph, query, chunk_limit).unwrap_or_else(|error| {
        warn!(%error, "FTS5 search failed");
        RetrievalStageResult::empty(
            RetrievalLane::Fts,
            SearchStageOutcome::failed("FTS search failed"),
        )
    });
    assemble_fts(graph, query, limit, fts)
}

fn assemble_fts(
    graph: &KnowledgeGraph,
    query: &str,
    limit: usize,
    fts: RetrievalStageResult,
) -> Result<GraphSearchEvidence> {
    let query_id = Uuid::new_v4();
    let mut groups = Vec::<(Candidate, Vec<MatchedChunk>)>::new();
    let mut positions = HashMap::new();
    for row in fts.evidence {
        let index = *positions.entry(row.owner.id).or_insert_with(|| {
            groups.push((row.owner, Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(MatchedChunk {
            id: row.chunk_id,
            token_count: crate::text::count_tokens(&row.content).max(1),
            content: row.content,
            score: None,
            fts_rank: Some(row.rank),
            fts_score: row.fts_score,
            semantic_rank: None,
            semantic_distance: None,
            hq_semantic_rank: None,
            hq_semantic_distance: None,
        });
    }
    let nodes = SearchWindow::take(&mut groups, limit);
    let mut hits = Vec::with_capacity(nodes.count);
    for (owner, chunks) in groups {
        if let Some((node, handle)) = graph
            .storage
            .cited_node(owner.id)
            .context("Node hydration failed")?
            && handle == owner.handle
        {
            hits.push(GraphHit::new(
                query_id,
                hits.len() + 1,
                node,
                handle,
                chunks,
            ));
        }
    }
    let disabled = SearchStageOutcome::skipped("disabled by keyword-only search");
    Ok(GraphSearchEvidence {
        query_id,
        query: query.to_string(),
        requested: GraphSearchMode::Fts,
        generation_slot_fallback: false,
        outcomes: SearchStageOutcomes {
            fts: fts.outcome,
            standard_semantic: disabled.clone(),
            high_quality_semantic: disabled.clone(),
            reranking: disabled,
        },
        coverage: SearchCoverage {
            fts: fts.window,
            standard_semantic: None,
            high_quality_semantic: None,
            nodes,
            missing_nodes: nodes.count - hits.len(),
        },
        hits,
    })
}

async fn retrieve_semantic(
    request: &SearchRequest<'_>,
    semantic_lane: SemanticLane,
) -> Result<RetrievalStageResult> {
    let lane = semantic_lane.retrieval_lane();
    if request.config.alpha == 0.0 {
        debug!(lane = semantic_lane.display_name(), "Semantic lane skipped");
        return Ok(RetrievalStageResult::empty(
            lane,
            semantic_lane.disabled_outcome(),
        ));
    }

    // Selection may have already excluded an incompatible provider. Report
    // the persisted cause rather than suggesting a worker is simply missing.
    let missing = |fallback| {
        let outcome = match request
            .graph
            .storage
            .stored_embedding_space(semantic_lane.target())
        {
            Err(error) => semantic_lane.incompatible_outcome(&error),
            Ok(_) => fallback,
        };
        RetrievalStageResult::unavailable_lane(lane, outcome)
    };
    let Some(queue) = semantic_lane.queue(request) else {
        return Ok(missing(semantic_lane.missing_lane_outcome()));
    };
    if !queue.has_embedding() {
        info!(
            lane = semantic_lane.display_name(),
            "Semantic lane has no embedding worker"
        );
        return Ok(missing(semantic_lane.missing_worker_outcome()));
    }

    let Some(space) = queue.embedding_space() else {
        return Ok(RetrievalStageResult::unavailable_lane(
            lane,
            semantic_lane.unknown_identity_outcome(),
        ));
    };
    // Job submission is eager; keep it inside the future so graph lane
    // identity and cancellation still gate even enqueueing the query.
    retrieve_semantic_with(request, semantic_lane, space, async {
        queue
            .submit_search_embedding(
                request.query,
                request.cancellation.clone(),
                match (request.caller, semantic_lane) {
                    (SearchCaller::User, SemanticLane::HighQuality) => {
                        SearchCaller::UserHighQuality
                    }
                    (caller, _) => caller,
                },
            )
            .await
    })
    .await
}

async fn retrieve_semantic_with(
    request: &SearchRequest<'_>,
    semantic_lane: SemanticLane,
    space: &EmbeddingSpace,
    embed: impl Future<Output = crate::queue::InferenceResult<Vec<f32>>>,
) -> Result<RetrievalStageResult> {
    let lane = semantic_lane.retrieval_lane();
    let access = match request
        .graph
        .storage
        .prepare_embedding_lane(semantic_lane.target(), space)
    {
        Ok(access) => access,
        Err(error) => {
            warn!(%error, lane = semantic_lane.display_name(), "Semantic lane disabled for this search");
            return Ok(RetrievalStageResult::unavailable_lane(
                lane,
                semantic_lane.incompatible_outcome(&error),
            ));
        }
    };

    request.check_cancelled()?;
    debug!(
        lane = semantic_lane.display_name(),
        "Embedding query for semantic ANN search"
    );
    let query_embedding = match embed.await {
        Ok(embedding) => embedding,
        Err(_error) if request.cancellation.is_cancelled() => {
            return Err(request.cancellation.error().into());
        }
        Err(
            crate::queue::InferenceError::CapabilityUnavailable { .. }
            | crate::queue::InferenceError::FabricBusy,
        ) if request.queue.is_none() => {
            return Ok(RetrievalStageResult::empty(
                lane,
                SearchStageOutcome::unavailable(
                    "standard semantic search requires a compatible resident embedding alongside chat; retained keyword results",
                ),
            ));
        }
        Err(InferenceError::CapabilityUnavailable { .. }) => {
            return Ok(RetrievalStageResult::empty(
                lane,
                SearchStageOutcome::unavailable(format!(
                    "{} query embedding unavailable; other available results were retained",
                    semantic_lane.display_name()
                )),
            ));
        }
        Err(error) if admission_denied(&error) => {
            debug!(%error, lane = semantic_lane.display_name(), "Semantic service unavailable");
            return Ok(RetrievalStageResult::deferred(lane));
        }
        Err(error) => {
            warn!(
                %error,
                lane = semantic_lane.display_name(),
                "Query embedding failed; retaining other search paths"
            );
            return Ok(RetrievalStageResult::empty(
                lane,
                semantic_lane.embedding_failed_outcome(),
            ));
        }
    };

    request.check_cancelled()?;
    debug!(
        lane = semantic_lane.display_name(),
        limit = request.config.semantic_limit,
        "Running semantic ANN search"
    );
    let results = match request.graph.storage.cited_embedding_lane(
        &access,
        &query_embedding,
        request.config.semantic_limit,
    ) {
        Ok(results) => results,
        Err(_error) if request.cancellation.is_cancelled() => {
            return Err(request.cancellation.error().into());
        }
        Err(error) => {
            warn!(
                %error,
                lane = semantic_lane.display_name(),
                "Semantic ANN search failed; retaining other search paths"
            );
            return Ok(
                if error.is::<EmbeddingDimensionMismatch>()
                    || error.is::<EmbeddingLaneChanged>()
                    || error.is::<EmbeddingSpaceMismatch>()
                    || error.is::<UnidentifiedEmbeddingSpace>()
                {
                    RetrievalStageResult::unavailable_lane(
                        lane,
                        semantic_lane.incompatible_outcome(&error),
                    )
                } else {
                    RetrievalStageResult::empty(lane, semantic_lane.retrieval_failed_outcome())
                },
            );
        }
    };

    Ok(RetrievalStageResult::applied(
        lane,
        results
            .into_iter()
            .enumerate()
            .map(
                |(rank, (chunk_id, id, content, distance, handle))| RankedChunkEvidence {
                    lane,
                    rank,
                    chunk_id,
                    owner: Candidate { id, handle },
                    content,
                    fts_score: None,
                    distance: Some(distance),
                },
            )
            .collect(),
        request.config.semantic_limit,
    ))
}

/// Per-chunk state after all retrieval contributions have been fused.
struct ChunkMerge {
    owner: Candidate,
    chunk_id: ChunkId,
    content: String,
    rrf_score: f32,
    fts_score: Option<f64>,
    semantic_rank: Option<usize>,
    hq_semantic_rank: Option<usize>,
    fts_rank: Option<usize>,
    semantic_distance: Option<f32>,
    hq_semantic_distance: Option<f32>,
}

impl ChunkMerge {
    fn from_evidence(evidence: &RankedChunkEvidence) -> Self {
        Self {
            owner: evidence.owner.clone(),
            chunk_id: evidence.chunk_id,
            content: evidence.content.clone(),
            rrf_score: 0.0,
            fts_score: None,
            semantic_rank: None,
            hq_semantic_rank: None,
            fts_rank: None,
            semantic_distance: None,
            hq_semantic_distance: None,
        }
    }

    fn merge(&mut self, evidence: &RankedChunkEvidence, contribution: f32) {
        self.rrf_score += contribution;
        match evidence.lane {
            RetrievalLane::Fts => {
                self.fts_rank = Some(evidence.rank);
                self.fts_score = evidence.fts_score;
            }
            RetrievalLane::StandardSemantic => {
                self.semantic_rank = Some(evidence.rank);
                self.semantic_distance = evidence.distance;
            }
            RetrievalLane::HighQualitySemantic => {
                self.hq_semantic_rank = Some(evidence.rank);
                self.hq_semantic_distance = evidence.distance;
            }
        }
    }
}

/// Merge every ranked lane through one RRF insertion implementation.
fn fuse_ranked_evidence(
    stages: [&RetrievalStageResult; 3],
    config: NormalizedSearchConfig,
) -> Vec<ChunkMerge> {
    // Reads can straddle an edit that preserves the chunk UUID. Fuse only
    // the same owner and exact text; equal-score revisions keep lane order.
    let mut positions = HashMap::new();
    let mut fused = Vec::new();

    for stage in stages {
        let weight = stage.lane.contribution_weight(config);
        for evidence in &stage.evidence {
            let contribution = rank_contribution(weight, evidence.rank);
            let key = (
                evidence.chunk_id,
                &evidence.owner,
                evidence.content.as_str(),
            );
            let index = *positions.entry(key).or_insert_with(|| {
                fused.push(ChunkMerge::from_evidence(evidence));
                fused.len() - 1
            });
            fused[index].merge(evidence, contribution);
        }
    }

    fused.sort_by(|left, right| {
        descending_score(left.rrf_score, right.rrf_score)
            .then_with(|| left.chunk_id.0.cmp(&right.chunk_id.0))
    });
    fused
}

/// Per-node accumulator produced by grouping chunk-level RRF scores.
#[derive(Default)]
struct NodeAccumulator {
    total_score: f32,
    best_fts_rank: Option<usize>,
    best_semantic_distance: Option<f32>,
    best_hq_semantic_distance: Option<f32>,
    matching_chunk_count: usize,
    matched_chunks: Vec<MatchedChunk>,
}

fn aggregate_nodes(fused_chunks: Vec<ChunkMerge>) -> Vec<(Candidate, NodeAccumulator)> {
    let mut nodes: HashMap<Candidate, NodeAccumulator> = HashMap::new();

    for chunk in fused_chunks {
        let accumulator = nodes.entry(chunk.owner).or_default();
        accumulator.total_score += chunk.rrf_score;
        accumulator.matching_chunk_count += 1;
        accumulator.matched_chunks.push(MatchedChunk {
            id: chunk.chunk_id,
            token_count: crate::text::count_tokens(&chunk.content).max(1),
            content: chunk.content,
            score: Some(chunk.rrf_score),
            fts_rank: chunk.fts_rank,
            fts_score: chunk.fts_score,
            semantic_rank: chunk.semantic_rank,
            hq_semantic_rank: chunk.hq_semantic_rank,
            semantic_distance: chunk.semantic_distance,
            hq_semantic_distance: chunk.hq_semantic_distance,
        });
        if let Some(rank) = chunk.fts_rank {
            accumulator.best_fts_rank = Some(
                accumulator
                    .best_fts_rank
                    .map_or(rank, |previous| previous.min(rank)),
            );
        }
        if let Some(distance) = chunk.semantic_distance {
            accumulator.best_semantic_distance = Some(
                accumulator
                    .best_semantic_distance
                    .map_or(distance, |previous| previous.min(distance)),
            );
        }
        if let Some(distance) = chunk.hq_semantic_distance {
            accumulator.best_hq_semantic_distance = Some(
                accumulator
                    .best_hq_semantic_distance
                    .map_or(distance, |previous| previous.min(distance)),
            );
        }
    }

    let mut ranked: Vec<_> = nodes.into_iter().collect();
    ranked.sort_by(|left, right| {
        descending_score(left.1.total_score, right.1.total_score)
            .then_with(|| left.0.id.0.cmp(&right.0.id.0))
            .then_with(|| left.0.handle.cmp(&right.0.handle))
    });
    ranked
}

/// Convert ranked node accumulators into complete public results using graph reads only.
fn hydrate_nodes(
    graph: &KnowledgeGraph,
    ranked_nodes: Vec<(Candidate, NodeAccumulator)>,
) -> Result<Vec<NodeSearchResult>> {
    let mut results = Vec::with_capacity(ranked_nodes.len());

    for (owner, accumulator) in ranked_nodes {
        let object_id = owner.id;
        let chunks = graph.get_text_chunks(object_id)?;
        let edges = graph.get_relationships(object_id)?;
        // Check after the UUID-based reads so replacement during hydration
        // cannot attach the new record's chunks or edges to the old evidence.
        let (node, handle) = match graph.storage.cited_node(object_id)? {
            Some((node, handle)) if handle == owner.handle => (node, handle),
            _ => {
                warn!(
                    id = %object_id,
                    "Winning node disappeared or was replaced during hydration; skipping"
                );
                continue;
            }
        };

        let mut connected_node_names = HashMap::new();
        for edge in &edges {
            let other_id = if edge.from == object_id {
                edge.to
            } else {
                edge.from
            };
            if connected_node_names.contains_key(&other_id) {
                continue;
            }
            match graph.get_object(other_id)? {
                Some(other) => {
                    connected_node_names.insert(
                        other_id,
                        ConnectedNode {
                            name: other.name,
                            object_type: other.object_type,
                        },
                    );
                }
                None => {
                    warn!(
                        id = %other_id,
                        "Edge endpoint node not found; omitting connected-node summary"
                    );
                }
            }
        }

        results.push(NodeSearchResult {
            node,
            handle,
            chunks,
            matched_chunks: accumulator.matched_chunks,
            edges,
            connected_node_names,
            score: accumulator.total_score,
            sources: SearchSources {
                fts_rank: accumulator.best_fts_rank,
                semantic_distance: accumulator.best_semantic_distance,
                hq_semantic_distance: accumulator.best_hq_semantic_distance,
                rerank_score: None,
            },
        });
    }

    debug!(nodes = results.len(), "Search hydration complete");
    Ok(results)
}

struct RerankStageResult {
    results: Vec<NodeSearchResult>,
    outcome: SearchStageOutcome,
}

async fn rerank_nodes(
    request: &SearchRequest<'_>,
    mut results: Vec<NodeSearchResult>,
    service_unavailable: bool,
) -> Result<RerankStageResult> {
    if !request.config.rerank {
        return Ok(RerankStageResult {
            results,
            outcome: SearchStageOutcome::skipped("reranking disabled by configuration"),
        });
    }
    if results.is_empty() {
        return Ok(RerankStageResult {
            results,
            outcome: SearchStageOutcome::skipped(
                "reranking skipped because retrieval returned no nodes",
            ),
        });
    }
    let Some(queue) = request.queue.filter(|queue| queue.has_reranking()) else {
        info!(
            "Reranking was requested but no reranking worker is registered; retaining RRF scores"
        );
        return Ok(RerankStageResult {
            results,
            outcome: SearchStageOutcome::unavailable(
                "reranking unavailable; reciprocal-rank scores were retained",
            ),
        });
    };

    if service_unavailable {
        return Ok(rerank_deferred(results));
    }
    request.check_cancelled()?;
    let documents = build_rerank_documents(&results);
    debug!(documents = documents.len(), "Submitting rerank candidates");
    let ranked = match queue
        .submit_search_rerank(
            request.query,
            documents,
            Some(results.len()),
            request.cancellation.clone(),
            request.caller,
        )
        .await
    {
        Ok(ranked) => ranked,
        Err(_error) if request.cancellation.is_cancelled() => {
            return Err(request.cancellation.error().into());
        }
        Err(error)
            if admission_denied(&error)
                || matches!(error, InferenceError::CapabilityUnavailable { .. }) =>
        {
            debug!(%error, "Reranking service unavailable");
            return Ok(rerank_deferred(results));
        }
        Err(error) => {
            warn!(%error, "Reranking failed; retaining RRF scores");
            return Ok(RerankStageResult {
                results,
                outcome: SearchStageOutcome::failed(
                    "reranking failed; reciprocal-rank scores were retained",
                ),
            });
        }
    };

    if let Err(reason) = apply_rerank_scores(&mut results, &ranked) {
        warn!(
            reason,
            "Reranking response was invalid; retaining RRF scores"
        );
        return Ok(RerankStageResult {
            results,
            outcome: SearchStageOutcome::failed(
                "reranking returned an invalid response; reciprocal-rank scores were retained",
            ),
        });
    }

    debug!(results = results.len(), "Reranking complete");
    Ok(RerankStageResult {
        results,
        outcome: SearchStageOutcome::applied(),
    })
}

fn rerank_deferred(results: Vec<NodeSearchResult>) -> RerankStageResult {
    RerankStageResult {
        results,
        outcome: SearchStageOutcome::unavailable(
            "reranking is busy or unavailable; reciprocal-rank scores were retained",
        ),
    }
}

fn build_rerank_documents(results: &[NodeSearchResult]) -> Vec<String> {
    results
        .iter()
        .map(|result| {
            let edge_lines = result
                .edges
                .iter()
                .filter_map(|edge| {
                    let from_name = if edge.from == result.node.id {
                        result.node.name.clone()
                    } else {
                        result.connected_node_names.get(&edge.from)?.name.clone()
                    };
                    let to_name = if edge.to == result.node.id {
                        result.node.name.clone()
                    } else {
                        result.connected_node_names.get(&edge.to)?.name.clone()
                    };
                    Some(edge.evidence(&from_name, &to_name))
                })
                .flatten()
                .collect();
            let mut document = result.node.search_document(edge_lines).text;
            if !result.matched_chunks.is_empty() {
                document.push_str("\nMatched content:");
                for chunk in &result.matched_chunks {
                    document.push('\n');
                    document.push_str(&chunk.content);
                }
            }
            document
        })
        .collect()
}

fn apply_rerank_scores(
    results: &mut [NodeSearchResult],
    ranked: &[RerankDocument],
) -> std::result::Result<(), &'static str> {
    if ranked.len() != results.len() {
        return Err("reranker returned an incomplete result set");
    }

    let mut scores = vec![None; results.len()];
    for document in ranked {
        if document.index >= results.len() {
            return Err("reranker returned an out-of-bounds index");
        }
        if !document.score.is_finite() {
            return Err("reranker returned a non-finite score");
        }
        if scores[document.index].replace(document.score).is_some() {
            return Err("reranker returned a duplicate index");
        }
    }

    for (result, score) in results.iter_mut().zip(scores) {
        let score = score.expect("validated reranking response covers every result");
        result.sources.rerank_score = Some(score);
        result.score = score;
    }
    results.sort_by(|left, right| {
        descending_score(left.score, right.score).then_with(|| left.node.id.0.cmp(&right.node.id.0))
    });
    Ok(())
}

fn descending_score(left: f32, right: f32) -> Ordering {
    right.partial_cmp(&left).unwrap_or(Ordering::Equal)
}

fn log_fused_chunks(chunks: &[ChunkMerge]) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let mut buffer = format!("── HYBRID FUSION ({} unique chunks) ──\n", chunks.len());
    for chunk in chunks {
        let _ = writeln!(
            buffer,
            "  chunk={} obj={} score={:.6} fts_rank={:?} sem_dist={:?} hq_dist={:?}",
            chunk.chunk_id,
            chunk.owner.id,
            chunk.rrf_score,
            chunk.fts_rank,
            chunk.semantic_distance,
            chunk.hq_semantic_distance
        );
    }
    debug!("{buffer}");
}

fn log_aggregated_nodes(nodes: &[(Candidate, NodeAccumulator)], limit: usize) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let mut buffer = format!(
        "── HYBRID NODE AGGREGATION ({} nodes, limit {limit}) ──\n",
        nodes.len()
    );
    for (owner, accumulator) in nodes {
        let object_id = owner.id;
        let _ = writeln!(
            buffer,
            "  obj={object_id} score={:.6} chunks={} fts_rank={:?} sem_dist={:?} hq_dist={:?}",
            accumulator.total_score,
            accumulator.matching_chunk_count,
            accumulator.best_fts_rank,
            accumulator.best_semantic_distance,
            accumulator.best_hq_semantic_distance
        );
    }
    debug!("{buffer}");
}

pub(super) async fn execute(request: SearchRequest<'_>) -> Result<SearchResponse> {
    request.check_cancelled()?;

    let fts = retrieve_fts(&request);
    let standard = retrieve_semantic(&request, SemanticLane::Standard).await?;
    // A conflicting reservation (including an awaiting agent's own chat)
    // must not incur a fresh queue deadline for every remaining stage.
    let high_quality = match (request.hq_queue, standard.blocked_by) {
        (Some(_), Some(RetrievalBlock::AdmissionDenied)) => {
            RetrievalStageResult::deferred(RetrievalLane::HighQualitySemantic)
        }
        (Some(_), Some(RetrievalBlock::LaneUnavailable)) => RetrievalStageResult::empty(
            RetrievalLane::HighQualitySemantic,
            SearchStageOutcome::unavailable(
                "HQ semantic search requires a compatible standard embedding lane",
            ),
        ),
        _ => retrieve_semantic(&request, SemanticLane::HighQuality).await?,
    };
    assemble(request, fts, standard, high_quality).await
}

/// The native tool supplies exactly one resident-only standard query. There
/// is no reference to a general queue: no legacy fallback, HQ or rerank I/O.
#[cfg(target_os = "linux")]
pub(crate) async fn execute_native_awaited(
    graph: &KnowledgeGraph,
    query: &str,
    config: &HybridSearchConfig,
    cancellation: CancellationToken,
    standard: Option<(
        &EmbeddingSpace,
        impl Future<Output = crate::queue::InferenceResult<Vec<f32>>>,
    )>,
) -> Result<SearchResponse> {
    let request = SearchRequest {
        graph,
        queue: None,
        hq_queue: None,
        query,
        config: NormalizedSearchConfig::from(config),
        cancellation,
        caller: SearchCaller::Unbound,
    };
    request.check_cancelled()?;
    let fts = retrieve_fts(&request);
    let lane = SemanticLane::Standard;
    let standard = if request.config.alpha == 0.0 {
        RetrievalStageResult::empty(lane.retrieval_lane(), lane.disabled_outcome())
    } else if let Some((space, embed)) = standard {
        retrieve_semantic_with(&request, lane, space, embed).await?
    } else {
        RetrievalStageResult::empty(lane.retrieval_lane(), lane.missing_lane_outcome())
    };
    let lane = SemanticLane::HighQuality;
    let hq = retrieve_semantic(&request, lane).await?;
    assemble(request, fts, standard, hq).await
}

async fn assemble(
    request: SearchRequest<'_>,
    fts: RetrievalStageResult,
    standard: RetrievalStageResult,
    high_quality: RetrievalStageResult,
) -> Result<SearchResponse> {
    if request.queue.is_some() {
        fts.log_candidates();
        standard.log_candidates();
        high_quality.log_candidates();
    }

    request.check_cancelled()?;
    let fused = fuse_ranked_evidence([&fts, &standard, &high_quality], request.config);
    if request.queue.is_some() {
        log_fused_chunks(&fused);
    }
    let mut ranked_nodes = aggregate_nodes(fused);
    let nodes = SearchWindow::take(&mut ranked_nodes, request.config.limit);
    log_aggregated_nodes(&ranked_nodes, request.config.limit);

    request.check_cancelled()?;
    let hydrated = hydrate_nodes(request.graph, ranked_nodes)?;

    request.check_cancelled()?;
    let reranked = rerank_nodes(
        &request,
        hydrated,
        standard.blocked_by == Some(RetrievalBlock::AdmissionDenied)
            || high_quality.blocked_by == Some(RetrievalBlock::AdmissionDenied),
    )
    .await?;
    request.check_cancelled()?;

    debug!(
        results = reranked.results.len(),
        "Returning staged hybrid-search response"
    );
    Ok(SearchResponse {
        query: request.query.to_string(),
        coverage: SearchCoverage {
            fts: fts.window,
            standard_semantic: standard.window,
            high_quality_semantic: high_quality.window,
            nodes,
            missing_nodes: nodes.count - reranked.results.len(),
        },
        results: reranked.results,
        outcomes: SearchStageOutcomes {
            fts: fts.outcome,
            standard_semantic: standard.outcome,
            high_quality_semantic: high_quality.outcome,
            reranking: reranked.outcome,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ObjectBuilder;
    use tempfile::TempDir;

    fn evidence(
        lane: RetrievalLane,
        rank: usize,
        chunk_id: ChunkId,
        object_id: ObjectId,
        distance: Option<f32>,
    ) -> RankedChunkEvidence {
        RankedChunkEvidence {
            lane,
            rank,
            chunk_id,
            owner: Candidate {
                id: object_id,
                handle: "fixture:node".into(),
            },
            content: format!("content-{chunk_id}"),
            fts_score: (lane == RetrievalLane::Fts).then_some(-1.5),
            distance,
        }
    }

    #[tokio::test]
    async fn fusion_keeps_each_lane_with_the_chunk_text_it_retrieved() -> Result<()> {
        use crate::{ChunkType, TextChunk, queue::InferenceQueueBuilder};

        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        let node = ObjectBuilder::location("Harbor".into()).add_to_graph(&graph)?;
        let mut chunk = TextChunk::new(node, "Oldtown".into(), ChunkType::UserNote);
        let space = EmbeddingSpace::fixture("standard", 768);
        let vector = vec![1.0; 768];
        graph.storage.upsert_chunk(chunk.clone())?;
        graph.upsert_chunk_embedding(&space, chunk.id, &vector)?;

        let queue = InferenceQueueBuilder::new().build();
        let request = SearchRequest::new(
            &graph,
            &queue,
            None,
            "Oldtown",
            &HybridSearchConfig::default(),
            CancellationToken::new(),
            SearchCaller::Unbound,
        );
        let fts = retrieve_fts(&request);
        // Run the edit inside the embedding future: after FTS, before ANN.
        let standard = retrieve_semantic_with(&request, SemanticLane::Standard, &space, async {
            chunk.content = "Newtown".into();
            graph.storage.upsert_chunk(chunk.clone()).unwrap();
            graph
                .upsert_chunk_embedding(&space, chunk.id, &vector)
                .unwrap();
            Ok(vector)
        })
        .await?;
        let hq = retrieve_semantic(&request, SemanticLane::HighQuality).await?;
        let response = assemble(request, fts, standard, hq).await?;
        let hit = &response.results[0];
        assert_eq!(hit.matched_chunks.len(), 2);
        let matched = |text| {
            hit.matched_chunks
                .iter()
                .find(|c| c.content == text)
                .unwrap()
        };
        let old = matched("Oldtown");
        let new = matched("Newtown");
        assert_eq!((old.id, new.id), (chunk.id, chunk.id));
        assert_eq!((old.fts_rank, old.semantic_rank), (Some(0), None));
        assert!(old.fts_score.is_some() && old.semantic_distance.is_none());
        assert_eq!((new.fts_rank, new.semantic_rank), (None, Some(0)));
        assert!(new.fts_score.is_none() && new.semantic_distance.is_some());
        assert_eq!(hit.score, 1.0 / RRF_K);
        Ok(())
    }

    #[test]
    fn fusion_merges_lane_evidence_once_before_node_aggregation() {
        let shared_node = ObjectId::new_v4();
        let other_node = ObjectId::new_v4();
        let shared_chunk = ChunkId::new_v4();
        let other_chunk = ChunkId::new_v4();
        let fts = RetrievalStageResult::applied(
            RetrievalLane::Fts,
            vec![
                evidence(RetrievalLane::Fts, 0, shared_chunk, shared_node, None),
                evidence(RetrievalLane::Fts, 1, other_chunk, other_node, None),
            ],
            20,
        );
        let standard = RetrievalStageResult::applied(
            RetrievalLane::StandardSemantic,
            vec![evidence(
                RetrievalLane::StandardSemantic,
                1,
                shared_chunk,
                shared_node,
                Some(0.2),
            )],
            20,
        );
        let high_quality = RetrievalStageResult::applied(
            RetrievalLane::HighQualitySemantic,
            vec![evidence(
                RetrievalLane::HighQualitySemantic,
                2,
                shared_chunk,
                shared_node,
                Some(0.1),
            )],
            20,
        );
        let config = NormalizedSearchConfig {
            alpha: 0.5,
            fts_limit: 20,
            semantic_limit: 20,
            rerank: false,
            limit: 3,
            hq_semantic_boost: 3.0,
        };

        let fused = fuse_ranked_evidence([&fts, &standard, &high_quality], config);
        assert_eq!(fused.len(), 2);
        let shared = fused
            .iter()
            .find(|chunk| chunk.chunk_id == shared_chunk)
            .unwrap();
        let expected = 0.5 / RRF_K + 0.5 / (RRF_K + 1.0) + 1.5 / (RRF_K + 2.0);
        assert!((shared.rrf_score - expected).abs() < f32::EPSILON);
        assert_eq!(shared.fts_rank, Some(0));
        assert_eq!(shared.semantic_distance, Some(0.2));
        assert_eq!(shared.hq_semantic_distance, Some(0.1));

        let nodes = aggregate_nodes(fused);
        assert_eq!(nodes[0].0.id, shared_node);
        assert_eq!(nodes[0].1.matched_chunks.len(), 1);
        let matched = &nodes[0].1.matched_chunks[0];
        assert_eq!(matched.fts_score, Some(-1.5));
        assert_eq!(matched.semantic_rank, Some(1));
        assert_eq!(matched.hq_semantic_rank, Some(2));
    }

    #[test]
    fn equal_scores_use_stable_identifier_tie_breakers() {
        let low_object = ObjectId::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let high_object = ObjectId::parse_str("00000000-0000-0000-0000-000000000002").unwrap();
        let low_chunk = ChunkId::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let high_chunk = ChunkId::parse_str("00000000-0000-0000-0000-000000000002").unwrap();
        let fts = RetrievalStageResult::applied(
            RetrievalLane::Fts,
            vec![evidence(
                RetrievalLane::Fts,
                0,
                high_chunk,
                high_object,
                None,
            )],
            20,
        );
        let standard = RetrievalStageResult::applied(
            RetrievalLane::StandardSemantic,
            vec![evidence(
                RetrievalLane::StandardSemantic,
                0,
                low_chunk,
                low_object,
                Some(0.1),
            )],
            20,
        );
        let high_quality =
            RetrievalStageResult::applied(RetrievalLane::HighQualitySemantic, Vec::new(), 20);
        let config = NormalizedSearchConfig {
            alpha: 0.5,
            fts_limit: 20,
            semantic_limit: 20,
            rerank: false,
            limit: 3,
            hq_semantic_boost: 3.0,
        };

        let fused = fuse_ranked_evidence([&fts, &standard, &high_quality], config);
        assert_eq!(
            fused.iter().map(|chunk| chunk.chunk_id).collect::<Vec<_>>(),
            vec![low_chunk, high_chunk]
        );
        let nodes = aggregate_nodes(fused);
        assert_eq!(
            nodes.iter().map(|(owner, _)| owner.id).collect::<Vec<_>>(),
            vec![low_object, high_object]
        );
    }

    #[test]
    fn equal_rerank_scores_use_stable_node_identifier_tie_breaker() {
        let temp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let first = ObjectBuilder::character("First".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let second = ObjectBuilder::character("Second".to_string())
            .add_to_graph(&graph)
            .unwrap();
        let candidate = |id| Candidate {
            id,
            handle: graph
                .citation_handle(graph.world_id().unwrap(), id)
                .unwrap()
                .unwrap(),
        };
        let ranked = vec![
            (
                candidate(second),
                NodeAccumulator {
                    total_score: 1.0,
                    ..Default::default()
                },
            ),
            (
                candidate(first),
                NodeAccumulator {
                    total_score: 1.0,
                    ..Default::default()
                },
            ),
        ];
        let mut results = hydrate_nodes(&graph, ranked).unwrap();
        let scores = vec![
            RerankDocument {
                index: 1,
                score: 0.5,
                document: None,
            },
            RerankDocument {
                index: 0,
                score: 0.5,
                document: None,
            },
        ];

        apply_rerank_scores(&mut results, &scores).unwrap();
        let mut expected = vec![first, second];
        expected.sort_by_key(|row| row.0);
        assert_eq!(
            results
                .iter()
                .map(|result| result.node.id)
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn keyword_final_rank_excludes_vanished_winners_but_keeps_lane_rank() -> Result<()> {
        let temp = TempDir::new()?;
        let graph = KnowledgeGraph::new(temp.path())?;
        for name in ["North", "South"] {
            let id = ObjectBuilder::location(name.into()).add_to_graph(&graph)?;
            graph.add_text_chunk(id, "Harbor".into(), crate::ChunkType::UserNote)?;
        }
        let fts = fts_stage(&graph, "Harbor", 8)?;
        let survivor = fts.evidence[1].owner.id;
        let replaced = graph.get_object(fts.evidence[0].owner.id)?.unwrap();
        graph.delete_object(replaced.id)?;
        graph.add_object(replaced)?;
        let result = assemble_fts(&graph, "Harbor", 2, fts)?;
        assert_eq!(result.coverage.nodes.count, 2);
        assert_eq!(result.coverage.missing_nodes, 1);
        assert_eq!(result.hits.len(), 1);
        let hit = &result.hits[0];
        assert_eq!(hit.id, survivor);
        assert_eq!(hit.matched_chunks[0].fts_rank, Some(1));
        assert_eq!(hit.rank, 1);
        Ok(())
    }

    #[tokio::test]
    async fn ranked_search_keeps_incarnations_separate_across_embedding_and_hydration() -> Result<()>
    {
        use crate::{ChunkType, TextChunk, queue::InferenceQueueBuilder};

        for replace_before_ann in [false, true] {
            let temp = TempDir::new()?;
            let graph = KnowledgeGraph::new(temp.path())?;
            let node = ObjectBuilder::location("Harbor".into()).build();
            graph.add_object(node.clone())?;
            let chunk = TextChunk::new(node.id, "Harbor".into(), ChunkType::UserNote);
            let space = EmbeddingSpace::fixture("standard", 768);
            let vector = vec![1.0; 768];
            let index = || -> Result<()> {
                graph.storage.upsert_chunk(chunk.clone())?;
                graph.upsert_chunk_embedding(&space, chunk.id, &vector)
            };
            let replace = || -> Result<()> {
                graph.delete_object(node.id)?;
                graph.add_object(node.clone())?;
                index()
            };
            index()?;
            let queue = InferenceQueueBuilder::new().build();
            let request = SearchRequest::new(
                &graph,
                &queue,
                None,
                "Harbor",
                &HybridSearchConfig::default(),
                CancellationToken::new(),
                SearchCaller::Unbound,
            );
            let fts = retrieve_fts(&request);
            let standard =
                retrieve_semantic_with(&request, SemanticLane::Standard, &space, async {
                    if replace_before_ann {
                        replace().unwrap();
                    }
                    Ok(vector.clone())
                })
                .await?;
            let hq = retrieve_semantic(&request, SemanticLane::HighQuality).await?;
            if !replace_before_ann {
                replace()?;
            }
            let response = assemble(request, fts, standard, hq).await?;
            assert_eq!(response.coverage.fts.unwrap().count, 1);
            assert_eq!(response.coverage.standard_semantic.unwrap().count, 1);
            assert_eq!(response.coverage.missing_nodes, 1);
            assert_eq!(response.results.len(), usize::from(replace_before_ann));
            if replace_before_ann {
                let hit = &response.results[0];
                assert_eq!(hit.handle, "location:harbor-2");
                assert_eq!(hit.matched_chunks.len(), 1);
                assert_eq!(hit.matched_chunks[0].semantic_rank, Some(0));
                assert_eq!(hit.matched_chunks[0].fts_rank, None);
                assert_eq!(hit.score, 0.5 / RRF_K);
            }
        }
        Ok(())
    }

    #[test]
    fn hydration_skips_a_node_deleted_after_retrieval() {
        let temp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let ranked = vec![(
            Candidate {
                id: ObjectId::new_v4(),
                handle: "missing:node".into(),
            },
            NodeAccumulator {
                total_score: 1.0,
                ..Default::default()
            },
        )];

        assert!(hydrate_nodes(&graph, ranked).unwrap().is_empty());
    }
}
