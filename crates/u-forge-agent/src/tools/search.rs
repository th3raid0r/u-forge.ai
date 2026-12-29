use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use u_forge_core::search::{
    GraphSearchEvidence, GraphSearchMode, GraphSearchRequest, HybridSearchConfig, NodeSearchResult,
    SearchCaller, SearchResponse, SearchStageOutcomes, SearchStageStatus,
};
use u_forge_core::{
    KnowledgeGraph,
    queue::{CancellationToken, InferenceQueue},
    types::ChunkId,
};

use super::{ReadFormat, ToolError, validation};
use crate::budget::Progress;

impl ReadFormat {
    fn citation(self, handle: &str) -> String {
        match self {
            Self::Ordinary => format!(" [cite: {handle}]"),
            Self::Script => String::new(),
        }
    }
}

/// Include the existing binding so the model can choose the corresponding
/// rules when the same object label appears in several namespaces.
fn append_binding(output: &mut String, binding: Option<&str>) {
    if let Some(name) = binding {
        output.push_str(&format!("  Schema binding: {name:?}\n"));
    }
}

/// Format a single [`NodeSearchResult`] into LLM-readable text.
fn format_node_result(result: &NodeSearchResult, index: usize, format: ReadFormat) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "[{}] {} ({}) [id: {}]{} — score: {:.4} {}\n",
        index + 1,
        result.node.name,
        result.node.object_type,
        result.node.id,
        format.citation(&result.handle),
        result.score,
        result.sources.label()
    ));
    append_binding(&mut s, result.node.schema_name.as_deref());
    if let Some(desc) = result.node.get_property("description") {
        s.push_str(&format!("  Description: {desc}\n"));
    }
    let tags: Vec<&str> = result
        .node
        .get_json_property("tags")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    if !tags.is_empty() {
        s.push_str(&format!("  Tags: {}\n", tags.join(", ")));
    }
    if let Some(chunk) = result.matched_chunks.first() {
        append_evidence(&mut s, chunk.id, &chunk.content);
    } else if let Some(chunk) = result.chunks.first() {
        append_evidence(&mut s, chunk.id, &chunk.content);
    }
    s
}

/// Keep the complete best match. The request fitter evicts older history;
/// truncating here could drop the very field the tool was asked to retrieve.
pub(crate) fn append_evidence(output: &mut String, id: ChunkId, content: &str) {
    output.push_str(&format!("  Chunk: {id}\n  Matched content: {content}\n"));
}

// ── FtsSearchTool ─────────────────────────────────────────────────────────────

/// Arguments for [`FtsSearchTool`].
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FtsSearchArgs {
    pub query: String,
    /// Default: saved count.
    pub limit: Option<usize>,
}

/// full-text keyword search over the knowledge graph (SQLite FTS5).
///
/// Fast, exact keyword matching. Good for specific names, terms, and phrases.
/// Results are grouped by node and returned with matching text snippets.
#[derive(Clone)]
pub struct FtsSearchTool {
    graph: Arc<KnowledgeGraph>,
    settings: HybridSearchConfig,
    format: ReadFormat,
}

impl FtsSearchTool {
    pub fn new(graph: Arc<KnowledgeGraph>) -> Self {
        Self {
            graph,
            settings: HybridSearchConfig::default(),
            format: ReadFormat::Ordinary,
        }
    }

    pub(crate) fn for_script(mut self) -> Self {
        self.format = ReadFormat::Script;
        self
    }

    /// The same validated keyword read as the ordinary tool, before display.
    pub fn evidence(&self, raw: serde_json::Value) -> Result<GraphSearchEvidence, ToolError> {
        let args: FtsSearchArgs = validation::decode(Self::NAME, raw)?;
        let request = self.settings.words(args.limit);
        let response = request.run_words(&self.graph, &args.query, &CancellationToken::new())?;
        if response.outcomes.fts.status == SearchStageStatus::IntentionallySkipped {
            return Err(ToolError::Input(
                "Query contains no searchable terms after removing punctuation.".to_string(),
            ));
        }
        Ok(response.into_evidence(request.requested, false))
    }
}

impl FtsSearchTool {
    pub(crate) const NAME: &'static str = validation::FTS_NAME;

    pub async fn call(&self, raw: serde_json::Value) -> Result<String, ToolError> {
        self.search(raw)
    }
}

impl FtsSearchTool {
    pub(crate) fn search(&self, raw: serde_json::Value) -> Result<String, ToolError> {
        self.search_for_turn(raw, None)
    }

    pub(crate) fn search_for_turn(
        &self,
        raw: serde_json::Value,
        progress: Option<&Progress>,
    ) -> Result<String, ToolError> {
        let response = self.evidence(raw)?;
        if response.outcomes.fts.status == SearchStageStatus::Failed {
            return Err(ToolError::Diagnostic("FTS search failed".to_string()));
        }
        let query = &response.query;
        let count = response.hits.len();
        if count == 0 {
            return Ok(format!("FTS search found no results for \"{query}\"."));
        }

        let mut output = format!("FTS search results for \"{query}\" ({count} nodes):\n\n");
        for hit in response.hits {
            if let Some(progress) = progress {
                progress.search_hit(
                    hit.id,
                    &hit.name,
                    &hit.object_type,
                    hit.schema_name.as_deref(),
                    hit.matched_chunks
                        .first()
                        .map(|chunk| (chunk.id, &chunk.content)),
                );
            }
            output.push_str(&format!(
                "[{}] {} ({}) [id: {}]{}\n",
                hit.rank,
                hit.name,
                hit.object_type,
                hit.id,
                self.format.citation(&hit.handle)
            ));
            append_binding(&mut output, hit.schema_name.as_deref());
            if let Some(chunk) = hit.matched_chunks.first() {
                append_evidence(&mut output, chunk.id, &chunk.content);
            }
            output.push('\n');
        }
        Ok(output)
    }
}

// ── Ranked search adapter ─────────────────────────────────────────────────────

/// Shared dependencies and parent-token ownership for ranked search tools.
#[derive(Clone)]
struct RankedSearchContext {
    graph: Arc<KnowledgeGraph>,
    queue: Arc<InferenceQueue>,
    hq_queue: Option<Arc<InferenceQueue>>,
    cancellation: CancellationToken,
    settings: HybridSearchConfig,
    progress: Option<Progress>,
}

impl RankedSearchContext {
    fn new(graph: Arc<KnowledgeGraph>, queue: Arc<InferenceQueue>) -> Self {
        Self {
            graph,
            queue,
            hq_queue: None,
            cancellation: CancellationToken::new(),
            settings: HybridSearchConfig::default(),
            progress: None,
        }
    }

    fn with_hq_queue(mut self, hq_queue: Option<Arc<InferenceQueue>>) -> Self {
        self.hq_queue = hq_queue;
        self
    }
}

impl crate::GraphAgent {
    pub(crate) fn fts_search(&self) -> FtsSearchTool {
        FtsSearchTool {
            graph: self.graph.clone(),
            settings: self.search_config,
            format: ReadFormat::Ordinary,
        }
    }

    fn ranked_search_context(&self) -> RankedSearchContext {
        RankedSearchContext {
            graph: self.graph.clone(),
            queue: self.queue.clone(),
            hq_queue: self.hq_queue.clone(),
            settings: self.search_config,
            cancellation: CancellationToken::new(),
            progress: None,
        }
    }

    pub(crate) fn hybrid_search(&self) -> HybridSearchTool {
        HybridSearchTool {
            context: self.ranked_search_context(),
            format: ReadFormat::Ordinary,
        }
    }

    pub(crate) fn semantic_search(&self) -> SemanticSearchTool {
        SemanticSearchTool {
            context: self.ranked_search_context(),
            format: ReadFormat::Ordinary,
        }
    }
}

struct RankedSearchRequest<'a> {
    context: &'a RankedSearchContext,
    query: String,
    request: GraphSearchRequest,
}

impl RankedSearchRequest<'_> {
    async fn retrieve(&self) -> anyhow::Result<SearchResponse> {
        self.request
            .run(
                &self.context.graph,
                &self.context.queue,
                self.context.hq_queue.as_deref(),
                &self.query,
                self.context.cancellation.clone(),
                SearchCaller::Unbound,
            )
            .await
    }

    async fn evidence(self) -> anyhow::Result<GraphSearchEvidence> {
        Ok(self
            .retrieve()
            .await?
            .into_evidence(self.request.requested, false))
    }

    async fn execute(self, format: ReadFormat) -> Result<String, ToolError> {
        let (label, tool) = match self.request.requested {
            GraphSearchMode::Semantic => ("Semantic", validation::SEMANTIC_NAME),
            GraphSearchMode::Hybrid { .. } => ("Hybrid", validation::HYBRID_NAME),
            GraphSearchMode::Fts => unreachable!("keyword display is synchronous"),
        };
        let response = self.retrieve().await.map_err(|error| {
            tracing::error!(tool, %error, "ranked search tool failed");
            ToolError::Diagnostic(format!("{label} search failed: {error:#}"))
        })?;
        if let Some(progress) = &self.context.progress {
            for hit in &response.results {
                let node = &hit.node;
                let chunk = hit
                    .matched_chunks
                    .first()
                    .map(|chunk| (chunk.id, &chunk.content))
                    .or_else(|| hit.chunks.first().map(|chunk| (chunk.id, &chunk.content)));
                progress.search_hit(
                    node.id,
                    &node.name,
                    &node.object_type,
                    node.schema_name.as_deref(),
                    chunk,
                );
                if let Some(description) = node.get_property("description") {
                    progress.fact((node.id, "description", description));
                }
                if let Some(tags) = node
                    .get_json_property("tags")
                    .and_then(|value| value.as_array())
                {
                    for tag in tags.iter().filter_map(|value| value.as_str()) {
                        progress.fact((node.id, "tag", tag));
                    }
                }
            }
        }
        let fallback = !response.results.is_empty()
            && self
                .request
                .used_words_after_empty_meaning(&response.outcomes);
        let mut display = format_search_response(
            label,
            &response.query,
            response.results,
            &response.outcomes,
            format,
        )?;
        if fallback {
            display.push_str("No meaning matches; showing keyword matches.\n");
        }
        Ok(display)
    }
}

// ── SemanticSearchTool ────────────────────────────────────────────────────────

/// Arguments for [`SemanticSearchTool`].
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticSearchArgs {
    pub query: String,
    /// Default: saved count.
    pub limit: Option<usize>,
}

/// embedding-based semantic search over the knowledge graph.
///
/// Embeds the query then runs ANN search over stored chunk vectors.
/// Finds conceptually related content even when keywords don't match.
/// Requires an embedding-capable [`InferenceQueue`].
#[derive(Clone)]
pub struct SemanticSearchTool {
    context: RankedSearchContext,
    format: ReadFormat,
}

impl SemanticSearchTool {
    pub(crate) fn observe(mut self, progress: Option<Progress>) -> Self {
        self.context.progress = progress;
        self
    }

    pub fn new(graph: Arc<KnowledgeGraph>, queue: Arc<InferenceQueue>) -> Self {
        Self {
            context: RankedSearchContext::new(graph, queue),
            format: ReadFormat::Ordinary,
        }
    }

    pub(crate) fn for_script(mut self) -> Self {
        self.format = ReadFormat::Script;
        self
    }

    pub fn with_hq_queue(mut self, hq_queue: Option<Arc<InferenceQueue>>) -> Self {
        self.context = self.context.with_hq_queue(hq_queue);
        self
    }

    pub(crate) fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
        self.context.cancellation = cancellation;
        self
    }

    fn request(&self, raw: serde_json::Value) -> Result<RankedSearchRequest<'_>, ToolError> {
        let args: SemanticSearchArgs = validation::decode(Self::NAME, raw)?;
        Ok(RankedSearchRequest {
            context: &self.context,
            query: args.query,
            request: self.context.settings.meaning(args.limit),
        })
    }

    /// Validated search without display formatting. Parent interruption remains
    /// a typed inference error, not an empty result or a reduced stage.
    pub async fn evidence(&self, raw: serde_json::Value) -> anyhow::Result<GraphSearchEvidence> {
        self.request(raw)?.evidence().await
    }
}

impl SemanticSearchTool {
    pub(crate) const NAME: &'static str = validation::SEMANTIC_NAME;

    pub async fn call(&self, raw: serde_json::Value) -> Result<String, ToolError> {
        self.request(raw)?.execute(self.format).await
    }
}

// ── HybridSearchTool ──────────────────────────────────────────────────────────

/// Arguments for [`HybridSearchTool`].
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HybridSearchArgs {
    pub query: String,
    /// Default: saved count.
    pub limit: Option<usize>,
    /// Saved weight: keyword (0) to semantic (1).
    pub alpha: Option<f32>,
    /// Default: saved setting.
    pub rerank: Option<bool>,
}

/// hybrid search combining FTS5, semantic ANN, and optional reranking.
///
/// Returns fully hydrated node results including description, tags,
/// relationships, and content. Best general-purpose search tool.
#[derive(Clone)]
pub struct HybridSearchTool {
    context: RankedSearchContext,
    format: ReadFormat,
}

impl HybridSearchTool {
    pub(crate) fn observe(mut self, progress: Option<Progress>) -> Self {
        self.context.progress = progress;
        self
    }

    pub fn new(graph: Arc<KnowledgeGraph>, queue: Arc<InferenceQueue>) -> Self {
        Self {
            context: RankedSearchContext::new(graph, queue),
            format: ReadFormat::Ordinary,
        }
    }

    pub(crate) fn for_script(mut self) -> Self {
        self.format = ReadFormat::Script;
        self
    }

    pub fn with_hq_queue(mut self, hq_queue: Option<Arc<InferenceQueue>>) -> Self {
        self.context = self.context.with_hq_queue(hq_queue);
        self
    }

    pub(crate) fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
        self.context.cancellation = cancellation;
        self
    }

    fn request(&self, raw: serde_json::Value) -> Result<RankedSearchRequest<'_>, ToolError> {
        let args: HybridSearchArgs = validation::decode(Self::NAME, raw)?;
        Ok(RankedSearchRequest {
            context: &self.context,
            query: args.query,
            request: self
                .context
                .settings
                .best_match(args.limit, args.alpha, args.rerank),
        })
    }

    /// Validated search without display formatting. Parent interruption remains
    /// a typed inference error, not an empty result or a reduced stage.
    pub async fn evidence(&self, raw: serde_json::Value) -> anyhow::Result<GraphSearchEvidence> {
        self.request(raw)?.evidence().await
    }
}

impl HybridSearchTool {
    pub(crate) const NAME: &'static str = validation::HYBRID_NAME;

    pub async fn call(&self, raw: serde_json::Value) -> Result<String, ToolError> {
        self.request(raw)?.execute(self.format).await
    }
}

fn search_stage_diagnostics(outcomes: &SearchStageOutcomes) -> Vec<String> {
    [
        ("FTS", &outcomes.fts),
        ("standard semantic", &outcomes.standard_semantic),
        ("HQ semantic", &outcomes.high_quality_semantic),
        ("reranking", &outcomes.reranking),
    ]
    .into_iter()
    .filter(|(_, outcome)| {
        matches!(
            outcome.status,
            SearchStageStatus::Unavailable | SearchStageStatus::Failed
        )
    })
    .map(|(label, outcome)| {
        format!(
            "{label}: {}",
            outcome
                .diagnostic
                .as_deref()
                .unwrap_or("could not complete")
        )
    })
    .collect()
}

pub(crate) fn format_search_response(
    label: &str,
    query: &str,
    results: Vec<NodeSearchResult>,
    outcomes: &SearchStageOutcomes,
    format: ReadFormat,
) -> Result<String, ToolError> {
    let diagnostics = search_stage_diagnostics(outcomes);
    let semantic_applied = outcomes.standard_semantic.status == SearchStageStatus::Applied
        || outcomes.high_quality_semantic.status == SearchStageStatus::Applied;
    if results.is_empty() {
        let mut output = if label == "Semantic" && !semantic_applied {
            format!("Semantic search is unavailable for \"{query}\".")
        } else {
            format!("{label} search found no results for \"{query}\".")
        };
        if !diagnostics.is_empty() {
            output.push_str(" Reasons: ");
            output.push_str(&diagnostics.join("; "));
            output.push('.');
        }
        if label == "Semantic" && !semantic_applied {
            output.push_str(
                " Try keyword search. If the embedding space is incompatible or unidentified, rebuild the semantic index from Settings.",
            );
        } else {
            output.push_str(" Try rephrasing the query or verify that graph content is indexed.");
        }
        return Ok(output);
    }

    let mut output = format!(
        "{label} search results for \"{query}\" ({} nodes):\n\n",
        results.len()
    );
    for (index, result) in results.iter().enumerate() {
        output.push_str(&format_node_result(result, index, format));
        output.push('\n');
    }
    if !diagnostics.is_empty() {
        output.push_str("Search completed with reduced capabilities: ");
        output.push_str(&diagnostics.join("; "));
        output.push('\n');
    }
    Ok(output)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod script;

#[cfg(all(test, target_os = "linux"))]
mod owned;

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;
    use tempfile::TempDir;
    use u_forge_core::{
        ChunkType, ObjectBuilder,
        queue::{InferenceError, InferenceQueueBuilder},
        search::WindowEnd,
    };

    #[tokio::test]
    async fn ordinary_hits_keep_each_echo_with_its_own_handle_and_cue() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
        let mut expected = Vec::new();
        for (cue, suffix) in [("Iron gate", ""), ("Salt pier", "-2")] {
            let id = ObjectBuilder::custom("place".into(), "Echo [North]".into())
                .with_description(cue.into())
                .add_to_graph(&graph)?;
            expected.push((format!("[id: {id}] [cite: place:echo-north{suffix}]"), cue));
        }
        graph.refresh_search(&CancellationToken::new())?;
        let (queue, _) = crate::tests::counting_embedding_queue();
        u_forge_core::ingest::embed_all_chunks(
            &graph,
            &queue,
            u_forge_core::EmbeddingTarget::Standard,
        )
        .await?;
        let fts = FtsSearchTool::new(graph.clone());
        let hybrid = HybridSearchTool::new(graph.clone(), queue.clone());
        let semantic = SemanticSearchTool::new(graph, queue);
        let args = json!({"query":"Echo\n\nNorth"});
        for text in [
            fts.call(args.clone()).await?,
            hybrid.call(args.clone()).await?,
            semantic.call(args.clone()).await?,
        ] {
            assert!(
                text.contains(" search results for \"Echo\n\nNorth\" (2 nodes):\n\n"),
                "{text}"
            );
            for (header, cue) in &expected {
                assert!(
                    text.split("\n\n")
                        .any(|block| block.contains(header) && block.contains(cue)),
                    "{text}"
                );
            }
        }
        for text in [
            fts.for_script().call(args.clone()).await?,
            hybrid.for_script().call(args.clone()).await?,
            semantic.for_script().call(args).await?,
        ] {
            assert!(
                text.contains(" search results for \"Echo\n\nNorth\" (2 nodes):\n\n"),
                "{text}"
            );
            assert!(
                text.contains("[id: ") && !text.contains("[cite: "),
                "{text}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn keyword_evidence_distinguishes_limits_empty_and_query_errors() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let graph = Arc::new(KnowledgeGraph::new(tmp.path())?);
        for text in ["salt", "iron"] {
            let id = ObjectBuilder::location("Echo [North]".into()).add_to_graph(&graph)?;
            graph.add_text_chunk(id, format!("pier {text}"), ChunkType::UserNote)?;
        }
        let tool = FtsSearchTool::new(graph.clone());
        let args = json!({"query":"pier?", "limit":1});
        let result = tool.evidence(args.clone())?;
        assert_eq!(result.coverage.nodes.end, WindowEnd::Truncated);
        assert_eq!(result.coverage.fts.unwrap().end, WindowEnd::Exhausted);
        assert_eq!(
            result.coverage.fts.unwrap().limit,
            HybridSearchConfig::default().fts_limit
        );
        let hit = &result.hits[0];
        let chunk = &hit.matched_chunks[0];
        assert!(hit.rrf_score.is_some() && chunk.fts_score.is_some());
        assert_eq!(chunk.fts_rank, Some(0));
        assert_eq!(
            tool.call(args).await?,
            format!(
                "FTS search results for \"pier?\" (1 nodes):\n\n[1] Echo [North] (location) [id: {}] [cite: {}]\n  Chunk: {}\n  Matched content: {}\n\n",
                hit.id, hit.handle, chunk.id, chunk.content
            )
        );
        let empty = tool.evidence(json!({"query":"absent"}))?;
        assert!(empty.hits.is_empty());
        assert_eq!(empty.outcomes.fts.status, SearchStageStatus::Applied);
        assert_eq!(empty.coverage.fts.unwrap().count, 0);
        assert!(matches!(
            tool.evidence(json!({"query":"??"})),
            Err(ToolError::Input(_))
        ));
        // A bare FTS5 operator reaches SQLite but isn't a valid expression.
        let invalid = json!({"query":"OR"});
        let failed = tool.evidence(invalid.clone())?;
        assert_eq!(failed.query, "OR");
        assert_eq!(failed.outcomes.fts.status, SearchStageStatus::Failed);
        assert!(failed.coverage.fts.is_none());
        assert!(matches!(
            tool.call(invalid.clone()).await,
            Err(ToolError::Diagnostic(_))
        ));
        let hybrid = HybridSearchTool::new(graph, Arc::new(InferenceQueueBuilder::new().build()));
        let failed = hybrid.evidence(invalid).await?;
        assert!(failed.hits.is_empty());
        assert_eq!(failed.outcomes.fts.status, SearchStageStatus::Failed);
        assert!(failed.coverage.fts.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_semantics_do_not_substitute_keywords_for_semantic_only()
    -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let graph = Arc::new(KnowledgeGraph::new(tmp.path())?);
        let node = ObjectBuilder::location("Echo [North]".into()).add_to_graph(&graph)?;
        graph.add_text_chunk(node, "pier salt".into(), ChunkType::UserNote)?;
        let queue = Arc::new(InferenceQueueBuilder::new().build());
        let semantic = SemanticSearchTool::new(graph.clone(), queue.clone());
        let args = json!({"query":"pier"});
        let unavailable = semantic.evidence(args.clone()).await?;
        assert!(unavailable.hits.is_empty());
        assert!(!unavailable.generation_slot_fallback);
        assert_eq!(
            unavailable.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert_eq!(
            unavailable.outcomes.fts.status,
            SearchStageStatus::IntentionallySkipped
        );
        let token = CancellationToken::new();
        let hybrid = HybridSearchTool::new(graph, queue).with_cancellation(token.clone());
        let second = hybrid.evidence(args.clone()).await?;
        assert_eq!(unavailable.requested, GraphSearchMode::Semantic);
        assert_eq!(
            second.requested,
            GraphSearchMode::Hybrid {
                alpha: 0.5,
                rerank: true
            }
        );
        assert_ne!(unavailable.query_id, second.query_id);
        assert!(!second.generation_slot_fallback);
        assert_eq!(second.outcomes.fts.status, SearchStageStatus::Applied);
        assert_eq!(
            second.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert_eq!(second.hits[0].id, node);
        assert!(second.hits[0].matched_chunks[0].semantic_distance.is_none());
        let display = semantic.call(args.clone()).await?;
        assert!(
            display.starts_with("Semantic search is unavailable"),
            "{display}"
        );
        token.cancel();
        let error = hybrid.evidence(args).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<InferenceError>(),
            Some(InferenceError::Cancelled)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn saved_full_meaning_weight_falls_back_only_for_implicit_best_match()
    -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
        let id = ObjectBuilder::location("Beacon Point".into()).add_to_graph(&graph)?;
        graph.add_text_chunk(
            id,
            "The lighthouse keeper has vanished.".into(),
            ChunkType::UserNote,
        )?;
        let mut agent = crate::GraphAgent::graph_only(graph)?;
        agent.set_search_config(HybridSearchConfig {
            alpha: 1.0,
            fts_limit: 15,
            limit: 2,
            ..Default::default()
        });
        let query = json!({"query":"lighthouse"});
        let (queue, _) = crate::tests::counting_embedding_queue();
        for (agent, status) in [
            (agent.clone(), SearchStageStatus::Unavailable),
            (
                agent.with_graph_queues(queue, None),
                SearchStageStatus::Applied,
            ),
        ] {
            let best = agent.hybrid_search().evidence(query.clone()).await?;
            assert_eq!(best.hits[0].id, id);
            assert_eq!(best.coverage.fts.unwrap().limit, 15);
            assert_eq!(best.coverage.nodes.limit, 2);
            assert_eq!(best.coverage.nodes.count, 1);
            assert_eq!(best.outcomes.standard_semantic.status, status);
            let window = best.coverage.standard_semantic;
            if status == SearchStageStatus::Applied {
                let empty = window.unwrap();
                assert_eq!((empty.count, empty.end), (0, WindowEnd::Exhausted));
                let text = agent.hybrid_search().call(query.clone()).await?;
                assert!(text.contains("showing keyword matches"), "{text}");
            } else {
                assert_eq!(window, None);
            }
            for only in [
                agent.semantic_search().evidence(query.clone()).await?,
                agent
                    .hybrid_search()
                    .evidence(json!({"query":"lighthouse","alpha":1}))
                    .await?,
            ] {
                assert!(only.hits.is_empty());
                assert!(only.coverage.fts.is_none());
                assert_eq!(only.coverage.standard_semantic, window);
            }
        }
        Ok(())
    }

    #[test]
    fn ranked_search_modes_preserve_saved_candidates_and_explicit_overrides() {
        let settings = HybridSearchConfig {
            alpha: 0.8,
            rerank: true,
            fts_limit: 15,
            semantic_limit: 35,
            limit: 6,
            hq_semantic_boost: 2.5,
        };
        assert_eq!(settings.best_match(None, None, None).config, settings);
        assert_eq!(
            settings.meaning(Some(7)).config,
            HybridSearchConfig {
                alpha: 1.0,
                rerank: false,
                limit: 7,
                ..settings
            }
        );
        assert_eq!(
            settings.best_match(Some(4), Some(2.0), Some(false)).config,
            HybridSearchConfig {
                alpha: 1.0,
                rerank: false,
                limit: 4,
                ..settings
            }
        );
    }
}
