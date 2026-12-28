use std::sync::Arc;

use rig::{AgentBuilder, providers::openai::OpenAIConfig};
use u_forge_core::queue::InferenceQueue;
use u_forge_core::{AssistantMode, EffectiveAgentBudget, KnowledgeGraph};

use crate::budget::{self, TokenEstimate};
use crate::stream::{AgentTools, http::AgentHttp};
use crate::tools::{
    FtsSearchTool, HybridSearchTool, SemanticSearchTool, UpsertEdgeTool, UpsertNodeTool,
    ViewpointTool, validation,
};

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
    budget::select_history_window(history, system_prompt, current_msg, 0, max_context_tokens)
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
    /// Maximum model calls per user message, including the final answer.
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
/// Wraps a rig `CompletionsClient` pointed at Lemonade's OpenAI-compatible
/// endpoint. Each cancellable streaming operation builds a fresh Rig agent and
/// runs the multi-turn search and mutation tool loop.
///
/// `Clone` is cheap — the inner client and Arc handles are reference-counted.
#[derive(Clone)]
pub struct GraphAgent {
    pub(crate) connection: Arc<u_forge_core::lemonade::LemonadeConnection>,
    pub(crate) graph: Arc<KnowledgeGraph>,
    pub(crate) macros: Arc<[crate::ScriptMacro]>,
    #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
    pub(crate) asterion_reads: Option<crate::tests::ordinary::asterion::Reads>,
    #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
    pub(crate) macro_plugin: Option<Arc<dyn rpi_agent::AgentTool>>,
    #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
    pub(crate) pause_write: Option<(
        u64,
        tokio::sync::mpsc::Sender<tokio_util::sync::CancellationToken>,
    )>,
    queue: Arc<InferenceQueue>,
    hq_queue: Option<Arc<InferenceQueue>>,
    base_prompt: String,
    tool_guidance: String,
    tool_definition_tokens: TokenEstimate,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) worker: Option<std::path::PathBuf>,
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
        let base_prompt: String = system_prompt.into();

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
            #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
            asterion_reads: None,
            #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
            macro_plugin: None,
            #[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
            pause_write: None,
            connection,
            graph,
            queue,
            hq_queue,
            base_prompt,
            tool_guidance,
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            worker: std::env::current_exe()
                .ok()
                .map(|exe| exe.with_file_name("u-forge-js-worker")),
            tool_definition_tokens: budget::estimate_tool_definitions(&tool_definitions),
        })
    }

    /// Compute Rig's flattened `additional_params` JSON from sampling knobs.
    ///
    /// Rig's OpenAI provider flattens this into the request body, so keys like
    /// `frequency_penalty`, `top_p`, `seed`, etc. end up as top-level fields
    /// in the OpenAI-compatible `/chat/completions` request.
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
                "\nFor ordinary search and viewpoint evidence, cite each record beside its name. \
                 Copy the supplied [cite: place:port-2] marker exactly (example); wrap a viewpoint handle the same way. \
                 Match duplicate names by evidence, keep suffixes and never guess a handle. Use UUIDs for tool arguments.",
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

    fn generation_tools(
        &self,
        tools: &AgentTools,
    ) -> (
        UpsertNodeTool,
        UpsertEdgeTool,
        HybridSearchTool,
        SemanticSearchTool,
    ) {
        let (nodes, edges) = self.mutation_tools(tools);
        let hybrid = HybridSearchTool::new(self.graph.clone(), self.queue.clone())
            .with_hq_queue(self.hq_queue.clone());
        let semantic = SemanticSearchTool::new(self.graph.clone(), self.queue.clone())
            .with_hq_queue(self.hq_queue.clone());
        (nodes, edges, hybrid, semantic)
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) fn code_host(
        &self,
        path: &std::path::Path,
        tools: &AgentTools,
    ) -> crate::tools::code_mode::CodeMode {
        let (nodes, edges, hybrid, semantic) = self.generation_tools(tools);
        crate::tools::code_mode::CodeMode {
            path: path.into(),
            graph: self.graph.clone(),
            tools: tools.clone(),
            macros: self.macros.clone(),
            hybrid: hybrid.for_script(),
            semantic: semantic.for_script(),
            nodes,
            edges,
        }
    }

    pub(crate) fn build_agent_with_params(
        &self,
        model_id: &str,
        reasoning: u_forge_core::ReasoningPolicy,
        params: &AgentParams,
        tools: &AgentTools,
        budget: budget::ContextHook,
        chat: u_forge_core::lemonade::chat::AgentChat,
    ) -> rig::agent::Agent {
        // Only the bound chat can reach the network. No provider credentials here.
        let model = OpenAIConfig::new("unused")
            .connect(AgentHttp(chat, budget.clone()))
            .chat(model_id);
        let mut builder = AgentBuilder::new(model)
            .preamble(budget.base_preamble())
            .add_hook(budget);
        if let Some(temp) = params.temperature {
            builder = builder.temperature(temp);
        }

        if let Some(max_tokens) = params.max_tokens {
            builder = builder.max_tokens(max_tokens);
        }
        let additional = Self::build_request_additional_params(params, reasoning);
        if !additional.as_object().is_none_or(serde_json::Map::is_empty) {
            builder = builder.additional_params(additional);
        }

        let (nodes, edges, hybrid, semantic) = self.generation_tools(tools);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if let Some(path) = &tools.worker {
            builder = builder.tool(self.code_host(path, tools));
        }
        if params.assistant_mode == AssistantMode::Code {
            return builder.build();
        }
        builder
            .tool(hybrid.during_generation(tools.cancellation.clone()))
            .tool(FtsSearchTool::new(self.graph.clone()))
            .tool(semantic.during_generation(tools.cancellation.clone()))
            .tool(nodes)
            .tool(edges)
            .tool(ViewpointTool::new(
                self.graph.clone(),
                tools.cancellation.clone(),
            ))
            .build()
    }
}
