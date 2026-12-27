//! Pi's direct-tool API excludes Code Mode. Resume a local tool call instead:
//! the native plugin gets a real ToolProgram, but no provider is opened.
use super::*;
use crate::tools::code_mode::{Read, graph_read};
use rpi_agent::{
    AgentContext, AgentLoopConfig, events::BroadcastEmitter, run_agent_loop_from_assistant,
    stream_fn,
};
use rpi_agent::{AgentError, AgentToolResult, LiveToolExposure, ToolResultPartial};
use rpi_ai::Tool;
use rpi_ai::{
    Api, AssistantMessage, Content, Model, StopReason,
    types::{ToolCall, ToolResultMessage},
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use u_forge_core::{EffectiveOntology, KnowledgeGraph};

pub(super) async fn execute(
    plugin: Arc<dyn AgentTool>,
    mut tools: Vec<Arc<dyn AgentTool>>,
    code: String,
) -> Result<ToolResultMessage> {
    let model = Model::new("local", "local", Api::Other("local".into()), "forge", "");
    let mut call = AssistantMessage::empty(model.api.clone(), &model.provider, &model.id, 0);
    call.stop_reason = StopReason::ToolUse;
    call.content.push(Content::ToolCall(ToolCall {
        kind: Default::default(),
        id: "script".into(),
        name: plugin.schema().name.clone(),
        arguments: json!({"code":code}),
        thought_signature: None,
        namespace: None,
        recorded: None,
    }));
    tools.push(plugin);
    let mut context = AgentContext::new(vec![AgentMessage::Assistant(Box::new(call))]);
    context.tools = tools;
    let config = AgentLoopConfig {
        model,
        should_stop_after_turn: Some(Arc::new(|_| Box::pin(async { true }))),
        convert_to_llm: rpi_agent::hooks::default_convert_to_llm_fn(),
        convert_to_llm_incremental: None,
        transform_context: None,
        get_api_key: None,
        prepare_next_turn: None,
        after_tool_results: None,
        get_steering_messages: None,
        get_follow_up_messages: None,
        pending_message_count: None,
        before_tool_call: None,
        after_tool_call: None,
        provider_hooks: None,
        tool_execution: ToolExecutionMode::Sequential,
        thinking_level: rpi_ai::types::ThinkingLevel::Off,
        api_key: None,
        timeout: None,
        stream_idle_timeout: None,
        max_retries: None,
        max_retry_delay: None,
        cache_retention: Default::default(),
        session_id: None,
        signal: Default::default(),
    };
    let mut messages = run_agent_loop_from_assistant(
        context,
        config,
        Arc::new(BroadcastEmitter::new(1).0),
        stream_fn(|_, _, _| panic!("saved scripts must not request an answer")),
    )
    .await?;
    let Some(AgentMessage::ToolResult(result)) = messages.pop() else {
        anyhow::bail!("missing native script result");
    };
    ensure!(
        messages.is_empty() && result.tool_name == "codemode",
        "unexpected script transcript"
    );
    Ok(*result)
}

pub(super) struct GraphRead {
    schema: Tool,
    graph: Arc<KnowledgeGraph>,
    ontology: Arc<EffectiveOntology>,
}

impl GraphRead {
    pub(super) fn new(graph: Arc<KnowledgeGraph>, ontology: Arc<EffectiveOntology>) -> Self {
        Self {
            schema: Tool {
                name: "read".into(),
                description: "Read graph records or schema".into(),
                parameters: rpi_ai::Schema::new(json!(schemars::schema_for!(Read))),
                constrained_sampling: None,
            },
            graph,
            ontology,
        }
    }
}

#[async_trait::async_trait]
impl AgentTool for GraphRead {
    fn schema(&self) -> &Tool {
        &self.schema
    }
    fn label(&self) -> &str {
        &self.schema.name
    }
    fn exposure(&self) -> LiveToolExposure {
        LiveToolExposure::CodeMode
    }
    async fn execute(
        &self,
        _: &str,
        args: Value,
        signal: CancellationToken,
        _: Arc<dyn Fn(ToolResultPartial) + Send + Sync>,
    ) -> Result<AgentToolResult, AgentError> {
        let graph = self.graph.clone();
        let ontology = self.ontology.clone();
        tokio::select! {
            biased;
            _ = signal.cancelled() => Err(AgentError::Abort),
            result = tokio::task::spawn_blocking(move || graph_read(&graph, &ontology, args)) =>
                result.map_err(|e| AgentError::Tool(e.to_string()))?
                    .map(AgentToolResult::text)
                    .map_err(|e| AgentError::Tool(e.into())),
        }
    }
}
