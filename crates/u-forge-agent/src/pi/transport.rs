//! Pi's OpenAI provider owns its HTTP client and keeps the encoder and chunk
//! reducer private. Inject only the chat-completion mapping; Forge owns the wire.
use super::*;
use crate::{
    AgentParams, GraphAgent,
    budget::{ContextHook, estimate_tool_definitions},
};
use futures::{StreamExt, TryStreamExt};
use rpi_ai::{
    Api, AssistantMessage, AssistantMessageEvent as Event,
    AssistantMessageEventStreamProducer as Producer, Content, Context as Conversation, DoneReason,
    Message, Model, event_stream::create_assistant_message_event_stream_with_cancellation,
};
use serde_json::json;
use std::collections::BTreeMap;
use tokio::sync::mpsc;
use u_forge_core::{
    ReasoningPolicy,
    lemonade::{ChatEvent, ChatEventSink, ChatUsage, chat::AgentChat},
    schema::EffectiveOntology,
};

pub(super) struct Snapshot {
    pub model: String,
    pub params: AgentParams,
    pub reasoning: ReasoningPolicy,
    pub ontology: Arc<EffectiveOntology>,
    pub prompt: String,
}

fn wire_message(message: &Message) -> Result<Value> {
    Ok(match message {
        Message::User(user) => {
            json!({"role":"user", "content": user.content.as_text().context("expected text prompt")?})
        }
        Message::Assistant(reply) => {
            let mut message =
                json!({"role":"assistant", "content":Content::text_only(&reply.content, "")});
            let calls = reply.content.iter().filter_map(|part| match part {
                Content::ToolCall(call) => Some(json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments.to_string()}})),
                _ => None,
            }).collect::<Vec<_>>();
            if !calls.is_empty() {
                message["tool_calls"] = Value::Array(calls);
            }
            message
        }
        Message::ToolResult(result) => {
            json!({"role":"tool","tool_call_id":result.tool_call_id,"content":Content::text_only(&result.content, "")})
        }
    })
}

impl Snapshot {
    pub(super) fn fit(
        &self,
        context: &Conversation,
        loaded: Option<usize>,
        citing: bool,
    ) -> Result<(Value, usize)> {
        let mut messages = context
            .messages
            .iter()
            .map(wire_message)
            .collect::<Result<Vec<_>>>()?;
        let tools = context
            .tools
            .iter()
            .map(|tool| json!({"type":"function", "function":tool}))
            .collect::<Vec<_>>();
        let budget = ContextHook::new(
            &self.params,
            self.ontology.clone(),
            context.system_prompt.clone().unwrap_or_default(),
            &self.prompt,
            estimate_tool_definitions(&tools.iter().map(Value::to_string).collect::<Vec<_>>()),
        );
        if let Some(tokens) = loaded {
            budget.set_loaded_context(tokens);
        }
        let (system, input, reserve) = budget.fit_active_turn(&messages, citing)?;
        if !system.is_empty() {
            messages.insert(0, json!({"role":"system","content":system}));
        }
        let mut body = GraphAgent::build_request_additional_params(&self.params, self.reasoning);
        body["model"] = json!(self.model);
        body["stream"] = json!(true);
        body["stream_options"] = json!({"include_usage":true});
        body["messages"] = Value::Array(messages);
        body["tools"] = Value::Array(tools);
        if self.params.assistant_mode == AssistantMode::Code && context.messages.len() == 1 {
            body["tool_choice"] = json!("required");
        }
        if reserve > 0 {
            body["max_tokens"] = json!(reserve);
        }
        if let Some(temp) = self.params.temperature {
            body["temperature"] = json!(temp);
        }
        Ok((body, input))
    }
}

pub(super) enum Route {
    Ordinary(AgentChat, Option<tokio::sync::oneshot::Sender<()>>),
    Staged(Arc<super::staged::Staged>),
}

/// Poll the producer and Pi together under ChatRunContext. A Stop drops the
/// factory, the current stream and the prompt together, not a detached task.
pub(super) async fn drive(
    snapshot: Snapshot,
    route: Route,
    sink: ChatEventSink,
    tool: Arc<dyn AgentTool>,
) -> Result<String> {
    drive_with(snapshot, route, &sink, None, |turn| {
        turn.context.tools.push(tool)
    })
    .await
}

pub(super) const GRAPH_CODE: &str = concat!(
    "Write the async body directly, e.g. `return await graph.read({op:'stats'});` ",
    "If defining main, finish with `return await main();` so the outer body returns evidence. ",
    "Use `return help();` or `return help('graph.read');` for the actual API. ",
    "tools.read returns JSON text. Use await macro(name, params) for saved programs. ",
    "Resolve full names first; a missing exact match is not absence. Ask if unclear. ",
    "For resolved sender a and recipient b, relationships are edges, not graph.items collections. ",
    "For relationship type string type: `const links = []; let offset = 0; do { ",
    "const page = await graph.related(a,offset); if (!page) return {incomplete:true}; ",
    "links.push(...page.items.filter(e => e.direction==='out' && e.to===b.id && e.edge_type===type)); ",
    "offset = page.next_offset; } while (offset !== null);` ",
    "Select e from links by e.from_anchor?.collection and e.from_anchor?.key for keyed sources. ",
    "Personal speech: `return await graph.viewpoint({viewpoint_id:b.id,subject_id:a.id});` ",
    "Use records of kind 'speech', not private GM facts. ",
    "Only for requested edits, merge changed fields (object changes) into existing metadata: ",
    "`await graph.edit({op:'update',version:e.version,edge:{edge_type:e.edge_type,",
    "from:{id:e.from,anchor:e.from_anchor??null},to:{id:e.to,anchor:e.to_anchor??null}},",
    "metadata:{...e.metadata,...changes}});` ",
    "Await writes in order. Only committed receipts establish saves, even after errors. ",
    "Read back with graph.related and return the verified fields. No RegExp. ",
    "Loading the Forge bindings uses one of the 128 native calls."
);

#[cfg(target_arch = "x86_64")]
impl GraphAgent {
    /// Test-only Code turn with the same accepted request and durable binding as Rig.
    pub(crate) fn start_pi_code_reported(
        self: Arc<Self>,
        request: crate::AgentRunRequest,
        binding: u_forge_core::MutationRun,
    ) -> (
        u_forge_core::lemonade::ChatRunHandle,
        crate::WriteReportHandle,
    ) {
        use crate::stream::AgentTools;
        use u_forge_core::lemonade::ChatRunError;
        let mut budget = self.prepare_budget(&request.prompt, &request.params);
        if let Some(id) = binding.selection() {
            budget.bind_selection(id);
        }
        let tools = AgentTools::new(
            binding,
            budget.ontology.clone(),
            request.context.cancellation.clone(),
        );
        let report = tools.writes.handle(self.graph.clone());
        let snapshot = Snapshot {
            model: request.model_id,
            params: request.params,
            reasoning: request.reasoning,
            ontology: tools.ontology.clone(),
            prompt: request.prompt,
        };
        let run = request.context.start_assistant(move |mut sink| async move {
            let chat = sink
                .agent_chat(self.connection.clone().unwrap(), &snapshot.model)
                .await
                .map_err(|e| ChatRunError::Runtime(format!("{e:#}")))?;
            let result = drive_with(
                snapshot,
                Route::Ordinary(chat, None),
                &sink,
                Some(&budget),
                |turn| {
                    turn.context.system_prompt = format!(
                        "{}\nCall codemode with action execute and a JavaScript body in code.\n{}",
                        budget.base_preamble(),
                        include_str!("../code_mode.md")
                    );
                    saved::install(turn, &self, &tools, budget.clone());
                },
            )
            .await;
            self.finish_indexing(&tools).await;
            let answer = result.map_err(|e| ChatRunError::Agent(format!("{e:#}")))?;
            budget.finish_answer(&sink, answer).await
        });
        (run, report)
    }
}

async fn drive_with(
    snapshot: Snapshot,
    mut route: Route,
    sink: &ChatEventSink,
    graph_budget: Option<&ContextHook>,
    configure: impl FnOnce(&mut Turn),
) -> Result<String> {
    let model = Model::new(
        &snapshot.model,
        &snapshot.model,
        Api::OpenaiCompletions,
        "lemonade",
        "",
    );
    let (tx, mut rx) = mpsc::channel(1);
    let mode = snapshot.params.assistant_mode;
    let builder = |executed: Arc<AtomicBool>| {
        let mut turn = Turn::new(
            model.clone(),
            rpi_agent::async_stream_fn(move |_, context, opts| {
                let tx = tx.clone();
                let publish = mode != AssistantMode::Code || executed.load(Ordering::Acquire);
                Box::pin(async move {
                    let (producer, stream) =
                        create_assistant_message_event_stream_with_cancellation(&opts.signal);
                    let _ = tx.send((context.clone(), producer, publish)).await;
                    stream
                })
            }),
        );
        turn.context.system_prompt = snapshot.params.system_prompt.clone().unwrap_or_default();
        configure(&mut turn);
        turn
    };
    let run = prompt(
        builder,
        snapshot.params.assistant_mode,
        vec![],
        || plugin(Path::new(&std::env::var("UFORGE_TEST_PI_PLUGIN")?)),
        &snapshot.prompt,
    );
    let dispatch = async {
        while let Some((mut context, mut producer, publish)) = rx.recv().await {
            // Describe the environment installed for this turn before fit counts
            // and serializes the same declarations. Bare Pi keeps its native API.
            if graph_budget.is_some()
                && let Some(code) = context
                    .tools
                    .iter_mut()
                    .find(|tool| tool.name == "codemode")
            {
                code.description = GRAPH_CODE.into();
            }
            // Only the trailing batch is new. Deliver in the same order as
            // the starts and the transcript, including multi-script replies.
            let batch = context
                .messages
                .rsplit(|m| !matches!(m, Message::ToolResult(_)))
                .next()
                .unwrap_or_default();
            for message in batch {
                if let Message::ToolResult(result) = message {
                    sink.send(ChatEvent::ToolResult {
                        internal_id: result.tool_call_id.clone(),
                        content: Content::text_only(&result.content, ""),
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                }
            }
            // Each dispatch refits its own wire schema, but the script's sources
            // belong to the accepted turn. Read them without consuming the suffix.
            let citing = graph_budget.is_some_and(ContextHook::has_script_sources);
            let (body, input) = snapshot.fit(&context, sink.loaded_context(), citing)?;
            eprintln!(
                "Pi model={} loaded={:?} messages={} input={input} reserve={} tools={:?}",
                snapshot.model,
                sink.loaded_context(),
                context.messages.len(),
                body["max_tokens"],
                context.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
            );
            let mut reply =
                AssistantMessage::empty(model.api.clone(), &model.provider, &model.id, 0);
            producer
                .push(Event::Start {
                    partial: Arc::new(reply.clone()),
                })
                .await;
            let reason = match &mut route {
                Route::Staged(stage) => {
                    let (reason, usage) = stage.turn(body, &snapshot.prompt, &mut reply).await?;
                    if let Some(usage) = usage {
                        record_usage(sink, &mut reply, usage).await?;
                    }
                    if reason == DoneReason::Stop {
                        sink.send(ChatEvent::TextDelta(Content::text_only(&reply.content, "")))
                            .await
                            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                    }
                    reason
                }
                Route::Ordinary(chat, first_delta) => {
                    stream(
                        chat.stream_fitted(body, input),
                        &mut producer,
                        &mut reply,
                        sink,
                        publish,
                        first_delta,
                    )
                    .await?
                }
            };
            for part in &reply.content {
                if let Content::ToolCall(call) = part {
                    sink.send(ChatEvent::ToolCallStart {
                        internal_id: call.id.clone(),
                        name: call.name.clone(),
                        args_display: call.arguments.to_string(),
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                }
            }
            reply.stop_reason = reason.into();
            producer
                .push(Event::Done {
                    reason,
                    message: reply,
                })
                .await;
        }
        Ok(())
    };
    let (messages, ()) = tokio::try_join!(run, dispatch)?;
    let Some(AgentMessage::Assistant(answer)) = messages.last() else {
        anyhow::bail!("incomplete Pi answer");
    };
    ensure!(
        answer.stop_reason == rpi_ai::StopReason::Stop,
        "incomplete Pi answer: {:?}",
        answer.stop_reason
    );
    let text = Content::text_only(&answer.content, "");
    ensure!(!text.is_empty(), "empty Pi answer");
    Ok(text)
}

async fn record_usage(
    sink: &ChatEventSink,
    reply: &mut AssistantMessage,
    usage: ChatUsage,
) -> Result<()> {
    reply.usage.input = usage.prompt_tokens.into();
    reply.usage.output = usage.completion_tokens.into();
    reply.usage.total_tokens = usage.total_tokens.into();
    sink.send(ChatEvent::Usage(usage))
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))
}

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    args: String,
}

async fn stream(
    blocks: impl futures::Stream<Item = Result<Vec<u8>>>,
    producer: &mut Producer,
    reply: &mut AssistantMessage,
    sink: &ChatEventSink,
    publish: bool,
    first_delta: &mut Option<tokio::sync::oneshot::Sender<()>>,
) -> Result<DoneReason> {
    let blocks = blocks
        .map_ok(bytes::Bytes::from)
        .map_err(std::io::Error::other);
    let mut events = std::pin::pin!(sse_stream::SseByteStream::new(blocks));
    let mut calls = BTreeMap::<u64, Call>::new();
    let mut finish = None;
    // [DONE] is not settlement. Wait for AgentChat EOF before giving Pi a
    // terminal message that could start a tool or another dispatch.
    while let Some(event) = events.next().await {
        let Some(data) = event?.data else {
            continue;
        };
        if data == "[DONE]" {
            continue;
        }
        let chunk: Value = serde_json::from_str(&data)?;
        if !chunk["usage"].is_null() {
            let usage: ChatUsage = serde_json::from_value(chunk["usage"].clone())?;
            record_usage(sink, reply, usage).await?;
        }
        let choice = &chunk["choices"][0];
        let delta = &choice["delta"];
        if let Some(text) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            if publish {
                sink.send(ChatEvent::TextDelta(text.into()))
                    .await
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                // The generation Stop fixture pauses *after* publishing, before
                // consuming another delta. ChatRunContext drops this wait on Stop.
                if let Some(ready) = first_delta.take() {
                    let _ = ready.send(());
                    std::future::pending::<()>().await;
                }
            }
            if let Some(Content::Text(part)) = reply.content.last_mut() {
                part.text.push_str(text);
            } else {
                reply.content.push(Content::text(text));
            }
            producer
                .push(Event::TextDelta {
                    content_index: reply.content.len() - 1,
                    delta: text.into(),
                    partial: Arc::new(reply.clone()),
                })
                .await;
        }
        if let Some(parts) = delta["tool_calls"].as_array() {
            for part in parts {
                let call = calls
                    .entry(part["index"].as_u64().context("tool call index")?)
                    .or_default();
                call.id.push_str(part["id"].as_str().unwrap_or_default());
                call.name
                    .push_str(part["function"]["name"].as_str().unwrap_or_default());
                call.args
                    .push_str(part["function"]["arguments"].as_str().unwrap_or_default());
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            finish = Some(reason.to_owned());
        }
    }
    for call in calls.into_values() {
        ensure!(
            !call.id.is_empty() && !call.name.is_empty(),
            "incomplete tool call"
        );
        reply.content.push(Content::tool_call(
            call.id,
            call.name,
            serde_json::from_str(&call.args)?,
        ));
    }
    match finish.as_deref() {
        Some("stop") => Ok(DoneReason::Stop),
        Some("tool_calls") => Ok(DoneReason::ToolUse),
        reason => anyhow::bail!("incomplete completion: {reason:?}"),
    }
}
