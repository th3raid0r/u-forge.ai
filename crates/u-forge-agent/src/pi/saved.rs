//! Pi's direct-tool API excludes Code Mode. Resume a local tool call instead:
//! the native plugin gets a real ToolProgram, but no provider is opened.
mod refusals;

use super::*;
use crate::{
    GraphAgent, ScriptMacro, ToolError,
    stream::AgentTools,
    tools::{
        ViewpointTool,
        code_mode::{Read, Stop, graph_read, script_reply, script_write},
        mutation::MutationOutcome,
        validation,
    },
};
use rpi_agent::{AgentContext, AgentLoopConfig, run_agent_loop_from_assistant, stream_fn};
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
) -> Result<(ToolResultMessage, Vec<u64>)> {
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
    let calls = Arc::new(refusals::Calls::default());
    let mut messages = run_agent_loop_from_assistant(
        context,
        config,
        calls.clone(),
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
    Ok((*result, calls.refused()))
}

pub(super) struct Binding {
    schema: Tool,
    operation: Operation,
}

enum Operation {
    Read(Arc<KnowledgeGraph>, Arc<EffectiveOntology>),
    Viewpoint(ViewpointTool),
    Snapshot(String),
    Write(Arc<Writes>),
}

struct Writes {
    agent: GraphAgent,
    tools: AgentTools,
    committed: tokio::sync::Mutex<Vec<MutationOutcome>>,
}

impl Writes {
    async fn dispatch(self: Arc<Self>, name: String, args: Value) -> Result<String, AgentError> {
        let call = refusals::script_call()
            .ok_or_else(|| AgentError::Tool("missing native script call".into()))?;
        // Pi may drop this future while SQLite is running. Fence publication
        // through the same child token used by the worker, not a second grant.
        let stop = Stop(self.tools.cancellation.child_token());
        let mut tools = self.tools.clone();
        tools.cancellation = stop.0.clone();
        tokio::task::spawn_blocking(move || {
            tools
                .cancellation
                .check_cancelled()
                .map_err(|_| AgentError::Abort)?;
            let (nodes, edges) = self.agent.mutation_tools(&tools);
            let mut committed = self.committed.blocking_lock();
            tokio::runtime::Handle::current()
                .block_on(script_write(
                    &tools,
                    &nodes,
                    &edges,
                    call,
                    &name,
                    args,
                    &mut committed,
                ))
                .map_err(|reason| AgentError::Tool(reason.into()))
        })
        .await
        .map_err(|e| AgentError::Tool(e.to_string()))?
    }
}

impl Binding {
    pub(super) fn read(graph: Arc<KnowledgeGraph>, ontology: Arc<EffectiveOntology>) -> Self {
        Self {
            schema: Tool {
                name: "read".into(),
                description: "Read graph records or schema".into(),
                parameters: rpi_ai::Schema::new(json!(schemars::schema_for!(Read))),
                constrained_sampling: None,
            },
            operation: Operation::Read(graph, ontology),
        }
    }
}

#[async_trait::async_trait]
impl AgentTool for Binding {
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
        use rig::tool::{Tool as _, ToolContext};
        let operation = async {
            match &self.operation {
                Operation::Read(graph, ontology) => {
                    let (graph, ontology) = (graph.clone(), ontology.clone());
                    tokio::task::spawn_blocking(move || graph_read(&graph, &ontology, args))
                        .await
                        .map_err(|e| AgentError::Tool(e.to_string()))?
                        .map_err(|e| AgentError::Tool(e.into()))
                }
                Operation::Viewpoint(tool) => tool
                    .call(&mut ToolContext::new(), args)
                    .await
                    .map_err(|_| AgentError::Tool("read refused".into())),
                Operation::Snapshot(snapshot) => Ok(snapshot.clone()),
                Operation::Write(writes) => {
                    // Saved helpers wrap every value. Direct native calls
                    // through globalThis.tools still pass plain objects.
                    let input = match args {
                        Value::Object(mut fields)
                            if fields.len() == 1 && fields.contains_key("input") =>
                        {
                            fields.remove("input").unwrap()
                        }
                        raw => raw,
                    };
                    let text = writes
                        .clone()
                        .dispatch(self.schema.name.clone(), input)
                        .await?;
                    // Test rendezvous after SQLite publication, before even the
                    // nested Pi result (and therefore the next JS statement).
                    if let Some((call, tx)) = &writes.agent.pause_write
                        && refusals::script_call() == Some(*call)
                    {
                        tx.send(signal.clone())
                            .await
                            .map_err(|_| AgentError::Abort)?;
                        signal.cancelled().await;
                        return Err(AgentError::Abort);
                    }
                    Ok(text)
                }
            }
        };
        tokio::select! {
            biased;
            _ = signal.cancelled() => Err(AgentError::Abort),
            result = operation => result.map(AgentToolResult::text),
        }
    }
}

pub(crate) async fn run(
    plugin: Arc<dyn AgentTool>,
    agent: &GraphAgent,
    tools: &AgentTools,
    script: ScriptMacro,
) -> Result<Value, ToolError> {
    use u_forge_js_worker::MAX_CODE_BYTES;
    if script.code.len() > MAX_CODE_BYTES {
        return Err(ToolError::Input(
            "Macro exceeds 64 KiB of UTF-8 JavaScript".into(),
        ));
    }
    // Fetch source as data in one start. Neither the helper code nor the
    // rest of the library reduces the 64 KiB available to a saved body.
    let snapshot = Binding {
        schema: Tool {
            name: "saved_script".into(),
            description: "This run's saved body, parameters and macro library".into(),
            parameters: rpi_ai::Schema::empty_object(),
            constrained_sampling: None,
        },
        operation: Operation::Snapshot(
            json!({
                "code": script.code, "params":script.params, "macros":&*agent.macros,
            })
            .to_string(),
        ),
    };
    let viewpoint = Binding {
        schema: read::schema(validation::VIEWPOINT_NAME),
        operation: Operation::Viewpoint(ViewpointTool::new(
            agent.graph.clone(),
            tools.cancellation.clone(),
        )),
    };
    let read = Binding::read(agent.graph.clone(), tools.ontology.clone());
    let code = format!(
        "const run = {};\nconst makeHelp = {};\n{}",
        include_str!("../../../u-forge-js-worker/src/program.js"),
        include_str!("../../../u-forge-js-worker/src/help.js"),
        include_str!("saved.js")
    );
    let write_refusals = tools.writes.script_refusals();
    let writes = Arc::new(Writes {
        agent: agent.clone(),
        tools: tools.clone(),
        committed: Default::default(),
    });
    let mut bindings: Vec<Arc<dyn AgentTool>> =
        vec![Arc::new(snapshot), Arc::new(read), Arc::new(viewpoint)];
    for name in [
        validation::UPSERT_NODE_NAME,
        validation::UPSERT_EDGE_NAME,
        "edit",
    ] {
        // Only the transport envelope is typed here. Forge validates the
        // original value and records even preflight refusals in the write log.
        bindings.push(Arc::new(Binding {
            schema: Tool {
                name: name.into(),
                description: "Bound graph mutation".into(),
                parameters: rpi_ai::Schema::new(json!({"type":"object"})),
                constrained_sampling: None,
            },
            operation: Operation::Write(writes.clone()),
        }));
    }
    let (result, refused) = execute(plugin, bindings, code)
        .await
        .map_err(|e| ToolError::Diagnostic(e.to_string()))?;
    let details = result.details.unwrap_or_default();
    let outcome = if result.is_error {
        let error = details["error"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| Content::text_only(&result.content, ""));
        Err(error)
    } else {
        details["result"]["value"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| "Missing saved script result".to_string())
    };
    let committed = writes.committed.lock().await;
    Ok(script_reply(
        outcome,
        &committed,
        &refused,
        write_refusals(),
    ))
}
