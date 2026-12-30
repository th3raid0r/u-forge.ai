//! Resolve saved search options once, before choosing a caller's presentation.
use super::{
    GraphSearchMode, HybridSearchConfig, SearchCaller, SearchResponse, SearchStageStatus, pipeline,
};
use crate::{
    KnowledgeGraph,
    queue::{CancellationToken, InferenceQueue},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphSearchRequest {
    pub requested: GraphSearchMode,
    pub config: HybridSearchConfig,
    fallback_to_words: bool,
}

impl HybridSearchConfig {
    pub fn words(self, limit: Option<usize>) -> GraphSearchRequest {
        GraphSearchRequest {
            requested: GraphSearchMode::Fts,
            config: Self {
                alpha: 0.0,
                rerank: false,
                limit: limit.unwrap_or(self.limit),
                ..self
            },
            fallback_to_words: false,
        }
    }

    pub fn meaning(self, limit: Option<usize>) -> GraphSearchRequest {
        GraphSearchRequest {
            requested: GraphSearchMode::Semantic,
            config: Self {
                alpha: 1.0,
                rerank: false,
                limit: limit.unwrap_or(self.limit),
                ..self
            },
            fallback_to_words: false,
        }
    }

    pub fn best_match(
        self,
        limit: Option<usize>,
        alpha: Option<f32>,
        rerank: Option<bool>,
    ) -> GraphSearchRequest {
        // A saved 100% Meaning slider still allows Best Match to find Words
        // when semantic retrieval is empty. An explicit alpha=1 is vector-only.
        let fallback_to_words = alpha.is_none() && self.alpha >= 1.0;
        let alpha = alpha.unwrap_or(self.alpha).clamp(0.0, 1.0);
        let rerank = rerank.unwrap_or(self.rerank);
        GraphSearchRequest {
            requested: GraphSearchMode::Hybrid { alpha, rerank },
            config: Self {
                alpha,
                rerank,
                limit: limit.unwrap_or(self.limit),
                ..self
            },
            fallback_to_words,
        }
    }
}

impl GraphSearchRequest {
    /// Saved all-Meaning Best Match permits a separate Words pass on empty
    /// retrieval. An explicit alpha of one does not.
    pub fn allows_words_on_empty(self) -> bool {
        self.fallback_to_words
    }

    /// For display only: an empty but successful Meaning search led to Words.
    pub fn used_words_after_empty_meaning(self, outcomes: &super::SearchStageOutcomes) -> bool {
        self.fallback_to_words
            && outcomes.standard_semantic.status == SearchStageStatus::Applied
            && outcomes.fts.status == SearchStageStatus::Applied
    }

    /// Synchronous entry for keyword tools running on a blocking worker.
    pub fn run_words(
        self,
        graph: &KnowledgeGraph,
        query: &str,
        cancellation: &CancellationToken,
    ) -> anyhow::Result<SearchResponse> {
        debug_assert_eq!(self.requested, GraphSearchMode::Fts);
        pipeline::words(graph, query, &self.config, cancellation)
    }

    /// The panel and tools share retrieval, but only chat-bound queues can
    /// borrow a paused generation's reservation.
    pub async fn run(
        self,
        graph: &KnowledgeGraph,
        queue: &InferenceQueue,
        hq_queue: Option<&InferenceQueue>,
        query: &str,
        cancellation: CancellationToken,
        caller: SearchCaller,
    ) -> anyhow::Result<SearchResponse> {
        if self.requested == GraphSearchMode::Fts {
            return self.run_words(graph, query, &cancellation);
        }
        let mut response = pipeline::execute(pipeline::SearchRequest::new(
            graph,
            queue,
            hq_queue,
            query,
            &self.config,
            cancellation.clone(),
            caller,
        ))
        .await?;
        if self.allows_words_on_empty() && response.results.is_empty() {
            let lexical = self
                .config
                .words(None)
                .run_words(graph, query, &cancellation)?;
            response.results = lexical.results;
            response.outcomes.fts = lexical.outcomes.fts;
            response.coverage.fts = lexical.coverage.fts;
            response.coverage.nodes = lexical.coverage.nodes;
            response.coverage.missing_nodes = lexical.coverage.missing_nodes;
        }
        Ok(response)
    }
}
