//! Native Forge bindings shared by provider-issued Code and saved programs.
//! Only saved programs resume a local tool call instead of opening a provider.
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
use rpi_agent::{AgentError, AgentToolResult, LiveToolExposure, ToolResultPartial};
use rpi_agent::{run_agent_loop_from_assistant, stream_fn};
use rpi_ai::Tool;
use rpi_ai::{
    Api, AssistantMessage, Content, Model, StopReason,
    types::{ToolCall, ToolResultMessage},
};
use serde_json::json;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;
use u_forge_core::{EffectiveOntology, KnowledgeGraph};

// The native extension checks inline code. Saved bodies arrive as data.
const MAX_CODE_BYTES: usize = 64 * 1024;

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
    let mut config = loop_config(model);
    config.should_stop_after_turn = Some(Arc::new(|_| Box::pin(async { true })));
    let calls = Arc::new(refusals::Calls::default());
    let _abort = config.signal.clone().drop_guard();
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
    Ok((*result, calls.take_refused()))
}

pub(super) struct Binding {
    schema: Tool,
    operation: Operation,
}

enum Operation {
    Read(
        Arc<KnowledgeGraph>,
        Arc<EffectiveOntology>,
        u_forge_core::queue::CancellationToken,
    ),
    Search(crate::FtsSearchTool),
    Viewpoint(ViewpointTool),
    Snapshot(Arc<Mutex<Value>>),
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
        // through a child token of the accepted turn, not a second grant.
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
    pub(super) fn read(
        graph: Arc<KnowledgeGraph>,
        ontology: Arc<EffectiveOntology>,
        cancellation: u_forge_core::queue::CancellationToken,
    ) -> Self {
        Self {
            schema: Tool {
                name: "read".into(),
                description: "Read graph records or schema".into(),
                parameters: rpi_ai::Schema::new(json!(schemars::schema_for!(Read))),
                constrained_sampling: None,
            },
            operation: Operation::Read(graph, ontology, cancellation),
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
        let operation = async {
            match &self.operation {
                Operation::Read(graph, ontology, cancellation) => {
                    let (graph, ontology) = (graph.clone(), ontology.clone());
                    // Dropping the Pi child must also stop a blocking batch between owners.
                    let stop = Stop(cancellation.child_token());
                    let cancel = stop.0.clone();
                    tokio::task::spawn_blocking(move || {
                        graph_read(&graph, &ontology, &cancel, args)
                    })
                    .await
                    .map_err(|e| AgentError::Tool(e.to_string()))?
                    .map_err(|e| AgentError::Tool(e.into()))
                }
                Operation::Search(tool) => {
                    let mut raw = args;
                    let mode = raw.as_object_mut().and_then(|args| args.remove("mode"));
                    if mode.as_ref().and_then(Value::as_str) != Some("fts") {
                        return Err(AgentError::Tool("Expected search mode 'fts'".into()));
                    }
                    let tool = tool.clone();
                    tokio::task::spawn_blocking(move || {
                        let evidence = tool.evidence(raw)?;
                        serde_json::to_string(&evidence)
                            .map_err(|e| ToolError::Diagnostic(e.to_string()))
                    })
                    .await
                    .map_err(|e| AgentError::Tool(e.to_string()))?
                    .map_err(AgentError::from)
                }
                Operation::Viewpoint(tool) => tool
                    .call(args)
                    .await
                    .map_err(|_| AgentError::Tool("read refused".into())),
                Operation::Snapshot(snapshot) => Ok(snapshot.lock().unwrap().to_string()),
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
                    #[cfg(test)]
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

fn program() -> String {
    format!(
        "const run = {};\nconst makeHelp = {};\n{}",
        include_str!("program.js"),
        include_str!("help.js"),
        include_str!("saved.js")
    )
}

fn bindings(
    agent: &GraphAgent,
    tools: &AgentTools,
    source: Arc<Mutex<Value>>,
    direct: bool,
) -> (Vec<Arc<dyn AgentTool>>, Arc<Writes>) {
    // Fetch source as data in one start. Neither the helper code nor the
    // rest of the library reduces the 64 KiB available to a saved body.
    let snapshot = Binding {
        schema: Tool {
            name: "saved_script".into(),
            description: "This run's saved body, parameters and macro library".into(),
            parameters: rpi_ai::Schema::empty_object(),
            constrained_sampling: None,
        },
        operation: Operation::Snapshot(source),
    };
    let search = Binding {
        schema: Tool {
            name: "search".into(),
            description: "Structured GM graph search evidence".into(),
            // Pass the original arguments through to Forge's search validators.
            parameters: rpi_ai::Schema::new(json!({"type":"object"})),
            constrained_sampling: None,
        },
        operation: Operation::Search(crate::FtsSearchTool::new(agent.graph.clone())),
    };
    let viewpoint = Binding {
        schema: read::schema(validation::VIEWPOINT_NAME),
        operation: Operation::Viewpoint(
            ViewpointTool::new(agent.graph.clone(), tools.cancellation.clone()).for_script(),
        ),
    };
    let read = Binding::read(
        agent.graph.clone(),
        tools.ontology.clone(),
        tools.cancellation.clone(),
    );
    let writes = Arc::new(Writes {
        agent: agent.clone(),
        tools: tools.clone(),
        committed: Default::default(),
    });
    let mut bindings: Vec<Arc<dyn AgentTool>> = vec![
        Arc::new(snapshot),
        Arc::new(read),
        Arc::new(search),
        Arc::new(viewpoint),
    ];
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
    ordinary::install(&mut bindings, agent, tools, direct);
    (bindings, writes)
}

fn outcome(is_error: bool, details: &Value, content: &[Content]) -> Result<String, String> {
    if is_error {
        Err(details["error"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| Content::text_only(content, "")))
    } else {
        details["result"]["value"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| "Missing script result".to_string())
    }
}

/// Pi validates and records the original model call. Only the native execution
/// arguments change; the continuation sees the source and Forge's own receipts.
pub(super) fn install(
    turn: &mut Turn,
    agent: &GraphAgent,
    tools: &AgentTools,
    budget: crate::budget::ContextHook,
) {
    use rpi_agent::{AfterToolCallResult, BeforeToolCallResult, TextContentOrImage};
    let source = Arc::new(Mutex::new(json!({"macros":&*agent.macros})));
    let (bindings, writes) = bindings(agent, tools, source.clone(), !budget.force_code_mode);
    turn.context.tools.extend(bindings);
    let calls = Arc::new(refusals::Calls::for_agent(agent));
    turn.emitter = calls.clone();

    // Sequential dispatch shares mutation slots across scripts, not script
    // ordinals, result lists or refusal details.
    let active = Arc::new(Mutex::new(None));
    let begin = active.clone();
    let log = tools.writes.clone();
    turn.config.before_tool_call = Some(Arc::new(move |call, _| {
        let mut update = None;
        if executes(&call.tool_call.name, call.args) {
            let code = call.args["code"].as_str().unwrap();
            // Leave out-of-range source to the native validator unchanged.
            if !code.trim().is_empty() && code.len() <= MAX_CODE_BYTES {
                source.lock().unwrap()["code"] = json!(code);
                *begin.lock().unwrap() = Some(log.script_refusals());
                let mut args = call.args.clone();
                args["code"] = Value::String(program());
                update = Some(BeforeToolCallResult {
                    args: Some(args),
                    ..Default::default()
                });
            }
        }
        Box::pin(async move { update })
    }));
    turn.config.after_tool_call = Some(Arc::new(move |call, _| {
        if call.tool_call.name != "codemode" {
            return Box::pin(async { None });
        }
        let Some(details) = active.lock().unwrap().take() else {
            return Box::pin(async { None });
        };
        let value = outcome(
            call.is_error,
            &call.result.details,
            &call.result.clone().into_content(),
        );
        // Only a successful script's own return value can supply citations.
        if let Ok(text) = &value {
            budget.observe_script_value(text);
        }
        let refused = calls.take_refused();
        let writes = writes.clone();
        Box::pin(async move {
            let committed = std::mem::take(&mut *writes.committed.lock().await);
            let error = value.is_err();
            let mut reply = script_reply(value, &committed, &refused, details());
            // Empty output is valid (including after a write), but tells the
            // issuer nothing about a lookup. Keep saved-program values intact.
            if reply["value"] == "" {
                let writes = if committed.is_empty() {
                    "No committed receipt was returned by this script. Do not claim a save or repeat unverified writes."
                } else {
                    "Check committed receipts. Read back those changes; do not repeat them."
                };
                reply["feedback"] = json!(format!(
                    "Empty return, not evidence of absence or verification. {writes} \
                     Return the awaited result from the outer body: use `return await main();` instead of `main();` if you defined main."
                ));
            } else if !error && !committed.is_empty() {
                reply["feedback"] = json!(
                    "Do not repeat committed writes: another write in this turn is a separate operation. \
                     Answer from verified readback. For missing verification, read only. \
                     Continue any distinct unfinished work."
                );
            }
            Some(AfterToolCallResult {
                content: Some(vec![TextContentOrImage::text(reply.to_string())]),
                is_error: Some(error),
                ..Default::default()
            })
        })
    }));
}

pub(crate) async fn run(
    plugin: Arc<dyn AgentTool>,
    agent: &GraphAgent,
    tools: &AgentTools,
    script: ScriptMacro,
) -> Result<Value, ToolError> {
    if script.code.len() > MAX_CODE_BYTES {
        return Err(ToolError::Input(
            "Macro exceeds 64 KiB of UTF-8 JavaScript".into(),
        ));
    }
    let source = Arc::new(Mutex::new(
        json!({"code":script.code,"params":script.params,"macros":&*agent.macros}),
    ));
    let (bindings, writes) = bindings(agent, tools, source, false);
    let write_refusals = tools.writes.script_refusals();
    let code = program();
    let (result, refused) = execute(plugin, bindings, code)
        .await
        .map_err(|e| ToolError::Diagnostic(e.to_string()))?;
    let details = result.details.unwrap_or_default();
    let outcome = outcome(result.is_error, &details, &result.content);
    let committed = writes.committed.lock().await;
    Ok(script_reply(
        outcome,
        &committed,
        &refused,
        write_refusals(),
    ))
}
