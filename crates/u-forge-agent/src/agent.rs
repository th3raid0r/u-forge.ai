use std::sync::Arc;

use u_forge_core::queue::InferenceQueue;
use u_forge_core::{AssistantMode, EffectiveAgentBudget, HybridSearchConfig, KnowledgeGraph};

use crate::budget::{self, TokenEstimate};
use crate::stream::AgentTools;
use crate::tools::{UpsertEdgeTool, UpsertNodeTool, validation};

/// A single prior conversation turn for context injection.
///
/// `role` is `"user"` or `"assistant"`.
#[derive(Debug, Clone)]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
}

/// Return the subset of `history` that fits inside the available token budget.
///
/// The active model context is the only ceiling. If older messages do not fit,
/// they are replaced by an explicit notice that the visible messages are the
/// most recent portion of a longer conversation.
///
/// Messages are evaluated newest-first; the returned `Vec` is in chronological
/// order (oldest first), ready to pass directly to `history()`.
pub fn select_history_window(
    history: &[HistoryMessage],
    system_prompt: &str,
    current_msg: &str,
    max_context_tokens: usize,
) -> Vec<HistoryMessage> {
    budget::select_history_window(history, system_prompt, current_msg, 0, max_context_tokens).0
}

/// Prompt, tool and generation settings for one agent run.
#[derive(Debug, Clone)]
pub struct AgentParams {
    /// Override the GraphAgent's default system prompt for this run. An empty
    /// override omits the base prompt, not the graph/tool guidance.
    pub system_prompt: Option<String>,
    /// Sampling temperature. `None` defers to the server/model default.
    pub temperature: Option<f64>,
    /// Maximum generation tokens.
    pub max_tokens: Option<u64>,
    /// Nucleus sampling threshold (0.0–1.0).
    pub top_p: Option<f64>,
    /// Top-k sampling (llama.cpp).
    pub top_k: Option<u32>,
    /// Min-p sampling (llama.cpp).
    pub min_p: Option<f64>,
    /// Penalise repeated tokens by frequency (-2.0–2.0).
    pub frequency_penalty: Option<f64>,
    /// Penalise tokens that appeared at all (-2.0–2.0).
    pub presence_penalty: Option<f64>,
    /// Repetition penalty (llama.cpp, typically 1.0–1.5).
    pub repetition_penalty: Option<f64>,
    /// RNG seed for reproducible generation.
    pub seed: Option<u64>,
    /// Stop sequences.
    pub stop: Option<Vec<String>>,
    /// Explicit model call limit including the answer, or ChatConfig's automatic marker.
    pub max_tool_turns: usize,
    /// Tool selection for this turn, including all continuations.
    pub assistant_mode: AssistantMode,
    /// Reconciled model context and independent repeat policy.
    pub budget: EffectiveAgentBudget,
}

impl Default for AgentParams {
    fn default() -> Self {
        Self {
            system_prompt: None,
            temperature: None,
            max_tokens: None,
            top_p: None,
            top_k: None,
            min_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            repetition_penalty: None,
            seed: None,
            stop: None,
            max_tool_turns: u_forge_core::ChatConfig::default_max_tool_turns(),
            assistant_mode: AssistantMode::default(),
            budget: EffectiveAgentBudget::default(),
        }
    }
}

/// A configured agent backed by the graph tools.
///
/// Each send builds a fresh embedded Pi loop. Forge owns the graph,
/// conversation settings, admission and the selected Lemonade transport.
#[derive(Clone)]
pub struct GraphAgent {
    pub(crate) connection: Option<Arc<u_forge_core::lemonade::LemonadeConnection>>,
    pub(crate) graph: Arc<KnowledgeGraph>,
    pub(crate) macros: Arc<[crate::ScriptMacro]>,
    pub(crate) documents: Option<Arc<crate::tools::documents::LibraryHandle>>,
    pub(crate) document_standard: Option<Arc<InferenceQueue>>,
    pub(crate) document_hq: Option<Arc<InferenceQueue>>,
    #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
    pub(crate) asterion_reads: Option<crate::tests::ordinary::asterion::Reads>,
    #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
    pub(crate) script_cost: Option<crate::pi::saved::ScriptCost>,
    #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
    pub(crate) pause_write: Option<(
        u64,
        tokio::sync::mpsc::Sender<tokio_util::sync::CancellationToken>,
    )>,
    pub(crate) queue: Arc<InferenceQueue>,
    pub(crate) hq_queue: Option<Arc<InferenceQueue>>,
    pub(crate) search_config: HybridSearchConfig,
    pub(crate) base_prompt: String,
    tool_guidance: String,
    tool_definition_tokens: TokenEstimate,
}

impl GraphAgent {
    /// Build a `GraphAgent` connected to the given Lemonade base URL,
    /// e.g. `http://localhost:13305/api/v1`.
    pub fn new(
        lemonade_url: &str,
        graph: Arc<KnowledgeGraph>,
        queue: Arc<InferenceQueue>,
        hq_queue: Option<Arc<InferenceQueue>>,
        system_prompt: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let connection = Arc::new(u_forge_core::lemonade::LemonadeConnection::external(
            lemonade_url,
        )?);
        Self::new_with_connection(connection, graph, queue, hq_queue, system_prompt)
    }

    pub fn new_with_connection(
        connection: Arc<u_forge_core::lemonade::LemonadeConnection>,
        graph: Arc<KnowledgeGraph>,
        queue: Arc<InferenceQueue>,
        hq_queue: Option<Arc<InferenceQueue>>,
        system_prompt: impl Into<String>,
    ) -> anyhow::Result<Self> {
        Self::configured(
            Some(connection),
            graph,
            queue,
            hq_queue,
            system_prompt.into(),
        )
    }

    /// A queued read-only turn must still target the workspace that accepted it.
    pub fn uses_graph(&self, graph: &Arc<KnowledgeGraph>) -> bool {
        Arc::ptr_eq(&self.graph, graph)
    }

    /// Bind the global library with this graph's subscriptions.
    /// No book metadata or passages are included in the prompt.
    pub fn with_documents(mut self, data_dir: impl Into<std::path::PathBuf>) -> Self {
        self.set_document_queues(Some(self.queue.clone()), self.hq_queue.clone());
        self.documents = Some(Arc::new(crate::tools::documents::LibraryHandle::new(
            data_dir.into(),
            self.graph.clone(),
        )));
        self
    }

    /// Document retrieval follows the active library profile, which
    /// can be replaced or retired independently of the graph/chat binding.
    pub fn set_document_queues(
        &mut self,
        standard: Option<Arc<InferenceQueue>>,
        hq: Option<Arc<InferenceQueue>>,
    ) {
        self.document_standard = standard;
        self.document_hq = hq;
    }

    /// A saved program snapshots active retrieval at Run, even if the chat
    /// connection outlived the last available graph workers.
    pub fn set_graph_queues(
        &mut self,
        standard: Option<Arc<InferenceQueue>>,
        hq: Option<Arc<InferenceQueue>>,
    ) {
        self.queue = standard
            .unwrap_or_else(|| Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build()));
        self.hq_queue = hq;
    }

    /// Local saved programs need graph authority, not an answer model or endpoint.
    pub fn graph_only(graph: Arc<KnowledgeGraph>) -> anyhow::Result<Self> {
        Self::configured(
            None,
            graph,
            Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build()),
            None,
            String::new(),
        )
    }

    fn configured(
        connection: Option<Arc<u_forge_core::lemonade::LemonadeConnection>>,
        graph: Arc<KnowledgeGraph>,
        queue: Arc<InferenceQueue>,
        hq_queue: Option<Arc<InferenceQueue>>,
        base_prompt: String,
    ) -> anyhow::Result<Self> {
        let tool_guidance = "\
## Tool-use guidelines

For edits, read existing targets and values first; ask if ambiguous. Use supplied premises and author only requested details. \
Save one node per call with schema types and fields; preserve unrelated collection entries. Keep the name unless renaming. \
Use upsert_edge for plain links with optional weight and complete string metadata. For unsupported item selectors, explain what remains in Details. \
Read back changes. Never repeat completed work. Answer when sufficient; separate missing or unverified parts and proposals from saved facts.
For personal knowledge or speech call viewpoint with explicit UUIDs; use only its evidence, not selection, GM search, prior answers or another viewpoint. \
Public does not mean learned. Distinguish personal facts and connections from attributed speech (Mara told Ivo …), not truth or belief. Label inference; missing is unknown, not false."
            .to_string();

        let tool_definitions = validation::serialized_tool_definitions()?;

        Ok(Self {
            macros: crate::ScriptMacro::examples().into(),
            documents: None,
            document_standard: None,
            document_hq: None,
            #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
            asterion_reads: None,
            #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
            script_cost: None,
            #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
            pause_write: None,
            connection,
            graph,
            queue,
            hq_queue,
            search_config: HybridSearchConfig::default(),
            base_prompt,
            tool_guidance,
            tool_definition_tokens: budget::estimate_tool_definitions(&tool_definitions),
        })
    }

    #[cfg(test)]
    pub(crate) fn build_additional_params(params: &AgentParams) -> Option<serde_json::Value> {
        let value =
            Self::build_request_additional_params(params, u_forge_core::ReasoningPolicy::Default);
        (value != serde_json::json!({})).then_some(value)
    }

    pub(crate) fn build_request_additional_params(
        params: &AgentParams,
        reasoning: u_forge_core::ReasoningPolicy,
    ) -> serde_json::Value {
        serde_json::json!(u_forge_core::lemonade::chat::ChatSampling {
            top_p: params.top_p,
            top_k: params.top_k,
            min_p: params.min_p,
            frequency_penalty: params.frequency_penalty,
            presence_penalty: params.presence_penalty,
            repetition_penalty: params.repetition_penalty,
            seed: params.seed,
            stop: params.stop.as_deref(),
            enable_thinking: reasoning.request_hint(),
        })
    }

    pub(crate) fn prepare_budget(
        &self,
        user_message: &str,
        params: &AgentParams,
    ) -> budget::ContextHook {
        let base_prompt = params.system_prompt.as_deref().unwrap_or(&self.base_prompt);
        let mut preamble = budget::compose_preamble(base_prompt, &self.tool_guidance, "");
        if params.assistant_mode != AssistantMode::Code {
            preamble.push_str(
                "\nLink names inline, not separately: [Port](cite:place:port-2) or UUID-only [Name](id:UUID). \
                 Copy search/viewpoint handles with suffixes or UUIDs exactly. Match duplicates by evidence; never guess. \
                 Use UUIDs for tool arguments.",
            );
        }
        budget::ContextHook::new(
            params,
            self.graph.ontology(),
            preamble,
            user_message,
            self.tool_definition_tokens,
        )
    }

    pub(crate) async fn finish_indexing(&self, tools: &AgentTools) {
        let Some(plan) = tools.take_pending() else {
            return;
        };
        if let Err(error) = self.graph.refresh_search(&tools.cancellation) {
            tracing::warn!(%error, "Deferred keyword indexing did not complete");
            return;
        }
        if !self.queue.has_embedding() {
            return;
        }
        plan.execute_with_cancellation(
            &self.graph,
            &self.queue,
            self.hq_queue.as_deref(),
            tools.cancellation.clone(),
            |_| {},
        )
        .await;
    }

    pub(crate) fn mutation_tools(&self, tools: &AgentTools) -> (UpsertNodeTool, UpsertEdgeTool) {
        let nodes = UpsertNodeTool::new(
            self.graph.clone(),
            self.queue.clone(),
            self.hq_queue.clone(),
        )
        .during_generation(tools.clone());
        let edges = UpsertEdgeTool::new(
            self.graph.clone(),
            self.queue.clone(),
            self.hq_queue.clone(),
        )
        .during_generation(tools.clone());
        (nodes, edges)
    }

    /// Install only on this Pi run's tool catalog. Deferred indexing keeps
    /// the original queues, after the model loop has released the session.
    pub(crate) fn with_chat_search(&self, chat: &u_forge_core::lemonade::chat::AgentChat) -> Self {
        let bind = |queue: &Arc<InferenceQueue>| Arc::new(chat.search_queue(queue));
        Self {
            queue: bind(&self.queue),
            hq_queue: self.hq_queue.as_ref().map(bind),
            document_standard: self.document_standard.as_ref().map(bind),
            document_hq: self.document_hq.as_ref().map(bind),
            ..self.clone()
        }
    }

    /// Snapshot the saved search options for this turn or standalone macro.
    pub fn set_search_config(&mut self, config: HybridSearchConfig) {
        self.search_config = config;
    }
}
