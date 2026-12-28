use std::sync::Arc;

use rig::tool::{Tool, ToolContext};
use schemars::JsonSchema;
use serde::Deserialize;
use u_forge_core::search::{
    GraphSearchEvidence, GraphSearchMode, HybridSearchConfig, NodeSearchResult, SearchResponse,
    SearchStageOutcomes, SearchStageStatus, search_fts_evidence,
    search_hybrid_response_with_cancellation,
};
use u_forge_core::{
    KnowledgeGraph,
    queue::{CancellationToken, InferenceQueue},
    types::ChunkId,
};

use super::{ReadFormat, ToolError, validation};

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
    /// Default 5.
    pub limit: Option<usize>,
}

/// Rig tool: full-text keyword search over the knowledge graph (SQLite FTS5).
///
/// Fast, exact keyword matching. Good for specific names, terms, and phrases.
/// Results are grouped by node and returned with matching text snippets.
#[derive(Clone)]
pub struct FtsSearchTool {
    graph: Arc<KnowledgeGraph>,
    format: ReadFormat,
}

impl FtsSearchTool {
    pub fn new(graph: Arc<KnowledgeGraph>) -> Self {
        Self {
            graph,
            format: ReadFormat::Ordinary,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
    pub(crate) fn for_script(mut self) -> Self {
        self.format = ReadFormat::Script;
        self
    }

    /// The same validated keyword read as the ordinary tool, before display.
    pub fn evidence(&self, raw: serde_json::Value) -> Result<GraphSearchEvidence, ToolError> {
        let args: FtsSearchArgs = validation::decode(Self::NAME, raw)?;
        let response = search_fts_evidence(&self.graph, &args.query, args.limit.unwrap_or(5))?;
        if response.outcomes.fts.status == SearchStageStatus::IntentionallySkipped {
            return Err(ToolError::Input(
                "Query contains no searchable terms after removing punctuation.".to_string(),
            ));
        }
        Ok(response)
    }
}

impl Tool for FtsSearchTool {
    const NAME: &'static str = validation::FTS_NAME;

    type Error = ToolError;
    type Args = serde_json::Value;
    type Output = String;

    fn map_error(&self, error: Self::Error) -> rig::tool::ToolExecutionError {
        error.into_rig()
    }

    fn description(&self) -> String {
        validation::find(Self::NAME)
            .expect("FTS tool is present in the catalog")
            .description
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        validation::find(Self::NAME)
            .expect("FTS tool is present in the catalog")
            .parameters()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        raw: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        self.search(raw)
    }
}

impl FtsSearchTool {
    pub(crate) fn search(&self, raw: serde_json::Value) -> Result<String, ToolError> {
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
    generation_reserved: bool,
}

impl RankedSearchContext {
    fn new(graph: Arc<KnowledgeGraph>, queue: Arc<InferenceQueue>) -> Self {
        Self {
            graph,
            queue,
            hq_queue: None,
            cancellation: CancellationToken::new(),
            generation_reserved: false,
        }
    }

    fn with_hq_queue(mut self, hq_queue: Option<Arc<InferenceQueue>>) -> Self {
        self.hq_queue = hq_queue;
        self
    }

    fn during_generation(mut self, cancellation: CancellationToken) -> Self {
        self.generation_reserved = true;
        self.cancellation = cancellation;
        self
    }
}

/// Intentional protocol differences between semantic-only and hybrid tools.
enum RankedSearchMode {
    Semantic {
        limit: usize,
    },
    Hybrid {
        limit: usize,
        alpha: f32,
        rerank: bool,
    },
}

impl RankedSearchMode {
    fn label(&self) -> &'static str {
        match self {
            Self::Semantic { .. } => "Semantic",
            Self::Hybrid { .. } => "Hybrid",
        }
    }

    fn tool_name(&self) -> &'static str {
        match self {
            Self::Semantic { .. } => validation::SEMANTIC_NAME,
            Self::Hybrid { .. } => validation::HYBRID_NAME,
        }
    }

    fn config(&self) -> HybridSearchConfig {
        match *self {
            Self::Semantic { limit } => HybridSearchConfig {
                alpha: 1.0,
                semantic_limit: limit.saturating_mul(4),
                rerank: false,
                limit,
                ..HybridSearchConfig::default()
            },
            Self::Hybrid {
                limit,
                alpha,
                rerank,
            } => HybridSearchConfig {
                limit,
                alpha: alpha.clamp(0.0, 1.0),
                rerank,
                ..HybridSearchConfig::default()
            },
        }
    }
}

struct RankedSearchRequest<'a> {
    context: &'a RankedSearchContext,
    query: String,
    mode: RankedSearchMode,
}

impl RankedSearchRequest<'_> {
    fn label(&self) -> &'static str {
        if self.context.generation_reserved {
            "FTS (keyword-only fallback: chat holds the serving slot; semantic and rerank not run)"
        } else {
            self.mode.label()
        }
    }

    async fn retrieve(&self) -> anyhow::Result<SearchResponse> {
        let mut config = self.mode.config();
        if self.context.generation_reserved {
            // Never wait on our own grant or force a model load from a tool.
            config.alpha = 0.0;
            config.rerank = false;
        }
        search_hybrid_response_with_cancellation(
            &self.context.graph,
            &self.context.queue,
            self.context.hq_queue.as_deref(),
            &self.query,
            &config,
            self.context.cancellation.clone(),
        )
        .await
    }

    async fn evidence(self) -> anyhow::Result<GraphSearchEvidence> {
        let requested = match self.mode {
            RankedSearchMode::Semantic { .. } => GraphSearchMode::Semantic,
            RankedSearchMode::Hybrid { alpha, rerank, .. } => {
                GraphSearchMode::Hybrid { alpha, rerank }
            }
        };
        Ok(self
            .retrieve()
            .await?
            .into_evidence(requested, self.context.generation_reserved))
    }

    async fn execute(self, format: ReadFormat) -> Result<String, ToolError> {
        let label = self.label();
        let response = self.retrieve().await.map_err(|error| {
            tracing::error!(tool = self.mode.tool_name(), %error, "ranked search tool failed");
            ToolError::Diagnostic(format!("{label} search failed: {error:#}"))
        })?;
        format_search_response(
            label,
            &response.query,
            response.results,
            &response.outcomes,
            format,
        )
    }
}

// ── SemanticSearchTool ────────────────────────────────────────────────────────

/// Arguments for [`SemanticSearchTool`].
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticSearchArgs {
    pub query: String,
    /// Default 5.
    pub limit: Option<usize>,
}

/// Rig tool: embedding-based semantic search over the knowledge graph.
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
    pub fn new(graph: Arc<KnowledgeGraph>, queue: Arc<InferenceQueue>) -> Self {
        Self {
            context: RankedSearchContext::new(graph, queue),
            format: ReadFormat::Ordinary,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
    pub(crate) fn for_script(mut self) -> Self {
        self.format = ReadFormat::Script;
        self
    }

    pub fn with_hq_queue(mut self, hq_queue: Option<Arc<InferenceQueue>>) -> Self {
        self.context = self.context.with_hq_queue(hq_queue);
        self
    }

    pub(crate) fn during_generation(mut self, cancellation: CancellationToken) -> Self {
        self.context = self.context.during_generation(cancellation);
        self
    }

    fn request(&self, raw: serde_json::Value) -> Result<RankedSearchRequest<'_>, ToolError> {
        let args: SemanticSearchArgs = validation::decode(Self::NAME, raw)?;
        Ok(RankedSearchRequest {
            context: &self.context,
            query: args.query,
            mode: RankedSearchMode::Semantic {
                limit: args.limit.unwrap_or(5),
            },
        })
    }

    /// Validated search without display formatting. Parent interruption remains
    /// a typed inference error, not an empty result or a reduced stage.
    pub async fn evidence(&self, raw: serde_json::Value) -> anyhow::Result<GraphSearchEvidence> {
        self.request(raw)?.evidence().await
    }
}

impl Tool for SemanticSearchTool {
    const NAME: &'static str = validation::SEMANTIC_NAME;

    type Error = ToolError;
    type Args = serde_json::Value;
    type Output = String;

    fn map_error(&self, error: Self::Error) -> rig::tool::ToolExecutionError {
        error.into_rig()
    }

    fn description(&self) -> String {
        validation::find(Self::NAME)
            .expect("semantic tool is present in the catalog")
            .description
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        validation::find(Self::NAME)
            .expect("semantic tool is present in the catalog")
            .parameters()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        raw: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        self.request(raw)?.execute(self.format).await
    }
}

// ── HybridSearchTool ──────────────────────────────────────────────────────────

/// Arguments for [`HybridSearchTool`].
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HybridSearchArgs {
    pub query: String,
    /// Default 3.
    pub limit: Option<usize>,
    /// Keyword (0) to semantic (1); default 0.5.
    pub alpha: Option<f32>,
    /// Default true if available.
    pub rerank: Option<bool>,
}

/// Rig tool: hybrid search combining FTS5, semantic ANN, and optional reranking.
///
/// Returns fully hydrated node results including description, tags,
/// relationships, and content. Best general-purpose search tool.
#[derive(Clone)]
pub struct HybridSearchTool {
    context: RankedSearchContext,
    format: ReadFormat,
}

impl HybridSearchTool {
    pub fn new(graph: Arc<KnowledgeGraph>, queue: Arc<InferenceQueue>) -> Self {
        Self {
            context: RankedSearchContext::new(graph, queue),
            format: ReadFormat::Ordinary,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
    pub(crate) fn for_script(mut self) -> Self {
        self.format = ReadFormat::Script;
        self
    }

    pub fn with_hq_queue(mut self, hq_queue: Option<Arc<InferenceQueue>>) -> Self {
        self.context = self.context.with_hq_queue(hq_queue);
        self
    }

    pub(crate) fn during_generation(mut self, cancellation: CancellationToken) -> Self {
        self.context = self.context.during_generation(cancellation);
        self
    }

    fn request(&self, raw: serde_json::Value) -> Result<RankedSearchRequest<'_>, ToolError> {
        let args: HybridSearchArgs = validation::decode(Self::NAME, raw)?;
        Ok(RankedSearchRequest {
            context: &self.context,
            query: args.query,
            mode: RankedSearchMode::Hybrid {
                limit: args.limit.unwrap_or(3),
                alpha: args.alpha.unwrap_or(0.5),
                rerank: args.rerank.unwrap_or(true),
            },
        })
    }

    /// Validated search without display formatting. Parent interruption remains
    /// a typed inference error, not an empty result or a reduced stage.
    pub async fn evidence(&self, raw: serde_json::Value) -> anyhow::Result<GraphSearchEvidence> {
        self.request(raw)?.evidence().await
    }
}

impl Tool for HybridSearchTool {
    const NAME: &'static str = validation::HYBRID_NAME;

    type Error = ToolError;
    type Args = serde_json::Value;
    type Output = String;

    fn map_error(&self, error: Self::Error) -> rig::tool::ToolExecutionError {
        error.into_rig()
    }

    fn description(&self) -> String {
        validation::find(Self::NAME)
            .expect("hybrid tool is present in the catalog")
            .description
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        validation::find(Self::NAME)
            .expect("hybrid tool is present in the catalog")
            .parameters()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        raw: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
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
        let queue = Arc::new(InferenceQueueBuilder::new().build());
        let fts = FtsSearchTool::new(graph.clone());
        let hybrid = HybridSearchTool::new(graph.clone(), queue.clone());
        let semantic =
            SemanticSearchTool::new(graph, queue).during_generation(CancellationToken::new());
        let args = json!({"query":"Echo\n\nNorth"});
        let mut ctx = ToolContext::new();
        for text in [
            fts.call(&mut ctx, args.clone()).await?,
            hybrid.call(&mut ctx, args.clone()).await?,
            semantic.call(&mut ctx, args.clone()).await?,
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
            fts.for_script().call(&mut ctx, args.clone()).await?,
            hybrid.for_script().call(&mut ctx, args.clone()).await?,
            semantic.for_script().call(&mut ctx, args).await?,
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
        let hit = &result.hits[0];
        let chunk = &hit.matched_chunks[0];
        assert!(hit.rrf_score.is_none() && chunk.fts_score.is_some());
        assert_eq!(chunk.fts_rank, Some(0));
        assert_eq!(
            tool.call(&mut ToolContext::new(), args).await?,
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
            tool.call(&mut ToolContext::new(), invalid.clone()).await,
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
    async fn generation_slot_fallback_keeps_requested_mode_without_claiming_semantics()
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
        let semantic = semantic.during_generation(token.clone());
        let hybrid = HybridSearchTool::new(graph, queue).during_generation(token.clone());
        let first = semantic.evidence(args.clone()).await?;
        let second = hybrid.evidence(args.clone()).await?;
        assert_eq!(first.requested, GraphSearchMode::Semantic);
        assert_eq!(
            second.requested,
            GraphSearchMode::Hybrid {
                alpha: 0.5,
                rerank: true
            }
        );
        assert_ne!(first.query_id, second.query_id);
        for result in [first, second] {
            assert!(result.generation_slot_fallback);
            assert_eq!(result.outcomes.fts.status, SearchStageStatus::Applied);
            for stage in [
                result.outcomes.standard_semantic,
                result.outcomes.high_quality_semantic,
                result.outcomes.reranking,
            ] {
                assert_eq!(stage.status, SearchStageStatus::IntentionallySkipped);
            }
            assert_eq!(result.hits[0].id, node);
            assert!(result.hits[0].matched_chunks[0].semantic_distance.is_none());
        }
        let display = semantic.call(&mut ToolContext::new(), args.clone()).await?;
        assert!(display.starts_with(
            "FTS (keyword-only fallback: chat holds the serving slot; semantic and rerank not run)"
        ));
        assert!(display.contains(&format!(
            "Echo [North] (location) [id: {node}] [cite: location:echo-north] — score: 0.0167 [FTS]"
        )));
        token.cancel();
        let error = hybrid.evidence(args).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<InferenceError>(),
            Some(InferenceError::Cancelled)
        ));
        Ok(())
    }

    #[test]
    fn ranked_search_modes_preserve_tool_specific_configuration() {
        let semantic = RankedSearchMode::Semantic { limit: 7 }.config();
        assert_eq!(semantic.alpha, 1.0);
        assert_eq!(semantic.semantic_limit, 28);
        assert!(!semantic.rerank);
        assert_eq!(semantic.limit, 7);

        let hybrid = RankedSearchMode::Hybrid {
            limit: 4,
            alpha: 2.0,
            rerank: false,
        }
        .config();
        assert_eq!(hybrid.alpha, 1.0);
        assert_eq!(
            hybrid.semantic_limit,
            HybridSearchConfig::default().semantic_limit
        );
        assert!(!hybrid.rerank);
        assert_eq!(hybrid.limit, 4);
    }
}
