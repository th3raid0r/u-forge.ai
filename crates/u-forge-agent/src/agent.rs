use std::sync::Arc;

use rig::{AgentBuilder, providers::openai::OpenAIConfig};
use u_forge_core::queue::InferenceQueue;
use u_forge_core::{EffectiveAgentBudget, KnowledgeGraph};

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
    /// Offer only run_js and require it before the final answer.
    pub force_code_mode: bool,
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
            force_code_mode: false,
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

1. **For requested edits**, use reads, not trial writes, to identify existing targets and check current values. \
   Ask if identity is ambiguous. Once targets are clear, use the user's supplied premises and author \
   only the new details they requested. Neither needs to be found in search first. Save only requested \
   changes and read them back.
2. **One call per node.** Include name, object_type and known requested properties in upsert_node. \
   Omitting node_id creates a new record. For updates use the existing UUID as node_id, keep the \
   name unless renaming, and preserve unrelated entries in any collection you supply.
3. **Refer to the schema below** for valid object_type values and their properties. \
   Use the property names and types exactly as listed. upsert_edge writes plain links. \
   For item selectors or metadata use graph.edit inside run_js if available; otherwise \
   explain what the GM must finish in Details.
4. **Stop when done.** Answer when the evidence is sufficient. Continue for missing facts, \
   another page or a corrected request; don't repeat completed work. Verify each requested fact \
   against saved records. Report missing or unverified parts separately from saved facts and proposals.
5. For what someone could know or say, call viewpoint with explicit UUIDs; ask if ambiguous. \
   Never use selection, GM search snippets, prior answers or another viewpoint as evidence. \
   Public means available, not learned. Distinguish personal facts and direct connections from \
   speech (say 'Mara told Ivo …', not truth or belief). Label inference. Missing is unknown, not false."
            .to_string();

        let tool_definitions = validation::serialized_tool_definitions()?;

        Ok(Self {
            macros: crate::ScriptMacro::examples().into(),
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
        budget::ContextHook::new(
            params,
            self.graph.ontology(),
            budget::compose_preamble(base_prompt, &self.tool_guidance, ""),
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

    fn generation_tools(
        &self,
        tools: &AgentTools,
    ) -> (
        UpsertNodeTool,
        UpsertEdgeTool,
        HybridSearchTool,
        SemanticSearchTool,
    ) {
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
        model_budget: Option<&EffectiveAgentBudget>,
    ) -> crate::tools::code_mode::CodeMode {
        let (nodes, edges, hybrid, semantic) = self.generation_tools(tools);
        crate::tools::code_mode::CodeMode {
            path: path.into(),
            unknown_model_window: model_budget.is_some_and(|b| b.context_tokens == usize::MAX),
            graph: self.graph.clone(),
            tools: tools.clone(),
            macros: self.macros.clone(),
            hybrid,
            semantic,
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
            .connect(AgentHttp(chat))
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
            builder = builder.tool(self.code_host(path, tools, Some(&params.budget)));
        }
        if params.force_code_mode {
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
