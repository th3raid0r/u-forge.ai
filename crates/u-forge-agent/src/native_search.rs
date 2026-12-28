//! The qualified CPU owner lends one read and retains the answer capability.
//! Neither the ordinary provider nor the script plugin participates.
#[cfg(test)]
mod tests;

use anyhow::ensure;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::sync::Arc;
#[cfg(test)]
use u_forge_core::lemonade::{ChatRunError, NativeCall, NativeSearchRun};
use u_forge_core::{
    AssistantMode, KnowledgeGraph,
    lemonade::{ChatRunHandle, NativeSearchOptions, NativeSearchPolicy, StagedNativeSearch},
    search::SearchResponse,
};

use crate::{
    AgentRunRequest, GraphAgent,
    budget::{ContextHook, compose_preamble},
    pi::{
        staged,
        transport::{Snapshot, wire_history},
    },
    tools::{HybridSearchArgs, format_search_response, validation},
};

impl GraphAgent {
    /// Start a single read-only search and answer using only the qualified
    /// owner. Do not construct a legacy client or queue for this runner.
    pub fn start_native_search(
        graph: Arc<KnowledgeGraph>,
        route: StagedNativeSearch,
        system_prompt: String,
        request: AgentRunRequest,
    ) -> anyhow::Result<ChatRunHandle> {
        ensure!(
            request.model_id == route.model() && request.context.profile.is_none(),
            "native agent requires only its exact staged profile"
        );
        ensure!(
            request.reasoning.request_hint() != Some(true),
            "native agent does not support thinking"
        );
        let mut params = request.params;
        ensure!(
            params.assistant_mode != AssistantMode::Code,
            "Native search does not support Code mode"
        );
        params.budget.context_tokens = params.budget.context_tokens.min(route.context_tokens());

        params.assistant_mode = AssistantMode::Tool;
        params.max_tool_turns = params.max_tool_turns.min(2);
        params.max_tokens.get_or_insert(256);
        let budget = ContextHook::new(
            &params,
            graph.ontology(),
            compose_preamble(
                params.system_prompt.as_deref().unwrap_or(&system_prompt),
                "Use search_hybrid once to look up relevant facts, then answer from the result.",
                "",
            ),
            &request.prompt,
            crate::estimate_tokens(""),
        );
        let snapshot = Snapshot {
            model: request.model_id,
            params,
            reasoning: request.reasoning,
            #[cfg(test)]
            ontology: budget.ontology.clone(),
            prompt: request.prompt,
            history: wire_history(&request.history),
        };
        Ok(route.start(
            graph,
            NativeSearchPolicy { validate, present },
            request.context.cancellation,
            move |run, sink| staged::drive_search(run, sink, snapshot, budget),
        ))
    }
}

pub(super) fn validate(raw: &Value) -> anyhow::Result<NativeSearchOptions> {
    let args: HybridSearchArgs = validation::decode(validation::HYBRID_NAME, raw.clone())?;
    Ok(NativeSearchOptions {
        limit: args.limit.unwrap_or(3),
        alpha: args.alpha.unwrap_or(0.5).clamp(0.0, 1.0),
        rerank: args.rerank.unwrap_or(true),
    })
}

pub(super) fn present(response: SearchResponse) -> anyhow::Result<String> {
    Ok(format_search_response(
        "Hybrid",
        &response.query,
        response.results,
        &response.outcomes,
        crate::tools::ReadFormat::Ordinary,
    )?)
}
